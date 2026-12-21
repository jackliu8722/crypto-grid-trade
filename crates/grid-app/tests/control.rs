mod common;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/stateful_http.rs"]
mod stateful_http;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use adapter_binance::config::Clock;
use grid_app::application::Application;
use grid_app::control::{
    CONTROL_SOCKET_FILE, ControlClientError, StopOutcome, request_strategy_stop,
};
use grid_app::runner::{LoopExit, RunError, run_configured_controlled};
use grid_app::startup::prepare_startup;
use grid_core::model::ids::TimestampMillis;
use grid_core::polling::{PollingState, PollingStatus};
use grid_store::state_file::{AccountIdentity, StateFile, StateRoot};
use stateful_http::Venue;
use tokio::sync::{Notify, watch};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

// Keep paths short so `<dir>/control.sock` stays well under macOS 104-byte sun_path limit.
struct ShortTempDir(PathBuf);

impl ShortTempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "gc-{tag}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn single_pair_config(data_dir: &Path, endpoint: &str, interval_ms: u64) -> String {
    let base = common::VALID
        .replace(
            "data_dir = \".\"",
            &format!("data_dir = '{}'", data_dir.display()),
        )
        .replace("http://127.0.0.1:1", endpoint)
        .replace("lower_price = \"100\"", "lower_price = \"900\"")
        .replace("upper_price = \"200\"", "upper_price = \"960\"")
        .replace("grid_count = 10", "grid_count = 6")
        .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
        .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"");
    format!("{base}poll_interval_ms = {interval_ms}\n")
}

fn two_pair_config(data_dir: &Path, endpoint: &str, interval_ms: u64) -> String {
    let first = single_pair_config(data_dir, endpoint, interval_ms);
    let second = format!(
        r#"
[[strategies]]
strategy_id = "eth"
exchange_id = "binance"
account_id = "primary"
base_asset = "ETH"
quote_asset = "USDT"
market = "spot"
enabled = true
client_order_prefix = "eth-"
lower_price = "900"
upper_price = "960"
grid_count = 6
grid_mode = "arithmetic"
grid_quote_amount = "94"
initial_buy_levels = 2
sell_ratio = "0.99"
strategy_budget = "200"
poll_interval_ms = {interval_ms}
"#
    );
    format!("{first}{second}")
}

fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.insert(path.strip_prefix(root).unwrap().into(), None);
                walk(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().into(),
                    Some(std::fs::read(&path).unwrap()),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_stop_persists_intent_wakes_loop_and_cancels_orders_with_0600_socket() {
    use std::os::unix::fs::PermissionsExt;

    let dir = ShortTempDir::new("stop");
    let data_dir = dir.0.join("d");
    let venue = Arc::new(Venue::new());
    venue.symbol("BTCUSDT", "BTC");
    venue.symbol("ETHUSDT", "ETH");

    let toml = two_pair_config(&data_dir, &venue.http.base_url, 60_000);
    let now = Arc::new(AtomicU64::new(100_000));
    let clk = now.clone();
    let clock = Clock::new(Arc::new(move || clk.load(Ordering::Relaxed)));
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);

    let pass = Arc::new(AtomicUsize::new(0));
    let pass_ref = pass.clone();

    let (sleep_tx, mut sleep_rx) = watch::channel(0usize);
    let sleep_pass = pass.clone();
    let allow_sleep = Arc::new(Notify::new());
    let allow_sleep_ref = allow_sleep.clone();
    let now_sleep = now.clone();

    let handle = tokio::spawn(async move {
        run_configured_controlled(
            &toml,
            |_| Some("fictional-cred".into()),
            clock,
            move |d| {
                let tx = sleep_tx.clone();
                let current_pass = sleep_pass.clone();
                let allow = allow_sleep_ref.clone();
                let clk = now_sleep.clone();
                async move {
                    let _ = tx.send(current_pass.load(Ordering::Relaxed));
                    allow.notified().await;
                    let ms = u64::try_from(d.as_millis()).unwrap();
                    clk.fetch_add(ms, Ordering::Relaxed);
                }
            },
            shutdown_rx,
            move |_reports| {
                pass_ref.fetch_add(1, Ordering::Relaxed);
                false
            },
        )
        .await
    });

    // Pass 1 places 4 open orders and enters 60s sleep at now=100_000.
    tokio::time::timeout(Duration::from_secs(2), sleep_rx.wait_for(|&p| p == 1))
        .await
        .unwrap()
        .unwrap();

    let sock = data_dir.join(CONTROL_SOCKET_FILE);
    assert!(sock.exists());
    let mode = std::fs::symlink_metadata(&sock)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(venue.posts().len(), 4);

    // Stop btc while loop is sleeping 60_000ms: replies Stopping and wakes Pass 2 immediately (no clock advance).
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        request_strategy_stop(&data_dir, "btc"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res, StopOutcome::Stopping);

    // Pass 2 cancels btc-1/btc-2 (PendingCancel) and re-enters sleep without cancelling eth.
    tokio::time::timeout(Duration::from_secs(2), sleep_rx.wait_for(|&p| p == 2))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        venue
            .requests()
            .iter()
            .filter(|r| r.method == "DELETE")
            .count(),
        2
    );
    // While PendingCancel is not yet verified terminal, repeated stop reports Stopping.
    let mid = request_strategy_stop(&data_dir, "btc").await.unwrap();
    assert_eq!(mid, StopOutcome::Stopping);

    // Advance virtual sleep to next poll deadline: Pass 3 verifies btc Canceled (Stopped).
    allow_sleep.notify_one();
    tokio::time::timeout(Duration::from_secs(2), sleep_rx.wait_for(|&p| p == 3))
        .await
        .unwrap()
        .unwrap();

    // Repeated stop now confirms Stopped; unknown strategy is rejected without side effect.
    let second = request_strategy_stop(&data_dir, "btc").await.unwrap();
    assert_eq!(second, StopOutcome::Stopped);
    let unknown = request_strategy_stop(&data_dir, "unknown").await.unwrap();
    assert_eq!(unknown, StopOutcome::UnknownStrategy);

    // Stop the remaining active strategy eth: Pass 4 cancels immediately, Pass 5 verifies and exits Idle.
    let eth_res = request_strategy_stop(&data_dir, "eth").await.unwrap();
    assert_eq!(eth_res, StopOutcome::Stopping);
    tokio::time::timeout(Duration::from_secs(2), sleep_rx.wait_for(|&p| p == 4))
        .await
        .unwrap()
        .unwrap();
    allow_sleep.notify_one();

    let exit = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(pass.load(Ordering::Relaxed), 5);
    assert!(!sock.exists());

    let identity = AccountIdentity {
        exchange_id: "binance".into(),
        account_id: "primary".into(),
    };
    let (_, restored) = StateFile::open::<PollingState>(&data_dir, identity).unwrap();
    for id in ["btc", "eth"] {
        assert!(restored.strategies[id].stopped);
        assert!(
            restored.strategies[id]
                .orders
                .iter()
                .all(|o| o.status == PollingStatus::Canceled)
        );
    }
}

