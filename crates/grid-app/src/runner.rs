//! Single-owner timed polling loop and startup-to-loop application entry point.
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use adapter_binance::config::Clock;
use grid_core::model::ids::{AccountKey, TimestampMillis};
use grid_runtime::executor::StrategyStatus;
use grid_store::state_file::StateRoot;
use tokio::sync::watch;

use crate::ConfigError;
use crate::application::{AccountRunError, AccountRunReport, Application, ApplicationStopError};
use crate::bootstrap::BootstrapError;
use crate::control::{ControlConnection, ControlServer, StopOutcome};
use crate::logging::{BusinessLogger, PassSnapshot, StatusMetaStore};
use crate::startup::prepare_startup;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopExit {
    /// No active strategies remain (all stopped or disabled).
    Idle,
    /// Every active account entered the fail-closed reopen barrier.
    AllAccountsBlocked,
    /// Caller stop predicate terminated the loop cleanly.
    StoppedByCaller,
    /// Process termination signal (`SIGINT` / `SIGTERM`) stopped the loop cleanly.
    SignalShutdown,
}

/// Static error categories only: never retain file paths, credentials or raw payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunError {
    Config(ConfigError),
    StateRoot,
    ControlSocket,
    Bootstrap(BootstrapError),
    AllAccountsBlocked,
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => error.fmt(f),
            Self::StateRoot => f.write_str("cannot open or lock state root"),
            Self::ControlSocket => f.write_str("cannot bind control socket"),
            Self::Bootstrap(error) => error.fmt(f),
            Self::AllAccountsBlocked => f.write_str("all active accounts require reopen"),
        }
    }
}
impl std::error::Error for RunError {}

struct LoopTelemetry {
    logger: BusinessLogger,
    status: StatusMetaStore,
}

struct ControlStopReport {
    strategy_id: String,
    account: Option<AccountKey>,
    outcome: StopOutcome,
    account_error: Option<AccountRunError>,
}

/// Drive `Application::run_once` at the earliest active pair/defer deadline without
/// busy polling or burst catch-up after slow passes.
pub async fn run_loop<F, Fut>(
    app: &mut Application,
    clock: impl Fn() -> TimestampMillis,
    sleep: F,
    should_stop: impl FnMut(&BTreeMap<AccountKey, AccountRunReport>) -> bool,
) -> LoopExit
where
    F: FnMut(Duration) -> Fut,
    Fut: Future<Output = ()>,
{
    run_loop_observed(app, clock, sleep, None, None, None, should_stop).await
}

/// Same polling loop as `run_loop`, wired with optional local control server and OS signal
/// shutdown notification. Signals interrupt inter-poll sleep immediately and let any
/// active `run_once` pass finish saving safely without triggering `ReopenRequired`.
pub async fn run_loop_controlled<F, Fut>(
    app: &mut Application,
    clock: impl Fn() -> TimestampMillis,
    sleep: F,
    control: Option<&ControlServer>,
    shutdown: Option<watch::Receiver<bool>>,
    should_stop: impl FnMut(&BTreeMap<AccountKey, AccountRunReport>) -> bool,
) -> LoopExit
where
    F: FnMut(Duration) -> Fut,
    Fut: Future<Output = ()>,
{
    run_loop_observed(app, clock, sleep, control, shutdown, None, should_stop).await
}

