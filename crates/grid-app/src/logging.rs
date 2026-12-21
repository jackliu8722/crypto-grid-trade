//! Non-authoritative query/error metadata (`status.json`) and redacted dual-sink business logging.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use grid_core::model::amount::{BaseQty, Price};
use grid_core::model::ids::{AccountKey, TimestampMillis};
use grid_core::model::order::OrderSide;
use grid_core::polling::{PlaceRejection, PollingReceipt, PollingStatus};
use grid_runtime::executor::{PairExecution, StrategyStatus};
use grid_runtime::poller::{PollError, QueryKind};
use grid_store::layout::validate_id;
use serde::{Deserialize, Serialize};

use crate::application::{AccountRunError, AccountRunReport, Application};
use crate::control::StopOutcome;
use crate::runner::LoopExit;

const OBSERVABILITY_SCHEMA_VERSION: u32 = 1;
pub const STATUS_META_FILE: &str = "status.json";
const STATUS_META_TEMP_FILE: &str = "status.json.tmp";
pub const LOGS_DIR_NAME: &str = "logs";
pub const LOG_FILE_NAME: &str = "grid.log";

/// Static error marker for unavailable or corrupt non-authoritative observability state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObservabilityUnavailable;
impl std::fmt::Display for ObservabilityUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("observability metadata unavailable")
    }
}
impl std::error::Error for ObservabilityUnavailable {}

/// Closed static error categories for observability and logs; never retain raw strings or paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LastErrorCode {
    QueryTimeoutOpenOrders,
    QueryTimeoutOrder,
    QueryTimeoutFills,
    QueryTimeoutRules,
    QueryTimeoutBook,
    QueryRateLimited,
    QueryLocalDeferred,
    ActionLocalDeferred,
    QueryUnauthorized,
    QueryUnavailable,
    QueryInvalidObservation,
    QueryConfigError,
    QueryOwnershipError,
    QueryCoreError,
    QueryUnsupported,
    AccountStoreError,
    AccountCoreError,
    AccountInvalidState,
    AccountWorkerFailed,
    AccountReopenRequired,
}

impl LastErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QueryTimeoutOpenOrders => "query_timeout_open_orders",
            Self::QueryTimeoutOrder => "query_timeout_order",
            Self::QueryTimeoutFills => "query_timeout_fills",
            Self::QueryTimeoutRules => "query_timeout_rules",
            Self::QueryTimeoutBook => "query_timeout_book",
            Self::QueryRateLimited => "query_rate_limited",
            Self::QueryLocalDeferred => "query_local_deferred",
            Self::ActionLocalDeferred => "action_local_deferred",
            Self::QueryUnauthorized => "query_unauthorized",
            Self::QueryUnavailable => "query_unavailable",
            Self::QueryInvalidObservation => "query_invalid_observation",
            Self::QueryConfigError => "query_config_error",
            Self::QueryOwnershipError => "query_ownership_error",
            Self::QueryCoreError => "query_core_error",
            Self::QueryUnsupported => "query_unsupported",
            Self::AccountStoreError => "account_store_error",
            Self::AccountCoreError => "account_core_error",
            Self::AccountInvalidState => "account_invalid_state",
            Self::AccountWorkerFailed => "account_worker_failed",
            Self::AccountReopenRequired => "account_reopen_required",
        }
    }
}

impl From<&PollError> for LastErrorCode {
    fn from(error: &PollError) -> Self {
        match error {
            PollError::Config(_) => Self::QueryConfigError,
            PollError::Ownership => Self::QueryOwnershipError,
            PollError::InvalidObservation(_) => Self::QueryInvalidObservation,
            PollError::Core(_) => Self::QueryCoreError,
            PollError::Timeout(kind) => match kind {
                QueryKind::OpenOrders => Self::QueryTimeoutOpenOrders,
                QueryKind::Order => Self::QueryTimeoutOrder,
                QueryKind::Fills => Self::QueryTimeoutFills,
                QueryKind::Rules => Self::QueryTimeoutRules,
                QueryKind::Book => Self::QueryTimeoutBook,
            },
            PollError::Adapter { error, .. } => match error {
                exchange_api::AdapterError::RateLimited { .. } => Self::QueryRateLimited,
                exchange_api::AdapterError::LocalDeferred { .. } => Self::QueryLocalDeferred,
                exchange_api::AdapterError::Unauthorized => Self::QueryUnauthorized,
                exchange_api::AdapterError::Unsupported => Self::QueryUnsupported,
                exchange_api::AdapterError::Unavailable(_)
                | exchange_api::AdapterError::OutcomeUnknown
                | exchange_api::AdapterError::InvalidOrder(_)
                | exchange_api::AdapterError::MakerWouldTake
                | exchange_api::AdapterError::InsufficientFunds => Self::QueryUnavailable,
            },
        }
    }
}

