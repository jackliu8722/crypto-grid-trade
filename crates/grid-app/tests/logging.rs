mod common;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)]
#[path = "../../adapter-binance/tests/support/stateful_http.rs"]
mod stateful_http;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adapter_binance::config::Clock;
use grid_app::control::request_strategy_stop;
use grid_app::logging::{LOG_FILE_NAME, LOGS_DIR_NAME, STATUS_META_FILE};
use grid_app::runner::{LoopExit, RunError, run_configured_observed};
use grid_app::view::read_status;
use grid_core::model::ids::AccountKey;
use grid_core::model::market::MarketKind;
use grid_store::state_file::{AccountIdentity, AccountStateLayout};
use mock_http::{MockExchange, MockResponse};
use serde_json::json;
use stateful_http::Venue;
use tokio::sync::{Notify, watch};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct ShortDir(PathBuf);
impl ShortDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "gl-{tag}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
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

#[derive(Clone, Default)]
struct SharedTerminal(Arc<Mutex<Vec<u8>>>);
impl SharedTerminal {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}
impl Write for SharedTerminal {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn pair_config(data_dir: &Path, endpoint: &str) -> String {
    format!(
        "{}poll_interval_ms = 3000\nreprice_wait_ms = 60000\n",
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
    )
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dual_sink_business_logs_cover_orders_fills_batches_reprice_unknown_and_redaction() {
    use std::os::unix::fs::PermissionsExt;

    let root = ShortDir::new("full");
    let data_dir = root.0.join("secret-dir-sentinel");
    let venue = Arc::new(Venue::new());
    venue.symbol("BTCUSDT", "BTC");
    let toml = pair_config(&data_dir, &venue.http.base_url);

    let now = Arc::new(AtomicU64::new(100_000));
    let clk = now.clone();
    let clock = Clock::new(Arc::new(move || clk.load(Ordering::Relaxed)));
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);

