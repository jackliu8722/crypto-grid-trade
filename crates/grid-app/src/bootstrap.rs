//! Explicit account startup; callers own the process and polling lifecycle.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use exchange_api::ExchangeAdapter;
use grid_core::grid::generate_grid;
use grid_core::model::ids::{AccountKey, StrategyId, TimestampMillis};
use grid_core::model::market::MarketKind;
use grid_core::polling::{
    OrderSequence, PollingCell, PollingState, validate_polling_config, validate_polling_grid,
};
use grid_runtime::executor::{PollingRuntime, StrategyStatus};
use grid_runtime::poller::{PairPollingConfig, validate_account_config};
use grid_store::layout::validate_id;
use grid_store::state_file::{AccountIdentity, AccountState, StateFile, StateRoot};

use crate::{PreparedAccount, PreparedConfig, PreparedStrategy};

/// Deliberately retain no raw store/Adapter/parser errors: they may contain private data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootstrapError {
    State,
    Config,
    DisabledRequiresStop,
    Rules,
    Grid,
    Worker,
    Runtime,
}
impl std::fmt::Display for BootstrapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "account bootstrap failed: {self:?}")
    }
}
impl std::error::Error for BootstrapError {}

pub struct BootstrappedAccount {
    pub runtime: PollingRuntime,
    /// Exactly the persisted strategy set, including already stopped strategies.
    pub configs: BTreeMap<String, PairPollingConfig>,
}
impl std::fmt::Debug for BootstrappedAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BootstrappedAccount")
            .finish_non_exhaustive()
    }
}

/// Validate the complete configuration and all existing accounts before any Adapter call.
/// Account traversal is ordered by key, and returned runtimes retain their store/root locks.
/// Initialization is atomic per account, not across accounts: a later failure can leave
/// earlier accounts fully initialized. No trading cycle is run, even on partial failure.
pub async fn bootstrap_accounts(
    root: Arc<StateRoot>,
    config: &PreparedConfig,
    adapters: &BTreeMap<AccountKey, &dyn ExchangeAdapter>,
    clock: impl Fn() -> TimestampMillis,
) -> Result<BTreeMap<AccountKey, BootstrappedAccount>, BootstrapError> {
    if config.data_dir.as_os_str().is_empty()
        || config.accounts.is_empty()
        || config.strategies.is_empty()
        || adapters.len() != config.accounts.len()
    {
        return Err(BootstrapError::Config);
    }
    let mut accounts = BTreeMap::new();
    for account in &config.accounts {
        if account.key.exchange_id != "binance"
            || account.request_timeout_ms == 0
            || account.book_max_age_ms == 0
            || crate::endpoint(&account.rest_endpoint).is_err()
            || crate::environment_reference(&account.api_key_env, "api_key_env").is_err()
            || crate::environment_reference(&account.api_secret_env, "api_secret_env").is_err()
            || !adapters.contains_key(&account.key)
            || accounts.insert(&account.key, account).is_some()
        {
            return Err(BootstrapError::Config);
        }
    }
    let mut strategy_ids = BTreeSet::new();
    for strategy in &config.strategies {
        let owner = accounts
            .get(&strategy.account)
            .ok_or(BootstrapError::Config)?;
        if !strategy_ids.insert(&strategy.strategy_id)
            || strategy.polling.request_timeout_ms != owner.request_timeout_ms
            || strategy.polling.book_max_age_ms != owner.book_max_age_ms
            || crate::asset(&strategy.polling.instrument.base_asset, "base_asset").is_err()
            || crate::asset(&strategy.polling.instrument.quote_asset, "quote_asset").is_err()
            || strategy.polling.instrument.base_asset == strategy.polling.instrument.quote_asset
            || strategy.polling.strategy.reprice_wait_ms == 0
        {
            return Err(BootstrapError::Config);
        }
    }
    let mut prepared = BTreeMap::new();
    for (key, account) in &accounts {
        prepared.insert(
            *key,
            prepared_strategies(
                account,
                config.strategies.iter().filter(|s| s.account == **key),
            )?,
        );
    }
    let mut result = BTreeMap::new();
    let mut missing = Vec::new();
    for (key, account) in &accounts {
        let strategies = &prepared[key];
        if let Some(boot) = preflight_account(root.clone(), account, strategies).await? {
            result.insert((*key).clone(), boot);
        } else {
            missing.push((*key, *account));
        }
    }
    for (key, account) in missing {
        if let Some(boot) = initialize_account(
            root.clone(),
            account,
            &prepared[key],
            *adapters.get(key).ok_or(BootstrapError::Config)?,
            &clock,
        )
        .await?
        {
            result.insert(key.clone(), boot);
        }
    }
    Ok(result)
}