async fn run_loop_observed<F, Fut>(
    app: &mut Application,
    clock: impl Fn() -> TimestampMillis,
    mut sleep: F,
    control: Option<&ControlServer>,
    mut shutdown: Option<watch::Receiver<bool>>,
    mut telemetry: Option<&mut LoopTelemetry>,
    mut should_stop: impl FnMut(&BTreeMap<AccountKey, AccountRunReport>) -> bool,
) -> LoopExit
where
    F: FnMut(Duration) -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        if is_shutdown(&shutdown) {
            return LoopExit::SignalShutdown;
        }
        drain_control(control, &shutdown, app, &clock, telemetry.as_deref_mut()).await;
        if is_shutdown(&shutdown) {
            return LoopExit::SignalShutdown;
        }
        let Some(due) = app.next_due_at() else {
            return if app.has_blocked_account() {
                LoopExit::AllAccountsBlocked
            } else {
                LoopExit::Idle
            };
        };
        let now = clock();
        if due > now {
            let sleep_fut = sleep(Duration::from_millis(due.0 - now.0));
            enum WaitOutcome {
                Elapsed,
                Control(ControlConnection),
                AcceptError,
                Shutdown,
            }
            let outcome = tokio::select! {
                biased;
                _ = wait_shutdown(shutdown.as_mut()) => WaitOutcome::Shutdown,
                accepted = accept_control(control) => match accepted {
                    Ok(conn) => WaitOutcome::Control(conn),
                    Err(()) => WaitOutcome::AcceptError,
                },
                _ = sleep_fut => WaitOutcome::Elapsed,
            };
            match outcome {
                WaitOutcome::Shutdown => return LoopExit::SignalShutdown,
                WaitOutcome::Control(conn) => {
                    if let Some(report) = handle_control_connection(conn, app, &clock).await
                        && let Some(tel) = telemetry.as_deref_mut()
                    {
                        record_control_telemetry(tel, clock(), report).await;
                    }
                    continue;
                }
                WaitOutcome::AcceptError => {
                    tokio::select! {
                        biased;
                        _ = wait_shutdown(shutdown.as_mut()) => return LoopExit::SignalShutdown,
                        _ = tokio::time::sleep(Duration::from_millis(50)) => continue,
                    }
                }
                WaitOutcome::Elapsed => {}
            }
        }
        if is_shutdown(&shutdown) {
            return LoopExit::SignalShutdown;
        }
        let pre = PassSnapshot::capture(app);
        let reports = app.run_once(&clock).await;
        if let Some(tel) = telemetry.as_deref_mut() {
            let after_ts = clock();
            tel.logger.log_pass(after_ts, &pre, app, &reports);
            tel.status.record_pass(&pre, &reports, after_ts);
            if tel.status.persist().await.is_err() {
                tel.logger
                    .log_warning(after_ts, "status_meta_write_failed", "io_error");
            }
            tel.logger.flush().await;
        }
        if is_shutdown(&shutdown) {
            return LoopExit::SignalShutdown;
        }
        if should_stop(&reports) {
            return LoopExit::StoppedByCaller;
        }
    }
}

/// Prepare configuration and credentials once, acquire the shared state root, bind
/// `<data_dir>/control.sock`, bootstrap accounts, and run the timed polling loop with
/// `tokio::time::sleep`, `SIGINT`/`SIGTERM` handling, `status.json`, and redacted logging.
pub async fn run_configured(
    input: &str,
    resolve_env: impl FnMut(&str) -> Option<String>,
    clock: Clock,
) -> Result<LoopExit, RunError> {
    let (shutdown, signal_task) = spawn_signal_watcher();
    let result = run_configured_observed(
        input,
        resolve_env,
        clock,
        tokio::time::sleep,
        shutdown,
        Box::new(std::io::stderr()),
        |_| false,
    )
    .await;
    signal_task.abort();
    result
}

