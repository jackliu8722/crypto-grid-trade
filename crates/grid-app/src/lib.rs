//! Local configuration preparation and explicit account startup.
pub mod application;
pub mod bootstrap;
pub mod control;
pub mod logging;
pub mod runner;
pub mod startup;
pub mod view;
use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use adapter_binance::BinanceAdapter;
use adapter_binance::config::{BinanceConfig, Clock, Credentials, Endpoints};
use adapter_binance::rate_limit::SharedRateLimiter;
use grid_core::grid::{GridMode, GridParams};
use grid_core::model::amount::{Price, QuoteAmount, SellRatio};
use grid_core::model::ids::{AccountKey, InstrumentId};
use grid_core::model::market::MarketKind;
use grid_core::polling::{OrderSequence, PollingConfig, validate_polling_config};
use grid_runtime::poller::PairPollingConfig;
use rust_decimal::Decimal;
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub struct PreparedConfig {
    pub data_dir: PathBuf,
    pub accounts: Vec<PreparedAccount>,
    /// Includes disabled strategies: they still participate in ownership and recovery.
    pub strategies: Vec<PreparedStrategy>,
}

pub struct PreparedAccount {
    pub key: AccountKey,
    pub rest_endpoint: String,
    pub api_key_env: String,
    pub api_secret_env: String,
    pub request_timeout_ms: u64,
    pub book_max_age_ms: u64,
}

impl PreparedAccount {
    /// Bind the prepared REST settings to explicitly supplied credentials and clock.
    pub fn binance_adapter(
        &self,
        credentials: Credentials,
        clock: Clock,
    ) -> Result<BinanceAdapter, ConfigError> {
        BinanceAdapter::with_request_timeout(
            BinanceConfig {
                account: self.key.clone(),
                endpoints: Endpoints {
                    rest: self.rest_endpoint.clone(),
                    ws_streams: String::new(),
                    ws_api: String::new(),
                },
                credentials,
                clock,
            },
            self.request_timeout_ms,
        )
        .map_err(|_| ConfigError::Invalid("binance adapter"))
    }

    /// Bind the prepared REST settings to explicitly supplied credentials, clock and shared limiter.
    pub fn binance_adapter_with_limiter(
        &self,
        credentials: Credentials,
        clock: Clock,
        limiter: Arc<SharedRateLimiter>,
    ) -> Result<BinanceAdapter, ConfigError> {
        BinanceAdapter::with_rate_limiter(
            BinanceConfig {
                account: self.key.clone(),
                endpoints: Endpoints {
                    rest: self.rest_endpoint.clone(),
                    ws_streams: String::new(),
                    ws_api: String::new(),
                },
                credentials,
                clock,
            },
            self.request_timeout_ms,
            limiter,
        )
        .map_err(|_| ConfigError::Invalid("binance adapter"))
    }
}

pub struct PreparedStrategy {
    pub strategy_id: String,
    pub account: AccountKey,
    pub enabled: bool,
    pub client_order_prefix: String,
    /// Exchange rules are required before generating and persisting the fixed price table.
    pub grid: GridParams,
    pub polling: PairPollingConfig,
}

// Debug must never become an accidental config/endpoint/environment disclosure path.
macro_rules! opaque_debug {
    ($($ty:ty),+ $(,)?) => {$(
        impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($ty)).finish_non_exhaustive()
            }
        }
    )+};
}
opaque_debug!(PreparedConfig, PreparedAccount, PreparedStrategy);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    Parse,
    Invalid(&'static str),
    MissingEnvironment(&'static str),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse => f.write_str("invalid TOML configuration"),
            Self::Invalid(field) => write!(f, "invalid configuration: {field}"),
            Self::MissingEnvironment(field) => {
                write!(f, "missing credential environment value: {field}")
            }
        }
    }
}
impl std::error::Error for ConfigError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    data_dir: PathBuf,
    accounts: Vec<RawAccount>,
    strategies: Vec<RawStrategy>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAccount {
    exchange_id: String,
    account_id: String,
    rest_endpoint: String,
    api_key_env: String,
    api_secret_env: String,
    request_timeout_ms: u64,
    book_max_age_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStrategy {
    strategy_id: String,
    exchange_id: String,
    account_id: String,
    base_asset: String,
    quote_asset: String,
    market: String,
    enabled: bool,
    client_order_prefix: String,
    lower_price: String,
    upper_price: String,
    grid_count: u32,
    grid_mode: String,
    grid_quote_amount: String,
    initial_buy_levels: usize,
    sell_ratio: String,
    strategy_budget: String,
    #[serde(default = "default_poll_interval")]
    poll_interval_ms: u64,
    #[serde(default = "default_reprice_wait")]
    reprice_wait_ms: u64,
}

fn default_poll_interval() -> u64 {
    3000
}
fn default_reprice_wait() -> u64 {
    60000
}

fn decimal(value: &str, field: &'static str) -> Result<Decimal, ConfigError> {
    Decimal::from_str_exact(value).map_err(|_| ConfigError::Invalid(field))
}

fn identifier(value: &str, field: &'static str) -> Result<(), ConfigError> {
    // Match grid-store::layout::validate_id for account directories and strategy keys.
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ConfigError::Invalid(field));
    }
    Ok(())
}

