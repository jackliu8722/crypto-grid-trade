//! One application owner for account runtimes, adapters and the shared state-root lock.
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use adapter_binance::rate_limit::SharedRateLimiter;
use exchange_api::ExchangeAdapter;
use grid_core::model::ids::{AccountKey, TimestampMillis};
use grid_core::polling::PollingState;
use grid_runtime::executor::{ExecutionError, PairExecution, StrategyStatus};
use grid_store::state_file::{AccountState, StateRoot};

use crate::PreparedConfig;
use crate::bootstrap::{BootstrapError, BootstrappedAccount, bootstrap_accounts};
use crate::startup::Startup;

/// Static categories only: runtime errors may contain private strings or local paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountRunError {
    Store,
    Core,
    InvalidState,
    WorkerFailed,
    ReopenRequired,
}
impl fmt::Display for AccountRunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "account run failed: {self:?}")
    }
}
impl std::error::Error for AccountRunError {}
impl From<ExecutionError> for AccountRunError {
    fn from(error: ExecutionError) -> Self {
        match error {
            ExecutionError::Store(_) => Self::Store,
            ExecutionError::Core(_) => Self::Core,
            ExecutionError::InvalidState(_) => Self::InvalidState,
            ExecutionError::WorkerFailed => Self::WorkerFailed,
            ExecutionError::ReopenRequired => Self::ReopenRequired,
        }
    }
}

/// Static categories only; no target identifiers or raw runtime errors are retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplicationStopError {
    UnknownStrategy,
    Runtime(AccountRunError),
}
impl fmt::Display for ApplicationStopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "application stop failed: {self:?}")
    }
}
impl std::error::Error for ApplicationStopError {}

pub struct AccountRunReport {
    result: Result<BTreeMap<String, PairExecution>, AccountRunError>,
}
impl AccountRunReport {
    /// Inspect typed outcomes explicitly. Nested query errors can contain private data;
    /// callers must not directly format or log them. Render static categories instead.
    pub fn result(&self) -> &Result<BTreeMap<String, PairExecution>, AccountRunError> {
        &self.result
    }
}
impl fmt::Debug for AccountRunReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountRunReport").finish_non_exhaustive()
    }
}

struct OwnedAccount {
    adapter: Arc<dyn ExchangeAdapter>,
    boot: Option<BootstrappedAccount>,
}

pub struct Application {
    accounts: BTreeMap<AccountKey, OwnedAccount>,
    rate_limiter: Option<Arc<SharedRateLimiter>>,
    // Retain the root even when every new strategy is disabled and has no runtime.
    _root: Arc<StateRoot>,
}
impl Application {
    /// Complete all-account local preflight and initialization before allowing a pass.
    /// The caller acquires the root and explicitly supplies adapters and credentials.
    /// Construction never runs a trading cycle; an error may leave initialized accounts.
    pub async fn new(
        root: Arc<StateRoot>,
        config: &PreparedConfig,
        adapters: BTreeMap<AccountKey, Arc<dyn ExchangeAdapter>>,
        clock: impl Fn() -> TimestampMillis,
    ) -> Result<Self, BootstrapError> {
        Self::build(root, config, adapters, None, clock).await
    }

    /// Construct the owner from a prepared startup bundle, sharing its in-memory rate limiter.
    /// Existing-account restarts keep local preflight zero-HTTP; `run_once` serially primes
    /// exchange rate limits before the first poll if no account needed fresh initialization.
    pub async fn from_startup(
        root: Arc<StateRoot>,
        startup: &Startup,
        clock: impl Fn() -> TimestampMillis,
    ) -> Result<Self, BootstrapError> {
        Self::with_rate_limiter(
            root,
            &startup.config,
            startup.adapters.clone(),
            startup.rate_limiter.clone(),
            clock,
        )
        .await
    }

