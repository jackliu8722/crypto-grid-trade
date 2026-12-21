mod common;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/stateful_http.rs"]
mod stateful_http;

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use adapter_binance::config::Clock;
use grid_app::application::Application;
use grid_app::startup::prepare_startup;
use grid_core::model::ids::TimestampMillis;
use grid_runtime::executor::StrategyStatus;
use grid_store::state_file::StateRoot;
use mock_http::MockExchange;
use stateful_http::Venue;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new(input: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "grid-config-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("grid.toml"), input).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn check_is_local_and_does_not_create_data_directory() {
    let fixture = Fixture::new(&common::VALID.replace("data_dir = \".\"", "data_dir = \"absent\""));
    let result = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["config", "check", "--config", "grid.toml"])
        .current_dir(&fixture.0)
        .env("GRID_TEST_KEY", "synthetic-key")
        .env("GRID_TEST_SECRET", "synthetic-secret")
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result);
    assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.contains("local"));
    assert!(!stdout.contains("synthetic"));
}

#[test]
fn unknown_commands_and_missing_arguments_fail() {
    for args in [
        vec!["run"],
        vec!["run", "--config"],
        vec!["run", "--config", ""],
        vec!["run", "--config", "grid.toml", "--unexpected"],
        vec!["status"],
        vec!["strategy", "stop"],
        vec!["strategy", "stop", "--data-dir", "."],
        vec!["strategy", "stop", "--id", "btc"],
        vec!["strategy", "stop", "--data-dir", "", "--id", "btc"],
        vec!["strategy", "stop", "--data-dir", ".", "--id", ""],
        vec!["strategy", "stop", "--data-dir", ".", "--data-dir", "."],
        vec![
            "strategy",
            "stop",
            "--data-dir",
            ".",
            "--id",
            "btc",
            "--extra",
        ],
        vec!["config", "check"],
        vec!["config", "check", "--config"],
        vec!["config", "check", "--config", "missing", "--unexpected"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_grid"))
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
    }
}

#[test]
fn parser_errors_and_missing_environment_are_sanitized() {
    for input in [
        format!(
            "SENSITIVE_SENTINEL = 'SENSITIVE_SENTINEL'\n{}",
            common::VALID
        ),
        common::VALID.replace("GRID_TEST_SECRET", "SENSITIVE_SENTINEL"),
    ] {
        let fixture = Fixture::new(&input);
        let output = Command::new(env!("CARGO_BIN_EXE_grid"))
            .args(["config", "check", "--config", "grid.toml"])
            .current_dir(&fixture.0)
            .env_remove("GRID_TEST_KEY")
            .env_remove("GRID_TEST_SECRET")
            .env_remove("SENSITIVE_SENTINEL")
            .output()
            .unwrap();
        assert!(!output.status.success());
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!combined.contains("SENSITIVE_SENTINEL"));
        assert!(!combined.contains("grid.toml"));
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
    }
}

#[test]
fn empty_environment_values_are_missing_credentials() {
    let fixture = Fixture::new(common::VALID);
    let output = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["config", "check", "--config", "grid.toml"])
        .current_dir(&fixture.0)
        .env("GRID_TEST_KEY", "")
        .env("GRID_TEST_SECRET", "synthetic-secret")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("synthetic"));
}