impl From<AccountRunError> for LastErrorCode {
    fn from(error: AccountRunError) -> Self {
        match error {
            AccountRunError::Store => Self::AccountStoreError,
            AccountRunError::Core => Self::AccountCoreError,
            AccountRunError::InvalidState => Self::AccountInvalidState,
            AccountRunError::WorkerFailed => Self::AccountWorkerFailed,
            AccountRunError::ReopenRequired => Self::AccountReopenRequired,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyObservability {
    pub last_query_at: Option<u64>,
    pub last_error: Option<LastErrorCode>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountObservability {
    pub last_query_at: Option<u64>,
    pub last_error: Option<LastErrorCode>,
    pub strategies: BTreeMap<String, StrategyObservability>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservabilityFile {
    pub schema_version: u32,
    pub accounts: BTreeMap<String, AccountObservability>,
}

impl Default for ObservabilityFile {
    fn default() -> Self {
        Self {
            schema_version: OBSERVABILITY_SCHEMA_VERSION,
            accounts: BTreeMap::new(),
        }
    }
}

/// Read `<data_dir>/status.json` read-only. Absent file returns `Ok(None)`; corrupt,
/// symlinked, hardlinked, wrong-permission or invalid-ID metadata fails cleanly.
pub fn read_observability(
    root: &Path,
) -> Result<Option<ObservabilityFile>, ObservabilityUnavailable> {
    let root_meta = fs::symlink_metadata(root).map_err(|_| ObservabilityUnavailable)?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(ObservabilityUnavailable);
    }
    let path = root.join(STATUS_META_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) => check_plain_private_file(&meta)?,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ObservabilityUnavailable),
    }
    let bytes = fs::read(&path).map_err(|_| ObservabilityUnavailable)?;
    let file: ObservabilityFile =
        serde_json::from_slice(&bytes).map_err(|_| ObservabilityUnavailable)?;
    if file.schema_version != OBSERVABILITY_SCHEMA_VERSION {
        return Err(ObservabilityUnavailable);
    }
    for (account_id, account) in &file.accounts {
        validate_id(account_id).map_err(|_| ObservabilityUnavailable)?;
        for strategy_id in account.strategies.keys() {
            validate_id(strategy_id).map_err(|_| ObservabilityUnavailable)?;
        }
    }
    Ok(Some(file))
}

fn check_plain_private_file(meta: &fs::Metadata) -> Result<(), ObservabilityUnavailable> {
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(ObservabilityUnavailable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.nlink() != 1 || (meta.permissions().mode() & 0o777) != 0o600 {
            return Err(ObservabilityUnavailable);
        }
    }
    Ok(())
}

fn check_writable_plain_target(path: &Path) -> Result<(), ObservabilityUnavailable> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(ObservabilityUnavailable);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() != 1 {
                    return Err(ObservabilityUnavailable);
                }
            }
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ObservabilityUnavailable),
    }
}

pub struct StatusMetaStore {
    root: PathBuf,
    file: ObservabilityFile,
    dirty: bool,
}

impl StatusMetaStore {
    pub async fn load_or_empty(root: &Path) -> Self {
        let root_buf = root.to_path_buf();
        let file = tokio::task::spawn_blocking(move || read_observability(&root_buf))
            .await
            .ok()
            .and_then(|res| res.ok())
            .flatten()
            .unwrap_or_default();
        Self {
            root: root.to_path_buf(),
            file,
            dirty: false,
        }
    }

