//! 切片 2 限频准入验收：共享 IP 桶、账户 ORDERS 桶隔离、串行引导、每页扣费、
//! 成功头向上校准、429/418 共享 Retry-After、动态限额更新不清用量，以及与执行器的本地闭环。

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use adapter_binance::BinanceAdapter;
use adapter_binance::config::{BinanceConfig, Clock, Credentials, Endpoints};
use adapter_binance::rate_limit::SharedRateLimiter;
use exchange_api::{
    AdapterError, ExchangeAdapter, OrderDraft, OrderFillQuery, PreparedOrder, SubmitObservation,
};
use grid_core::model::amount::{BaseQty, Price};
use grid_core::model::ids::{
    AccountKey, AttemptId, InstrumentId, OrderKey, StrategyId, TimestampMillis,
};
use grid_core::model::market::MarketKind;
use grid_core::model::order::OrderSide;
use grid_core::polling::{
    OrderSequence, PollingCell, PollingConfig, PollingReceipt, PollingState, PollingStatus,
};
use grid_runtime::executor::{PairExecution, PollingRuntime};
use grid_runtime::poller::PairPollingConfig;
use grid_store::state_file::{AccountIdentity, AccountState, StateFile};
use serde_json::json;
use support::{MockExchange, MockResponse};

fn instrument() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}

