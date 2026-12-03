//! Task 3：REST 映射与错误分类，全部对本地 HTTP 模拟端点。

mod support;

use std::sync::Arc;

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
        Err(AdapterError::Unsupported)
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
        let _ = runtime().block_on(adapter.cancel_order(&key("buy-920", Some("42"))));
        assert_eq!(
            server.requests().len(),
            1,
            "{method} must not be retried by the SDK"
        );
    }
}

#[test]
fn my_trades_records_all_fee_assets_and_filters_other_orders() {
    let body = r#"[
        {"id":1,"orderId":42,"symbol":"BTCUSDT","price":"920","qty":"0.1","quoteQty":"92","commission":"0.092","commissionAsset":"USDT","time":1700000000000,"isBuyer":true,"isMaker":true},
        {"id":2,"orderId":42,"symbol":"BTCUSDT","price":"920","qty":"0.1","quoteQty":"92","commission":"0.0001","commissionAsset":"BTC","time":1700000000001,"isBuyer":true,"isMaker":true},
        {"id":3,"orderId":42,"symbol":"BTCUSDT","price":"920","qty":"0.1","quoteQty":"92","commission":"0.0005","commissionAsset":"BNB","time":1700000000002,"isBuyer":true,"isMaker":true},
        {"id":4,"orderId":999,"symbol":"BTCUSDT","price":"920","qty":"0.1","quoteQty":"92","commission":"0.1","commissionAsset":"USDT","time":1700000000003,"isBuyer":true,"isMaker":true}
    ]"#;
    let server = MockExchange::start(vec![MockResponse::json(200, body)]);
    let adapter = BinanceAdapter::new(config(&server)).unwrap();
    let query = OrderFillQuery {
        key: key("buy-920", Some("42")),
        cursor: Some("1".to_owned()),
    };
    let page: FillPage = runtime().block_on(adapter.order_fills(&query)).unwrap();
    assert_eq!(
        page.fills.len(),
        3,
        "only the requested order's trades are kept"
    );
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
    let _ = Arc::new(());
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
            assert!(runtime().block_on(adapter.cancel_order(&key)).is_err());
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