fn environment_reference(value: &str, field: &'static str) -> Result<(), ConfigError> {
    if value.is_empty()
        || !value.bytes().enumerate().all(|(index, b)| {
            b == b'_' || b.is_ascii_alphabetic() || (index > 0 && b.is_ascii_digit())
        })
    {
        return Err(ConfigError::Invalid(field));
    }
    Ok(())
}

fn endpoint(value: &str) -> Result<(), ConfigError> {
    if !(value.starts_with("http://") || value.starts_with("https://"))
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(ConfigError::Invalid("rest_endpoint"));
    }
    // Url normalizes empty userinfo away, so reject it before parsing too.
    let authority = value
        .split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .ok_or(ConfigError::Invalid("rest_endpoint"))?;
    if authority.contains('@') {
        return Err(ConfigError::Invalid("rest_endpoint"));
    }
    let url = url::Url::parse(value).map_err(|_| ConfigError::Invalid("rest_endpoint"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ConfigError::Invalid("rest_endpoint"));
    }
    Ok(())
}

fn asset(value: &str, field: &'static str) -> Result<(), ConfigError> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return Err(ConfigError::Invalid(field));
    }
    Ok(())
}

/// v1: each UTF-8 field is preceded by its u64 big-endian byte length.
/// Decimal normalization makes equivalent spellings identical across restarts.
/// Business timers participate; enabled, paths, endpoint, credential references and
/// transport freshness/timeout do not change persisted grid/order ownership.
fn fingerprint(strategy: &PreparedStrategy) -> String {
    let grid = &strategy.grid;
    let polling = &strategy.polling;
    let business = &polling.strategy;
    let fields = [
        "grid-config-v1".to_owned(),
        strategy.strategy_id.clone(),
        strategy.account.exchange_id.clone(),
        strategy.account.account_id.clone(),
        "spot".to_owned(),
        polling.instrument.base_asset.clone(),
        polling.instrument.quote_asset.clone(),
        strategy.client_order_prefix.clone(),
        grid.lower.get().normalize().to_string(),
        grid.upper.get().normalize().to_string(),
        grid.grid_count.to_string(),
        match grid.mode {
            GridMode::Arithmetic => "arithmetic",
            GridMode::Geometric => "geometric",
        }
        .to_owned(),
        business.grid_quote_amount.get().normalize().to_string(),
        business.initial_buy_levels.to_string(),
        business.sell_ratio.get().normalize().to_string(),
        business.strategy_budget.get().normalize().to_string(),
        polling.poll_interval_ms.to_string(),
        business.reprice_wait_ms.to_string(),
    ];
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    format!("v1:{:x}", hash.finalize())
}

