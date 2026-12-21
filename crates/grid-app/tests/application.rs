mod common;
#[allow(dead_code)] // Shared HTTP helpers also cover unrelated Adapter scenarios.
#[path = "../../adapter-binance/tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)] // Shared venue helpers also cover unrelated Adapter scenarios.
#[path = "../../adapter-binance/tests/support/stateful_http.rs"]
mod stateful_http;

use adapter_binance::config::{Clock, Credentials};
use exchange_api::ExchangeAdapter;
use grid_app::application::{AccountRunError, Application, ApplicationStopError};
use grid_app::bootstrap::{BootstrapError, bootstrap_account};
use grid_app::{PreparedConfig, prepare_config};
use grid_core::model::ids::{AccountKey, TimestampMillis};
use grid_runtime::executor::{PairExecution, StrategyStatus};
use grid_store::state_file::{AccountIdentity, AccountState, AccountStateLayout, StateRoot};
use stateful_http::Venue;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

struct Fixture {
    path: PathBuf,
    root: Option<Arc<StateRoot>>,
    config: PreparedConfig,
    venues: Vec<Venue>,
    adapters: BTreeMap<AccountKey, Arc<dyn ExchangeAdapter>>,
}
impl Fixture {
    async fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "grid-app-owner-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let input = common::VALID
            .replace("lower_price = \"100\"", "lower_price = \"900\"")
            .replace("upper_price = \"200\"", "upper_price = \"960\"")
            .replace("grid_count = 10", "grid_count = 6")
            .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
            .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"");
        let mut config = prepare_config(&input, |_| true).unwrap();
        let mut second = prepare_config(
            &input
                .replace("\"primary\"", "\"secondary\"")
                .replace("\"btc\"", "\"eth\"")
                .replace("\"BTC\"", "\"ETH\"")
                .replace("\"btc-\"", "\"eth-\""),
            |_| true,
        )
        .unwrap();
        config.accounts.append(&mut second.accounts);
        config.strategies.append(&mut second.strategies);
        let venues = vec![Venue::new(), Venue::new()];
        venues[0].symbol("BTCUSDT", "BTC");
        venues[1].symbol("ETHUSDT", "ETH");
        let adapters = config
            .accounts
            .iter_mut()
            .zip(&venues)
            .map(|(account, venue)| {
                account.rest_endpoint = venue.http.base_url.clone();
                let adapter = account
                    .binance_adapter(
                        Credentials {
                            api_key: "fictional-key".into(),
                            api_secret: "fictional-secret".into(),
                        },
                        Clock::fixed(100_000),
                    )
                    .unwrap();
                (
                    account.key.clone(),
                    Arc::new(adapter) as Arc<dyn ExchangeAdapter>,
                )
            })
            .collect();
        let root_path = path.clone();
        let root = Arc::new(
            tokio::task::spawn_blocking(move || StateRoot::create(root_path))
                .await
                .unwrap()
                .unwrap(),
        );
        Self {
            path,
            root: Some(root),
            config,
            venues,
            adapters,
        }
    }
    async fn application(&mut self) -> Result<Application, grid_app::bootstrap::BootstrapError> {
        Application::new(
            self.root.take().unwrap(),
            &self.config,
            self.adapters.clone(),
            || TimestampMillis(100_000),
        )
        .await
    }
    fn layout(&self, index: usize) -> AccountStateLayout {
        let account = &self.config.accounts[index].key;
        AccountStateLayout::new(
            &self.path,
            &AccountIdentity {
                exchange_id: account.exchange_id.clone(),
                account_id: account.account_id.clone(),
            },
        )
        .unwrap()
    }
    fn requests(&self) -> Vec<usize> {
        self.venues.iter().map(|v| v.requests().len()).collect()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[tokio::test]
async fn disabled_application_retains_exclusive_root_until_it_is_dropped() {
    let mut f = Fixture::new().await;
    for strategy in &mut f.config.strategies {
        strategy.enabled = false;
    }
    let mut app = f.application().await.unwrap();
    assert!(StateRoot::open(&f.path).is_err());
    assert!(app.run_once(|| TimestampMillis(100_000)).await.is_empty());
    assert!(
        f.config
            .accounts
            .iter()
            .all(|a| app.account_state(&a.key).is_none())
    );
    assert_eq!(f.requests(), vec![0, 0]);
    assert!(!f.path.join("binance").exists());
    drop(app);
    assert!(StateRoot::open(&f.path).is_ok());
}

#[tokio::test]
async fn construction_preflights_all_accounts_before_http_and_never_trades() {
    let mut f = Fixture::new().await;
    let account = &f.config.accounts[1];
    drop(
        bootstrap_account(
            f.root.as_ref().unwrap().clone(),
            account,
            f.config
                .strategies
                .iter()
                .filter(|s| s.account == account.key),
            f.adapters[&account.key].as_ref(),
            || TimestampMillis(100_000),
        )
        .await
        .unwrap()
        .unwrap(),
    );
    std::fs::write(f.layout(1).state_path, b"private malformed state").unwrap();
    let before = f.requests();
    let error = f.application().await.err().unwrap();
    assert_eq!(error, BootstrapError::State);
    assert_eq!(f.requests(), before);
    assert!(!f.layout(0).state_path.exists());
    assert!(f.venues.iter().all(|v| v.posts().is_empty()));
    assert_eq!(
        format!("{error:?} {error}"),
        "State account bootstrap failed: State"
    );
}

#[tokio::test]
async fn application_runs_accounts_in_order_and_reopen_preserves_orders_without_duplicates() {
    let mut f = Fixture::new().await;
    // Configuration order must not determine account execution order.
    f.config.accounts.reverse();
    let primary = f.config.strategies[0].account.clone();
    let secondary = f.config.strategies[1].account.clone();
    let mut app = f.application().await.unwrap();
    assert!(f.venues.iter().all(|v| v.posts().is_empty()));
    assert!(StateRoot::open(&f.path).is_err());
    let traversal = Arc::new(std::sync::Mutex::new(Vec::new()));
    for (index, venue) in f.venues.iter().enumerate() {
        let traversal = traversal.clone();
        let (account, strategy) = if index == 0 {
            ("primary", "btc")
        } else {
            ("secondary", "eth")
        };
        let state_path = f.path.join("binance").join(account).join("state.json");
        venue.observe(move |request| {
            traversal.lock().unwrap().push(index);
            if request.method == "POST" {
                let saved: grid_store::state_file::AccountState<grid_core::polling::PollingState> =
                    serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
                assert!(
                    saved.strategies[strategy].orders.iter().any(|order| {
                        order.key.client_order_id
                            == stateful_http::params(request)["newClientOrderId"]
                            && order.request_pending
                    }),
                    "POST before persisted intent"
                );
            }
        });
    }
    let reports = app.run_once(|| TimestampMillis(100_000)).await;
    assert_eq!(
        reports.keys().collect::<Vec<_>>(),
        vec![&primary, &secondary]
    );
    for (account, strategy) in [(&primary, "btc"), (&secondary, "eth")] {
        let pairs = reports[account].result().as_ref().unwrap();
        assert!(
            matches!(&pairs[strategy], PairExecution::Executed { receipts } if receipts.len() == 2)
        );
        assert_eq!(
            app.account_state(account).unwrap().strategies[strategy]
                .orders
                .len(),
            2
        );
    }
    assert_eq!(
        f.venues.iter().map(|v| v.posts().len()).collect::<Vec<_>>(),
        vec![2, 2]
    );
    let traversal = traversal.lock().unwrap().clone();
    assert!(traversal.contains(&0) && traversal.contains(&1));
    assert!(traversal.windows(2).all(|pair| pair[0] <= pair[1]));
    for venue in &f.venues {
        venue.clear_observer();
    }
    let saved = [
        app.account_state(&primary).unwrap().clone(),
        app.account_state(&secondary).unwrap().clone(),
    ];
    assert_eq!(format!("{app:?}"), "Application { .. }");
    drop(app);
    f.root = Some(Arc::new(StateRoot::open(&f.path).unwrap()));
    let before = f.requests();
    let mut reopened = f.application().await.unwrap();
    assert_eq!(f.requests(), before, "reopen bootstrap must remain local");
    assert_eq!(reopened.account_state(&primary), Some(&saved[0]));
    assert_eq!(reopened.account_state(&secondary), Some(&saved[1]));
    assert!(
        reopened
            .run_once(|| TimestampMillis(100_001))
            .await
            .values()
            .all(|r| r.result().is_ok())
    );
    assert_eq!(
        f.venues.iter().map(|v| v.posts().len()).collect::<Vec<_>>(),
        vec![2, 2]
    );
    assert!(StateRoot::open(&f.path).is_err());
    drop(reopened);
    assert!(StateRoot::open(&f.path).is_ok());
}

#[tokio::test]
async fn failed_account_stays_blocked_while_other_account_continues() {
    let mut f = Fixture::new().await;
    let primary = f.config.accounts[0].key.clone();
    let secondary = f.config.accounts[1].key.clone();
    let mut app = f.application().await.unwrap();
    let layout = f.layout(0);
    let displaced = layout.account_lock_path.with_extension("displaced");
    std::fs::rename(&layout.account_lock_path, &displaced).unwrap();
    let reports = app.run_once(|| TimestampMillis(100_000)).await;
    assert_eq!(reports[&primary].result(), &Err(AccountRunError::Store));
    assert!(reports[&secondary].result().is_ok());
    assert!(f.venues[0].posts().is_empty());
    assert_eq!(f.venues[1].posts().len(), 2);
    let blocked = app.account_state(&primary).unwrap().clone();
    assert!(!blocked.strategies["btc"].initialized);
    assert_eq!(
        format!("{:?}", reports[&primary]),
        "AccountRunReport { .. }"
    );
    assert!(!format!("{reports:?}").contains(&f.path.to_string_lossy().to_string()));
    // Restoring the path does not authorize an implicit reopen/resume of the runtime.
    std::fs::rename(displaced, layout.account_lock_path).unwrap();
    let before = f.requests();
    let reports = app.run_once(|| TimestampMillis(103_000)).await;
    assert_eq!(
        reports[&primary].result(),
        &Err(AccountRunError::ReopenRequired)
    );
    assert!(reports[&secondary].result().is_ok());
    assert_eq!(f.requests()[0], before[0], "blocked account issued HTTP");
    assert!(
        f.requests()[1] > before[1],
        "healthy account was not polled"
    );
    assert_eq!(app.account_state(&primary), Some(&blocked));
}

#[tokio::test]
async fn query_failure_is_reported_without_blocking_other_accounts_or_implicit_trades() {
    let mut f = Fixture::new().await;
    let primary = f.config.accounts[0].key.clone();
    let secondary = f.config.accounts[1].key.clone();
    let mut app = f.application().await.unwrap();
    f.venues[0].fault(
        "GET",
        "/api/v3/openOrders",
        "BTCUSDT",
        mock_http::MockResponse::json(500, "private-response-sentinel"),
        false,
    );
    let reports = app.run_once(|| TimestampMillis(100_000)).await;
    assert!(matches!(
        &reports[&primary].result().as_ref().unwrap()["btc"],
        PairExecution::QueryFailed(_)
    ));
    assert!(reports[&secondary].result().is_ok());
    assert!(f.venues[0].posts().is_empty());
    assert_eq!(f.venues[1].posts().len(), 2);
    assert!(!format!("{app:?} {reports:?}").contains("private-response-sentinel"));
    let reports = app.run_once(|| TimestampMillis(103_000)).await;
    assert!(reports.values().all(|report| report.result().is_ok()));
    assert_eq!(f.venues[0].posts().len(), 2);
    assert_eq!(f.venues[1].posts().len(), 2);
}

#[tokio::test]
async fn owner_stop_persists_without_http_then_normal_passes_confirm_terminal_orders() {
    let mut f = Fixture::new().await;
    let primary = f.config.accounts[0].key.clone();
    let secondary = f.config.accounts[1].key.clone();
    let mut app = f.application().await.unwrap();
    assert!(
        app.run_once(|| TimestampMillis(100_000))
            .await
            .values()
            .all(|report| report.result().is_ok())
    );
    let path = f.layout(0).state_path;
    let before = f.requests();
    let other = app.account_state(&secondary).unwrap().clone();
    app.request_stop(&primary, "btc", TimestampMillis(101_000))
        .await
        .unwrap();
    let saved_bytes = std::fs::read(&path).unwrap();
    let saved: AccountState<grid_core::polling::PollingState> =
        serde_json::from_slice(&saved_bytes).unwrap();
    assert!(saved.strategies["btc"].stopped, "stop intent was not saved");
    assert_eq!(saved.last_saved_at, 101_000);
    assert_eq!(app.account_state(&primary), Some(&saved));
    assert_eq!(app.account_state(&secondary), Some(&other));
    assert_eq!(
        app.strategy_status(&primary, "btc"),
        Some(StrategyStatus::Stopping)
    );
    assert_eq!(
        app.strategy_status(&secondary, "eth"),
        Some(StrategyStatus::Running)
    );
    app.request_stop(&primary, "btc", TimestampMillis(102_000))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
    assert_eq!(f.requests(), before, "stop/status issued HTTP");

    let state_path = path.clone();
    f.venues[0].observe(move |request| {
        assert_ne!(request.method, "POST", "stopping strategy placed an order");
        if request.method == "DELETE" {
            let saved: AccountState<grid_core::polling::PollingState> =
                serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
            assert!(saved.strategies["btc"].stopped);
            let client = &stateful_http::params(request)["origClientOrderId"];
            assert!(
                saved.strategies["btc"]
                    .orders
                    .iter()
                    .any(|order| { &order.key.client_order_id == client && order.cancel_pending })
            );
        }
    });
    let reports = app.run_once(|| TimestampMillis(103_000)).await;
    assert!(reports.values().all(|report| report.result().is_ok()));
    assert_eq!(
        app.strategy_status(&primary, "btc"),
        Some(StrategyStatus::Stopping)
    );
    assert!(f.venues[0].active().is_empty());
    assert_eq!(
        f.venues[0]
            .requests()
            .iter()
            .filter(|r| r.method == "DELETE")
            .count(),
        2
    );
    assert_eq!(f.venues[1].active().len(), 2);
    assert!(f.venues[1].requests().iter().all(|r| r.method != "DELETE"));
    let reports = app.run_once(|| TimestampMillis(106_000)).await;
    assert!(reports.values().all(|report| report.result().is_ok()));
    assert_eq!(
        app.strategy_status(&primary, "btc"),
        Some(StrategyStatus::Stopped)
    );
    let terminal: AccountState<grid_core::polling::PollingState> =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(app.account_state(&primary), Some(&terminal));
    assert!(terminal.strategies["btc"].orders.iter().all(|order| {
        !order.cancel_pending && !order.request_pending && order.facts_complete().unwrap()
    }));
    drop(app);
    f.root = Some(Arc::new(StateRoot::open(&f.path).unwrap()));
    let before = f.requests();
    let mut reopened = f.application().await.unwrap();
    assert_eq!(f.requests(), before, "reopen must remain local");
    assert_eq!(
        reopened.strategy_status(&primary, "btc"),
        Some(StrategyStatus::Stopped)
    );
    assert_eq!(reopened.account_state(&primary), Some(&terminal));
    assert!(
        reopened
            .run_once(|| TimestampMillis(109_000))
            .await
            .values()
            .all(|r| r.result().is_ok())
    );
    assert_eq!(
        reopened.strategy_status(&primary, "btc"),
        Some(StrategyStatus::Stopped)
    );
    assert_eq!(
        f.venues.iter().map(|v| v.posts().len()).collect::<Vec<_>>(),
        vec![2, 2]
    );
}

#[tokio::test]
async fn owner_stop_save_failure_is_static_and_blocks_only_the_failed_account() {
    let mut f = Fixture::new().await;
    let primary = f.config.accounts[0].key.clone();
    let secondary = f.config.accounts[1].key.clone();
    let mut app = f.application().await.unwrap();
    let layout = f.layout(0);
    let saved = std::fs::read(&layout.state_path).unwrap();
    let state = app.account_state(&primary).unwrap().clone();
    let before = f.requests();
    std::fs::create_dir(&layout.temp_path).unwrap();
    let error = app
        .request_stop(&primary, "btc", TimestampMillis(101_000))
        .await
        .unwrap_err();
    assert_eq!(error, ApplicationStopError::Runtime(AccountRunError::Store));
    assert_eq!(
        format!("{error:?} {error}"),
        "Runtime(Store) application stop failed: Runtime(Store)"
    );
    assert_eq!(std::fs::read(&layout.state_path).unwrap(), saved);
    assert_eq!(app.account_state(&primary), Some(&state));
    assert_ne!(
        app.strategy_status(&primary, "btc"),
        Some(StrategyStatus::Stopped)
    );
    assert_eq!(f.requests(), before);
    // Repairing the filesystem must not silently reopen this owner's runtime.
    std::fs::remove_dir(&layout.temp_path).unwrap();
    assert_eq!(
        app.request_stop(&primary, "btc", TimestampMillis(102_000))
            .await,
        Err(ApplicationStopError::Runtime(
            AccountRunError::ReopenRequired
        ))
    );
    let reports = app.run_once(|| TimestampMillis(103_000)).await;
    assert_eq!(
        reports[&primary].result(),
        &Err(AccountRunError::ReopenRequired)
    );
    assert!(reports[&secondary].result().is_ok());
    assert_eq!(f.requests()[0], before[0]);
    assert_eq!(f.venues[1].posts().len(), 2);
    assert_eq!(std::fs::read(&layout.state_path).unwrap(), saved);
}

#[tokio::test]
async fn owner_stop_unknown_targets_leave_disk_and_http_untouched() {
    let mut f = Fixture::new().await;
    f.config.strategies[1].enabled = false;
    let primary = f.config.accounts[0].key.clone();
    let secondary = f.config.accounts[1].key.clone();
    let mut missing = primary.clone();
    missing.account_id = "private-target-sentinel".into();
    let mut app = f.application().await.unwrap();
    let layout = f.layout(0);
    let bytes = std::fs::read(&layout.state_path).unwrap();
    let before = f.requests();
    // Unknown targets must be rejected before attempting any state save.
    std::fs::create_dir(&layout.temp_path).unwrap();
    for (account, id) in [(&missing, "btc"), (&secondary, "eth"), (&primary, "eth")] {
        assert_eq!(app.strategy_status(account, id), None);
        let error = app
            .request_stop(account, id, TimestampMillis(101_000))
            .await
            .unwrap_err();
        assert_eq!(error, ApplicationStopError::UnknownStrategy);
        assert_eq!(
            format!("{error:?} {error}"),
            "UnknownStrategy application stop failed: UnknownStrategy"
        );
        assert_eq!(std::fs::read(&layout.state_path).unwrap(), bytes);
        assert!(!f.layout(1).account_dir.exists());
        assert_eq!(f.requests(), before);
    }
    std::fs::remove_dir(&layout.temp_path).unwrap();
    app.request_stop(&primary, "btc", TimestampMillis(102_000))
        .await
        .unwrap();
    assert_eq!(
        app.strategy_status(&primary, "btc"),
        Some(StrategyStatus::Stopped)
    );
    assert_eq!(
        f.requests(),
        before,
        "valid stop after unknown targets issued HTTP"
    );
}

#[tokio::test]
async fn reopened_accounts_with_shared_rate_limiter_bootstrap_rules_before_first_poll() {
    static NEXT: AtomicU64 = AtomicU64::new(1000);
    let root_path = std::env::temp_dir().join(format!(
        "grid-app-reopen-limiter-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let venue_a = Venue::new();
    let venue_b = Venue::new();
    venue_a.symbol("BTCUSDT", "BTC");
    venue_b.symbol("ETHUSDT", "ETH");

    let base = common::VALID
        .replace(
            "data_dir = \".\"",
            &format!("data_dir = '{}'", root_path.display()),
        )
        .replace("lower_price = \"100\"", "lower_price = \"900\"")
        .replace("upper_price = \"200\"", "upper_price = \"960\"")
        .replace("grid_count = 10", "grid_count = 6")
        .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
        .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"")
        .replace("http://127.0.0.1:1", &venue_a.http.base_url);
    let second = common::VALID
        .split_once("[[accounts]]")
        .unwrap()
        .1
        .replace("primary", "secondary")
        .replace("strategy_id = \"btc\"", "strategy_id = \"eth\"")
        .replace("base_asset = \"BTC\"", "base_asset = \"ETH\"")
        .replace(
            "client_order_prefix = \"btc-\"",
            "client_order_prefix = \"eth-\"",
        )
        .replace("lower_price = \"100\"", "lower_price = \"900\"")
        .replace("upper_price = \"200\"", "upper_price = \"960\"")
        .replace("grid_count = 10", "grid_count = 6")
        .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
        .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"")
        .replace("http://127.0.0.1:1", &venue_b.http.base_url);
    let toml = format!("{base}\n[[accounts]]{second}");

    // First process: initialize both accounts cleanly and exit.
    let s1 = grid_app::startup::prepare_startup(
        &toml,
        |_| Some("fictional-cred".into()),
        Clock::fixed(100_000),
    )
    .unwrap();
    let r1_path = root_path.clone();
    let root1 = Arc::new(
        tokio::task::spawn_blocking(move || StateRoot::create(r1_path))
            .await
            .unwrap()
            .unwrap(),
    );
    let app1 = Application::from_startup(root1, &s1, || TimestampMillis(100_000))
        .await
        .unwrap();
    assert!(s1.rate_limiter.is_initialized());
    drop(app1);

    // Second process (reopen existing accounts with a fresh uninitialized shared limiter):
    let before_a = venue_a.requests().len();
    let before_b = venue_b.requests().len();
    let s2 = grid_app::startup::prepare_startup(
        &toml,
        |_| Some("fictional-cred".into()),
        Clock::fixed(200_000),
    )
    .unwrap();
    assert!(!s2.rate_limiter.is_initialized());
    let r2_path = root_path.clone();
    let root2 = Arc::new(
        tokio::task::spawn_blocking(move || StateRoot::open(r2_path))
            .await
            .unwrap()
            .unwrap(),
    );
    let mut app2 = Application::from_startup(root2, &s2, || TimestampMillis(200_000))
        .await
        .unwrap();
    // Local preflight issued zero HTTP requests; limiter is still uninitialized until run_once.
    assert_eq!(venue_a.requests().len(), before_a);
    assert_eq!(venue_b.requests().len(), before_b);
    assert!(!s2.rate_limiter.is_initialized());

    // First run_once primes exchangeInfo once and both accounts complete polling & placing!
    let reports = app2.run_once(|| TimestampMillis(200_000)).await;
    assert!(s2.rate_limiter.is_initialized());
    for (account, strategy) in [
        (&s2.config.accounts[0].key, "btc"),
        (&s2.config.accounts[1].key, "eth"),
    ] {
        let pairs = reports[account].result().as_ref().unwrap();
        assert!(
            matches!(&pairs[strategy], PairExecution::Executed { receipts } if receipts.len() == 2),
            "unexpected report for {strategy}: {pairs:?}"
        );
    }
    assert_eq!(venue_a.posts().len(), 2);
    assert_eq!(venue_b.posts().len(), 2);
    let _ = std::fs::remove_dir_all(&root_path);
}

#[tokio::test]
async fn prime_rate_limits_falls_through_failing_first_account_to_healthy_second_account() {
    static NEXT: AtomicU64 = AtomicU64::new(2000);
    let root_path = std::env::temp_dir().join(format!(
        "grid-app-prime-fallthrough-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let venue_a = Venue::new();
    let venue_b = Venue::new();
    venue_a.symbol("BTCUSDT", "BTC");
    venue_b.symbol("ETHUSDT", "ETH");

    let base = common::VALID
        .replace(
            "data_dir = \".\"",
            &format!("data_dir = '{}'", root_path.display()),
        )
        .replace("account_id = \"primary\"", "account_id = \"alpha\"")
        .replace("lower_price = \"100\"", "lower_price = \"900\"")
        .replace("upper_price = \"200\"", "upper_price = \"960\"")
        .replace("grid_count = 10", "grid_count = 6")
        .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
        .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"")
        .replace("http://127.0.0.1:1", &venue_a.http.base_url);
    let second = common::VALID
        .split_once("[[accounts]]")
        .unwrap()
        .1
        .replace("primary", "beta")
        .replace("alpha", "beta")
        .replace("strategy_id = \"btc\"", "strategy_id = \"eth\"")
        .replace("base_asset = \"BTC\"", "base_asset = \"ETH\"")
        .replace(
            "client_order_prefix = \"btc-\"",
            "client_order_prefix = \"eth-\"",
        )
        .replace("lower_price = \"100\"", "lower_price = \"900\"")
        .replace("upper_price = \"200\"", "upper_price = \"960\"")
        .replace("grid_count = 10", "grid_count = 6")
        .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
        .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"")
        .replace("http://127.0.0.1:1", &venue_b.http.base_url);
    let toml = format!("{base}\n[[accounts]]{second}");

    let s1 = grid_app::startup::prepare_startup(
        &toml,
        |_| Some("fictional-cred".into()),
        Clock::fixed(100_000),
    )
    .unwrap();
    let r1_path = root_path.clone();
    let root1 = Arc::new(
        tokio::task::spawn_blocking(move || StateRoot::create(r1_path))
            .await
            .unwrap()
            .unwrap(),
    );
    let app1 = Application::from_startup(root1, &s1, || TimestampMillis(100_000))
        .await
        .unwrap();
    drop(app1);

    // On reopen, first account (alpha) fails /api/v3/exchangeInfo, while second account (beta) succeeds.
    venue_a.fault(
        "GET",
        "/api/v3/exchangeInfo",
        "BTCUSDT",
        mock_http::MockResponse::json(503, r#"{"msg":"alpha unavailable"}"#),
        false,
    );
    let s2 = grid_app::startup::prepare_startup(
        &toml,
        |_| Some("fictional-cred".into()),
        Clock::fixed(200_000),
    )
    .unwrap();
    let r2_path = root_path.clone();
    let root2 = Arc::new(
        tokio::task::spawn_blocking(move || StateRoot::open(r2_path))
            .await
            .unwrap()
            .unwrap(),
    );
    let mut app2 = Application::from_startup(root2, &s2, || TimestampMillis(200_000))
        .await
        .unwrap();
    assert!(!s2.rate_limiter.is_initialized());

    let reports = app2.run_once(|| TimestampMillis(200_000)).await;
    assert!(s2.rate_limiter.is_initialized());
    let beta_pairs = reports[&s2.config.accounts[1].key]
        .result()
        .as_ref()
        .unwrap();
    assert!(matches!(
        &beta_pairs["eth"],
        PairExecution::Executed { receipts } if receipts.len() == 2
    ));
    assert_eq!(venue_b.posts().len(), 2);
    let _ = std::fs::remove_dir_all(&root_path);
}