    pub fn record_pass(
        &mut self,
        pre: &PassSnapshot,
        reports: &BTreeMap<AccountKey, AccountRunReport>,
        at: TimestampMillis,
    ) {
        let before = self.file.clone();
        for (account_key, report) in reports {
            if validate_id(&account_key.account_id).is_err() {
                continue;
            }
            let entry = self
                .file
                .accounts
                .entry(account_key.account_id.clone())
                .or_default();
            match report.result() {
                Ok(pair_map) => {
                    entry.last_error = None;
                    for (strategy_id, execution) in pair_map {
                        if validate_id(strategy_id).is_err() {
                            continue;
                        }
                        let pre_info = pre
                            .strategies
                            .get(&(account_key.clone(), strategy_id.clone()));
                        let already_stopped = pre_info.is_some_and(|s| s.already_stopped);
                        let was_deferred = pre_info.is_some_and(|s| s.was_deferred);
                        let strat = entry.strategies.entry(strategy_id.clone()).or_default();
                        match execution {
                            PairExecution::NotDue { .. } => {}
                            PairExecution::Executed { .. } => {
                                if !already_stopped {
                                    strat.last_error = None;
                                    if !was_deferred {
                                        strat.last_query_at = Some(at.0);
                                        entry.last_query_at = Some(at.0);
                                    }
                                }
                            }
                            PairExecution::Deferred { .. } => {
                                strat.last_error = Some(LastErrorCode::ActionLocalDeferred);
                                if !was_deferred {
                                    strat.last_query_at = Some(at.0);
                                    entry.last_query_at = Some(at.0);
                                }
                            }
                            PairExecution::QueryFailed(error) => {
                                strat.last_query_at = Some(at.0);
                                strat.last_error = Some(LastErrorCode::from(error));
                                entry.last_query_at = Some(at.0);
                            }
                        }
                    }
                }
                Err(account_error) => {
                    entry.last_error = Some(LastErrorCode::from(*account_error));
                }
            }
        }
        if self.file != before {
            self.dirty = true;
        }
    }

    pub fn record_account_error(&mut self, account_key: &AccountKey, error: AccountRunError) {
        if validate_id(&account_key.account_id).is_err() {
            return;
        }
        let code = LastErrorCode::from(error);
        let entry = self
            .file
            .accounts
            .entry(account_key.account_id.clone())
            .or_default();
        if entry.last_error != Some(code) {
            entry.last_error = Some(code);
            self.dirty = true;
        }
    }

    pub async fn persist(&mut self) -> Result<(), ObservabilityUnavailable> {
        if !self.dirty {
            return Ok(());
        }
        let root = self.root.clone();
        let bytes = serde_json::to_vec(&self.file).map_err(|_| ObservabilityUnavailable)?;
        let res = tokio::task::spawn_blocking(move || persist_sync(&root, &bytes))
            .await
            .map_err(|_| ObservabilityUnavailable)?;
        if res.is_ok() {
            self.dirty = false;
        }
        res
    }
}

fn persist_sync(root: &Path, bytes: &[u8]) -> Result<(), ObservabilityUnavailable> {
    let root_meta = fs::symlink_metadata(root).map_err(|_| ObservabilityUnavailable)?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(ObservabilityUnavailable);
    }
    let final_path = root.join(STATUS_META_FILE);
    let temp_path = root.join(STATUS_META_TEMP_FILE);
    check_writable_plain_target(&final_path)?;
    check_writable_plain_target(&temp_path)?;

    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&temp_path)
        .map_err(|_| ObservabilityUnavailable)?;
    enforce_mode_0600(&file)?;
    file.write_all(bytes)
        .map_err(|_| ObservabilityUnavailable)?;
    file.sync_all().map_err(|_| ObservabilityUnavailable)?;
    drop(file);
    fs::rename(&temp_path, &final_path).map_err(|_| ObservabilityUnavailable)?;
    let dir = File::open(root).map_err(|_| ObservabilityUnavailable)?;
    dir.sync_all().map_err(|_| ObservabilityUnavailable)?;
    Ok(())
}

