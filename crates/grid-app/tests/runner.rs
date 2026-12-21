mod common;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/stateful_http.rs"]
mod stateful_http;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use adapter_binance::config::Clock;
use grid_app::application::{AccountRunError, Application};
use grid_app::runner::{LoopExit, RunError, run_configured_with, run_loop};
use grid_app::startup::prepare_startup;
use grid_core::model::ids::{AccountKey, TimestampMillis};
use grid_runtime::executor::{PairExecution, StrategyStatus};
use grid_store::state_file::{AccountIdentity, AccountStateLayout, StateRoot};
use mock_http::{MockExchange, MockResponse};
use serde_json::json;
use stateful_http::Venue;

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "grid-app-runner-{label}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn two_pair_config(
    data_dir: &std::path::Path,
    endpoint: &str,
    interval_a: u64,
    interval_b: u64,
) -> String {
    let first = common::VALID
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
    let first = format!("{first}poll_interval_ms = {interval_a}\n");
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
poll_interval_ms = {interval_b}
"#
    );
    format!("{first}{second}")
}

fn single_pair_config(data_dir: &std::path::Path, endpoint: &str) -> String {
    common::VALID
        .replace(
            "data_dir = \".\"",
            &format!("data_dir = '{}'", data_dir.display()),
        )
        .replace("http://127.0.0.1:1", endpoint)
        .replace("lower_price = \"100\"", "lower_price = \"900\"")
        .replace("upper_price = \"200\"", "upper_price = \"960\"")
        .replace("grid_count = 10", "grid_count = 6")
        .replace("grid_quote_amount = \"10\"", "grid_quote_amount = \"94\"")
        .replace("strategy_budget = \"100\"", "strategy_budget = \"200\"")
}

fn virtual_clock(now: &Arc<AtomicU64>) -> Clock {
    let clk = now.clone();
    Clock::new(Arc::new(move || clk.load(Ordering::Relaxed)))
}

fn layout_for(root: &std::path::Path, account_id: &str) -> AccountStateLayout {
    AccountStateLayout::new(
        root,
        &AccountIdentity {
            exchange_id: "binance".into(),
            account_id: account_id.into(),
        },
    )
    .unwrap()
}

fn exchange_info_response(
    orders_interval: &str,
    orders_num: u32,
    orders_limit: u64,
) -> MockResponse {
    let body = json!({
        "rateLimits": [
            {"rateLimitType": "REQUEST_WEIGHT", "interval": "MINUTE", "intervalNum": 1, "limit": 6000},
            {"rateLimitType": "ORDERS", "interval": orders_interval, "intervalNum": orders_num, "limit": orders_limit},
            {"rateLimitType": "RAW_REQUESTS", "interval": "MINUTE", "intervalNum": 5, "limit": 61000}
        ],
        "symbols": [{
            "symbol": "BTCUSDT",
            "status": "TRADING",
            "baseAsset": "BTC",
            "quoteAsset": "USDT",
            "isSpotTradingAllowed": true,
            "permissions": [],
            "permissionSets": [["SPOT"]],
            "orderTypes": ["LIMIT_MAKER"],
            "filters": [
                {"filterType": "PRICE_FILTER", "minPrice": "0", "maxPrice": "0", "tickSize": "0.01"},
                {"filterType": "LOT_SIZE", "minQty": "0.001", "maxQty": "1000", "stepSize": "0.001"},
                {"filterType": "NOTIONAL", "minNotional": "1", "maxNotional": "1000000"}
            ]
        }]
    })
    .to_string();
    MockResponse::json(200, &body)
}

fn order_ack(client_id: &str, order_id: u64, price: &str, qty: &str) -> MockResponse {
    MockResponse::json(
        200,
        &json!({
            "symbol": "BTCUSDT",
            "orderId": order_id,
            "clientOrderId": client_id,
            "side": "BUY",
            "transactTime": 1_700_000_000_000_i64,
            "price": price,
            "origQty": qty,
            "executedQty": "0",
            "cummulativeQuoteQty": "0",
            "status": "NEW"
        })
        .to_string(),
    )
}