/// Open an existing complete account, or explicitly initialize a missing/empty account.
/// A new account with no enabled strategies is inactive (`None`); it is not persisted.
/// This function never runs a trading cycle. Call the returned runtime's normal `run_once`.
/// All file operations run on the blocking pool. The caller must hold the shared root.
/// The input must contain the full configured strategy set for this account; cross-account
/// application preflight remains the caller's responsibility.
pub async fn bootstrap_account<'a>(
    root: Arc<StateRoot>,
    account: &PreparedAccount,
    strategies: impl IntoIterator<Item = &'a PreparedStrategy>,
    adapter: &dyn ExchangeAdapter,
    clock: impl Fn() -> TimestampMillis,
) -> Result<Option<BootstrappedAccount>, BootstrapError> {
    let strategies = prepared_strategies(account, strategies)?;
    if let Some(boot) = preflight_account(root.clone(), account, &strategies).await? {
        return Ok(Some(boot));
    }
    initialize_account(root, account, &strategies, adapter, clock).await
}

async fn preflight_account(
    root: Arc<StateRoot>,
    account: &PreparedAccount,
    strategies: &BTreeMap<&str, &PreparedStrategy>,
) -> Result<Option<BootstrappedAccount>, BootstrapError> {
    let identity = AccountIdentity {
        exchange_id: account.key.exchange_id.clone(),
        account_id: account.key.account_id.clone(),
    };
    let read_root = root.clone();
    let read_identity = identity.clone();
    // MissingState alone cannot prove a new account: marker/lock/tmp/old-layout residues
    // are a failed or incompatible existing account and must never become empty assets.
    let existing = tokio::task::spawn_blocking(move || {
        let layout = read_root.account_layout(&read_identity)?;
        match std::fs::read_dir(&layout.account_dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(grid_store::StoreError::Io("read account directory".into())),
            Ok(mut entries) => match entries.next() {
                None => Ok(None),
                Some(Err(_)) => Err(grid_store::StoreError::Io("read account entry".into())),
                Some(Ok(_)) => {
                    StateFile::open_in_root::<PollingState>(read_root, read_identity).map(Some)
                }
            },
        }
    })
    .await
    .map_err(|_| BootstrapError::Worker)?
    .map_err(|_| BootstrapError::State)?;

    let Some((store, state)) = existing else {
        return Ok(None);
    };
    let configs = existing_configs(&state, strategies)?;
    finish_account(store, configs, strategies).await.map(Some)
}

async fn initialize_account(
    root: Arc<StateRoot>,
    account: &PreparedAccount,
    strategies: &BTreeMap<&str, &PreparedStrategy>,
    adapter: &dyn ExchangeAdapter,
    clock: impl Fn() -> TimestampMillis,
) -> Result<Option<BootstrappedAccount>, BootstrapError> {
    let enabled: Vec<_> = strategies.values().filter(|s| s.enabled).collect();
    if enabled.is_empty() {
        return Ok(None);
    }
    let mut states = BTreeMap::new();
    let mut configs = BTreeMap::new();
    for prepared in enabled {
        let rules = tokio::time::timeout(
            Duration::from_millis(prepared.polling.request_timeout_ms),
            adapter.instrument_rules(&prepared.polling.instrument),
        )
        .await
        .map_err(|_| BootstrapError::Rules)?
        .map_err(|_| BootstrapError::Rules)?;
        let grid = generate_grid(&prepared.grid, &rules).map_err(|_| BootstrapError::Grid)?;
        validate_polling_grid(&grid.prices, &prepared.polling.strategy, &rules)
            .map_err(|_| BootstrapError::Grid)?;
        let state = PollingState {
            account: account.key.clone(),
            strategy_id: StrategyId::new(&prepared.strategy_id),
            instrument: prepared.polling.instrument.clone(),
            config_fingerprint: prepared.polling.config_fingerprint.clone(),
            cells: vec![PollingCell::default(); grid.prices.len() - 1],
            prices: grid.prices,
            stopped: false,
            sequence: OrderSequence {
                prefix: prepared.client_order_prefix.clone(),
                next: 1,
            },
            initialized: false,
            lowest_buy_index: None,
            orders: vec![],
            batches: vec![],
        };
        states.insert(prepared.strategy_id.clone(), state);
        configs.insert(prepared.strategy_id.clone(), prepared.polling.clone());
    }
    let identity = AccountIdentity {
        exchange_id: account.key.exchange_id.clone(),
        account_id: account.key.account_id.clone(),
    };
    let state = AccountState::new(identity.clone(), states, clock().0);
    validate_account_config(&state, &configs).map_err(|_| BootstrapError::Config)?;
    let store =
        tokio::task::spawn_blocking(move || StateFile::initialize_in_root(root, identity, &state))
            .await
            .map_err(|_| BootstrapError::Worker)?
            .map_err(|_| BootstrapError::State)?;
    finish_account(store, configs, strategies).await.map(Some)
}