    // Trigger query failure on Pass 1 openOrders, then unknown POST on Pass 2 first order.
    venue.fault(
        "GET",
        "/api/v3/openOrders",
        "BTCUSDT",
        MockResponse::json(503, r#"{"msg":"RAW_EXCHANGE_QUERY_SECRET"}"#),
        false,
    );
    venue.fault(
        "POST",
        "/api/v3/order",
        "BTCUSDT",
        MockResponse::json(500, r#"{"msg":"RAW_EXCHANGE_POST_SECRET"}"#),
        true,
    );

    let terminal = SharedTerminal::default();
    let (sleep_tx, mut sleep_rx) = watch::channel(0usize);
    let pass = Arc::new(AtomicUsize::new(0));
    let sleep_pass = pass.clone();
    let allow_sleep = Arc::new(Notify::new());
    let allow_sleep_ref = allow_sleep.clone();
    let now_sleep = now.clone();
    let pass_ref = pass.clone();

    let toml_run = toml.clone();
    let term_sink = Box::new(terminal.clone());
    let handle = tokio::spawn(async move {
        run_configured_observed(
            &toml_run,
            |var| match var {
                "GRID_TEST_KEY" => Some("FICTIONAL_API_KEY_SENTINEL".into()),
                "GRID_TEST_SECRET" => Some("FICTIONAL_API_SECRET_SENTINEL".into()),
                _ => None,
            },
            clock,
            move |d| {
                let tx = sleep_tx.clone();
                let p = sleep_pass.clone();
                let allow = allow_sleep_ref.clone();
                let clk = now_sleep.clone();
                async move {
                    let _ = tx.send(p.load(Ordering::Relaxed));
                    allow.notified().await;
                    let ms = u64::try_from(d.as_millis()).unwrap();
                    clk.fetch_add(ms, Ordering::Relaxed);
                }
            },
            shutdown_rx,
            term_sink,
            move |_| {
                pass_ref.fetch_add(1, Ordering::Relaxed);
                false
            },
        )
        .await
    });

    // Pass 1: query failed (503).
    sleep_rx.wait_for(|&p| p == 1).await.unwrap();
    // Pass 2: btc-1 hits faulted POST (accept=true, 500 -> PlaceUnknown); btc-2 PlaceAccepted.
    allow_sleep.notify_one();
    sleep_rx.wait_for(|&p| p == 2).await.unwrap();

    // Pass 3: queries resolve btc-1 from Unknown -> Open!
    allow_sleep.notify_one();
    sleep_rx.wait_for(|&p| p == 3).await.unwrap();

    // Fill btc-1 -> Pass 4 records order_fill, creates batch, places sell btc-3 at 960.
    venue.fill("btc-1", "0.100", Some("BTC"), "0.001");
    allow_sleep.notify_one();
    sleep_rx.wait_for(|&p| p == 4).await.unwrap();

    // Wait > reprice_wait_ms (60_000) and drop best ask below 960 so Pass 5 cancels btc-3 (reason=reprice).
    now.fetch_add(61_000, Ordering::Relaxed);
    venue.book("BTCUSDT", "945", "955");
    allow_sleep.notify_one();
    sleep_rx.wait_for(|&p| p == 5).await.unwrap();

    // Pass 6 confirms btc-3 Canceled and places replacement sell btc-4 at 955.
    allow_sleep.notify_one();
    sleep_rx.wait_for(|&p| p == 6).await.unwrap();

    // Fill btc-4 -> Pass 7 settles batch (batch_completed) and queues rebuy; then issue strategy stop.
    venue.fill("btc-4", "0.098", Some("USDT"), "0.093");
    allow_sleep.notify_one();
    sleep_rx.wait_for(|&p| p == 7).await.unwrap();

    let stop_outcome = request_strategy_stop(&data_dir, "btc").await.unwrap();
    assert_eq!(stop_outcome, grid_app::control::StopOutcome::Stopping);
    // Pass 8 cancels open buy orders with reason=stop; Pass 9 verifies terminal and exits Idle.
    sleep_rx.wait_for(|&p| p == 8).await.unwrap();
    allow_sleep.notify_one();

    let exit = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(exit, LoopExit::Idle);

    let logs_dir = data_dir.join(LOGS_DIR_NAME);
    let log_file = logs_dir.join(LOG_FILE_NAME);
    assert_eq!(
        std::fs::symlink_metadata(&logs_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::symlink_metadata(&log_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let file_text = std::fs::read_to_string(&log_file).unwrap();
    let term_text = terminal.text();
    assert_eq!(file_text, term_text);

    for expected in [
        "event=runtime_started",
        "event=query_failed account=primary strategy=btc pair=BTC/USDT reason=query_unavailable",
        "event=order_place_unknown account=primary strategy=btc pair=BTC/USDT order=btc-1",
        "event=unknown_resolved account=primary strategy=btc pair=BTC/USDT order=btc-1 outcome=Open",
        "event=order_place_accepted account=primary strategy=btc pair=BTC/USDT order=btc-2",
        "event=order_fill account=primary strategy=btc pair=BTC/USDT order=btc-1",
        "event=batch_created account=primary strategy=btc pair=BTC/USDT batch=btc-1",
        "event=order_cancel_confirmed account=primary strategy=btc pair=BTC/USDT order=btc-3",
        "reason=reprice",
        "event=batch_completed account=primary strategy=btc pair=BTC/USDT batch=btc-1",
        "event=strategy_stop_requested strategy=btc outcome=stopping",
        "reason=stop",
        "event=runtime_exited reason=idle",
    ] {
        assert!(
            term_text.contains(expected),
            "missing `{expected}` in terminal/file log:\n{term_text}"
        );
    }

    let status_json = std::fs::read_to_string(data_dir.join(STATUS_META_FILE)).unwrap();
    let status_view = read_status(&data_dir).unwrap();
    for surface in [&term_text, &file_text, &status_json, &status_view] {
        for forbidden in [
            "FICTIONAL_API_KEY_SENTINEL",
            "FICTIONAL_API_SECRET_SENTINEL",
            "RAW_EXCHANGE_QUERY_SECRET",
            "RAW_EXCHANGE_POST_SECRET",
            "secret-dir-sentinel",
            "signature=",
            "X-MBX-APIKEY",
        ] {
            assert!(
                !surface.contains(forbidden),
                "leaked `{forbidden}` in surface:\n{surface}"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn deferred_rate_limit_action_is_logged_with_local_reason() {
    let root = ShortDir::new("defer");
    let data_dir = root.0.join("d");
    let info_body = json!({
        "rateLimits": [
            {"rateLimitType": "REQUEST_WEIGHT", "interval": "MINUTE", "intervalNum": 1, "limit": 6000},
            {"rateLimitType": "ORDERS", "interval": "SECOND", "intervalNum": 10, "limit": 1},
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
    let order_ack = |cid: &str, id: u64, price: &str, qty: &str| {
        MockResponse::json(
            200,
            &json!({
                "symbol": "BTCUSDT",
                "orderId": id,
                "clientOrderId": cid,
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
    };
    let server = MockExchange::start(vec![
        MockResponse::json(200, &info_body),
        MockResponse::json(200, "[]"),
        MockResponse::json(200, &info_body),
        MockResponse::json(
            200,
            r#"{"symbol":"BTCUSDT","bidPrice":"945.00","askPrice":"946.00"}"#,
        ),
        order_ack("btc-1", 1, "940", "0.100"),
        order_ack("btc-2", 2, "930", "0.101"),
    ]);

    let toml = pair_config(&data_dir, &server.base_url)
        .replace("book_max_age_ms = 5000", "book_max_age_ms = 15000");
    let now = Arc::new(AtomicU64::new(100_000));
    let clk = now.clone();
    let clock = Clock::new(Arc::new(move || clk.load(Ordering::Relaxed)));
    let now_sleep = now.clone();
    let defer_dir = data_dir.clone();
    let (_tx, rx) = watch::channel(false);
    let passes = Arc::new(AtomicUsize::new(0));
    let passes_chk = passes.clone();
    let terminal = SharedTerminal::default();
    let observed_pass1_status = Arc::new(Mutex::new(None));
    let observed_pass1_slot = observed_pass1_status.clone();

    let exit = run_configured_observed(
        &toml,
        |_| Some("FICTIONAL_CRED".into()),
        clock,
        move |d| {
            let status_snapshot = read_status(&defer_dir).unwrap();
            *observed_pass1_slot.lock().unwrap() = Some(status_snapshot);
            let ms = u64::try_from(d.as_millis()).unwrap();
            now_sleep.fetch_add(ms, Ordering::Relaxed);
            std::future::ready(())
        },
        rx,
        Box::new(terminal.clone()),
        move |_| passes_chk.fetch_add(1, Ordering::Relaxed) + 1 >= 2,
    )
    .await
    .unwrap();
    assert_eq!(exit, LoopExit::StoppedByCaller);

    let pass1_status = observed_pass1_status.lock().unwrap().take().unwrap();
    assert!(
        pass1_status.contains("last_query_at=100000")
            && pass1_status.contains("last_error=action_local_deferred")
            && !pass1_status.contains("query_local_deferred"),
        "unexpected Pass 1 deferred status:\n{pass1_status}"
    );
    let pass2_status = read_status(&data_dir).unwrap();
    assert!(
        pass2_status.contains("last_query_at=100000")
            && !pass2_status.contains("last_query_at=110000")
            && pass2_status.contains("last_error=none"),
        "deferred resume pass must preserve original last_query_at and clear last_error:\n{pass2_status}"
    );

    let log_text =
        std::fs::read_to_string(data_dir.join(LOGS_DIR_NAME).join(LOG_FILE_NAME)).unwrap();
    assert_eq!(log_text, terminal.text());
    assert!(log_text.contains(
        "event=action_deferred account=primary strategy=btc pair=BTC/USDT retry_at=110000 reason=local_rate_limit"
    ));
    assert!(log_text.contains(
        "event=order_place_accepted account=primary strategy=btc pair=BTC/USDT order=btc-2"
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn log_file_write_failure_emits_terminal_warning_and_never_masks_store_failure() {
    let root = ShortDir::new("logfail");
    let data_dir = root.0.join("path-leak-sentinel");
    let logs_dir = data_dir.join(LOGS_DIR_NAME);
    std::fs::create_dir_all(logs_dir.join(LOG_FILE_NAME)).unwrap();

    let venue = Venue::new();
    venue.symbol("BTCUSDT", "BTC");
    let toml = pair_config(&data_dir, &venue.http.base_url);

    // Trigger Store save failure as soon as Pass 1 reaches openOrders.
    let layout = AccountStateLayout::new(
        &data_dir,
        &AccountIdentity {
            exchange_id: "binance".into(),
            account_id: "primary".into(),
        },
    )
    .unwrap();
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

    let terminal = SharedTerminal::default();
    let (_tx, rx) = watch::channel(false);
    let err = run_configured_observed(
        &toml,
        |var| match var {
            "GRID_TEST_KEY" => Some("FICTIONAL_MASK_KEY_SENTINEL".into()),
            "GRID_TEST_SECRET" => Some("FICTIONAL_MASK_SECRET_SENTINEL".into()),
            _ => None,
        },
        Clock::fixed(100_000),
        |_| std::future::ready(()),
        rx,
        Box::new(terminal.clone()),
        |_| false,
    )
    .await
    .unwrap_err();

    assert_eq!(err, RunError::AllAccountsBlocked);
    let term_text = terminal.text();
    assert!(term_text.contains("level=warn event=log_file_write_failed reason=io_error"));
    assert!(term_text.contains("event=account_error account=primary reason=account_store_error"));
    assert!(term_text.contains("event=runtime_exited reason=all_accounts_blocked"));
    for forbidden in [
        "path-leak-sentinel",
        "FICTIONAL_MASK_KEY_SENTINEL",
        "FICTIONAL_MASK_SECRET_SENTINEL",
    ] {
        assert!(!term_text.contains(forbidden));
        assert!(!format!("{err} {err:?}").contains(forbidden));
    }
    let _account_key_unused = AccountKey::new("binance", "primary", MarketKind::Spot);
}