#[test]
fn run_errors_never_disclose_credentials_env_names_or_config_paths() {
    let fixture = Fixture::new(
        &common::VALID
            .replace("GRID_TEST_KEY", "SECRET_ENV_NAME_SENTINEL")
            .replace("GRID_TEST_SECRET", "SECRET_ENV_SECRET_SENTINEL"),
    );
    for (args, env_val) in [
        (
            vec!["run", "--config", "missing-path-sentinel.toml"],
            Some("SYNTHETIC_CRED_SENTINEL"),
        ),
        (vec!["run", "--config", "grid.toml"], None),
        (vec!["run", "--config", "grid.toml"], Some("")),
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_grid"));
        cmd.args(&args).current_dir(&fixture.0);
        cmd.env_remove("SECRET_ENV_NAME_SENTINEL");
        cmd.env_remove("SECRET_ENV_SECRET_SENTINEL");
        if let Some(val) = env_val {
            cmd.env("SECRET_ENV_NAME_SENTINEL", val);
            cmd.env("SECRET_ENV_SECRET_SENTINEL", val);
        }
        let output = cmd.output().unwrap();
        assert!(!output.status.success());
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for sensitive in [
            "SECRET_ENV_NAME_SENTINEL",
            "SECRET_ENV_SECRET_SENTINEL",
            "SYNTHETIC_CRED_SENTINEL",
            "missing-path-sentinel.toml",
            "grid.toml",
        ] {
            assert!(
                !combined.contains(sensitive),
                "leaked {sensitive} in {combined}"
            );
        }
    }
}

#[test]
fn run_exits_idle_when_all_strategies_disabled_and_redacts_env_credentials() {
    let data_dir = "state-root";
    let input = common::VALID
        .replace("data_dir = \".\"", &format!("data_dir = \"{data_dir}\""))
        .replace("enabled = true", "enabled = false");
    let fixture = Fixture::new(&input);

    let output = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["run", "--config", "grid.toml"])
        .current_dir(&fixture.0)
        .env("GRID_TEST_KEY", "FICTIONAL_CLI_KEY_SENTINEL")
        .env("GRID_TEST_SECRET", "FICTIONAL_CLI_SECRET_SENTINEL")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stdout.contains("idle"));
    for sensitive in [
        "FICTIONAL_CLI_KEY_SENTINEL",
        "FICTIONAL_CLI_SECRET_SENTINEL",
        "GRID_TEST_KEY",
        "GRID_TEST_SECRET",
    ] {
        assert!(!stdout.contains(sensitive));
        assert!(!stderr.contains(sensitive));
    }
}

#[test]
fn run_reopens_stopped_account_with_zero_http_and_preserves_stopped_state() {
    let fixture = Fixture::new("");
    let data_dir = fixture.0.join("state-root");
    let venue = Venue::new();
    venue.symbol("BTCUSDT", "BTC");
    let toml = common::VALID
        .replace(
            "data_dir = \".\"",
            &format!("data_dir = '{}'", data_dir.display()),
        )
        .replace("http://127.0.0.1:1", &venue.http.base_url)
        .replace("lower_price = \"100\"", "lower_price = \"900\"")
        .replace("upper_price = \"200\"", "upper_price = \"960\"")
        .replace("grid_count = 10", "grid_count = 6")
        .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
        .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let startup = prepare_startup(
            &toml,
            |_| Some("FICTIONAL_STOPPED_CRED".into()),
            Clock::fixed(100_000),
        )
        .unwrap();
        let root = Arc::new(StateRoot::create(&data_dir).unwrap());
        let mut app = Application::from_startup(root, &startup, || TimestampMillis(100_000))
            .await
            .unwrap();
        app.request_stop(
            &startup.config.accounts[0].key,
            "btc",
            TimestampMillis(100_001),
        )
        .await
        .unwrap();
        assert_eq!(
            app.strategy_status(&startup.config.accounts[0].key, "btc"),
            Some(StrategyStatus::Stopped)
        );
    });

    // Replace endpoint with empty MockExchange: any HTTP request would be captured.
    let server = MockExchange::start(vec![]);
    let stopped_toml = toml.replace(&venue.http.base_url, &server.base_url);
    std::fs::write(fixture.0.join("grid.toml"), stopped_toml).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["run", "--config", "grid.toml"])
        .current_dir(&fixture.0)
        .env("GRID_TEST_KEY", "FICTIONAL_STOPPED_KEY_SENTINEL")
        .env("GRID_TEST_SECRET", "FICTIONAL_STOPPED_SECRET_SENTINEL")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(server.requests().is_empty());

    let status_out = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["status", "--data-dir", data_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(status_out.status.success(), "{status_out:?}");
    let status_text = String::from_utf8(status_out.stdout).unwrap();
    assert!(status_text.contains("stop_intent=true"));
    assert!(!status_text.contains("order="));
}

