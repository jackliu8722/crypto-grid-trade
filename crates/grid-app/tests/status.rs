#[allow(dead_code)]
mod common;
#[path = "../../grid-core/tests/polling_support/mod.rs"]
mod domain;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/stateful_http.rs"]
mod stateful_http;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use grid_app::view::read_status;
use grid_core::model::ids::{AccountKey, StrategyId};
use grid_core::model::market::MarketKind;
use grid_core::model::order::OrderSide;
use grid_core::polling::{PollingState, PollingStatus, budget_used, validate_polling_state};
use grid_store::state_file::{AccountIdentity, AccountState, StateFile, StateRoot};

struct Fixture {
    path: PathBuf,
    root: Arc<StateRoot>,
    files: Vec<StateFile>,
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "grid-status-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let root = Arc::new(StateRoot::create(&path).unwrap());
        Self {
            path,
            root,
            files: vec![],
        }
    }
    fn add(&mut self, account: &str, states: Vec<PollingState>) {
        let identity = AccountIdentity {
            exchange_id: "binance".into(),
            account_id: account.into(),
        };
        let strategies = states
            .into_iter()
            .map(|mut state| {
                state.account = AccountKey::new("binance", account, MarketKind::Spot);
                for order in &mut state.orders {
                    order.key.account = state.account.clone();
                    for fill in &mut order.fills {
                        fill.key.account = state.account.clone();
                    }
                }
                validate_polling_state(&state).unwrap();
                (state.strategy_id.to_string(), state)
            })
            .collect();
        let state = AccountState::new(identity.clone(), strategies, 123456);
        self.files
            .push(StateFile::initialize_in_root(self.root.clone(), identity, &state).unwrap());
    }
    fn state_path(&self, account: &str) -> PathBuf {
        self.path.join("binance").join(account).join("state.json")
    }
    fn cli(&self, dir: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_grid"))
            .args(["status", "--data-dir", dir])
            .current_dir(&self.path)
            .env_clear()
            .output()
            .unwrap()
    }
    fn mutate(&self, account: &str, change: impl FnOnce(&mut serde_json::Value)) {
        let path = self.state_path(account);
        let mut value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut value);
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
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
fn plain(id: &str, base: &str) -> PollingState {
    let mut state = domain::state();
    state.strategy_id = StrategyId::new(id);
    state.instrument.base_asset = base.into();
    state.sequence.prefix = format!("{id}-");
    state
}
fn unavailable(output: &Output) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "status unavailable\n"
    );
}

#[test]
fn public_reader_displays_only_committed_account_snapshots() {
    let mut f = Fixture::new();
    f.add("primary", vec![plain("btc", "BTC")]);
    let text = read_status(&f.path).unwrap();
    assert!(text.contains("account=binance/primary"));
    assert!(text.contains("saved snapshot"));
    assert!(text.contains("last_saved_at=123456"));
    assert!(text.contains("last_query_at=not recorded"));
    assert!(!text.contains("last_query_at=123456"));
    assert!(!text.contains("Running") && !text.contains("Stopped"));
}

#[tokio::test]
async fn cli_is_read_only_without_config_credentials_or_http_while_owner_holds_locks() {
    let venue = mock_http::MockExchange::start(vec![]);
    let mut f = Fixture::new();
    f.add("primary", vec![plain("btc", "BTC")]);
    let owner = grid_runtime::executor::PollingRuntime::from_store(f.files.pop().unwrap())
        .await
        .unwrap();
    assert!(StateRoot::open(&f.path).is_err());
    let before = tree(&f.path);
    let output = f.cli(".");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(tree(&f.path), before);
    assert_eq!(venue.requests().len(), 0);
    assert!(StateRoot::open(&f.path).is_err());
    assert!(!String::from_utf8_lossy(&output.stdout).contains(f.path.to_str().unwrap()));
    drop(owner);
}