    pub async fn with_rate_limiter(
        root: Arc<StateRoot>,
        config: &PreparedConfig,
        adapters: BTreeMap<AccountKey, Arc<dyn ExchangeAdapter>>,
        rate_limiter: Arc<SharedRateLimiter>,
        clock: impl Fn() -> TimestampMillis,
    ) -> Result<Self, BootstrapError> {
        Self::build(root, config, adapters, Some(rate_limiter), clock).await
    }

    async fn build(
        root: Arc<StateRoot>,
        config: &PreparedConfig,
        adapters: BTreeMap<AccountKey, Arc<dyn ExchangeAdapter>>,
        rate_limiter: Option<Arc<SharedRateLimiter>>,
        clock: impl Fn() -> TimestampMillis,
    ) -> Result<Self, BootstrapError> {
        let borrowed = adapters
            .iter()
            .map(|(key, adapter)| (key.clone(), adapter.as_ref()))
            .collect();
        let mut boots = bootstrap_accounts(root.clone(), config, &borrowed, clock).await?;
        let accounts = adapters
            .into_iter()
            .map(|(key, adapter)| {
                let boot = boots.remove(&key);
                (key, OwnedAccount { adapter, boot })
            })
            .collect();
        Ok(Self {
            accounts,
            rate_limiter,
            _root: root,
        })
    }

    pub fn account_state(&self, key: &AccountKey) -> Option<&AccountState<PollingState>> {
        self.accounts
            .get(key)?
            .boot
            .as_ref()
            .map(|boot| boot.runtime.state())
    }

    pub fn account_states(
        &self,
    ) -> impl Iterator<Item = (&AccountKey, Option<&AccountState<PollingState>>)> {
        self.accounts
            .iter()
            .map(|(key, account)| (key, account.boot.as_ref().map(|boot| boot.runtime.state())))
    }

    pub fn find_strategy_account(&self, id: &str) -> Option<AccountKey> {
        self.accounts.iter().find_map(|(key, account)| {
            account
                .boot
                .as_ref()?
                .runtime
                .strategy_status(id)
                .map(|_| key.clone())
        })
    }

    pub fn has_blocked_account(&self) -> bool {
        self.accounts.values().any(|account| {
            account
                .boot
                .as_ref()
                .is_some_and(|b| b.runtime.is_blocked())
        })
    }

    pub fn next_due_at(&self) -> Option<TimestampMillis> {
        self.accounts
            .values()
            .filter_map(|account| {
                let boot = account.boot.as_ref()?;
                boot.runtime.next_due_at(&boot.configs)
            })
            .min()
    }

    /// Inspect the existing runtime status without IO or a separate lifecycle.
    pub fn strategy_status(&self, key: &AccountKey, id: &str) -> Option<StrategyStatus> {
        self.accounts
            .get(key)?
            .boot
            .as_ref()?
            .runtime
            .strategy_status(id)
    }

    pub fn strategy_has_deferred(&self, key: &AccountKey, id: &str) -> bool {
        self.accounts
            .get(key)
            .and_then(|account| account.boot.as_ref())
            .is_some_and(|boot| boot.runtime.has_deferred(id))
    }

    /// Persist only the stop intent; success does not mean all orders are terminal.
    /// Later ordinary `run_once` passes query, cancel and save final facts. Unknown
    /// accounts, uninitialized accounts and unsaved strategies perform no IO.
    pub async fn request_stop(
        &mut self,
        key: &AccountKey,
        id: &str,
        at: TimestampMillis,
    ) -> Result<(), ApplicationStopError> {
        let boot = self
            .accounts
            .get_mut(key)
            .and_then(|account| account.boot.as_mut())
            .filter(|boot| boot.runtime.strategy_status(id).is_some())
            .ok_or(ApplicationStopError::UnknownStrategy)?;
        boot.runtime
            .request_stop(id, at)
            .await
            .map_err(|error| ApplicationStopError::Runtime(AccountRunError::from(error)))
    }