fn enforce_mode_0600(file: &File) -> Result<(), ObservabilityUnavailable> {
    let meta = file.metadata().map_err(|_| ObservabilityUnavailable)?;
    if !meta.is_file() {
        return Err(ObservabilityUnavailable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.nlink() != 1 {
            return Err(ObservabilityUnavailable);
        }
        if (meta.permissions().mode() & 0o777) != 0o600 {
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            file.set_permissions(perms)
                .map_err(|_| ObservabilityUnavailable)?;
        }
    }
    Ok(())
}

#[derive(Clone)]
struct OrderPreSnapshot {
    status: PollingStatus,
    fills_len: usize,
}

#[derive(Clone)]
struct BatchPreSnapshot {
    complete: bool,
}

#[derive(Clone)]
struct StrategyPreSnapshot {
    already_stopped: bool,
    was_deferred: bool,
    orders: BTreeMap<String, OrderPreSnapshot>,
    batches: BTreeMap<String, BatchPreSnapshot>,
}

/// Pre-pass runtime facts used to emit accurate order-fill, resolution and batch deltas.
pub struct PassSnapshot {
    strategies: BTreeMap<(AccountKey, String), StrategyPreSnapshot>,
}

impl PassSnapshot {
    pub fn capture(app: &Application) -> Self {
        let mut strategies = BTreeMap::new();
        for (account_key, state_opt) in app.account_states() {
            let Some(account_state) = state_opt else {
                continue;
            };
            for (strategy_id, state) in &account_state.strategies {
                let already_stopped =
                    app.strategy_status(account_key, strategy_id) == Some(StrategyStatus::Stopped);
                let was_deferred = app.strategy_has_deferred(account_key, strategy_id);
                let orders = state
                    .orders
                    .iter()
                    .map(|order| {
                        (
                            order.key.client_order_id.clone(),
                            OrderPreSnapshot {
                                status: order.status,
                                fills_len: order.fills.len(),
                            },
                        )
                    })
                    .collect();
                let batches = state
                    .batches
                    .iter()
                    .map(|batch| {
                        (
                            batch.buy_order_id.clone(),
                            BatchPreSnapshot {
                                complete: batch.complete,
                            },
                        )
                    })
                    .collect();
                strategies.insert(
                    (account_key.clone(), strategy_id.clone()),
                    StrategyPreSnapshot {
                        already_stopped,
                        was_deferred,
                        orders,
                        batches,
                    },
                );
            }
        }
        Self { strategies }
    }
}

struct LogWriter {
    terminal: Box<dyn Write + Send>,
    file: Option<File>,
    file_path: PathBuf,
    warned_file_error: bool,
}

impl LogWriter {
    fn open(root: &Path, mut terminal: Box<dyn Write + Send>) -> Self {
        let logs_dir = root.join(LOGS_DIR_NAME);
        let file_path = logs_dir.join(LOG_FILE_NAME);
        match open_private_log_file(root, &logs_dir, &file_path) {
            Ok(file) => Self {
                terminal,
                file: Some(file),
                file_path,
                warned_file_error: false,
            },
            Err(ObservabilityUnavailable) => {
                let _ = writeln!(
                    terminal,
                    "level=warn event=log_file_write_failed reason=io_error"
                );
                let _ = terminal.flush();
                Self {
                    terminal,
                    file: None,
                    file_path,
                    warned_file_error: true,
                }
            }
        }
    }

    fn write_lines(&mut self, lines: Vec<String>) {
        for line in lines {
            let _ = writeln!(self.terminal, "{line}");
            if let Some(file) = self.file.as_mut() {
                let write_res = if verify_open_log_target(&self.file_path).is_ok() {
                    writeln!(file, "{line}").and_then(|()| file.flush())
                } else {
                    Err(std::io::Error::other("invalid log target"))
                };
                if write_res.is_err() {
                    self.file = None;
                    if !self.warned_file_error {
                        self.warned_file_error = true;
                        let _ = writeln!(
                            self.terminal,
                            "level=warn event=log_file_write_failed reason=io_error"
                        );
                    }
                }
            }
        }
        let _ = self.terminal.flush();
    }
}

fn open_private_log_file(
    root: &Path,
    logs_dir: &Path,
    file_path: &Path,
) -> Result<File, ObservabilityUnavailable> {
    let root_meta = fs::symlink_metadata(root).map_err(|_| ObservabilityUnavailable)?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(ObservabilityUnavailable);
    }
    match fs::symlink_metadata(logs_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(ObservabilityUnavailable);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if (meta.permissions().mode() & 0o777) != 0o700 {
                    let mut perms = meta.permissions();
                    perms.set_mode(0o700);
                    fs::set_permissions(logs_dir, perms).map_err(|_| ObservabilityUnavailable)?;
                }
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder
                .create(logs_dir)
                .map_err(|_| ObservabilityUnavailable)?;
        }
        Err(_) => return Err(ObservabilityUnavailable),
    }
    check_writable_plain_target(file_path)?;
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(file_path).map_err(|_| ObservabilityUnavailable)?;
    enforce_mode_0600(&file)?;
    Ok(file)
}