async fn finish_account(
    store: StateFile,
    configs: BTreeMap<String, PairPollingConfig>,
    strategies: &BTreeMap<&str, &PreparedStrategy>,
) -> Result<BootstrappedAccount, BootstrapError> {
    let runtime = PollingRuntime::from_store(store)
        .await
        .map_err(|_| BootstrapError::Runtime)?;
    // Validate the actual runtime state too, including historical sell-ratio assertions.
    existing_configs(runtime.state(), strategies)?;
    for (id, prepared) in strategies {
        if !prepared.enabled
            && runtime.state().strategies.contains_key(*id)
            && runtime.strategy_status(id) != Some(StrategyStatus::Stopped)
        {
            return Err(BootstrapError::DisabledRequiresStop);
        }
    }
    Ok(BootstrappedAccount { runtime, configs })
}

fn prepared_strategies<'a>(
    account: &PreparedAccount,
    strategies: impl IntoIterator<Item = &'a PreparedStrategy>,
) -> Result<BTreeMap<&'a str, &'a PreparedStrategy>, BootstrapError> {
    let mut by_id = BTreeMap::new();
    let mut instruments = BTreeSet::new();
    if account.key.market != MarketKind::Spot {
        return Err(BootstrapError::Config);
    }
    validate_id(&account.key.exchange_id).map_err(|_| BootstrapError::Config)?;
    validate_id(&account.key.account_id).map_err(|_| BootstrapError::Config)?;
    for strategy in strategies {
        validate_id(&strategy.strategy_id).map_err(|_| BootstrapError::Config)?;
        validate_polling_config(&strategy.polling.strategy).map_err(|_| BootstrapError::Config)?;
        if strategy.account != account.key
            || strategy.polling.instrument.market != account.key.market
            || strategy.polling.config_fingerprint != crate::fingerprint(strategy)
            || strategy.grid.lower >= strategy.grid.upper
            || strategy.grid.grid_count == 0
            || strategy.polling.poll_interval_ms == 0
            || strategy.polling.request_timeout_ms == 0
            || strategy.polling.book_max_age_ms == 0
            || !instruments.insert(&strategy.polling.instrument)
            || by_id
                .insert(strategy.strategy_id.as_str(), strategy)
                .is_some()
        {
            return Err(BootstrapError::Config);
        }
        OrderSequence {
            prefix: strategy.client_order_prefix.clone(),
            next: 1,
        }
        .allocate()
        .map_err(|_| BootstrapError::Config)?;
        if by_id.values().any(|other| {
            other.strategy_id != strategy.strategy_id
                && (other
                    .client_order_prefix
                    .starts_with(&strategy.client_order_prefix)
                    || strategy
                        .client_order_prefix
                        .starts_with(&other.client_order_prefix))
        }) {
            return Err(BootstrapError::Config);
        }
    }
    Ok(by_id)
}

fn existing_configs(
    state: &AccountState<PollingState>,
    prepared: &BTreeMap<&str, &PreparedStrategy>,
) -> Result<BTreeMap<String, PairPollingConfig>, BootstrapError> {
    let mut configs = BTreeMap::new();
    for (id, saved) in &state.strategies {
        let config = prepared.get(id.as_str()).ok_or(BootstrapError::Config)?;
        // Preserve the core generator's inclusive [L, U] semantics: normalization may
        // raise L, and finite-precision arithmetic can leave the last price below U.
        if saved.strategy_id.as_str() != id
            || saved.account != config.account
            || saved.sequence.prefix != config.client_order_prefix
            || saved.prices.len() as u64 != u64::from(config.grid.grid_count) + 1
            || saved.prices.first().is_none_or(|p| *p < config.grid.lower)
            || saved.prices.last().is_none_or(|p| *p > config.grid.upper)
        {
            return Err(BootstrapError::Config);
        }
        configs.insert(id.clone(), config.polling.clone());
    }
    if prepared
        .iter()
        .any(|(id, config)| config.enabled && !state.strategies.contains_key(*id))
    {
        return Err(BootstrapError::Config);
    }
    validate_account_config(state, &configs).map_err(|_| BootstrapError::Config)?;
    Ok(configs)
}
