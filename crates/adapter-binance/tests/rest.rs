//! Task 3：REST 映射与错误分类，全部对本地 HTTP 模拟端点。

mod support;

use adapter_binance::BinanceAdapter;
use adapter_binance::config::{BinanceConfig, Clock, Credentials, Endpoints};
use exchange_api::{
    AdapterError, CancelObservation, ExchangeAdapter, FillPage, OrderDraft, OrderFillQuery,
    PreparedOrder, QueryObservation, RejectReason, SubmitObservation,
};
use grid_core::fees::FeeAsset;
use grid_core::model::amount::{BaseQty, Price};
use grid_core::model::ids::{AccountKey, AttemptId, InstrumentId, OrderKey};
use grid_core::model::market::MarketKind;
use grid_core::model::order::OrderSide;
use support::{MockExchange, MockResponse};

fn instrument() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}

fn account() -> AccountKey {
    AccountKey::new("binance", "sim-account", MarketKind::Spot)
}

fn config(server: &MockExchange) -> BinanceConfig {
    BinanceConfig {
        account: account(),
        endpoints: Endpoints {
            rest: server.base_url.clone(),
            ws_streams: "ws://127.0.0.1:1".to_owned(),
            ws_api: "ws://127.0.0.1:2".to_owned(),
        },
        credentials: Credentials {
            api_key: "fake-key".to_owned(),
            api_secret: "fake-secret".to_owned(),
        },
        clock: Clock::fixed(1_700_000_000_000),
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn prepared(client: &str) -> PreparedOrder {
    PreparedOrder {
        draft: OrderDraft {
            instrument: instrument(),
            side: OrderSide::Buy,
            price: "920.00".parse::<Price>().unwrap(),
            qty: "0.100".parse::<BaseQty>().unwrap(),
        },
        client_order_id: client.to_owned(),
        attempt_id: AttemptId::new("att-1"),
    }
}

fn key(client: &str, exchange: Option<&str>) -> OrderKey {
    OrderKey::new(account(), instrument(), client, exchange.map(str::to_owned))
}

fn new_order_response(status: &str, executed: &str) -> MockResponse {
    MockResponse::json(
        200,
        &format!(
            r#"{{"symbol":"BTCUSDT","orderId":42,"clientOrderId":"buy-920","side":"BUY","transactTime":1700000000000,"price":"920.00000000","origQty":"0.10000000","executedQty":"{executed}","cummulativeQuoteQty":"92.00000000","status":"{status}"}}"#
        ),
    )
}

#[test]
fn place_maker_uses_native_limit_maker_and_decimal_strings() {
    let server = MockExchange::start(vec![new_order_response("NEW", "0")]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let result = runtime().block_on(adapter.place_maker(&prepared("buy-920")));
    let SubmitObservation::Accepted { key: observed } = result.unwrap() else {
        panic!("expected accepted order");
    };
    assert_eq!(observed.exchange_order_id.as_deref(), Some("42"));
    assert_eq!(observed.client_order_id, "buy-920");
    let request = &server.requests()[0];
    assert_eq!(request.method, "POST");
    assert!(
        request.body.is_empty(),
        "parameters are signed in the query string"
    );
    assert!(request.target.starts_with("/api/v3/order?"));
    assert!(!request.target.contains("timeInForce"));
    for expected in [
        "symbol=BTCUSDT",
        "side=BUY",
        "type=LIMIT_MAKER",
        "price=920.00",
        "quantity=0.100",
        "newClientOrderId=buy-920",
        "newOrderRespType=RESULT",
        "recvWindow=5000",
        "timestamp=1700000000000",
        "signature=",
    ] {
        assert!(
            request.target.contains(expected),
            "missing {expected} in {}",
            request.target
        );
    }
}

#[test]
fn invalid_client_order_id_is_rejected_without_sending() {
    let server = MockExchange::start(vec![]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let result = runtime().block_on(adapter.place_maker(&prepared(&"x".repeat(37))));
    assert!(matches!(
        result,
        Ok(SubmitObservation::DefinitivelyRejected {
            reason: RejectReason::InvalidOrder
        })
    ));
    assert!(server.requests().is_empty());
}

#[test]
fn submit_rejections_and_unknown_results_are_not_confused() {
    for (response, expected) in [
        (
            MockResponse::binance_error(400, -2010, "Order would immediately match and take."),
            RejectReason::MakerWouldTake,
        ),
        (
            MockResponse::binance_error(
                400,
                -2010,
                "Account has insufficient balance for requested action.",
            ),
            RejectReason::InsufficientFunds,
        ),
        (
            MockResponse::binance_error(400, -1111, "BAD_PRECISION"),
            RejectReason::InvalidOrder,
        ),
    ] {
        let server = MockExchange::start(vec![response]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(matches!(
            runtime().block_on(adapter.place_maker(&prepared("buy-920"))),
            Ok(SubmitObservation::DefinitivelyRejected { reason }) if reason == expected
        ));
    }
    let server = MockExchange::start(vec![MockResponse::json(503, "{}")]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(matches!(
        runtime().block_on(adapter.place_maker(&prepared("buy-920"))),
        Ok(SubmitObservation::OutcomeUnknown { .. })
    ));
}

#[test]
fn rate_limit_is_surfaced_as_structured_error() {
    let mut response = MockResponse::binance_error(429, -1003, "Too many requests");
    response
        .headers
        .push(("Retry-After".to_owned(), "3".to_owned()));
    let server = MockExchange::start(vec![response]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(matches!(
        runtime().block_on(adapter.place_maker(&prepared("buy-920"))),
        Err(AdapterError::RateLimited { retry_after_ms }) if retry_after_ms == 3_000
    ));
}

#[test]
fn query_order_found_not_found_and_unknown_status() {
    let server = MockExchange::start(vec![new_order_response("FILLED", "0.10000000")]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let result = runtime()
        .block_on(adapter.query_order(&key("buy-920", None)))
        .unwrap();
    let QueryObservation::Found(snapshot) = result else {
        panic!("expected found order");
    };
    assert_eq!(
        snapshot.status,
        grid_core::model::state::OrderStatus::Filled
    );
    assert_eq!(snapshot.key.exchange_order_id.as_deref(), Some("42"));
    assert_eq!(snapshot.filled_qty.get().to_string(), "0.10000000");

    let server = MockExchange::start(vec![MockResponse::binance_error(
        400,
        -2013,
        "Order does not exist.",
    )]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(matches!(
        runtime().block_on(adapter.query_order(&key("buy-920", None))),
        Ok(QueryObservation::NotFound)
    ));

    let server = MockExchange::start(vec![new_order_response("FUTURE_STATUS", "0")]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(matches!(
        runtime().block_on(adapter.query_order(&key("buy-920", None))),
        Err(AdapterError::Unavailable(_))
    ));
}

#[test]
fn cancel_confirms_only_terminal_responses() {
    let server = MockExchange::start(vec![new_order_response("CANCELED", "0.01000000")]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(matches!(
        runtime().block_on(adapter.cancel_order(&key("buy-920", Some("42")))),
        Ok(CancelObservation::Canceled { final_filled_qty, .. }) if final_filled_qty.get().to_string() == "0.01000000"
    ));

    let server = MockExchange::start(vec![MockResponse::binance_error(
        400,
        -2011,
        "Unknown order sent.",
    )]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(matches!(
        runtime().block_on(adapter.cancel_order(&key("buy-920", Some("42")))),
        Ok(CancelObservation::NotFound)
    ));

    let server = MockExchange::start(vec![MockResponse::json(503, "{}")]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(matches!(
        runtime().block_on(adapter.cancel_order(&key("buy-920", Some("42")))),
        Ok(CancelObservation::OutcomeUnknown)
    ));
}

#[test]
fn sdk_auto_retry_is_disabled_for_get_and_delete() {
    for method in ["GET", "DELETE"] {
        let server = MockExchange::start(vec![
            MockResponse::json(500, "{}"),
            new_order_response("CANCELED", "0"),
        ]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        let rt = runtime();
        if method == "GET" {
            let result = rt.block_on(adapter.query_order(&key("buy-920", Some("42"))));
            assert!(matches!(result, Err(AdapterError::Unavailable(_))));
        } else {
            let result = rt.block_on(adapter.cancel_order(&key("buy-920", Some("42"))));
            assert!(matches!(result, Ok(CancelObservation::OutcomeUnknown)));
        }
        assert_eq!(
            server.requests().len(),
            1,
            "{method} must not be retried by the SDK"
        );
    }
}

#[test]
fn my_trades_records_all_fee_assets() {
    let body = r#"[
        {"id":1,"orderId":42,"symbol":"BTCUSDT","price":"920","qty":"0.1","quoteQty":"92","commission":"0.092","commissionAsset":"USDT","time":1700000000000,"isBuyer":true,"isMaker":true},
        {"id":2,"orderId":42,"symbol":"BTCUSDT","price":"920","qty":"0.1","quoteQty":"92","commission":"0.0001","commissionAsset":"BTC","time":1700000000001,"isBuyer":true,"isMaker":true},
        {"id":3,"orderId":42,"symbol":"BTCUSDT","price":"920","qty":"0.1","quoteQty":"92","commission":"0.0005","commissionAsset":"BNB","time":1700000000002,"isBuyer":true,"isMaker":true}
    ]"#;
    let server = MockExchange::start(vec![MockResponse::json(200, body)]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let query = OrderFillQuery {
        key: key("buy-920", Some("42")),
        cursor: Some("1".to_owned()),
    };
    let page: FillPage = runtime().block_on(adapter.order_fills(&query)).unwrap();
    assert_eq!(page.fills.len(), 3, "all requested order trades are kept");
    assert!(page.complete);
    assert_eq!(page.next_cursor, None);
    assert_eq!(page.fills[0].fee.as_ref().unwrap().asset, FeeAsset::Quote);
    assert_eq!(page.fills[1].fee.as_ref().unwrap().asset, FeeAsset::Base);
    assert_eq!(
        page.fills[2].fee.as_ref().unwrap().asset,
        FeeAsset::Third("BNB".to_owned())
    );
    let target = &server.requests()[0].target;
    assert!(target.contains("orderId=42"));
    assert!(target.contains("fromId=1"));
    assert!(target.contains("limit=1000"));
}

#[test]
fn missing_fee_is_reported_as_none_not_zero() {
    let body = r#"[{"id":1,"orderId":42,"symbol":"BTCUSDT","price":"920","qty":"0.1","quoteQty":"92","commission":"0","time":1700000000000,"isBuyer":true,"isMaker":true}]"#;
    let server = MockExchange::start(vec![MockResponse::json(200, body)]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let page = runtime()
        .block_on(adapter.order_fills(&OrderFillQuery {
            key: key("buy-920", Some("42")),
            cursor: None,
        }))
        .unwrap();
    assert!(page.fills[0].fee.is_none());
}

#[test]
fn balances_commission_and_book_are_mapped_with_injected_time() {
    let server = MockExchange::start(vec![
        MockResponse::json(
            200,
            r#"{"balances":[{"asset":"USDT","free":"1000.00000000","locked":"92.00000000"},{"asset":"BTC","free":"0.1","locked":"0"}]}"#,
        ),
        MockResponse::json(
            200,
            r#"{"standardCommission":{"maker":"0.001","taker":"0.001"},"taxCommission":{"maker":"0.0001","taker":"0.0001"},"discount":{"enabledForAccount":false}}"#,
        ),
        MockResponse::json(
            200,
            r#"{"symbol":"BTCUSDT","bidPrice":"919.00","askPrice":"921.00"}"#,
        ),
    ]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let rt = runtime();
    let balances = rt.block_on(adapter.balances()).unwrap();
    assert_eq!(balances.len(), 2);
    assert_eq!(balances[0].asset, "USDT");
    let fees = rt
        .block_on(adapter.estimate_fees(&prepared("buy-920").draft))
        .unwrap();
    assert_eq!(fees.conservative_rate.to_string(), "0.0011");
    let book = rt.block_on(adapter.best_book(&instrument())).unwrap();
    assert_eq!(book.received_at.0, 1_700_000_000_000);
    assert_eq!(book.best_ask.get().to_string(), "921.00");
}

#[test]
fn error_text_never_leaks_credentials() {
    let server = MockExchange::start(vec![MockResponse::binance_error(
        400,
        -2010,
        "Account has insufficient balance for requested action.",
    )]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let rendered = format!(
        "{:?}",
        runtime().block_on(adapter.place_maker(&prepared("buy-920")))
    );
    assert!(!rendered.contains("fake-key"));
    assert!(!rendered.contains("fake-secret"));
}

#[test]
fn open_orders_is_symbol_scoped_and_pending_cancel_never_means_terminal() {
    let response = new_order_response("PENDING_CANCEL", "0.01");
    let server = MockExchange::start(vec![MockResponse::json(
        200,
        &format!("[{}]", response.body),
    )]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let orders = runtime()
        .block_on(adapter.open_orders(&instrument()))
        .unwrap();
    assert_eq!(orders.len(), 1);
    assert!(!orders[0].status.is_terminal());
    let requests = server.requests();
    assert_eq!(requests[0].method, "GET");
    assert!(requests[0].target.starts_with("/api/v3/openOrders?"));
    assert!(requests[0].target.contains("symbol=BTCUSDT"));
}

#[test]
fn open_orders_malformed_response_is_error_not_empty_list() {
    let server = MockExchange::start(vec![MockResponse::json(200, "{}")]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(
        runtime()
            .block_on(adapter.open_orders(&instrument()))
            .is_err()
    );
}

#[test]
fn terminal_query_or_cancel_missing_execution_fields_cannot_claim_zero() {
    for method in ["query", "cancel"] {
        let server = MockExchange::start(vec![MockResponse::json(
            200,
            r#"{"symbol":"BTCUSDT","orderId":42,"clientOrderId":"buy-920","status":"CANCELED"}"#,
        )]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        let key = key("buy-920", Some("42"));
        if method == "query" {
            assert!(runtime().block_on(adapter.query_order(&key)).is_err());
        } else {
            assert!(matches!(
                runtime().block_on(adapter.cancel_order(&key)),
                Ok(CancelObservation::OutcomeUnknown)
            ));
        }
    }
}

#[test]
fn open_orders_requires_original_quantity_side_and_price() {
    let full: serde_json::Value =
        serde_json::from_str(&new_order_response("NEW", "0").body).unwrap();
    for field in ["origQty", "side", "price"] {
        let mut raw = full.clone();
        raw["side"] = serde_json::json!("BUY");
        raw.as_object_mut().unwrap().remove(field);
        let server = MockExchange::start(vec![MockResponse::json(
            200,
            &serde_json::json!([raw]).to_string(),
        )]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(
            runtime()
                .block_on(adapter.open_orders(&instrument()))
                .is_err(),
            "missing {field} must not be fabricated"
        );
    }
}

#[test]
fn validation_enforces_price_filter_bounds_before_notional() {
    let info = serde_json::json!({"symbols":[{
        "symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT",
        "orderTypes":["LIMIT_MAKER"],"permissions":[],"permissionSets":[["SPOT"]],"isSpotTradingAllowed":true,
        "filters":[
            {"filterType":"PRICE_FILTER","minPrice":"100","maxPrice":"1000","tickSize":"0.01"},
            {"filterType":"LOT_SIZE","minQty":"0.001","maxQty":"1000","stepSize":"0.001"},
            {"filterType":"NOTIONAL","minNotional":"1","maxNotional":"1000000"}
        ]
    }]});
    for price in ["99", "1001"] {
        let server = MockExchange::start(vec![
            MockResponse::json(200, &info.to_string()),
            MockResponse::json(
                200,
                r#"{"symbol":"BTCUSDT","bidPrice":"1","askPrice":"2000"}"#,
            ),
        ]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        let mut order = prepared("price-bounds").draft;
        order.price = price.parse().unwrap();
        assert!(matches!(
            runtime().block_on(adapter.validate_order(&order)),
            Ok(exchange_api::ValidationResult::Rejected(_))
        ));
    }
}

#[test]
fn simulated_venue_rejects_lot_step_and_notional_instead_of_accepting_every_post() {
    for (price, qty) in [("920", "0.0999"), ("1", "0.100"), ("1000000", "2")] {
        let server = MockExchange::start_with_spot_filters(vec![new_order_response("NEW", "0")]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        let mut request = prepared("filter-rejection");
        request.draft.price = price.parse().unwrap();
        request.draft.qty = qty.parse().unwrap();
        assert!(matches!(
            runtime().block_on(adapter.place_maker(&request)),
            Ok(SubmitObservation::DefinitivelyRejected {
                reason: RejectReason::InvalidOrder
            })
        ));
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].target.contains(&format!("quantity={qty}")));
    }
}

#[test]
fn open_orders_retains_manual_orders_and_precise_symbol_specific_facts() {
    for (base, quote, price, side, status) in [
        ("BTC", "USDT", "920.00000001", "BUY", "PARTIALLY_FILLED"),
        ("ETH", "BTC", "0.00000000", "SELL", "PENDING_CANCEL"),
    ] {
        let instrument = InstrumentId::new(base, quote, MarketKind::Spot);
        let response = serde_json::json!([
            {"symbol":format!("{base}{quote}"),"orderId":42,"clientOrderId":"grid-1","origQty":"0.1","executedQty":"0.01","cummulativeQuoteQty":"0.000000001","price":price,"side":side,"status":status},
            {"symbol":format!("{base}{quote}"),"orderId":43,"clientOrderId":"manual-mobile","origQty":"2","executedQty":"0","cummulativeQuoteQty":"0","price":price,"side":side,"status":"NEW"}
        ]);
        let server = MockExchange::start(vec![MockResponse::json(200, &response.to_string())]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        let orders = runtime()
            .block_on(adapter.open_orders(&instrument))
            .unwrap();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].original_qty, "0.1".parse().unwrap());
        assert_eq!(orders[0].filled_qty, "0.01".parse().unwrap());
        assert_eq!(orders[0].price.to_string(), price);
        assert_eq!(
            orders[0].side,
            if side == "BUY" {
                OrderSide::Buy
            } else {
                OrderSide::Sell
            }
        );
        assert_eq!(orders[0].key.instrument, instrument);
        assert_eq!(orders[1].key.client_order_id, "manual-mobile");
        assert_eq!(orders[1].key.exchange_order_id.as_deref(), Some("43"));
        assert!(!orders[0].status.is_terminal());
        assert!(
            server.requests()[0]
                .target
                .contains(&format!("symbol={base}{quote}"))
        );
    }
}

#[test]
fn mutation_transport_failures_preserve_unknown_and_read_failures_are_unavailable() {
    for fault in [
        MockResponse::disconnect(),
        MockResponse::truncated(),
        MockResponse::json(200, "not-json"),
    ] {
        for method in ["POST", "DELETE", "GET"] {
            let server = MockExchange::start(vec![fault.clone()]);
            let adapter = BinanceAdapter::new(config(&server)).unwrap();
            let rt = runtime();
            match method {
                "POST" => assert!(
                    matches!(rt.block_on(adapter.place_maker(&prepared("buy-920"))), Ok(SubmitObservation::OutcomeUnknown { attempt_id }) if attempt_id == AttemptId::new("att-1"))
                ),
                "DELETE" => assert!(matches!(
                    rt.block_on(adapter.cancel_order(&key("buy-920", Some("42")))),
                    Ok(CancelObservation::OutcomeUnknown)
                )),
                _ => assert!(matches!(
                    rt.block_on(adapter.query_order(&key("buy-920", Some("42")))),
                    Err(AdapterError::Unavailable(_))
                )),
            }
            assert_eq!(server.requests().len(), 1, "{method} must reach venue once");
        }
    }
}

#[test]
fn explicit_request_timeout_preserves_read_and_mutation_semantics_without_retry() {
    for method in ["GET", "POST", "DELETE"] {
        let server = MockExchange::start(vec![MockResponse::timeout()]);
        let mut cfg = config(&server);
        cfg.credentials.api_key = "FICTIONAL_TIMEOUT_KEY_SENTINEL".into();
        cfg.credentials.api_secret = "FICTIONAL_TIMEOUT_SECRET_SENTINEL".into();
        let adapter = BinanceAdapter::with_request_timeout(cfg, 100).unwrap();
        let request = prepared("timeout-client");
        let order_key = key("timeout-client", Some("42"));
        runtime().block_on(async {
            let guard = std::time::Duration::from_secs(2);
            let rendered = match method {
                "POST" => {
                    let result = tokio::time::timeout(guard, adapter.place_maker(&request))
                        .await
                        .expect("configured SDK timeout must finish before the guard");
                    let rendered = format!("{result:?}");
                    assert!(
                        matches!(result, Ok(SubmitObservation::OutcomeUnknown { attempt_id }) if attempt_id == request.attempt_id)
                    );
                    rendered
                }
                "DELETE" => {
                    let result = tokio::time::timeout(guard, adapter.cancel_order(&order_key))
                        .await
                        .expect("configured SDK timeout must finish before the guard");
                    let rendered = format!("{result:?}");
                    assert!(matches!(result, Ok(CancelObservation::OutcomeUnknown)));
                    rendered
                }
                _ => {
                    let result = tokio::time::timeout(guard, adapter.query_order(&order_key))
                        .await
                        .expect("configured SDK timeout must finish before the guard");
                    let rendered = format!("{result:?}");
                    assert!(matches!(result, Err(AdapterError::Unavailable(_))));
                    rendered
                }
            };
            assert!(!rendered.contains("FICTIONAL_TIMEOUT_KEY_SENTINEL"));
            assert!(!rendered.contains("FICTIONAL_TIMEOUT_SECRET_SENTINEL"));
        });
        let requests = server.requests();
        assert_eq!(requests.len(), 1, "SDK must send each request exactly once");
        assert_eq!(requests[0].method, method);
        if method == "POST" {
            assert!(
                requests[0]
                    .target
                    .contains("newClientOrderId=timeout-client")
            );
        } else {
            assert!(
                requests[0]
                    .target
                    .contains("origClientOrderId=timeout-client")
            );
        }
    }
}

#[test]
fn mutation_timeouts_are_unknown_without_sdk_retry() {
    for method in ["POST", "DELETE"] {
        // 服务在 Drop 时通过条件变量释放，不用 sleep 猜测请求时间。
        let server = MockExchange::start(vec![MockResponse::timeout()]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        let rt = runtime();
        if method == "POST" {
            assert!(matches!(
                rt.block_on(adapter.place_maker(&prepared("buy-920"))),
                Ok(SubmitObservation::OutcomeUnknown { .. })
            ));
        } else {
            assert!(matches!(
                rt.block_on(adapter.cancel_order(&key("buy-920", Some("42")))),
                Ok(CancelObservation::OutcomeUnknown)
            ));
        }
        assert_eq!(server.requests().len(), 1);
    }
}

#[test]
fn successful_submit_requires_complete_matching_order_facts() {
    let full: serde_json::Value =
        serde_json::from_str(&new_order_response("NEW", "0").body).unwrap();
    for (field, value) in [
        ("clientOrderId", serde_json::json!("other")),
        ("symbol", serde_json::json!("ETHUSDT")),
        ("orderId", serde_json::json!(-1)),
        ("origQty", serde_json::json!("0.2")),
        ("executedQty", serde_json::json!("0.2")),
        ("side", serde_json::json!("SELL")),
        ("price", serde_json::json!("921")),
        ("status", serde_json::json!("UNKNOWN")),
    ] {
        let mut raw = full.clone();
        raw[field] = value;
        let server = MockExchange::start(vec![MockResponse::json(200, &raw.to_string())]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(
            matches!(
                runtime().block_on(adapter.place_maker(&prepared("buy-920"))),
                Ok(SubmitObservation::OutcomeUnknown { .. })
            ),
            "mismatched {field}"
        );
    }
    for field in [
        "clientOrderId",
        "origQty",
        "executedQty",
        "cummulativeQuoteQty",
        "price",
        "side",
        "status",
    ] {
        let mut raw = full.clone();
        raw.as_object_mut().unwrap().remove(field);
        let server = MockExchange::start(vec![MockResponse::json(200, &raw.to_string())]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(
            matches!(
                runtime().block_on(adapter.place_maker(&prepared("buy-920"))),
                Ok(SubmitObservation::OutcomeUnknown { .. })
            ),
            "missing {field}"
        );
    }
}

#[test]
fn original_identity_survives_unknown_not_found_and_later_found_without_resubmit() {
    let server = MockExchange::start(vec![
        MockResponse::json(200, "{broken"),
        MockResponse::binance_error(400, -2013, "Order does not exist."),
        new_order_response("NEW", "0"),
    ]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let rt = runtime();
    let request = prepared("buy-920");
    assert!(
        matches!(rt.block_on(adapter.place_maker(&request)), Ok(SubmitObservation::OutcomeUnknown { attempt_id }) if attempt_id == request.attempt_id)
    );
    let original = key(&request.client_order_id, None);
    assert!(matches!(
        rt.block_on(adapter.query_order(&original)),
        Ok(QueryObservation::NotFound)
    ));
    let QueryObservation::Found(found) = rt.block_on(adapter.query_order(&original)).unwrap()
    else {
        panic!("expected later found");
    };
    assert_eq!(found.key.client_order_id, original.client_order_id);
    let requests = server.requests();
    assert_eq!(requests.iter().filter(|r| r.method == "POST").count(), 1);
    assert_eq!(requests.len(), 3);
    assert!(
        requests[1..]
            .iter()
            .all(|r| r.method == "GET" && r.target.contains("origClientOrderId=buy-920"))
    );
}

#[test]
fn queries_reject_other_order_identity_and_invalid_execution_facts() {
    let full: serde_json::Value =
        serde_json::from_str(&new_order_response("NEW", "0").body).unwrap();
    for (field, value) in [
        ("clientOrderId", serde_json::json!("other")),
        ("orderId", serde_json::json!(99)),
        ("executedQty", serde_json::json!("-1")),
        ("origQty", serde_json::json!("0")),
        ("price", serde_json::json!("79228162514264337593543950336")),
    ] {
        let mut raw = full.clone();
        raw[field] = value;
        let server = MockExchange::start(vec![MockResponse::json(200, &raw.to_string())]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(
            matches!(
                runtime().block_on(adapter.query_order(&key("buy-920", Some("42")))),
                Err(AdapterError::Unavailable(_))
            ),
            "{field}"
        );
    }
}

#[test]
fn cancellation_validates_original_identity_quantity_and_terminal_state() {
    let full: serde_json::Value =
        serde_json::from_str(&new_order_response("CANCELED", "0.01").body).unwrap();
    let mut official = full.clone();
    official["origClientOrderId"] = serde_json::json!("buy-920");
    official["clientOrderId"] = serde_json::json!("cancel-1");
    let server = MockExchange::start(vec![MockResponse::json(200, &official.to_string())]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let CancelObservation::Canceled {
        key: observed,
        final_filled_qty,
    } = runtime()
        .block_on(adapter.cancel_order(&key("buy-920", Some("42"))))
        .unwrap()
    else {
        panic!("expected cancellation");
    };
    assert_eq!(observed, key("buy-920", Some("42")));
    assert_eq!(final_filled_qty, "0.01".parse().unwrap());
    for (field, value) in [
        ("clientOrderId", serde_json::json!("other")),
        ("orderId", serde_json::json!(99)),
        ("symbol", serde_json::json!("ETHUSDT")),
        ("origQty", serde_json::json!("0.001")),
        ("executedQty", serde_json::json!("-1")),
        ("status", serde_json::json!("FUTURE_STATUS")),
        ("status", serde_json::json!("FILLED")),
    ] {
        let mut raw = full.clone();
        raw[field] = value;
        let server = MockExchange::start(vec![MockResponse::json(200, &raw.to_string())]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(
            matches!(
                runtime().block_on(adapter.cancel_order(&key("buy-920", Some("42")))),
                Ok(CancelObservation::OutcomeUnknown)
            ),
            "{field}"
        );
    }
}

fn raw_trade(id: i64) -> serde_json::Value {
    serde_json::json!({"id":id,"orderId":42,"symbol":"BTCUSDT","price":"920.00000001","qty":"0.00000001","quoteQty":"0.0000092000000001","commission":"0.0000000001","commissionAsset":"BNB","time":1700000000000_i64,"isBuyer":true,"isMaker":true})
}

#[test]
fn my_trades_starts_at_zero_and_paginates_all_raw_quantity_and_fees() {
    let first: Vec<_> = (0..1000).map(raw_trade).collect();
    let second: Vec<_> = (1000..1005).map(raw_trade).collect();
    let server = MockExchange::start(vec![
        MockResponse::json(200, &serde_json::json!(first).to_string()),
        MockResponse::json(200, &serde_json::json!(second).to_string()),
    ]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let rt = runtime();
    let mut query = OrderFillQuery {
        key: key("buy-920", Some("42")),
        cursor: None,
    };
    let first = rt.block_on(adapter.order_fills(&query)).unwrap();
    assert!(!first.complete);
    assert_eq!(first.next_cursor.as_deref(), Some("1000"));
    query.cursor = first.next_cursor.clone();
    let second = rt.block_on(adapter.order_fills(&query)).unwrap();
    assert!(second.complete);
    assert!(second.next_cursor.is_none());
    let fills: Vec<_> = first.fills.into_iter().chain(second.fills).collect();
    assert_eq!(fills.len(), 1005);
    assert_eq!(
        fills
            .iter()
            .map(|f| f.qty.get())
            .sum::<rust_decimal::Decimal>(),
        "0.00001005".parse().unwrap()
    );
    assert_eq!(
        fills
            .iter()
            .map(|f| f.fee.as_ref().unwrap().amount)
            .sum::<rust_decimal::Decimal>(),
        "0.0000001005".parse().unwrap()
    );
    assert!(fills.iter().all(
        |f| f.fee.as_ref().unwrap().asset == FeeAsset::Third("BNB".into())
            && f.fee.as_ref().unwrap().valuation.is_none()
    ));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].target.contains("fromId=0"));
    assert!(requests[1].target.contains("fromId=1000"));
    assert!(requests.iter().all(|r| r.target.contains("symbol=BTCUSDT")
        && r.target.contains("orderId=42")
        && r.target.contains("limit=1000")));
}

#[test]
fn missing_commission_or_asset_preserves_trade_as_missing_fee() {
    for field in ["commission", "commissionAsset"] {
        let mut raw = raw_trade(1);
        raw.as_object_mut().unwrap().remove(field);
        let server = MockExchange::start(vec![MockResponse::json(
            200,
            &serde_json::json!([raw]).to_string(),
        )]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        let page = runtime()
            .block_on(adapter.order_fills(&OrderFillQuery {
                key: key("buy-920", Some("42")),
                cursor: None,
            }))
            .unwrap();
        assert_eq!(page.fills.len(), 1);
        assert!(page.fills[0].fee.is_none());
    }
}

#[test]
fn trade_pages_reject_invalid_or_mismatched_facts_without_filtering() {
    for (field, value) in [
        ("orderId", serde_json::json!(999)),
        ("symbol", serde_json::json!("ETHUSDT")),
        ("id", serde_json::json!(-1)),
        ("time", serde_json::json!(-1)),
        ("qty", serde_json::json!("-1")),
        ("quoteQty", serde_json::json!("-1")),
        ("price", serde_json::json!("-1")),
        ("commission", serde_json::json!("-0.1")),
        (
            "commission",
            serde_json::json!("79228162514264337593543950336"),
        ),
        ("qty", serde_json::json!("79228162514264337593543950336")),
    ] {
        let mut raw = raw_trade(1);
        raw[field] = value;
        let server = MockExchange::start(vec![MockResponse::json(
            200,
            &serde_json::json!([raw]).to_string(),
        )]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(
            matches!(
                runtime().block_on(adapter.order_fills(&OrderFillQuery {
                    key: key("buy-920", Some("42")),
                    cursor: None
                })),
                Err(AdapterError::Unavailable(_))
            ),
            "{field}"
        );
    }
    for trades in [
        vec![raw_trade(1), raw_trade(1)],
        vec![raw_trade(2), raw_trade(1)],
        vec![raw_trade(0)],
    ] {
        let server = MockExchange::start(vec![MockResponse::json(
            200,
            &serde_json::json!(trades).to_string(),
        )]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(
            runtime()
                .block_on(adapter.order_fills(&OrderFillQuery {
                    key: key("buy-920", Some("42")),
                    cursor: Some("1".into())
                }))
                .is_err()
        );
    }
}

#[test]
fn invalid_trade_cursor_or_exchange_order_id_is_not_sent_or_rewritten() {
    for (order, cursor) in [
        (Some("-1"), None),
        (Some("garbage"), None),
        (Some("42"), Some("-1")),
        (Some("42"), Some("garbage")),
        (Some("42"), Some("9223372036854775808")),
    ] {
        let server = MockExchange::start(vec![]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(
            runtime()
                .block_on(adapter.order_fills(&OrderFillQuery {
                    key: key("buy-920", order),
                    cursor: cursor.map(str::to_owned)
                }))
                .is_err()
        );
        assert!(server.requests().is_empty());
    }
}

#[test]
fn resolving_fill_order_requires_matching_original_identity() {
    let server = MockExchange::start(vec![
        new_order_response("FILLED", "0.1"),
        MockResponse::json(200, "[]"),
    ]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let page = runtime()
        .block_on(adapter.order_fills(&OrderFillQuery {
            key: key("buy-920", None),
            cursor: None,
        }))
        .unwrap();
    assert!(page.complete);
    assert!(
        server.requests()[0]
            .target
            .contains("origClientOrderId=buy-920")
    );
    assert!(server.requests()[1].target.contains("fromId=0"));

    let mut raw: serde_json::Value =
        serde_json::from_str(&new_order_response("FILLED", "0.1").body).unwrap();
    raw["clientOrderId"] = serde_json::json!("other");
    let server = MockExchange::start(vec![MockResponse::json(200, &raw.to_string())]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(
        runtime()
            .block_on(adapter.order_fills(&OrderFillQuery {
                key: key("buy-920", None),
                cursor: None
            }))
            .is_err()
    );
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn large_retry_after_and_untrusted_error_text_remain_structured_and_redacted() {
    for status in [429, 418] {
        let mut response = MockResponse::binance_error(
            status,
            -1003,
            "fake-key fake-secret signature=untrusted-signature",
        );
        response
            .headers
            .push(("Retry-After".into(), u32::MAX.to_string()));
        let server = MockExchange::start(vec![response]);
        let cfg = config(&server);
        let rendered_config = format!("{cfg:?}");
        let adapter = BinanceAdapter::new(cfg).unwrap();
        let result = runtime().block_on(adapter.place_maker(&prepared("buy-920")));
        assert_eq!(
            result,
            Err(AdapterError::RateLimited {
                retry_after_ms: u64::from(u32::MAX) * 1000
            })
        );
        let rendered = format!("{rendered_config} {result:?}");
        for secret in [
            "fake-key",
            "fake-secret",
            "untrusted-signature",
            "signature=",
        ] {
            assert!(!rendered.contains(secret));
        }
        assert_eq!(server.requests().len(), 1);
    }
}

#[test]
fn invalid_balance_facts_are_read_unavailable() {
    let server = MockExchange::start(vec![MockResponse::json(
        200,
        r#"{"balances":[{"asset":"BTC","free":"-1","locked":"0"}]}"#,
    )]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(matches!(
        runtime().block_on(adapter.balances()),
        Err(AdapterError::Unavailable(_))
    ));
}

#[test]
fn native_maker_submission_preserves_decimal_precision_beyond_f64() {
    let mut request = prepared("precise-original:1");
    request.draft.price = "9007199254740993.00000001".parse().unwrap();
    request.draft.qty = "0.00000001".parse().unwrap();
    let mut raw: serde_json::Value =
        serde_json::from_str(&new_order_response("NEW", "0").body).unwrap();
    raw["clientOrderId"] = serde_json::json!(request.client_order_id);
    raw["price"] = serde_json::json!("9007199254740993.00000001");
    raw["origQty"] = serde_json::json!("0.00000001");
    let server = MockExchange::start(vec![MockResponse::json(200, &raw.to_string())]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let SubmitObservation::Accepted { key } =
        runtime().block_on(adapter.place_maker(&request)).unwrap()
    else {
        panic!("expected exact decimal acceptance");
    };
    assert_eq!(key.client_order_id, request.client_order_id);
    let requests = server.requests();
    assert!(
        requests[0]
            .target
            .contains("price=9007199254740993.00000001")
    );
    assert!(requests[0].target.contains("quantity=0.00000001"));
    assert!(!requests[0].target.contains("timeInForce"));
}

#[test]
fn full_trade_page_cannot_wrap_or_stall_the_cursor() {
    let page: Vec<_> = (i64::MAX - 999..=i64::MAX).map(raw_trade).collect();
    let server = MockExchange::start(vec![MockResponse::json(
        200,
        &serde_json::json!(page).to_string(),
    )]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    assert!(matches!(
        runtime().block_on(adapter.order_fills(&OrderFillQuery {
            key: key("buy-920", Some("42")),
            cursor: None
        })),
        Err(AdapterError::Unavailable(_))
    ));
}

#[test]
fn raw_trade_numbers_must_not_silently_round_excess_precision() {
    for field in ["qty", "quoteQty", "price", "commission"] {
        let mut raw = raw_trade(1);
        raw[field] = serde_json::json!("0.12345678901234567890123456789");
        let server = MockExchange::start(vec![MockResponse::json(
            200,
            &serde_json::json!([raw]).to_string(),
        )]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(
            matches!(
                runtime().block_on(adapter.order_fills(&OrderFillQuery {
                    key: key("buy-920", Some("42")),
                    cursor: None
                })),
                Err(AdapterError::Unavailable(_))
            ),
            "{field}"
        );
    }
}

#[test]
fn zero_quantity_is_rejected_before_sending() {
    let server = MockExchange::start(vec![]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let mut request = prepared("buy-920");
    request.draft.qty = "0".parse().unwrap();
    assert!(matches!(
        runtime().block_on(adapter.place_maker(&request)),
        Ok(SubmitObservation::DefinitivelyRejected {
            reason: RejectReason::InvalidOrder
        })
    ));
    assert!(server.requests().is_empty());
}

#[test]
fn read_only_exchange_failures_do_not_become_submission_rejections() {
    let server = MockExchange::start(vec![MockResponse::binance_error(
        400,
        -1111,
        "fake-key fake-secret signature=untrusted",
    )]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let result = runtime().block_on(adapter.query_order(&key("buy-920", Some("42"))));
    assert!(matches!(result, Err(AdapterError::Unavailable(_))));
    let rendered = format!("{result:?}");
    assert!(!rendered.contains("fake-key"));
    assert!(!rendered.contains("fake-secret"));
    assert!(!rendered.contains("signature="));
}

#[test]
fn book_ticker_identity_and_exact_prices_are_required_read_facts() {
    for raw in [
        serde_json::json!({"symbol":"ETHUSDT","bidPrice":"919","askPrice":"921"}),
        serde_json::json!({"symbol":"BTCUSDT","bidPrice":"0.12345678901234567890123456789","askPrice":"921"}),
        serde_json::json!({"symbol":"BTCUSDT","bidPrice":"919","askPrice":"921.00000000000000000000000000001"}),
        serde_json::json!({"symbol":"BTCUSDT","bidPrice":"-1","askPrice":"921"}),
    ] {
        let server = MockExchange::start(vec![MockResponse::json(200, &raw.to_string())]);
        let adapter = BinanceAdapter::new(config(&server)).unwrap();
        assert!(matches!(
            runtime().block_on(adapter.best_book(&instrument())),
            Err(AdapterError::Unavailable(_))
        ));
    }
}