fn verify_open_log_target(file_path: &Path) -> Result<(), ObservabilityUnavailable> {
    let meta = fs::symlink_metadata(file_path).map_err(|_| ObservabilityUnavailable)?;
    check_plain_private_file(&meta)
}

/// Redacted single-line business logger writing to terminal (`stderr`) and `<data_dir>/logs/grid.log`.
/// Buffers lines in memory synchronously and writes them on `spawn_blocking` during `flush()`.
pub struct BusinessLogger {
    writer: Option<LogWriter>,
    pending: Vec<String>,
}

impl BusinessLogger {
    pub async fn open(root: &Path, terminal: Box<dyn Write + Send>) -> Self {
        let root_buf = root.to_path_buf();
        let writer = tokio::task::spawn_blocking(move || LogWriter::open(&root_buf, terminal))
            .await
            .ok();
        Self {
            writer,
            pending: Vec::new(),
        }
    }

    pub fn log_started(&mut self, ts: TimestampMillis, accounts: usize, strategies: usize) {
        self.pending.push(format!(
            "ts={} level=info event=runtime_started accounts={} strategies={}",
            ts.0, accounts, strategies
        ));
    }

    pub fn log_stop_requested(
        &mut self,
        ts: TimestampMillis,
        strategy_id: &str,
        outcome: StopOutcome,
    ) {
        if validate_id(strategy_id).is_err() {
            return;
        }
        self.pending.push(format!(
            "ts={} level=info event=strategy_stop_requested strategy={} outcome={}",
            ts.0,
            strategy_id,
            stop_outcome_str(outcome)
        ));
    }

    pub fn log_exited(&mut self, ts: TimestampMillis, exit: LoopExit) {
        let reason = match exit {
            LoopExit::Idle => "idle",
            LoopExit::AllAccountsBlocked => "all_accounts_blocked",
            LoopExit::StoppedByCaller => "stopped_by_caller",
            LoopExit::SignalShutdown => "signal_shutdown",
        };
        let level = if matches!(exit, LoopExit::AllAccountsBlocked) {
            "warn"
        } else {
            "info"
        };
        self.pending.push(format!(
            "ts={} level={} event=runtime_exited reason={}",
            ts.0, level, reason
        ));
    }

    pub fn log_warning(&mut self, ts: TimestampMillis, event: &'static str, reason: &'static str) {
        self.pending.push(format!(
            "ts={} level=warn event={} reason={}",
            ts.0, event, reason
        ));
    }