    pub async fn request_stop_by_id(
        &mut self,
        id: &str,
        at: TimestampMillis,
    ) -> Result<StrategyStatus, ApplicationStopError> {
        let key = self
            .find_strategy_account(id)
            .ok_or(ApplicationStopError::UnknownStrategy)?;
        self.request_stop(&key, id, at).await?;
        self.strategy_status(&key, id)
            .ok_or(ApplicationStopError::UnknownStrategy)
    }

    /// Sequentially invoke the existing runtime once for each active account, in key
    /// order. An account failure is reported without preventing later accounts' passes.
    /// A failed or cancelled runtime is retained with its existing fail-closed barrier;
    /// this owner never reopens or automatically resumes it.
    pub async fn run_once(
        &mut self,
        clock: impl Fn() -> TimestampMillis,
    ) -> BTreeMap<AccountKey, AccountRunReport> {
        self.prime_rate_limits().await;
        let mut reports = BTreeMap::new();
        for (key, account) in &mut self.accounts {
            if let Some(boot) = &mut account.boot {
                let result = boot
                    .runtime
                    .run_once(account.adapter.as_ref(), &clock, &boot.configs)
                    .await
                    .map_err(AccountRunError::from);
                reports.insert(key.clone(), AccountRunReport { result });
            }
        }
        reports
    }

    /// Reopened accounts skip `exchangeInfo` during local preflight; serially try eligible
    /// non-blocked accounts before the first poll until `limiter.is_initialized()` becomes true
    /// so one failing or blocked account cannot starve later healthy accounts.
    async fn prime_rate_limits(&self) {
        let Some(limiter) = &self.rate_limiter else {
            return;
        };
        if limiter.is_initialized() {
            return;
        }
        for account in self.accounts.values() {
            if limiter.is_initialized() {
                break;
            }
            let Some(boot) = account.boot.as_ref() else {
                continue;
            };
            if boot.runtime.is_blocked() {
                continue;
            }
            let Some(config) = boot.configs.iter().find_map(|(id, config)| {
                (boot.runtime.strategy_status(id) != Some(StrategyStatus::Stopped))
                    .then_some(config)
            }) else {
                continue;
            };
            let _ = tokio::time::timeout(
                Duration::from_millis(config.request_timeout_ms),
                account.adapter.instrument_rules(&config.instrument),
            )
            .await;
        }
    }
}
impl fmt::Debug for Application {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Application").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use exchange_api::AdapterError;
    use grid_runtime::poller::{PollError, QueryKind};

    #[test]
    fn report_debug_never_formats_nested_private_adapter_errors() {
        let report = AccountRunReport {
            result: Ok(BTreeMap::from([(
                "strategy".into(),
                PairExecution::QueryFailed(PollError::Adapter {
                    kind: QueryKind::OpenOrders,
                    error: AdapterError::Unavailable("private-response-sentinel".into()),
                }),
            )])),
        };
        assert_eq!(format!("{report:?}"), "AccountRunReport { .. }");
        assert!(matches!(
            &report.result().as_ref().unwrap()["strategy"],
            PairExecution::QueryFailed(PollError::Adapter {
                kind: QueryKind::OpenOrders,
                ..
            })
        ));
    }

    #[test]
    fn fatal_error_categories_discard_raw_details() {
        for (source, expected) in [
            (
                ExecutionError::Store(grid_store::StoreError::Io("private-path-sentinel".into())),
                AccountRunError::Store,
            ),
            (
                ExecutionError::Core(grid_core::model::CoreError::StateConflict(
                    "private-state-sentinel".into(),
                )),
                AccountRunError::Core,
            ),
            (
                ExecutionError::InvalidState(PollError::InvalidObservation(
                    "private-observation-sentinel",
                )),
                AccountRunError::InvalidState,
            ),
            (ExecutionError::WorkerFailed, AccountRunError::WorkerFailed),
            (
                ExecutionError::ReopenRequired,
                AccountRunError::ReopenRequired,
            ),
        ] {
            let error = AccountRunError::from(source);
            assert_eq!(error, expected);
            assert!(!format!("{error:?} {error}").contains("private-"));
        }
    }
}