#[test]
fn stop_cli_when_runtime_not_running_fails_without_spawning_coordinator_or_mutating_state() {
    let dir = ShortTempDir::new("norun");
    let data_dir = dir.0.join("d");
    let venue = Venue::new();
    venue.symbol("BTCUSDT", "BTC");
    let toml = single_pair_config(&data_dir, &venue.http.base_url, 60_000);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let startup = prepare_startup(
            &toml,
            |_| Some("fictional-cred".into()),
            Clock::fixed(100_000),
        )
        .unwrap();
        let root = Arc::new(StateRoot::create(&data_dir).unwrap());
        let mut app = Application::from_startup(root, &startup, || TimestampMillis(100_000))
            .await
            .unwrap();
        app.run_once(|| TimestampMillis(100_000)).await;
    });

    let before_tree = tree(&data_dir);
    let before_reqs = venue.requests().len();

    let output = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args([
            "strategy",
            "stop",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--id",
            "btc",
        ])
        .env("GRID_TEST_KEY", "FICTIONAL_SENTINEL_KEY")
        .env("GRID_TEST_SECRET", "FICTIONAL_SENTINEL_SECRET")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("runtime not running"));
    assert!(!stderr.contains("FICTIONAL_SENTINEL"));
    assert!(!stderr.contains(&*data_dir.to_string_lossy()));
    assert_eq!(venue.requests().len(), before_reqs);
    assert_eq!(tree(&data_dir), before_tree);
}