    pub fn log_pass(
        &mut self,
        ts: TimestampMillis,
        pre: &PassSnapshot,
        app: &Application,
        reports: &BTreeMap<AccountKey, AccountRunReport>,
    ) {
        for (account_key, report) in reports {
            if validate_id(&account_key.account_id).is_err() {
                continue;
            }
            let acct = &account_key.account_id;
            match report.result() {
                Err(error) => {
                    self.pending.push(format!(
                        "ts={} level=error event=account_error account={} reason={}",
                        ts.0,
                        acct,
                        LastErrorCode::from(*error).as_str()
                    ));
                }
                Ok(pair_map) => {
                    let post_account = app.account_state(account_key);
                    for (strategy_id, execution) in pair_map {
                        if validate_id(strategy_id).is_err() {
                            continue;
                        }
                        let pre_strat = pre
                            .strategies
                            .get(&(account_key.clone(), strategy_id.clone()));
                        let post_strat = post_account.and_then(|a| a.strategies.get(strategy_id));
                        let pair_label = post_strat.map_or_else(
                            || "UNKNOWN".to_owned(),
                            |s| format!("{}/{}", s.instrument.base_asset, s.instrument.quote_asset),
                        );

                        match execution {
                            PairExecution::NotDue { .. } => {}
                            PairExecution::QueryFailed(error) => {
                                self.pending.push(format!(
                                    "ts={} level=warn event=query_failed account={} strategy={} pair={} reason={}",
                                    ts.0,
                                    acct,
                                    strategy_id,
                                    pair_label,
                                    LastErrorCode::from(error).as_str()
                                ));
                            }
                            PairExecution::Executed { receipts }
                            | PairExecution::Deferred { receipts, .. } => {
                                if let Some(post_state) = post_strat {
                                    self.log_state_deltas(
                                        ts,
                                        acct,
                                        strategy_id,
                                        &pair_label,
                                        pre_strat,
                                        post_state,
                                    );
                                    self.log_receipts(
                                        ts,
                                        acct,
                                        strategy_id,
                                        &pair_label,
                                        post_state,
                                        receipts,
                                    );
                                }
                                if let PairExecution::Deferred { retry_at, .. } = execution {
                                    self.pending.push(format!(
                                        "ts={} level=info event=action_deferred account={} strategy={} pair={} retry_at={} reason=local_rate_limit",
                                        ts.0, acct, strategy_id, pair_label, retry_at.0
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn log_state_deltas(
        &mut self,
        ts: TimestampMillis,
        account_id: &str,
        strategy_id: &str,
        pair_label: &str,
        pre_strat: Option<&StrategyPreSnapshot>,
        post_state: &grid_core::polling::PollingState,
    ) {
        let mut seen_orders = BTreeSet::new();
        for order in &post_state.orders {
            let cid = &order.key.client_order_id;
            if validate_id(cid).is_err() {
                continue;
            }
            seen_orders.insert(cid.as_str());
            let pre_order = pre_strat.and_then(|s| s.orders.get(cid));
            let pre_fills = pre_order.map_or(0, |o| o.fills_len);
            if order.fills.len() > pre_fills {
                let qty_sum = order.gross_qty().ok();
                self.pending.push(format!(
                    "ts={} level=info event=order_fill account={} strategy={} pair={} order={} side={} target_price={} actual_price={} fills={} filled_qty={} status={}",
                    ts.0,
                    account_id,
                    strategy_id,
                    pair_label,
                    cid,
                    side_str(order.side),
                    order.target_price,
                    order.price,
                    order.fills.len(),
                    qty_sum.map_or_else(|| "unknown".to_owned(), |q| q.to_string()),
                    polling_status_str(order.status)
                ));
            }
            if let Some(prev) = pre_order
                && prev.status == PollingStatus::Unknown
                && order.status != PollingStatus::Unknown
            {
                self.pending.push(format!(
                    "ts={} level=info event=unknown_resolved account={} strategy={} pair={} order={} outcome={}",
                    ts.0,
                    account_id,
                    strategy_id,
                    pair_label,
                    cid,
                    polling_status_str(order.status)
                ));
            }
        }
        for batch in &post_state.batches {
            if validate_id(&batch.buy_order_id).is_err() {
                continue;
            }
            let pre_batch = pre_strat.and_then(|s| s.batches.get(&batch.buy_order_id));
            match pre_batch {
                None => {
                    self.pending.push(format!(
                        "ts={} level=info event=batch_created account={} strategy={} pair={} batch={} target_price={} actual_received={} planned_sell={}",
                        ts.0,
                        account_id,
                        strategy_id,
                        pair_label,
                        batch.buy_order_id,
                        batch.target_price,
                        batch.actual_received,
                        batch.planned_sell
                    ));
                }
                Some(prev) if !prev.complete && batch.complete => {
                    self.pending.push(format!(
                        "ts={} level=info event=batch_completed account={} strategy={} pair={} batch={} target_price={} sold_qty={}",
                        ts.0,
                        account_id,
                        strategy_id,
                        pair_label,
                        batch.buy_order_id,
                        batch.target_price,
                        batch.sold_qty
                    ));
                }
                Some(_) => {}
            }
        }
    }

    fn log_receipts(
        &mut self,
        ts: TimestampMillis,
        account_id: &str,
        strategy_id: &str,
        pair_label: &str,
        post_state: &grid_core::polling::PollingState,
        receipts: &[(String, PollingReceipt)],
    ) {
        let cancel_reason = if post_state.stopped {
            "stop"
        } else {
            "reprice"
        };
        for (cid, receipt) in receipts {
            if validate_id(cid).is_err() {
                continue;
            }
            let order_meta = post_state
                .orders
                .iter()
                .find(|o| &o.key.client_order_id == cid);
            let side = order_meta.map_or("Unknown", |o| side_str(o.side));
            let target_price: Option<Price> = order_meta.map(|o| o.target_price);
            let actual_price: Option<Price> = order_meta.map(|o| o.price);
            let qty: Option<BaseQty> = order_meta.map(|o| o.qty);
            let target_str = target_price.map_or_else(|| "unknown".to_owned(), |p| p.to_string());
            let actual_str = actual_price.map_or_else(|| "unknown".to_owned(), |p| p.to_string());
            let qty_str = qty.map_or_else(|| "unknown".to_owned(), |q| q.to_string());

            match receipt {
                PollingReceipt::PlaceAccepted => {
                    self.pending.push(format!(
                        "ts={} level=info event=order_place_accepted account={} strategy={} pair={} order={} side={} target_price={} actual_price={} qty={} action=place outcome=accepted",
                        ts.0, account_id, strategy_id, pair_label, cid, side, target_str, actual_str, qty_str
                    ));
                }
                PollingReceipt::PlaceRejected { reason } => {
                    self.pending.push(format!(
                        "ts={} level=warn event=order_place_rejected account={} strategy={} pair={} order={} side={} target_price={} actual_price={} qty={} action=place outcome=rejected reason={}",
                        ts.0,
                        account_id,
                        strategy_id,
                        pair_label,
                        cid,
                        side,
                        target_str,
                        actual_str,
                        qty_str,
                        place_rejection_str(*reason)
                    ));
                }
                PollingReceipt::PlaceUnknown => {
                    self.pending.push(format!(
                        "ts={} level=warn event=order_place_unknown account={} strategy={} pair={} order={} side={} target_price={} actual_price={} qty={} action=place outcome=unknown reason=uncertain_submit",
                        ts.0, account_id, strategy_id, pair_label, cid, side, target_str, actual_str, qty_str
                    ));
                }
                PollingReceipt::CancelConfirmed { filled_qty } => {
                    self.pending.push(format!(
                        "ts={} level=info event=order_cancel_confirmed account={} strategy={} pair={} order={} side={} target_price={} actual_price={} filled_qty={} action=cancel outcome=confirmed reason={}",
                        ts.0, account_id, strategy_id, pair_label, cid, side, target_str, actual_str, filled_qty, cancel_reason
                    ));
                }
                PollingReceipt::CancelUnknown => {
                    self.pending.push(format!(
                        "ts={} level=warn event=order_cancel_unknown account={} strategy={} pair={} order={} side={} target_price={} actual_price={} action=cancel outcome=unknown reason=uncertain_cancel",
                        ts.0, account_id, strategy_id, pair_label, cid, side, target_str, actual_str
                    ));
                }
            }
        }
    }

    pub async fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let Some(mut writer) = self.writer.take() else {
            self.pending.clear();
            return;
        };
        let lines = std::mem::take(&mut self.pending);
        let returned = tokio::task::spawn_blocking(move || {
            writer.write_lines(lines);
            writer
        })
        .await;
        if let Ok(writer) = returned {
            self.writer = Some(writer);
        }
    }
}

const fn side_str(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "Buy",
        OrderSide::Sell => "Sell",
    }
}

const fn polling_status_str(status: PollingStatus) -> &'static str {
    match status {
        PollingStatus::Prepared => "Prepared",
        PollingStatus::Unknown => "Unknown",
        PollingStatus::Open => "Open",
        PollingStatus::PartiallyFilled => "PartiallyFilled",
        PollingStatus::PendingCancel => "PendingCancel",
        PollingStatus::Filled => "Filled",
        PollingStatus::Canceled => "Canceled",
        PollingStatus::Expired => "Expired",
        PollingStatus::Rejected => "Rejected",
    }
}

const fn place_rejection_str(reason: PlaceRejection) -> &'static str {
    match reason {
        PlaceRejection::MakerWouldTake => "maker_would_take",
        PlaceRejection::InsufficientFunds => "insufficient_funds",
        PlaceRejection::InvalidOrder => "invalid_order",
        PlaceRejection::Unsupported => "unsupported",
        PlaceRejection::StaleBook => "stale_book",
    }
}

const fn stop_outcome_str(outcome: StopOutcome) -> &'static str {
    match outcome {
        StopOutcome::Stopping => "stopping",
        StopOutcome::Stopped => "stopped",
        StopOutcome::UnknownStrategy => "unknown_strategy",
        StopOutcome::ReopenRequired => "reopen_required",
        StopOutcome::RuntimeError => "runtime_error",
    }
}