#[tokio::test]
async fn loop_sleeps_to_earliest_due_across_pairs_without_busy_polling() {
    let dir = TempDir::new("earliest-due");
    let venue = Venue::new();
    venue.symbol("BTCUSDT", "BTC");
    venue.symbol("ETHUSDT", "ETH");

    let toml = two_pair_config(&dir.0, &venue.http.base_url, 3_000, 10_000);
    let now = Arc::new(AtomicU64::new(100_000));
    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let passes = Arc::new(AtomicUsize::new(0));
    let eth_due_pass = Arc::new(Mutex::new(Vec::new()));

    let now_sleep = now.clone();
    let sleeps_rec = sleeps.clone();
    let passes_chk = passes.clone();
    let eth_rec = eth_due_pass.clone();

    let exit = run_configured_with(
        &toml,
        |_| Some("fictional-cred".into()),
        virtual_clock(&now),
        move |duration| {
            let ms = u64::try_from(duration.as_millis()).unwrap();
            sleeps_rec.lock().unwrap().push(ms);
            now_sleep.fetch_add(ms, Ordering::Relaxed);
            std::future::ready(())
        },
        move |reports| {
            let pass = passes_chk.fetch_add(1, Ordering::Relaxed) + 1;
            let account = reports.values().next().unwrap().result().as_ref().unwrap();
            if !matches!(account["eth"], PairExecution::NotDue { .. }) {
                eth_rec.lock().unwrap().push(pass);
            }
            pass >= 5
        },
    )
    .await
    .unwrap();

    assert_eq!(exit, LoopExit::StoppedByCaller);
    assert_eq!(*sleeps.lock().unwrap(), vec![3_000, 3_000, 3_000, 1_000]);
    // ETH ran on pass 1 (t=100_000) and pass 5 (t=110_000), NotDue on passes 2..=4.
    assert_eq!(*eth_due_pass.lock().unwrap(), vec![1, 5]);
}