/// Same startup and execution pipeline as `run_configured`, with injected sleep and stop
/// predicate for deterministic testing (without binding control socket or writing logs).
pub async fn run_configured_with<F, Fut>(
    input: &str,
    resolve_env: impl FnMut(&str) -> Option<String>,
    clock: Clock,
    sleep: F,
    should_stop: impl FnMut(&BTreeMap<AccountKey, AccountRunReport>) -> bool,
) -> Result<LoopExit, RunError>
where
    F: FnMut(Duration) -> Fut,
    Fut: Future<Output = ()>,
{
    let startup = prepare_startup(input, resolve_env, clock.clone()).map_err(RunError::Config)?;
    let data_dir = startup.config.data_dir.clone();
    let root = tokio::task::spawn_blocking(move || StateRoot::create(data_dir))
        .await
        .map_err(|_| RunError::StateRoot)?
        .map_err(|_| RunError::StateRoot)?;
    let root = Arc::new(root);
    let boot_clock = clock.clone();
    let mut app =
        Application::from_startup(root, &startup, move || TimestampMillis(boot_clock.now_ms()))
            .await
            .map_err(RunError::Bootstrap)?;
    let loop_clock = clock;
    let exit = run_loop(
        &mut app,
        move || TimestampMillis(loop_clock.now_ms()),
        sleep,
        should_stop,
    )
    .await;
    drop(app);
    if exit == LoopExit::AllAccountsBlocked {
        return Err(RunError::AllAccountsBlocked);
    }
    Ok(exit)
}

/// Same startup and execution pipeline as `run_configured`, binding `<data_dir>/control.sock`,
/// updating `status.json`, and writing `<data_dir>/logs/grid.log` while discarding terminal output.
pub async fn run_configured_controlled<F, Fut>(
    input: &str,
    resolve_env: impl FnMut(&str) -> Option<String>,
    clock: Clock,
    sleep: F,
    shutdown: watch::Receiver<bool>,
    should_stop: impl FnMut(&BTreeMap<AccountKey, AccountRunReport>) -> bool,
) -> Result<LoopExit, RunError>
where
    F: FnMut(Duration) -> Fut,
    Fut: Future<Output = ()>,
{
    run_configured_observed(
        input,
        resolve_env,
        clock,
        sleep,
        shutdown,
        Box::new(std::io::sink()),
        should_stop,
    )
    .await
}

/// Full startup-to-loop pipeline with injectable clock, sleep, shutdown signal, terminal log
/// sink and stop predicate for deterministic observability and error-isolation testing.
pub async fn run_configured_observed<F, Fut>(
    input: &str,
    resolve_env: impl FnMut(&str) -> Option<String>,
    clock: Clock,
    sleep: F,
    shutdown: watch::Receiver<bool>,
    terminal: Box<dyn Write + Send>,
    should_stop: impl FnMut(&BTreeMap<AccountKey, AccountRunReport>) -> bool,
) -> Result<LoopExit, RunError>
where
    F: FnMut(Duration) -> Fut,
    Fut: Future<Output = ()>,
{
    let startup = prepare_startup(input, resolve_env, clock.clone()).map_err(RunError::Config)?;
    let data_dir = startup.config.data_dir.clone();
    let root_dir = data_dir.clone();
    let root = tokio::task::spawn_blocking(move || StateRoot::create(root_dir))
        .await
        .map_err(|_| RunError::StateRoot)?
        .map_err(|_| RunError::StateRoot)?;
    let root = Arc::new(root);
    let boot_clock = clock.clone();
    let mut app =
        Application::from_startup(root, &startup, move || TimestampMillis(boot_clock.now_ms()))
            .await
            .map_err(RunError::Bootstrap)?;
    let control = match ControlServer::bind_async(data_dir.clone()).await {
        Ok(control) => control,
        Err(_) => {
            drop(app);
            return Err(RunError::ControlSocket);
        }
    };
    let logger = BusinessLogger::open(&data_dir, terminal).await;
    let status = StatusMetaStore::load_or_empty(&data_dir).await;
    let mut telemetry = LoopTelemetry { logger, status };

    telemetry.logger.log_started(
        TimestampMillis(clock.now_ms()),
        startup.config.accounts.len(),
        startup.config.strategies.len(),
    );
    telemetry.logger.flush().await;

    let loop_clock = clock.clone();
    let exit = run_loop_observed(
        &mut app,
        move || TimestampMillis(loop_clock.now_ms()),
        sleep,
        Some(&control),
        Some(shutdown),
        Some(&mut telemetry),
        should_stop,
    )
    .await;
    telemetry
        .logger
        .log_exited(TimestampMillis(clock.now_ms()), exit);
    telemetry.logger.flush().await;
    control.close().await;
    drop(app);
    if exit == LoopExit::AllAccountsBlocked {
        return Err(RunError::AllAccountsBlocked);
    }
    Ok(exit)
}