#[test]
fn run_rejects_locked_state_root_without_leaking_paths_or_credentials() {
    let fixture = Fixture::new(
        &common::VALID.replace("data_dir = \".\"", "data_dir = \"locked-root-sentinel\""),
    );
    let _held_root = StateRoot::create(fixture.0.join("locked-root-sentinel")).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_grid"));
    let mut cmd = output;
    cmd.args(["run", "--config", "grid.toml"])
        .current_dir(&fixture.0)
        .env("GRID_TEST_KEY", "FICTIONAL_LOCK_KEY_SENTINEL")
        .env("GRID_TEST_SECRET", "FICTIONAL_LOCK_SECRET_SENTINEL");
    let res = cmd.output().unwrap();
    assert!(!res.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(!combined.contains("locked-root-sentinel"));
    assert!(!combined.contains("FICTIONAL_LOCK_KEY_SENTINEL"));
    assert!(!combined.contains("FICTIONAL_LOCK_SECRET_SENTINEL"));
}

#[cfg(unix)]
struct ShortSockFixture(std::path::PathBuf);
#[cfg(unix)]
impl ShortSockFixture {
    fn new(tag: &str, toml: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "gcli-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("grid.toml"), toml).unwrap();
        Self(path)
    }
}
#[cfg(unix)]
impl Drop for ShortSockFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
struct ChildGuard(Option<std::process::Child>);
#[cfg(unix)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
fn wait_until(timeout_ms: u64, mut cond: impl FnMut() -> bool) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_millis(timeout_ms) {
        if cond() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    cond()
}

#[cfg(unix)]
#[test]
fn cli_run_and_strategy_stop_cancels_orders_and_cleans_socket() {
    use grid_app::control::CONTROL_SOCKET_FILE;
    use std::process::Stdio;

    let venue = Venue::new();
    venue.symbol("BTCUSDT", "BTC");
    let toml = format!(
        "{}poll_interval_ms = 1500\n",
        common::VALID
            .replace("data_dir = \".\"", "data_dir = \"d\"")
            .replace("http://127.0.0.1:1", &venue.http.base_url)
            .replace("lower_price = \"100\"", "lower_price = \"900\"")
            .replace("upper_price = \"200\"", "upper_price = \"960\"")
            .replace("grid_count = 10", "grid_count = 6")
            .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
            .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"")
    );
    let fixture = ShortSockFixture::new("stop", &toml);
    let data_dir = fixture.0.join("d");
    let sock = data_dir.join(CONTROL_SOCKET_FILE);

    let mut child = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["run", "--config", "grid.toml"])
        .current_dir(&fixture.0)
        .env("GRID_TEST_KEY", "FICTIONAL_PROCESS_KEY_SENTINEL")
        .env("GRID_TEST_SECRET", "FICTIONAL_PROCESS_SECRET_SENTINEL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let ready = wait_until(15_000, || sock.exists() && venue.posts().len() == 2);
    if !ready {
        let exited = child.try_wait().unwrap().map(|s| s.code());
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "child did not reach Pass 1 ready state within 15s (exited={exited:?}, sock_exists={}, posts={})",
            sock.exists(),
            venue.posts().len()
        );
    }
    let mut guard = ChildGuard(Some(child));

    let stop_out = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args([
            "strategy",
            "stop",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--id",
            "btc",
        ])
        .output()
        .unwrap();
    assert!(stop_out.status.success(), "{stop_out:?}");
    let stop_stdout = String::from_utf8(stop_out.stdout).unwrap();
    assert!(stop_stdout.contains("stopping"));

    let run_out = guard.0.take().unwrap().wait_with_output().unwrap();
    assert!(run_out.status.success(), "{run_out:?}");
    let run_stdout = String::from_utf8(run_out.stdout).unwrap();
    let run_stderr = String::from_utf8(run_out.stderr).unwrap();
    assert!(run_stdout.contains("idle"));
    assert!(!sock.exists());
    assert_eq!(
        venue
            .requests()
            .iter()
            .filter(|r| r.method == "DELETE")
            .count(),
        2
    );
    for secret in [
        "FICTIONAL_PROCESS_KEY_SENTINEL",
        "FICTIONAL_PROCESS_SECRET_SENTINEL",
    ] {
        assert!(!run_stdout.contains(secret));
        assert!(!run_stderr.contains(secret));
        assert!(!stop_stdout.contains(secret));
    }
}