/// Resolve only credential presence; neither the config nor errors retain credential values.
/// The caller supplies the resolver, avoiding process-global environment mutation in tests.
pub fn prepare_config(
    input: &str,
    mut env_present: impl FnMut(&str) -> bool,
) -> Result<PreparedConfig, ConfigError> {
    // Never expose the parser error: it can contain source lines and attacker-controlled keys.
    let raw: RawConfig = toml::from_str(input).map_err(|_| ConfigError::Parse)?;
    if raw.data_dir.as_os_str().is_empty() {
        return Err(ConfigError::Invalid("data_dir"));
    }
    if raw.accounts.is_empty() {
        return Err(ConfigError::Invalid("accounts"));
    }
    if raw.strategies.is_empty() {
        return Err(ConfigError::Invalid("strategies"));
    }
    let mut accounts = Vec::new();
    let mut account_keys = BTreeSet::new();
    for account in raw.accounts {
        if account.exchange_id != "binance" {
            return Err(ConfigError::Invalid("exchange_id"));
        }
        identifier(&account.account_id, "account_id")?;
        endpoint(&account.rest_endpoint)?;
        environment_reference(&account.api_key_env, "api_key_env")?;
        environment_reference(&account.api_secret_env, "api_secret_env")?;
        if account.request_timeout_ms == 0 {
            return Err(ConfigError::Invalid("request_timeout_ms"));
        }
        if account.book_max_age_ms == 0 {
            return Err(ConfigError::Invalid("book_max_age_ms"));
        }
        let key = AccountKey::new(account.exchange_id, account.account_id, MarketKind::Spot);
        if !account_keys.insert(key.clone()) {
            return Err(ConfigError::Invalid("accounts"));
        }
        if !env_present(&account.api_key_env) {
            return Err(ConfigError::MissingEnvironment("api_key_env"));
        }
        if !env_present(&account.api_secret_env) {
            return Err(ConfigError::MissingEnvironment("api_secret_env"));
        }
        accounts.push(PreparedAccount {
            key,
            rest_endpoint: account.rest_endpoint,
            api_key_env: account.api_key_env,
            api_secret_env: account.api_secret_env,
            request_timeout_ms: account.request_timeout_ms,
            book_max_age_ms: account.book_max_age_ms,
        });
    }
    let mut strategies: Vec<PreparedStrategy> = Vec::new();
    let mut strategy_ids = BTreeSet::new();
    let mut instruments = BTreeSet::new();
    for strategy in raw.strategies {
        identifier(&strategy.strategy_id, "strategy_id")?;
        identifier(&strategy.account_id, "account_id")?;
        if !strategy_ids.insert(strategy.strategy_id.clone()) {
            return Err(ConfigError::Invalid("strategy_id"));
        }
        asset(&strategy.base_asset, "base_asset")?;
        asset(&strategy.quote_asset, "quote_asset")?;
        if strategy.base_asset == strategy.quote_asset {
            return Err(ConfigError::Invalid("base_asset"));
        }
        OrderSequence {
            prefix: strategy.client_order_prefix.clone(),
            next: 0,
        }
        .allocate()
        .map_err(|_| ConfigError::Invalid("client_order_prefix"))?;
        let account = AccountKey::new(strategy.exchange_id, strategy.account_id, MarketKind::Spot);
        let owner = accounts
            .iter()
            .find(|candidate| candidate.key == account)
            .ok_or(ConfigError::Invalid("account_id"))?;
        if strategies.iter().any(|existing| {
            existing.account == account
                && (existing
                    .client_order_prefix
                    .starts_with(&strategy.client_order_prefix)
                    || strategy
                        .client_order_prefix
                        .starts_with(&existing.client_order_prefix))
        }) {
            return Err(ConfigError::Invalid("client_order_prefix"));
        }
        if strategy.market != "spot" {
            return Err(ConfigError::Invalid("market"));
        }
        let mode = match strategy.grid_mode.as_str() {
            "arithmetic" => GridMode::Arithmetic,
            "geometric" => GridMode::Geometric,
            _ => return Err(ConfigError::Invalid("grid_mode")),
        };
        let price = |value: &str, field| {
            Price::new(decimal(value, field)?).map_err(|_| ConfigError::Invalid(field))
        };
        let quote = |value: &str, field| {
            QuoteAmount::new(decimal(value, field)?).map_err(|_| ConfigError::Invalid(field))
        };
        let mut prepared = PreparedStrategy {
            strategy_id: strategy.strategy_id,
            account,
            enabled: strategy.enabled,
            client_order_prefix: strategy.client_order_prefix,
            grid: GridParams {
                mode,
                lower: price(&strategy.lower_price, "lower_price")?,
                upper: price(&strategy.upper_price, "upper_price")?,
                grid_count: strategy.grid_count,
            },
            polling: PairPollingConfig {
                instrument: InstrumentId::new(
                    strategy.base_asset,
                    strategy.quote_asset,
                    MarketKind::Spot,
                ),
                config_fingerprint: String::new(),
                strategy: PollingConfig {
                    grid_quote_amount: quote(&strategy.grid_quote_amount, "grid_quote_amount")?,
                    sell_ratio: SellRatio::new(decimal(&strategy.sell_ratio, "sell_ratio")?)
                        .map_err(|_| ConfigError::Invalid("sell_ratio"))?,
                    strategy_budget: quote(&strategy.strategy_budget, "strategy_budget")?,
                    initial_buy_levels: strategy.initial_buy_levels,
                    reprice_wait_ms: strategy.reprice_wait_ms,
                },
                poll_interval_ms: strategy.poll_interval_ms,
                request_timeout_ms: owner.request_timeout_ms,
                book_max_age_ms: owner.book_max_age_ms,
            },
        };
        if prepared.grid.lower >= prepared.grid.upper || prepared.grid.grid_count == 0 {
            return Err(ConfigError::Invalid("grid"));
        }
        validate_polling_config(&prepared.polling.strategy)
            .map_err(|_| ConfigError::Invalid("strategy"))?;
        if prepared.polling.poll_interval_ms == 0 {
            return Err(ConfigError::Invalid("poll_interval_ms"));
        }
        if prepared.polling.strategy.reprice_wait_ms == 0 {
            return Err(ConfigError::Invalid("reprice_wait_ms"));
        }
        if !instruments.insert((
            prepared.account.clone(),
            prepared.polling.instrument.clone(),
        )) {
            return Err(ConfigError::Invalid("instrument"));
        }
        prepared.polling.config_fingerprint = fingerprint(&prepared);
        strategies.push(prepared);
    }
    Ok(PreparedConfig {
        data_dir: raw.data_dir,
        accounts,
        strategies,
    })
}