async fn accept_control(control: Option<&ControlServer>) -> Result<ControlConnection, ()> {
    match control {
        Some(server) => server.accept().await,
        None => std::future::pending().await,
    }
}

async fn drain_control(
    control: Option<&ControlServer>,
    shutdown: &Option<watch::Receiver<bool>>,
    app: &mut Application,
    clock: &impl Fn() -> TimestampMillis,
    mut telemetry: Option<&mut LoopTelemetry>,
) {
    let Some(server) = control else {
        return;
    };
    for _ in 0..16 {
        if is_shutdown(shutdown) {
            return;
        }
        let conn = tokio::select! {
            biased;
            accepted = server.accept() => match accepted {
                Ok(conn) => conn,
                Err(()) => return,
            },
            _ = std::future::ready(()) => return,
        };
        if let Some(report) = handle_control_connection(conn, app, clock).await
            && let Some(tel) = telemetry.as_deref_mut()
        {
            record_control_telemetry(tel, clock(), report).await;
        }
    }
}

async fn record_control_telemetry(
    tel: &mut LoopTelemetry,
    at: TimestampMillis,
    report: ControlStopReport,
) {
    tel.logger
        .log_stop_requested(at, &report.strategy_id, report.outcome);
    if let (Some(account_key), Some(account_error)) = (report.account, report.account_error) {
        tel.status.record_account_error(&account_key, account_error);
        if tel.status.persist().await.is_err() {
            tel.logger
                .log_warning(at, "status_meta_write_failed", "io_error");
        }
    }
    tel.logger.flush().await;
}

async fn handle_control_connection(
    conn: ControlConnection,
    app: &mut Application,
    clock: &impl Fn() -> TimestampMillis,
) -> Option<ControlStopReport> {
    let mut target_account: Option<AccountKey> = None;
    let mut runtime_error: Option<AccountRunError> = None;
    let res = conn
        .handle(|strategy_id| {
            let found_account = app.find_strategy_account(&strategy_id);
            let acc_slot = &mut target_account;
            let err_slot = &mut runtime_error;
            async move {
                *acc_slot = found_account;
                let now = clock();
                match app.request_stop_by_id(&strategy_id, now).await {
                    Ok(StrategyStatus::Stopped) => StopOutcome::Stopped,
                    Ok(StrategyStatus::Running | StrategyStatus::Stopping) => StopOutcome::Stopping,
                    Err(ApplicationStopError::UnknownStrategy) => StopOutcome::UnknownStrategy,
                    Err(ApplicationStopError::Runtime(err)) => {
                        *err_slot = Some(err);
                        match err {
                            AccountRunError::ReopenRequired => StopOutcome::ReopenRequired,
                            _ => StopOutcome::RuntimeError,
                        }
                    }
                }
            }
        })
        .await;
    res.map(|(strategy_id, outcome)| ControlStopReport {
        strategy_id,
        account: target_account,
        outcome,
        account_error: runtime_error,
    })
}

async fn wait_shutdown(rx: Option<&mut watch::Receiver<bool>>) {
    match rx {
        Some(rx) => loop {
            if *rx.borrow_and_update() {
                return;
            }
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        },
        None => std::future::pending::<()>().await,
    }
}

fn is_shutdown(rx: &Option<watch::Receiver<bool>>) -> bool {
    rx.as_ref().is_some_and(|rx| *rx.borrow())
}

fn spawn_signal_watcher() -> (watch::Receiver<bool>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = watch::channel(false);
    let handle = tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            let ctrl_c = tokio::signal::ctrl_c();
            tokio::select! {
                _ = ctrl_c => {}
                _ = async {
                    match sigterm.as_mut() {
                        Some(sig) => {
                            let _ = sig.recv().await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                } => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = tx.send(true);
    });
    (rx, handle)
}