#[cfg(unix)]
#[tokio::test]
async fn stale_control_socket_is_cleaned_and_symlink_or_plain_file_is_rejected() {
    use std::os::unix::fs::symlink;

    // Sub-case A: stale Unix socket file left by an ungraceful previous crash is replaced after locking StateRoot.
    {
        let dir = ShortTempDir::new("stale");
        let data_dir = dir.0.join("d");
        std::fs::create_dir_all(&data_dir).unwrap();
        let sock = data_dir.join(CONTROL_SOCKET_FILE);
        let stale = tokio::net::UnixListener::bind(&sock).unwrap();
        drop(stale);
        assert!(sock.exists());

        let toml = single_pair_config(&data_dir, "http://127.0.0.1:1", 3_000)
            .replace("enabled = true", "enabled = false");
        let (_tx, rx) = watch::channel(false);
        let exit = run_configured_controlled(
            &toml,
            |_| Some("fictional-cred".into()),
            Clock::fixed(100_000),
            |_| std::future::ready(()),
            rx,
            |_| false,
        )
        .await
        .unwrap();
        assert_eq!(exit, LoopExit::Idle);
        assert!(!sock.exists());
    }

    // Sub-case B: symlink at control.sock is rejected cleanly without touching its target.
    {
        let dir = ShortTempDir::new("link");
        let data_dir = dir.0.join("d");
        std::fs::create_dir_all(&data_dir).unwrap();
        let target = dir.0.join("keep.txt");
        std::fs::write(&target, b"preserve").unwrap();
        let sock = data_dir.join(CONTROL_SOCKET_FILE);
        symlink(&target, &sock).unwrap();

        assert_eq!(
            request_strategy_stop(&data_dir, "btc").await,
            Err(ControlClientError::InvalidSocket)
        );
        let toml = single_pair_config(&data_dir, "http://127.0.0.1:1", 3_000)
            .replace("enabled = true", "enabled = false");
        let (_tx, rx) = watch::channel(false);
        let err = run_configured_controlled(
            &toml,
            |_| Some("fictional-cred".into()),
            Clock::fixed(100_000),
            |_| std::future::ready(()),
            rx,
            |_| false,
        )
        .await
        .unwrap_err();
        assert_eq!(err, RunError::ControlSocket);
        assert_eq!(std::fs::read(&target).unwrap(), b"preserve");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signal_shutdown_interrupts_sleep_without_setting_stopped_or_cancelling_orders() {
    let dir = ShortTempDir::new("sig-sleep");
    let data_dir = dir.0.join("d");
    let venue = Arc::new(Venue::new());
    venue.symbol("BTCUSDT", "BTC");
    let toml = single_pair_config(&data_dir, &venue.http.base_url, 60_000);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let sleeping = Arc::new(Notify::new());
    let sleeping_ref = sleeping.clone();

    let handle = tokio::spawn(async move {
        run_configured_controlled(
            &toml,
            |_| Some("fictional-cred".into()),
            Clock::fixed(100_000),
            move |d| {
                let notify = sleeping_ref.clone();
                async move {
                    notify.notify_one();
                    tokio::time::sleep(d).await;
                }
            },
            shutdown_rx,
            |_| false,
        )
        .await
    });

    sleeping.notified().await;
    shutdown_tx.send(true).unwrap();

    let exit = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(exit, LoopExit::SignalShutdown);
    assert!(!data_dir.join(CONTROL_SOCKET_FILE).exists());
    assert_eq!(venue.posts().len(), 2);
    assert_eq!(
        venue
            .requests()
            .iter()
            .filter(|r| r.method == "DELETE")
            .count(),
        0
    );

    let identity = AccountIdentity {
        exchange_id: "binance".into(),
        account_id: "primary".into(),
    };
    let (_, restored) = StateFile::open::<PollingState>(&data_dir, identity).unwrap();
    assert!(!restored.strategies["btc"].stopped);
    assert_eq!(restored.strategies["btc"].orders.len(), 2);
    assert!(
        restored.strategies["btc"]
            .orders
            .iter()
            .all(|o| o.status == PollingStatus::Open)
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signal_shutdown_mid_run_once_lets_current_save_finish_cleanly_without_reopen_barrier() {
    let dir = ShortTempDir::new("sig-mid");
    let data_dir = dir.0.join("d");
    let venue = Arc::new(Venue::new());
    venue.symbol("BTCUSDT", "BTC");
    let toml = single_pair_config(&data_dir, &venue.http.base_url, 60_000);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let post_count = Arc::new(AtomicUsize::new(0));
    let post_count_ref = post_count.clone();
    let tx_mid = shutdown_tx.clone();
    venue.observe(move |req| {
        if req.method == "POST"
            && req.target.starts_with("/api/v3/order")
            && post_count_ref.fetch_add(1, Ordering::Relaxed) == 0
        {
            // Trigger termination signal right in the middle of Pass 1 execution!
            let _ = tx_mid.send(true);
        }
    });

    let passes = Arc::new(AtomicUsize::new(0));
    let passes_ref = passes.clone();
    let exit = run_configured_controlled(
        &toml,
        |_| Some("fictional-cred".into()),
        Clock::fixed(100_000),
        |_| std::future::ready(()),
        shutdown_rx,
        move |_| {
            passes_ref.fetch_add(1, Ordering::Relaxed);
            false
        },
    )
    .await
    .unwrap();

    assert_eq!(exit, LoopExit::SignalShutdown);
    // Both orders from Pass 1 finished executing & saving before loop exited; Pass 2 never started.
    assert_eq!(venue.posts().len(), 2);
    assert_eq!(passes.load(Ordering::Relaxed), 0);

    // State opens and runs a fresh pass cleanly with zero ReopenRequired barrier!
    let startup = prepare_startup(
        &single_pair_config(&data_dir, &venue.http.base_url, 60_000),
        |_| Some("fictional-cred".into()),
        Clock::fixed(103_000),
    )
    .unwrap();
    let root = Arc::new(StateRoot::create(&data_dir).unwrap());
    let mut app = Application::from_startup(root, &startup, || TimestampMillis(103_000))
        .await
        .unwrap();
    assert!(!app.has_blocked_account());
    let reports = app.run_once(|| TimestampMillis(103_000)).await;
    assert!(reports.values().all(|r| r.result().is_ok()));
    assert!(!app.has_blocked_account());
}

#[cfg(unix)]
#[tokio::test]
async fn bootstrap_failure_never_binds_control_socket_or_creates_logs() {
    use grid_app::logging::LOGS_DIR_NAME;

    let dir = ShortTempDir::new("bootfail");
    let data_dir = dir.0.join("d");
    // Incompatible legacy directory triggers preflight Bootstrap(State) error.
    std::fs::create_dir_all(data_dir.join("binance/primary/spot")).unwrap();

    let venue = Venue::new();
    venue.symbol("BTCUSDT", "BTC");
    let toml = single_pair_config(&data_dir, &venue.http.base_url, 60_000);
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);

    let err = run_configured_controlled(
        &toml,
        |_| Some("fictional-cred".into()),
        Clock::fixed(100_000),
        |_| std::future::ready(()),
        shutdown_rx,
        |_| false,
    )
    .await
    .unwrap_err();

    assert!(matches!(err, RunError::Bootstrap(_)), "{err:?}");
    assert!(!data_dir.join(CONTROL_SOCKET_FILE).exists());
    assert!(!data_dir.join(LOGS_DIR_NAME).exists());
    assert!(venue.requests().is_empty());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_stop_store_failure_records_account_error_in_status_meta() {
    use grid_app::view::read_status;
    use grid_store::state_file::AccountStateLayout;

    let dir = ShortTempDir::new("stoperr");
    let data_dir = dir.0.join("d");
    let venue = Arc::new(Venue::new());
    venue.symbol("BTCUSDT", "BTC");

    let toml = single_pair_config(&data_dir, &venue.http.base_url, 60_000);
    let now = Arc::new(AtomicU64::new(100_000));
    let clk = now.clone();
    let clock = Clock::new(Arc::new(move || clk.load(Ordering::Relaxed)));
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);

    let pass = Arc::new(AtomicUsize::new(0));
    let pass_ref = pass.clone();
    let (sleep_tx, mut sleep_rx) = watch::channel(0usize);
    let sleep_pass = pass.clone();
    let allow_sleep = Arc::new(Notify::new());
    let allow_sleep_ref = allow_sleep.clone();
    let now_sleep = now.clone();

    let handle = tokio::spawn(async move {
        run_configured_controlled(
            &toml,
            |_| Some("fictional-cred".into()),
            clock,
            move |d| {
                let tx = sleep_tx.clone();
                let current_pass = sleep_pass.clone();
                let allow = allow_sleep_ref.clone();
                let clk = now_sleep.clone();
                async move {
                    let _ = tx.send(current_pass.load(Ordering::Relaxed));
                    allow.notified().await;
                    let ms = u64::try_from(d.as_millis()).unwrap();
                    clk.fetch_add(ms, Ordering::Relaxed);
                }
            },
            shutdown_rx,
            move |_| {
                pass_ref.fetch_add(1, Ordering::Relaxed);
                false
            },
        )
        .await
    });

    sleep_rx
        .wait_for(|&p| p >= 1)
        .await
        .expect("loop entered sleep after Pass 1");
    assert_eq!(venue.posts().len(), 2);

    // Block state saves before sending control stop so request_stop_by_id hits AccountRunError::Store.
    let layout = AccountStateLayout::new(
        &data_dir,
        &AccountIdentity {
            exchange_id: "binance".into(),
            account_id: "primary".into(),
        },
    )
    .unwrap();
    std::fs::create_dir(&layout.temp_path).unwrap();

    let outcome = request_strategy_stop(&data_dir, "btc").await.unwrap();
    assert_eq!(outcome, StopOutcome::RuntimeError);

    let err = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(err, RunError::AllAccountsBlocked);

    std::fs::remove_dir(&layout.temp_path).unwrap();
    let status_text = read_status(&data_dir).unwrap();
    assert!(
        status_text.contains("account=binance/primary")
            && status_text.contains("last_error=account_store_error"),
        "{status_text}"
    );
}