#[cfg(unix)]
#[test]
fn cli_run_sigterm_exits_cleanly_preserving_open_orders_and_unstopped_state() {
    use grid_app::control::CONTROL_SOCKET_FILE;
    use std::process::Stdio;

    let venue = Venue::new();
    venue.symbol("BTCUSDT", "BTC");
    let toml = format!(
        "{}poll_interval_ms = 60000\n",
        common::VALID
            .replace("data_dir = \".\"", "data_dir = \"d\"")
            .replace("http://127.0.0.1:1", &venue.http.base_url)
            .replace("lower_price = \"100\"", "lower_price = \"900\"")
            .replace("upper_price = \"200\"", "upper_price = \"960\"")
            .replace("grid_count = 10", "grid_count = 6")
            .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
            .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"")
    );
    let fixture = ShortSockFixture::new("term", &toml);
    let data_dir = fixture.0.join("d");
    let sock = data_dir.join(CONTROL_SOCKET_FILE);

    let mut child = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["run", "--config", "grid.toml"])
        .current_dir(&fixture.0)
        .env("GRID_TEST_KEY", "FICTIONAL_TERM_KEY_SENTINEL")
        .env("GRID_TEST_SECRET", "FICTIONAL_TERM_SECRET_SENTINEL")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();

    // Wait for Pass 1 to finish placing orders and persisting state.json.
    let state_file = data_dir.join("binance/primary/state.json");
    let ready = wait_until(15_000, || {
        sock.exists()
            && venue.posts().len() == 2
            && std::fs::read_to_string(&state_file).is_ok_and(|s| s.contains("\"status\":\"Open\""))
    });
    if !ready {
        let exited = child.try_wait().unwrap().map(|s| s.code());
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "child did not reach Pass 1 ready state within 15s (exited={exited:?}, sock_exists={}, posts={}, state_exists={})",
            sock.exists(),
            venue.posts().len(),
            state_file.exists()
        );
    }
    let mut guard = ChildGuard(Some(child));

    let kill_status = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .unwrap();
    assert!(kill_status.success());

    let run_out = guard.0.take().unwrap().wait_with_output().unwrap();
    assert!(run_out.status.success(), "{run_out:?}");
    let run_stdout = String::from_utf8(run_out.stdout).unwrap();
    assert!(run_stdout.contains("signal"));
    assert!(!sock.exists());
    assert_eq!(
        venue
            .requests()
            .iter()
            .filter(|r| r.method == "DELETE")
            .count(),
        0
    );

    let status_out = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["status", "--data-dir", data_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(status_out.status.success(), "{status_out:?}");
    let status_text = String::from_utf8(status_out.stdout).unwrap();
    assert!(status_text.contains("stop_intent=false"));
    assert!(status_text.contains("status=Open"));
    assert!(!run_stdout.contains("FICTIONAL_TERM_KEY_SENTINEL"));
    assert!(!run_stdout.contains("FICTIONAL_TERM_SECRET_SENTINEL"));
}
