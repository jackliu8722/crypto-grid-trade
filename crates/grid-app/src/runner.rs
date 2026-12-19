//! Single-owner timed polling loop and startup-to-loop application entry point.
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use adapter_binance::config::Clock;
use grid_core::model::ids::{AccountKey, TimestampMillis};
use grid_store::state_file::StateRoot;

use crate::ConfigError;
use crate::application::{AccountRunReport, Application};
use crate::bootstrap::BootstrapError;
use crate::startup::prepare_startup;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopExit {
    /// No active strategies remain (all stopped or disabled).
    Idle,
    /// Every active account entered the fail-closed reopen barrier.
    AllAccountsBlocked,
    /// Caller stop predicate terminated the loop cleanly.
    StoppedByCaller,
}

/// Static error categories only: never retain file paths, credentials or raw payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunError {
    Config(ConfigError),
    StateRoot,
    Bootstrap(BootstrapError),
    AllAccountsBlocked,
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => error.fmt(f),
            Self::StateRoot => f.write_str("cannot open or lock state root"),
            Self::Bootstrap(error) => error.fmt(f),
            Self::AllAccountsBlocked => f.write_str("all active accounts require reopen"),
        }
    }
}
impl std::error::Error for RunError {}

/// Drive `Application::run_once` at the earliest active pair/defer deadline without
/// busy polling or burst catch-up after slow passes.
pub async fn run_loop<F, Fut>(
    app: &mut Application,
    clock: impl Fn() -> TimestampMillis,
    mut sleep: F,
    mut should_stop: impl FnMut(&BTreeMap<AccountKey, AccountRunReport>) -> bool,
) -> LoopExit
where
    F: FnMut(Duration) -> Fut,
    Fut: Future<Output = ()>,
{
    loop {
        let Some(due) = app.next_due_at() else {
            return if app.has_blocked_account() {
                LoopExit::AllAccountsBlocked
            } else {
                LoopExit::Idle
            };
        };
        let now = clock();
        if due > now {
            sleep(Duration::from_millis(due.0 - now.0)).await;
        }
        let reports = app.run_once(&clock).await;
        if should_stop(&reports) {
            return LoopExit::StoppedByCaller;
        }
    }
}

/// Prepare configuration and credentials once, acquire the shared state root,
/// bootstrap accounts, and run the timed polling loop with `tokio::time::sleep`.
pub async fn run_configured(
    input: &str,
    resolve_env: impl FnMut(&str) -> Option<String>,
    clock: Clock,
) -> Result<LoopExit, RunError> {
    run_configured_with(input, resolve_env, clock, tokio::time::sleep, |_| false).await
}

/// Same startup and execution pipeline as `run_configured`, with injected sleep and stop
/// predicate for deterministic testing.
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
    if exit == LoopExit::AllAccountsBlocked {
        return Err(RunError::AllAccountsBlocked);
    }
    Ok(exit)
}