#[tokio::test]
async fn loop_wakes_at_deferred_retry_or_stale_at_before_poll_interval() {
    // Sub-case A: ORDERS 10S=1 defers btc-2 to 110_000 (< poll_interval 30_000), wakes cleanly at 110_000.
    {
        let dir = TempDir::new("defer-retry-wake");
        let server = MockExchange::start(vec![
            // Bootstrap exchangeInfo
            exchange_info_response("SECOND", 10, 1),
            // Pass 1 query: openOrders, bookTicker (rules hit 60s cache from bootstrap? No: Poller has its own cache!)
            MockResponse::json(200, "[]"),
            exchange_info_response("SECOND", 10, 1),
            MockResponse::json(
                200,
                r#"{"symbol":"BTCUSDT","bidPrice":"945.00","askPrice":"946.00"}"#,
            ),
            // Pass 1 places btc-1; btc-2 hits ORDERS 10S=1 -> LocalDeferred(10_000)
            order_ack("btc-1", 1, "940", "0.100"),
            // Pass 2 (t=110_000) resumes btc-2 with 0 re-query!
            order_ack("btc-2", 2, "930", "0.101"),
        ]);
        let toml = format!(
            "{}poll_interval_ms = 30000\n",
            single_pair_config(&dir.0, &server.base_url)
                .replace("book_max_age_ms = 5000", "book_max_age_ms = 15000")
        );
        let now = Arc::new(AtomicU64::new(100_000));
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let passes = Arc::new(AtomicUsize::new(0));
        let now_sleep = now.clone();
        let sleeps_rec = sleeps.clone();
        let passes_chk = passes.clone();

        let exit = run_configured_with(
            &toml,
            |_| Some("fictional-cred".into()),
            virtual_clock(&now),
            move |duration| {
                let ms = u64::try_from(duration.as_millis()).unwrap();
                sleeps_rec.lock().unwrap().push(ms);
                now_sleep.fetch_add(ms, Ordering::Relaxed);
                std::future::ready(())
            },
            move |reports| {
                let pass = passes_chk.fetch_add(1, Ordering::Relaxed) + 1;
                let pairs = reports.values().next().unwrap().result().as_ref().unwrap();
                if pass == 1 {
                    assert!(matches!(pairs["btc"], PairExecution::Deferred { .. }));
                    false
                } else {
                    assert!(matches!(
                        &pairs["btc"],
                        PairExecution::Executed { receipts } if receipts.len() == 1 && receipts[0].0 == "btc-2"
                    ));
                    true
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(exit, LoopExit::StoppedByCaller);
        assert_eq!(*sleeps.lock().unwrap(), vec![10_000]);
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|r| r.method == "POST")
                .count(),
            2
        );
    }

    // Sub-case B: ORDERS 1D=1 defers btc-2 by 24h (> book_max_age_ms=5000); loop wakes at stale_at=105_001.
    {
        let dir = TempDir::new("defer-stale-wake");
        let server = MockExchange::start(vec![
            exchange_info_response("DAY", 1, 1),
            MockResponse::json(200, "[]"),
            exchange_info_response("DAY", 1, 1),
            MockResponse::json(
                200,
                r#"{"symbol":"BTCUSDT","bidPrice":"945.00","askPrice":"946.00"}"#,
            ),
            order_ack("btc-1", 1, "940", "0.100"),
        ]);
        let toml = format!(
            "{}poll_interval_ms = 30000\n",
            single_pair_config(&dir.0, &server.base_url)
        );
        let now = Arc::new(AtomicU64::new(100_000));
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let passes = Arc::new(AtomicUsize::new(0));
        let now_sleep = now.clone();
        let sleeps_rec = sleeps.clone();
        let passes_chk = passes.clone();

        let exit = run_configured_with(
            &toml,
            |_| Some("fictional-cred".into()),
            virtual_clock(&now),
            move |duration| {
                let ms = u64::try_from(duration.as_millis()).unwrap();
                sleeps_rec.lock().unwrap().push(ms);
                now_sleep.fetch_add(ms, Ordering::Relaxed);
                std::future::ready(())
            },
            move |reports| {
                let pass = passes_chk.fetch_add(1, Ordering::Relaxed) + 1;
                let pairs = reports.values().next().unwrap().result().as_ref().unwrap();
                if pass == 1 {
                    assert!(matches!(pairs["btc"], PairExecution::Deferred { .. }));
                    false
                } else {
                    assert!(matches!(
                        &pairs["btc"],
                        PairExecution::Executed { receipts } if receipts.len() == 1 && receipts[0].0 == "btc-2"
                    ));
                    true
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(exit, LoopExit::StoppedByCaller);
        assert_eq!(*sleeps.lock().unwrap(), vec![5_001]);
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|r| r.method == "POST")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn loop_does_not_catch_up_burst_requests_after_slow_pass() {
    let dir = TempDir::new("no-burst-catchup");
    let venue = Venue::new();
    venue.symbol("BTCUSDT", "BTC");
    let now = Arc::new(AtomicU64::new(100_000));
    let slow_now = now.clone();
    let jumped = Arc::new(AtomicUsize::new(0));
    let jumped_flag = jumped.clone();
    venue.observe(move |req| {
        if req.method == "GET"
            && req.target.starts_with("/api/v3/openOrders?")
            && jumped_flag.fetch_add(1, Ordering::Relaxed) == 0
        {
            // Simulate a 15s stall during pass 1 (5 missed 3s intervals).
            slow_now.fetch_add(15_000, Ordering::Relaxed);
        }
    });

    let toml = single_pair_config(&dir.0, &venue.http.base_url);
    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let passes = Arc::new(AtomicUsize::new(0));
    let now_sleep = now.clone();
    let sleeps_rec = sleeps.clone();
    let passes_chk = passes.clone();

    let exit = run_configured_with(
        &toml,
        |_| Some("fictional-cred".into()),
        virtual_clock(&now),
        move |duration| {
            let ms = u64::try_from(duration.as_millis()).unwrap();
            sleeps_rec.lock().unwrap().push(ms);
            now_sleep.fetch_add(ms, Ordering::Relaxed);
            std::future::ready(())
        },
        move |_| {
            let pass = passes_chk.fetch_add(1, Ordering::Relaxed) + 1;
            pass >= 3
        },
    )
    .await
    .unwrap();

    assert_eq!(exit, LoopExit::StoppedByCaller);
    // Pass 1 starts at 100_000 (sets next_due=103_000) and finishes at 115_000.
    // Pass 2 runs once at 115_000 (no catch-up burst) and sets next_due=118_000, then sleeps 3_000ms.
    assert_eq!(*sleeps.lock().unwrap(), vec![3_000]);
    assert_eq!(
        venue
            .requests()
            .iter()
            .filter(|r| r.target.starts_with("/api/v3/openOrders?"))
            .count(),
        3
    );
}

#[tokio::test]
async fn loop_skips_blocked_account_while_serving_healthy_account_and_exits_when_all_blocked() {
    let dir = TempDir::new("blocked-account");
    let venue_a = Venue::new();
    let venue_b = Arc::new(Venue::new());
    let venue_b_chk = venue_b.clone();
    venue_a.symbol("BTCUSDT", "BTC");
    venue_b.symbol("ETHUSDT", "ETH");

    let first = single_pair_config(&dir.0, &venue_a.http.base_url);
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
    let toml = format!("{first}\n[[accounts]]{second}");

    let now = Arc::new(AtomicU64::new(100_000));
    let startup = prepare_startup(
        &toml,
        |_| Some("fictional-cred".into()),
        virtual_clock(&now),
    )
    .unwrap();
    let root_path = dir.0.clone();
    let root = Arc::new(
        tokio::task::spawn_blocking(move || StateRoot::create(root_path))
            .await
            .unwrap()
            .unwrap(),
    );
    let mut app = Application::from_startup(root, &startup, || TimestampMillis(100_000))
        .await
        .unwrap();

    // Break primary's temp_path so pass 1 blocks primary while secondary completes normally.
    let primary_key = AccountKey::new(
        "binance",
        "primary",
        grid_core::model::market::MarketKind::Spot,
    );
    let secondary_key = AccountKey::new(
        "binance",
        "secondary",
        grid_core::model::market::MarketKind::Spot,
    );
    let layout_a = layout_for(&dir.0, "primary");
    let layout_b = layout_for(&dir.0, "secondary");
    std::fs::create_dir(&layout_a.temp_path).unwrap();

    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let passes = Arc::new(AtomicUsize::new(0));
    let primary_req_after_block = Arc::new(AtomicUsize::new(0));
    let now_sleep = now.clone();
    let sleeps_rec = sleeps.clone();
    let passes_chk = passes.clone();
    let req_chk = primary_req_after_block.clone();
    let before_a_pass1 = Arc::new(AtomicUsize::new(0));
    let before_a_ref = before_a_pass1.clone();

    let exit = run_loop(
        &mut app,
        {
            let clk = now.clone();
            move || TimestampMillis(clk.load(Ordering::Relaxed))
        },
        move |duration| {
            let ms = u64::try_from(duration.as_millis()).unwrap();
            sleeps_rec.lock().unwrap().push(ms);
            now_sleep.fetch_add(ms, Ordering::Relaxed);
            std::future::ready(())
        },
        move |reports| {
            let pass = passes_chk.fetch_add(1, Ordering::Relaxed) + 1;
            if pass == 1 {
                assert_eq!(reports[&primary_key].result(), &Err(AccountRunError::Store));
                assert!(reports[&secondary_key].result().is_ok());
                before_a_ref.store(venue_a.requests().len(), Ordering::Relaxed);
            } else if pass == 2 {
                assert_eq!(
                    reports[&primary_key].result(),
                    &Err(AccountRunError::ReopenRequired)
                );
                assert!(reports[&secondary_key].result().is_ok());
                req_chk.store(venue_a.requests().len(), Ordering::Relaxed);
                // Now fill eth-1 and break secondary's temp_path: pass 3 plans sell -> save hits temp_path -> blocked.
                venue_b_chk.fill("eth-1", "0.100", Some("USDT"), "0.094");
                std::fs::create_dir(&layout_b.temp_path).unwrap();
            }
            pass >= 10
        },
    )
    .await;

    assert_eq!(exit, LoopExit::AllAccountsBlocked);
    assert_eq!(passes.load(Ordering::Relaxed), 3);
    assert_eq!(*sleeps.lock().unwrap(), vec![3_000, 3_000]);
    assert_eq!(
        primary_req_after_block.load(Ordering::Relaxed),
        before_a_pass1.load(Ordering::Relaxed)
    );
    assert_eq!(venue_b.posts().len(), 2);
}

#[tokio::test]
async fn loop_exits_idle_with_zero_http_when_all_strategies_stopped_or_disabled() {
    // Case 1: all strategies disabled
    {
        let dir = TempDir::new("idle-disabled");
        let server = MockExchange::start(vec![]);
        let toml = single_pair_config(&dir.0, &server.base_url)
            .replace("enabled = true", "enabled = false");
        let now = Arc::new(AtomicU64::new(100_000));
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let sleeps_rec = sleeps.clone();

        let exit = run_configured_with(
            &toml,
            |_| Some("fictional-cred".into()),
            virtual_clock(&now),
            move |d| {
                sleeps_rec.lock().unwrap().push(d);
                std::future::ready(())
            },
            |_| false,
        )
        .await
        .unwrap();

        assert_eq!(exit, LoopExit::Idle);
        assert!(sleeps.lock().unwrap().is_empty());
        assert!(server.requests().is_empty());
    }

    // Case 2: existing stopped account reopened via run_configured_with
    {
        let dir = TempDir::new("idle-stopped");
        let venue = Venue::new();
        venue.symbol("BTCUSDT", "BTC");
        let toml = single_pair_config(&dir.0, &venue.http.base_url);
        let now = Arc::new(AtomicU64::new(100_000));
        let startup = prepare_startup(
            &toml,
            |_| Some("fictional-cred".into()),
            virtual_clock(&now),
        )
        .unwrap();
        let root_path = dir.0.clone();
        let root = Arc::new(
            tokio::task::spawn_blocking(move || StateRoot::create(root_path))
                .await
                .unwrap()
                .unwrap(),
        );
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
        drop(app);

        let before = venue.requests().len();
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let sleeps_rec = sleeps.clone();
        let exit = run_configured_with(
            &toml,
            |_| Some("fictional-cred".into()),
            virtual_clock(&now),
            move |d| {
                sleeps_rec.lock().unwrap().push(d);
                std::future::ready(())
            },
            |_| false,
        )
        .await
        .unwrap();

        assert_eq!(exit, LoopExit::Idle);
        assert!(sleeps.lock().unwrap().is_empty());
        assert_eq!(venue.requests().len(), before);
    }
}

#[tokio::test]
async fn run_configured_with_reports_all_accounts_blocked_error() {
    let dir = TempDir::new("run-all-blocked-err");
    let venue = Venue::new();
    venue.symbol("BTCUSDT", "BTC");
    let toml = single_pair_config(&dir.0, &venue.http.base_url);
    let now = Arc::new(AtomicU64::new(100_000));

    // Bootstrap first so account_dir exists cleanly.
    let startup = prepare_startup(
        &toml,
        |_| Some("fictional-cred".into()),
        virtual_clock(&now),
    )
    .unwrap();
    let root_path = dir.0.clone();
    let root = Arc::new(
        tokio::task::spawn_blocking(move || StateRoot::create(root_path))
            .await
            .unwrap()
            .unwrap(),
    );
    let app = Application::from_startup(root, &startup, || TimestampMillis(100_000))
        .await
        .unwrap();
    drop(app);

    let layout = layout_for(&dir.0, "primary");
    let created = Arc::new(AtomicUsize::new(0));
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

    let passes = Arc::new(AtomicUsize::new(0));
    let passes_chk = passes.clone();
    let err = run_configured_with(
        &toml,
        |_| Some("fictional-cred".into()),
        virtual_clock(&now),
        |_| std::future::ready(()),
        move |_| passes_chk.fetch_add(1, Ordering::Relaxed) + 1 >= 5,
    )
    .await
    .unwrap_err();
    assert_eq!(err, RunError::AllAccountsBlocked);
    let rendered = format!("{err} {err:?}");
    assert!(!rendered.contains("fictional"));
    assert!(!rendered.contains(&*dir.0.to_string_lossy()));
}