#[test]
fn accounts_pairs_prices_orders_and_batches_have_stable_safe_output() {
    let mut f = Fixture::new();
    f.add("zeta", vec![plain("btc", "BTC")]);
    f.add("alpha", vec![plain("eth", "ETH"), plain("btc", "BTC")]);
    // Unrelated data-root directories and files are outside account discovery.
    std::fs::create_dir(f.path.join("work-directory")).unwrap();
    std::fs::write(f.path.join("notes"), "PRIVATE_SENTINEL").unwrap();
    let text = read_status(&f.path).unwrap();
    assert!(
        text.find("account=binance/alpha").unwrap() < text.find("account=binance/zeta").unwrap()
    );
    assert!(text.find("pair=BTC/USDT").unwrap() < text.find("pair=ETH/USDT").unwrap());
    assert!(text.find("grid_price=900").unwrap() < text.find("grid_price=910").unwrap());
    assert!(text.contains("not atomic across accounts"));
    assert!(!text.contains("PRIVATE_SENTINEL"));

    let mut rich = Fixture::new();
    let mut state = domain::buy_filled().state;
    state.stopped = true;
    state.config_fingerprint = "PRIVATE_SENTINEL".into();
    for order in &mut state.orders {
        order.key.exchange_order_id = Some("PRIVATE_SENTINEL\u{1b}[2J".into());
        for fill in &mut order.fills {
            fill.key.exchange_fill_id = "PRIVATE_SENTINEL".into();
        }
        if order.side == OrderSide::Sell {
            order.status = PollingStatus::Unknown;
            order.request_pending = true;
            order.cancel_pending = true;
        }
    }
    let used = budget_used(&state).unwrap();
    let batch = state.batches[0].clone();
    rich.add("primary", vec![state]);
    let text = read_status(&rich.path).unwrap();
    for expected in [
        "stop_intent=true",
        "status=Unknown",
        "request_pending=true",
        "cancel_pending=true",
        "target_price=",
        "actual_price=",
        "side=Sell",
        "qty=",
        "remaining=",
        "batch buy=",
        "received=",
        "planned=",
        "sold=",
        "retained=",
        "dust=",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    assert!(text.contains(&format!("budget_used={used}")));
    assert!(text.contains(&format!("received={}", batch.actual_received)));
    assert!(!text.contains("PRIVATE_SENTINEL") && !text.contains('\u{1b}'));
    let mut order_targets = vec![];
    for line in text
        .lines()
        .filter(|line| line.trim_start().starts_with("order="))
    {
        let target = line
            .split("target_price=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        order_targets.push(target.parse::<rust_decimal::Decimal>().unwrap());
    }
    assert!(order_targets.len() > 1);
    assert!(order_targets.windows(2).all(|pair| pair[0] <= pair[1]));
}

#[test]
fn missing_empty_corrupt_legacy_or_later_bad_accounts_fail_without_partial_output() {
    let empty = Fixture::new();
    let before = tree(&empty.path);
    unavailable(&empty.cli("absent-PRIVATE_SENTINEL"));
    unavailable(&empty.cli("."));
    assert_eq!(tree(&empty.path), before);
    for kind in [
        "corrupt",
        "missing",
        "legacy",
        "schema",
        "identity",
        "empty-account",
    ] {
        let mut f = Fixture::new();
        f.add("alpha", vec![plain("btc", "BTC")]);
        f.add("zeta", vec![plain("btc", "BTC")]);
        match kind {
            "corrupt" => std::fs::write(f.state_path("zeta"), "PRIVATE_SENTINEL\u{1b}[2J").unwrap(),
            "missing" => std::fs::remove_file(f.state_path("zeta")).unwrap(),
            "legacy" => std::fs::create_dir(f.path.join("binance/zeta/spot")).unwrap(),
            "schema" => f.mutate("zeta", |v| v["schema_version"] = 999.into()),
            "identity" => f.mutate("zeta", |v| {
                v["identity"]["account_id"] = "PRIVATE_SENTINEL".into()
            }),
            "empty-account" => f.mutate("zeta", |v| v["strategies"] = serde_json::json!({})),
            _ => unreachable!(),
        }
        let before = tree(&f.path);
        unavailable(&f.cli("."));
        assert_eq!(tree(&f.path), before, "{kind}");
        let error = read_status(&f.path).unwrap_err();
        assert_eq!(format!("{error}"), "status unavailable");
        assert!(!format!("{error:?}").contains("PRIVATE_SENTINEL"));
    }
}

#[test]
fn business_and_display_identity_corruption_are_rejected_without_leaking_payloads() {
    for kind in [
        "strategy-key",
        "market",
        "asset",
        "same-asset",
        "account",
        "prices",
        "prefix",
        "client-id",
        "duplicate-pair",
        "overlapping-prefix",
        "batch",
    ] {
        let mut f = Fixture::new();
        let state = if matches!(kind, "duplicate-pair" | "overlapping-prefix") {
            plain("grid", "BTC")
        } else {
            domain::buy_filled().state
        };
        f.add("primary", vec![state]);
        f.mutate("primary", |v| {
            let s = &mut v["strategies"]["grid"];
            match kind {
                "strategy-key" => s["strategy_id"] = "PRIVATE_SENTINEL\u{1b}[2J".into(),
                "market" => {
                    s["account"]["market"] = "Perpetual".into();
                    s["instrument"]["market"] = "Perpetual".into();
                }
                "asset" => s["instrument"]["base_asset"] = "PRIVATE_SENTINEL\u{1b}[2J".into(),
                "same-asset" => s["instrument"]["base_asset"] = "USDT".into(),
                "account" => s["account"]["account_id"] = "PRIVATE_SENTINEL".into(),
                "prices" => s["prices"][1] = s["prices"][0].clone(),
                "prefix" => s["sequence"]["prefix"] = "PRIVATE_SENTINEL\n".into(),
                "client-id" => {
                    s["orders"][0]["key"]["client_order_id"] =
                        "grid-PRIVATE_SENTINEL\u{1b}[2J".into()
                }
                "batch" => s["batches"][0]["sold_qty"] = "9999".into(),
                "duplicate-pair" | "overlapping-prefix" => {
                    let mut other = s.clone();
                    other["strategy_id"] = "other".into();
                    if kind == "overlapping-prefix" {
                        other["instrument"]["base_asset"] = "ETH".into();
                    }
                    v["strategies"]["other"] = other;
                }
                _ => unreachable!(),
            }
        });
        unavailable(&f.cli("."));
    }
}

#[cfg(unix)]
#[test]
fn symlink_or_invalid_account_directory_is_unavailable() {
    use std::os::unix::fs::symlink;
    for kind in ["symlink", "invalid", "non-directory"] {
        let mut f = Fixture::new();
        f.add("primary", vec![plain("btc", "BTC")]);
        match kind {
            "symlink" => {
                symlink(f.path.join("binance/primary"), f.path.join("binance/link")).unwrap()
            }
            "invalid" => std::fs::create_dir(f.path.join("binance/PRIVATE_SENTINEL\n")).unwrap(),
            "non-directory" => {
                std::fs::write(f.path.join("binance/other"), "PRIVATE_SENTINEL").unwrap()
            }
            _ => unreachable!(),
        }
        unavailable(&f.cli("."));
    }
}

#[test]
fn status_rejects_unknown_duplicate_missing_and_empty_arguments_without_side_effects() {
    let mut f = Fixture::new();
    f.add("primary", vec![plain("btc", "BTC")]);
    let before = tree(&f.path);
    for args in [
        vec!["status"],
        vec!["status", "--data-dir"],
        vec!["status", "--data-dir", ""],
        vec!["status", "--config", "."],
        vec!["status", "--data-dir", ".", "--unexpected"],
        vec!["status", "--data-dir", ".", "--data-dir", "."],
        vec!["status", "--data-dir", ".", "PRIVATE_SENTINEL"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_grid"))
            .args(&args)
            .current_dir(&f.path)
            .env_clear()
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("PRIVATE_SENTINEL"));
    }
    assert_eq!(tree(&f.path), before);
}

#[cfg(unix)]
#[test]
fn symlink_root_exchange_or_state_is_unavailable_without_mutation() {
    use std::os::unix::fs::symlink;
    for kind in ["root", "exchange", "state"] {
        let mut f = Fixture::new();
        f.add("primary", vec![plain("btc", "BTC")]);
        let path = match kind {
            "root" => f.path.clone(),
            "exchange" => f.path.join("binance"),
            "state" => f.state_path("primary"),
            _ => unreachable!(),
        };
        let target = f.path.join(format!("{kind}-link"));
        if kind == "state" {
            let original = std::fs::read(&path).unwrap();
            std::fs::write(&target, &original).unwrap();
            std::fs::remove_file(&path).unwrap();
            symlink(&target, &path).unwrap();
            unavailable(&f.cli("."));
            assert_eq!(std::fs::read(target).unwrap(), original);
        } else if kind == "root" {
            symlink(&path, &target).unwrap();
            unavailable(&f.cli("root-link"));
        } else {
            std::fs::rename(&path, &target).unwrap();
            symlink(&target, &path).unwrap();
            unavailable(&f.cli("."));
        }
    }
}

#[cfg(unix)]
#[test]
fn status_shows_last_query_at_and_redacted_last_error_without_http_or_disk_writes() {
    use adapter_binance::config::Clock;
    use grid_app::control::CONTROL_SOCKET_FILE;
    use grid_app::logging::STATUS_META_FILE;
    use grid_app::runner::{LoopExit, RunError, run_configured_controlled};
    use grid_store::state_file::AccountStateLayout;
    use mock_http::MockResponse;
    use stateful_http::Venue;
    use std::os::unix::fs::PermissionsExt;
    use tokio::sync::watch;

    static NEXT_META: AtomicU64 = AtomicU64::new(0);
    struct ShortDir(PathBuf);
    impl ShortDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "gs-{}-{}",
                std::process::id(),
                NEXT_META.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for ShortDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let root = ShortDir::new();
    let data_dir = root.0.join("d");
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

    let now = Arc::new(AtomicU64::new(100_000));
    let clk = now.clone();
    let clock = Clock::new(Arc::new(move || clk.load(Ordering::Relaxed)));
    let (_tx, rx) = watch::channel(false);

    // Pass 1: healthy poll at 100_000 -> writes status.json (0600) with last_query_at=100000, last_error=none.
    let passes = Arc::new(AtomicU64::new(0));
    let passes_chk = passes.clone();
    let exit = rt
        .block_on(run_configured_controlled(
            &toml,
            |_| Some("FICTIONAL_CRED".into()),
            clock.clone(),
            |_| std::future::ready(()),
            rx.clone(),
            move |_| passes_chk.fetch_add(1, Ordering::Relaxed) + 1 >= 1,
        ))
        .unwrap();
    assert_eq!(exit, LoopExit::StoppedByCaller);

    let status_file = data_dir.join(STATUS_META_FILE);
    assert!(status_file.is_file());
    assert!(!data_dir.join(CONTROL_SOCKET_FILE).exists());
    let mode = std::fs::symlink_metadata(&status_file)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let before_reqs = venue.requests().len();
    let before_tree = tree(&data_dir);
    let out = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["status", "--data-dir", data_dir.to_str().unwrap()])
        .env_clear()
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("last_query_at=100000"));
    assert!(text.contains("last_error=none"));
    assert!(!text.contains("Running") && !text.contains("Stopped"));
    assert_eq!(venue.requests().len(), before_reqs);
    assert_eq!(tree(&data_dir), before_tree);

    // Pass 2 at 103_000: HTTP 429 on openOrders with raw private body -> redacted last_error=query_rate_limited.
    now.store(103_000, Ordering::Relaxed);
    venue.fault(
        "GET",
        "/api/v3/openOrders",
        "BTCUSDT",
        MockResponse::json(429, r#"{"msg":"PRIVATE_RAW_RATE_LIMIT_BODY"}"#),
        false,
    );
    let passes2 = Arc::new(AtomicU64::new(0));
    let passes2_chk = passes2.clone();
    rt.block_on(run_configured_controlled(
        &toml,
        |_| Some("FICTIONAL_CRED".into()),
        clock.clone(),
        |_| std::future::ready(()),
        rx.clone(),
        move |_| passes2_chk.fetch_add(1, Ordering::Relaxed) + 1 >= 1,
    ))
    .unwrap();

    let text2 = read_status(&data_dir).unwrap();
    assert!(text2.contains("last_query_at=103000"));
    assert!(text2.contains("last_error=query_rate_limited"));
    assert!(!text2.contains("PRIVATE_RAW_RATE_LIMIT_BODY"));
    assert!(!text2.contains("Running") && !text2.contains("Stopped"));

    // Pass 3 at 106_000: store save failure updates account last_error=account_store_error while exiting AllAccountsBlocked.
    now.store(106_000, Ordering::Relaxed);
    venue.fill("btc-1", "0.100", Some("USDT"), "0.094");
    let layout = AccountStateLayout::new(
        &data_dir,
        &AccountIdentity {
            exchange_id: "binance".into(),
            account_id: "primary".into(),
        },
    )
    .unwrap();
    let created = Arc::new(AtomicU64::new(0));
    let created_flag = created.clone();
    let temp_path = layout.temp_path.clone();
    venue.observe(move |req| {
        if req.method == "GET"
            && req.target.starts_with("/api/v3/openOrders?")
            && created_flag.fetch_add(1, Ordering::Relaxed) == 0
        {
            std::fs::create_dir(&temp_path).unwrap();
        }
    });
    let err = rt
        .block_on(run_configured_controlled(
            &toml,
            |_| Some("FICTIONAL_CRED".into()),
            clock,
            |_| std::future::ready(()),
            rx,
            |_| false,
        ))
        .unwrap_err();
    assert_eq!(err, RunError::AllAccountsBlocked);
    std::fs::remove_dir(&layout.temp_path).unwrap();

    let text3 = read_status(&data_dir).unwrap();
    assert!(text3.contains("last_error=account_store_error"));
    assert!(text3.contains("last_query_at=103000"));
}

#[test]
fn corrupt_unknown_field_wrong_mode_or_symlink_status_meta_fails_unavailable() {
    use grid_app::logging::STATUS_META_FILE;

    for kind in ["corrupt", "schema", "unknown-field", "bad-id"] {
        let mut f = Fixture::new();
        f.add("primary", vec![plain("btc", "BTC")]);
        let path = f.path.join(STATUS_META_FILE);
        let body = match kind {
            "corrupt" => "PRIVATE_SENTINEL\u{1b}[2J".to_owned(),
            "schema" => r#"{"schema_version":99,"accounts":{}}"#.to_owned(),
            "unknown-field" => {
                r#"{"schema_version":1,"accounts":{},"extra":"PRIVATE_SENTINEL"}"#.to_owned()
            }
            "bad-id" => {
                r#"{"schema_version":1,"accounts":{"PRIVATE_SENTINEL\n":{"last_query_at":1,"last_error":null,"strategies":{}}}}"#.to_owned()
            }
            _ => unreachable!(),
        };
        std::fs::write(&path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let before = tree(&f.path);
        unavailable(&f.cli("."));
        assert_eq!(tree(&f.path), before, "{kind}");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        // Wrong permissions (0644 instead of 0600) -> status unavailable without modifying mode.
        let mut f = Fixture::new();
        f.add("primary", vec![plain("btc", "BTC")]);
        let path = f.path.join(STATUS_META_FILE);
        std::fs::write(&path, r#"{"schema_version":1,"accounts":{}}"#).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let before = tree(&f.path);
        unavailable(&f.cli("."));
        assert_eq!(tree(&f.path), before);

        // Symlinked status.json -> status unavailable without touching target.
        let mut f_link = Fixture::new();
        f_link.add("primary", vec![plain("btc", "BTC")]);
        let target = f_link.path.join("outside-target");
        std::fs::write(&target, b"preserve").unwrap();
        symlink(&target, f_link.path.join(STATUS_META_FILE)).unwrap();
        unavailable(&f_link.cli("."));
        assert_eq!(std::fs::read(&target).unwrap(), b"preserve");
    }
}