fn account(id: &str) -> AccountKey {
    AccountKey::new("binance", id, MarketKind::Spot)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn adapter_with(
    server: &MockExchange,
    acc_id: &str,
    now: Arc<AtomicU64>,
    limiter: Arc<SharedRateLimiter>,
) -> BinanceAdapter {
    let clock = Clock::new(Arc::new(move || now.load(Ordering::Relaxed)));
    BinanceAdapter::with_rate_limiter(
        BinanceConfig {
            account: account(acc_id),
            endpoints: Endpoints {
                rest: server.base_url.clone(),
                ws_streams: String::new(),
                ws_api: String::new(),
            },
            credentials: Credentials {
                api_key: "fake-key".to_owned(),
                api_secret: "fake-secret".to_owned(),
            },
            clock,
        },
        2_000,
        limiter,
    )
    .unwrap()
}

fn exchange_info_response(
    weight_1m: u64,
    orders_10s: u64,
    raw_5m: u64,
    headers: Vec<(&str, &str)>,
) -> MockResponse {
    let body = json!({
        "rateLimits": [
            {"rateLimitType": "REQUEST_WEIGHT", "interval": "MINUTE", "intervalNum": 1, "limit": weight_1m},
            {"rateLimitType": "ORDERS", "interval": "SECOND", "intervalNum": 10, "limit": orders_10s},
            {"rateLimitType": "RAW_REQUESTS", "interval": "MINUTE", "intervalNum": 5, "limit": raw_5m}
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
    let mut resp = MockResponse::json(200, &body);
    for (k, v) in headers {
        resp.headers.push((k.to_owned(), v.to_owned()));
    }
    resp
}

fn book_response(headers: Vec<(&str, &str)>) -> MockResponse {
    let mut resp = MockResponse::json(
        200,
        r#"{"symbol":"BTCUSDT","bidPrice":"945.00","askPrice":"946.00"}"#,
    );
    for (k, v) in headers {
        resp.headers.push((k.to_owned(), v.to_owned()));
    }
    resp
}

fn open_orders_response(headers: Vec<(&str, &str)>) -> MockResponse {
    let mut resp = MockResponse::json(200, "[]");
    for (k, v) in headers {
        resp.headers.push((k.to_owned(), v.to_owned()));
    }
    resp
}

fn new_order_response(
    client_id: &str,
    order_id: u64,
    price: &str,
    qty: &str,
    headers: Vec<(&str, &str)>,
) -> MockResponse {
    let body = json!({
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
    .to_string();
    let mut resp = MockResponse::json(200, &body);
    for (k, v) in headers {
        resp.headers.push((k.to_owned(), v.to_owned()));
    }
    resp
}

fn prepared_order(client_id: &str, price: &str, qty: &str) -> PreparedOrder {
    PreparedOrder {
        draft: OrderDraft {
            instrument: instrument(),
            side: OrderSide::Buy,
            price: price.parse::<Price>().unwrap(),
            qty: qty.parse::<BaseQty>().unwrap(),
        },
        client_order_id: client_id.to_owned(),
        attempt_id: AttemptId::new(client_id),
    }
}

#[test]
fn uninitialized_blocks_normal_requests_and_serializes_exchange_info_bootstrap() {
    let rt = runtime();
    let server = MockExchange::start(vec![exchange_info_response(25, 10, 100, vec![])]);
    let now = Arc::new(AtomicU64::new(60_000));
    let limiter = SharedRateLimiter::new();
    let adapter = adapter_with(&server, "acct-a", now.clone(), limiter.clone());

    assert!(!limiter.is_initialized());
    // 普通请求在未就绪时必须全部被本地拦截，0 HTTP。
    assert!(matches!(
        rt.block_on(adapter.open_orders(&instrument())),
        Err(AdapterError::LocalDeferred { .. })
    ));
    assert!(matches!(
        rt.block_on(adapter.best_book(&instrument())),
        Err(AdapterError::LocalDeferred { .. })
    ));
    assert!(matches!(
        rt.block_on(adapter.place_maker(&prepared_order("ord-1", "920.00", "0.100"))),
        Err(AdapterError::LocalDeferred { .. })
    ));
    assert!(matches!(
        rt.block_on(adapter.cancel_order(&OrderKey::new(
            account("acct-a"),
            instrument(),
            "ord-1",
            None
        ))),
        Err(AdapterError::LocalDeferred { .. })
    ));
    assert!(server.requests().is_empty());

    // 串行规则引导测试：第一个引导挂起在途时，第二个并发引导必须被 LocalDeferred 拦截。
    let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let slow_server = MockExchange::start_handler(move |_req| {
        let _ = arrived_tx.send(());
        let _ = release_rx.lock().unwrap().recv();
        exchange_info_response(25, 10, 100, vec![])
    });
    let slow_limiter = SharedRateLimiter::new();
    let slow_a = adapter_with(&slow_server, "acct-a", now.clone(), slow_limiter.clone());
    let slow_b = adapter_with(&slow_server, "acct-b", now.clone(), slow_limiter.clone());
    let handle = std::thread::spawn(move || {
        let rt2 = runtime();
        rt2.block_on(slow_a.instrument_rules(&instrument()))
    });
    arrived_rx.recv().unwrap();
    assert!(matches!(
        rt.block_on(slow_b.instrument_rules(&instrument())),
        Err(AdapterError::LocalDeferred { .. })
    ));
    let _ = release_tx.send(());
    assert!(handle.join().unwrap().is_ok());
    assert!(slow_limiter.is_initialized());
    assert_eq!(slow_server.requests().len(), 1);

    // 首次引导完成且已记入自身 20 权重：limit=25 时剩 5，权重 6 的 openOrders 立即被拒，0 新 HTTP。
    assert!(rt.block_on(adapter.instrument_rules(&instrument())).is_ok());
    assert!(limiter.is_initialized());
    assert!(matches!(
        rt.block_on(adapter.open_orders(&instrument())),
        Err(AdapterError::LocalDeferred { retry_after_ms }) if retry_after_ms == 60_000
    ));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn shared_ip_buckets_span_accounts_while_order_buckets_stay_isolated() {
    let rt = runtime();
    let server = MockExchange::start(vec![
        exchange_info_response(28, 1, 100, vec![]),
        open_orders_response(vec![]),
        book_response(vec![]),
    ]);
    let now = Arc::new(AtomicU64::new(120_000));
    let limiter = SharedRateLimiter::new();
    let acc_a = adapter_with(&server, "acct-a", now.clone(), limiter.clone());
    let acc_b = adapter_with(&server, "acct-b", now.clone(), limiter.clone());

    // 引导用 20，剩 8；账户 A 调 openOrders 用 6，剩 2；账户 B 调 openOrders（需 6 > 2）被共享 IP 桶拦截。
    rt.block_on(acc_a.instrument_rules(&instrument())).unwrap();
    rt.block_on(acc_a.open_orders(&instrument())).unwrap();
    assert!(matches!(
        rt.block_on(acc_b.open_orders(&instrument())),
        Err(AdapterError::LocalDeferred { retry_after_ms }) if retry_after_ms == 60_000
    ));
    // 账户 B 调 bookTicker（仅需 2 <= 2）能通过。
    assert!(rt.block_on(acc_b.best_book(&instrument())).is_ok());
    assert_eq!(server.requests().len(), 3);

    // 账户 ORDERS 桶隔离 + 多窗口原子性：weight 刚好留 22（引导 20 + A 下单 1 + B 下单 1），ORDERS 10S = 1。
    // A 第 2 笔因 ORDERS 满被拒时绝不能误扣共享 IP 权重或 RAW_REQUESTS，否则 B 将无法下单！
    let order_server = MockExchange::start(vec![
        exchange_info_response(22, 1, 3, vec![]),
        new_order_response("a-1", 1, "920.00", "0.100", vec![]),
        new_order_response("b-1", 2, "920.00", "0.100", vec![]),
    ]);
    let order_limiter = SharedRateLimiter::new();
    let oa = adapter_with(&order_server, "acct-a", now.clone(), order_limiter.clone());
    let ob = adapter_with(&order_server, "acct-b", now.clone(), order_limiter.clone());

    rt.block_on(oa.instrument_rules(&instrument())).unwrap();
    assert!(matches!(
        rt.block_on(oa.place_maker(&prepared_order("a-1", "920.00", "0.100"))),
        Ok(SubmitObservation::Accepted { .. })
    ));
    // 账户 A 第二笔在同 10S 窗口被拦截，0 HTTP。
    assert!(matches!(
        rt.block_on(oa.place_maker(&prepared_order("a-2", "920.00", "0.100"))),
        Err(AdapterError::LocalDeferred { retry_after_ms }) if retry_after_ms == 10_000
    ));
    // 同一时刻账户 B 有独立 ORDERS 桶，第一笔可成功！
    assert!(matches!(
        rt.block_on(ob.place_maker(&prepared_order("b-1", "920.00", "0.100"))),
        Ok(SubmitObservation::Accepted { .. })
    ));
    // now=120_000，5m 窗口 [0, 300_000) 剩余 180_000ms；三桶取最大等待时间 180_000ms。
    assert_eq!(
        rt.block_on(ob.place_maker(&prepared_order("b-2", "920.00", "0.100"))),
        Err(AdapterError::LocalDeferred {
            retry_after_ms: 180_000
        })
    );
    assert_eq!(order_server.requests().len(), 3);
}

#[test]
fn fill_pagination_and_extra_order_lookup_charge_every_http_request() {
    let rt = runtime();
    let full_page = |start_id: i64| -> MockResponse {
        let trades: Vec<_> = (0..1_000)
            .map(|offset| {
                json!({
                    "id": start_id + offset,
                    "orderId": 77,
                    "symbol": "BTCUSDT",
                    "price": "920.00",
                    "qty": "0.001",
                    "quoteQty": "0.92",
                    "commission": "0.000001",
                    "commissionAsset": "BTC",
                    "time": 1_700_000_000_000_i64,
                    "isBuyer": true,
                    "isMaker": true
                })
            })
            .collect();
        MockResponse::json(200, &serde_json::to_string(&trades).unwrap())
    };
    let order_lookup = MockResponse::json(
        200,
        r#"{"symbol":"BTCUSDT","orderId":77,"clientOrderId":"buy-77","side":"BUY","price":"920.00","origQty":"2.500","executedQty":"2.500","cummulativeQuoteQty":"2300.00","status":"FILLED"}"#,
    );
    // limit=34: exchangeInfo(20) + extra query_order(4) + page1(5) + page2(5) = 34，刚好耗尽；page3(5) 应被拦截！
    let server = MockExchange::start(vec![
        exchange_info_response(34, 10, 100, vec![]),
        order_lookup,
        full_page(1),
        full_page(1_001),
    ]);
    let now = Arc::new(AtomicU64::new(60_000));
    let limiter = SharedRateLimiter::new();
    let adapter = adapter_with(&server, "acct-a", now.clone(), limiter.clone());

    rt.block_on(adapter.instrument_rules(&instrument()))
        .unwrap();
    // 缺 exchange_order_id -> 内部先查单 (weight 4) 再查第 1 页 myTrades (weight 5)
    let page1 = rt
        .block_on(adapter.order_fills(&OrderFillQuery {
            key: OrderKey::new(account("acct-a"), instrument(), "buy-77", None),
            cursor: None,
        }))
        .unwrap();
    assert!(!page1.complete);
    assert_eq!(page1.next_cursor.as_deref(), Some("1001"));

    // 第 2 页用已知 orderId (weight 5)，刚好用完 34
    let page2 = rt
        .block_on(adapter.order_fills(&OrderFillQuery {
            key: OrderKey::new(account("acct-a"), instrument(), "buy-77", Some("77".into())),
            cursor: page1.next_cursor.clone(),
        }))
        .unwrap();
    assert!(!page2.complete);
    assert_eq!(page2.next_cursor.as_deref(), Some("2001"));

    // 第 3 页应被本地限频拦截，且不发 HTTP（保留前 4 次 HTTP 成本）
    assert!(matches!(
        rt.block_on(adapter.order_fills(&OrderFillQuery {
            key: OrderKey::new(account("acct-a"), instrument(), "buy-77", Some("77".into())),
            cursor: page2.next_cursor,
        })),
        Err(AdapterError::LocalDeferred { retry_after_ms }) if retry_after_ms == 60_000
    ));
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn success_headers_only_calibrate_usage_upward_never_downward() {
    let rt = runtime();
    let server = MockExchange::start(vec![
        exchange_info_response(100, 5, 100, vec![("X-MBX-USED-WEIGHT-1M", "95")]),
        // 返回更低的 10，绝不能把本地 95+2=97 往下覆盖！
        book_response(vec![("X-MBX-USED-WEIGHT-1M", "10")]),
        // 下单响应头把账户 ORDERS 10S 向上校准到 5（已满）
        new_order_response(
            "ord-1",
            1,
            "920.00",
            "0.100",
            vec![("X-MBX-ORDER-COUNT-10S", "5")],
        ),
    ]);
    let now = Arc::new(AtomicU64::new(60_000));
    let limiter = SharedRateLimiter::new();
    let adapter = adapter_with(&server, "acct-a", now.clone(), limiter.clone());

    rt.block_on(adapter.instrument_rules(&instrument()))
        .unwrap();
    // 响应头已将用量校准至 95 -> 权重 6 的 openOrders 被拒
    assert!(matches!(
        rt.block_on(adapter.open_orders(&instrument())),
        Err(AdapterError::LocalDeferred { .. })
    ));
    // 权重 2 的 bookTicker 通过（本地变为 97），服务端头汇报 10 不能向下覆盖
    rt.block_on(adapter.best_book(&instrument())).unwrap();
    assert!(matches!(
        rt.block_on(adapter.query_order(&OrderKey::new(
            account("acct-a"),
            instrument(),
            "ord-x",
            None
        ))),
        Err(AdapterError::LocalDeferred { .. })
    ));
    // 权重 1 的 place_maker 通过（98 <= 100），响应头 X-MBX-ORDER-COUNT-10S: 5 将账户订单桶向上校准至 5
    assert!(matches!(
        rt.block_on(adapter.place_maker(&prepared_order("ord-1", "920.00", "0.100"))),
        Ok(SubmitObservation::Accepted { .. })
    ));
    // 虽然权重还剩 2，但账户 ORDERS 10S 已达 5 -> 第二笔下单被拦截
    assert!(matches!(
        rt.block_on(adapter.place_maker(&prepared_order("ord-2", "920.00", "0.100"))),
        Err(AdapterError::LocalDeferred { retry_after_ms }) if retry_after_ms == 10_000
    ));
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn http_429_and_418_update_shared_retry_after_while_preserving_post_send_error() {
    let rt = runtime();
    let mut r429 = MockResponse::binance_error(429, -1003, "Too much request weight used");
    r429.headers.push(("Retry-After".into(), "5".into()));
    let mut r418 = MockResponse::binance_error(418, -1003, "IP banned");
    r418.headers.push(("Retry-After".into(), "10".into()));

    let server = MockExchange::start(vec![
        exchange_info_response(6000, 100, 1000, vec![]),
        r429,
        r418,
        book_response(vec![]),
    ]);
    let now = Arc::new(AtomicU64::new(60_000));
    let limiter = SharedRateLimiter::new();
    let acc_a = adapter_with(&server, "acct-a", now.clone(), limiter.clone());
    let acc_b = adapter_with(&server, "acct-b", now.clone(), limiter.clone());

    rt.block_on(acc_a.instrument_rules(&instrument())).unwrap();
    // 账户 A 真实发出下单后收到 429 + Retry-After: 5 -> 保留 RateLimited（非 LocalDeferred）
    assert_eq!(
        rt.block_on(acc_a.place_maker(&prepared_order("ord-1", "920.00", "0.100"))),
        Err(AdapterError::RateLimited {
            retry_after_ms: 5_000
        })
    );
    // 账户 B 共享冷却期，发送前直接 LocalDeferred，0 HTTP
    assert_eq!(
        rt.block_on(acc_b.best_book(&instrument())),
        Err(AdapterError::LocalDeferred {
            retry_after_ms: 5_000
        })
    );
    assert_eq!(server.requests().len(), 2);

    // 5 秒后放行，收到 418 + Retry-After: 10
    now.store(65_000, Ordering::Relaxed);
    assert_eq!(
        rt.block_on(acc_b.best_book(&instrument())),
        Err(AdapterError::RateLimited {
            retry_after_ms: 10_000
        })
    );
    assert_eq!(
        rt.block_on(acc_a.open_orders(&instrument())),
        Err(AdapterError::LocalDeferred {
            retry_after_ms: 10_000
        })
    );
    assert_eq!(server.requests().len(), 3);

    // 再过 10 秒后恢复正常
    now.store(75_000, Ordering::Relaxed);
    assert!(rt.block_on(acc_b.best_book(&instrument())).is_ok());
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn dynamic_rate_limit_update_preserves_existing_window_usage() {
    let rt = runtime();
    let server = MockExchange::start(vec![
        // 首次引导：1M 限额 100，ORDERS 10S 限额 5（引导用掉 20）
        exchange_info_response(100, 5, 100, vec![]),
        // 下 2 笔订单（+2 权重，+2 ORDERS -> 权重 22，ORDERS 2）
        new_order_response("ord-1", 1, "920.00", "0.100", vec![]),
        new_order_response("ord-2", 2, "920.00", "0.100", vec![]),
        // 再查一次 exchangeInfo（+20 权重 -> 42），同时动态收紧为 1M=46、ORDERS 10S=2！
        exchange_info_response(46, 2, 100, vec![]),
        // 权重 4 的 query_order (42+4=46 <= 46) 仍应通过
        MockResponse::json(
            200,
            r#"{"symbol":"BTCUSDT","orderId":1,"clientOrderId":"ord-1","side":"BUY","price":"920.00","origQty":"0.100","executedQty":"0","cummulativeQuoteQty":"0","status":"NEW"}"#,
        ),
    ]);
    let now = Arc::new(AtomicU64::new(60_000));
    let limiter = SharedRateLimiter::new();
    let adapter = adapter_with(&server, "acct-a", now.clone(), limiter.clone());

    rt.block_on(adapter.instrument_rules(&instrument()))
        .unwrap();
    rt.block_on(adapter.place_maker(&prepared_order("ord-1", "920.00", "0.100")))
        .unwrap();
    rt.block_on(adapter.place_maker(&prepared_order("ord-2", "920.00", "0.100")))
        .unwrap();
    // 动态更新限额：绝不清零已有用量（权重保持 42，订单保持 2）
    rt.block_on(adapter.instrument_rules(&instrument()))
        .unwrap();

    // ORDERS 已有 2 == 新限额 2 -> 下单立即被拒
    assert!(matches!(
        rt.block_on(adapter.place_maker(&prepared_order("ord-3", "920.00", "0.100"))),
        Err(AdapterError::LocalDeferred { retry_after_ms }) if retry_after_ms == 10_000
    ));
    // 权重已有 42，新限额 46 -> 权重 6 的 openOrders 被拒
    assert!(matches!(
        rt.block_on(adapter.open_orders(&instrument())),
        Err(AdapterError::LocalDeferred { retry_after_ms }) if retry_after_ms == 60_000
    ));
    // 权重 4 的 query_order (42+4=46) 通过
    assert!(
        rt.block_on(adapter.query_order(&OrderKey::new(
            account("acct-a"),
            instrument(),
            "ord-1",
            Some("1".into())
        )))
        .is_ok()
    );
    assert_eq!(server.requests().len(), 5);
}

#[test]
fn runtime_and_binance_adapter_rate_limit_e2e_no_http_on_defer_and_resumes_cleanly() {
    let rt = runtime();
    // ORDERS 10S = 1：2 笔初始买单第 1 笔发 POST 成功，第 2 笔本地延后（0 HTTP），窗口过期后直接续发第 2 笔。
    let server = MockExchange::start(vec![
        // 首次规则引导
        exchange_info_response(6000, 1, 1000, vec![]),
        // run_once #1 查询段：openOrders + exchangeInfo + bookTicker
        open_orders_response(vec![]),
        exchange_info_response(6000, 1, 1000, vec![]),
        book_response(vec![]),
        // run_once #1 第 1 笔买单 POST（g-1: 940 -> 0.106）
        new_order_response("g-1", 101, "940", "0.106", vec![]),
        // run_once #2（10S 窗口后）续发第 2 笔买单 POST（g-2: 930 -> 0.107），无重查！
        new_order_response("g-2", 102, "930", "0.107", vec![]),
    ]);

    let now = Arc::new(AtomicU64::new(100_000));
    let limiter = SharedRateLimiter::new();
    let adapter = adapter_with(&server, "acct-a", now.clone(), limiter.clone());
    // 启动先完成一次规则引导
    rt.block_on(adapter.instrument_rules(&instrument()))
        .unwrap();

    let dir = std::env::temp_dir().join(format!(
        "adapter-binance-rate-limit-e2e-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let identity = AccountIdentity {
        exchange_id: "binance".into(),
        account_id: "acct-a".into(),
    };
    let state = PollingState {
        account: account("acct-a"),
        strategy_id: StrategyId::new("BTC"),
        instrument: instrument(),
        config_fingerprint: "fp-1".into(),
        prices: ["900", "910", "920", "930", "940", "950"]
            .into_iter()
            .map(|p| p.parse().unwrap())
            .collect(),
        stopped: false,
        sequence: OrderSequence {
            prefix: "g-".into(),
            next: 1,
        },
        initialized: false,
        lowest_buy_index: None,
        cells: vec![PollingCell::default(); 5],
        orders: vec![],
        batches: vec![],
    };
    let file = StateFile::initialize(
        &dir,
        identity.clone(),
        &AccountState::new(identity, BTreeMap::from([("BTC".into(), state)]), 100_000),
    )
    .unwrap();
    let configs = BTreeMap::from([(
        "BTC".into(),
        PairPollingConfig {
            instrument: instrument(),
            config_fingerprint: "fp-1".into(),
            strategy: PollingConfig {
                grid_quote_amount: "100".parse().unwrap(),
                sell_ratio: "0.99".parse().unwrap(),
                strategy_budget: "1000".parse().unwrap(),
                initial_buy_levels: 2,
                reprice_wait_ms: 60_000,
            },
            poll_interval_ms: 30_000,
            request_timeout_ms: 2_000,
            book_max_age_ms: 15_000,
        },
    )]);

    let mut polling_rt = rt.block_on(PollingRuntime::from_store(file)).unwrap();
    let clk = now.clone();
    let r1 = rt
        .block_on(polling_rt.run_once(
            &adapter,
            move || TimestampMillis(clk.load(Ordering::Relaxed)),
            &configs,
        ))
        .unwrap();
    assert_eq!(
        r1["BTC"],
        PairExecution::Deferred {
            retry_at: TimestampMillis(110_000),
            receipts: vec![("g-1".into(), PollingReceipt::PlaceAccepted)],
        }
    );
    // g-2 被本地拦截：POST 总数仅为 1，且 g-2 仍为 Prepared（非 Unknown）
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| r.method == "POST")
            .count(),
        1
    );
    assert_eq!(
        polling_rt.state().strategies["BTC"].orders[1].status,
        PollingStatus::Prepared
    );
    assert_eq!(
        polling_rt.state().strategies["BTC"].orders[1].last_receipt,
        None
    );

    // 推进 10S 至 110_000（在 book_max_age_ms=15_000 之内）：续发 g-2，不重查也不重发 g-1
    now.store(110_000, Ordering::Relaxed);
    let clk = now.clone();
    let r2 = rt
        .block_on(polling_rt.run_once(
            &adapter,
            move || TimestampMillis(clk.load(Ordering::Relaxed)),
            &configs,
        ))
        .unwrap();
    assert_eq!(
        r2["BTC"],
        PairExecution::Executed {
            receipts: vec![("g-2".into(), PollingReceipt::PlaceAccepted)],
        }
    );
    let post_targets: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.method == "POST")
        .map(|r| r.target)
        .collect();
    assert_eq!(post_targets.len(), 2);
    assert!(post_targets[0].contains("newClientOrderId=g-1"));
    assert!(post_targets[1].contains("newClientOrderId=g-2"));
    let _ = std::fs::remove_dir_all(&dir);
}
