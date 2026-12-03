//! Task 9 契约测试：接口可动态分发、能力/未知结果语义、模拟实现与错误分型。
//!
//! 全部返回值由测试脚本显式安排；不连网络、不读取凭证、不 sleep。

mod support;

use exchange_api::*;
use grid_core::fees::{ActualFee, FeeAsset, FeeEstimate};
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::ids::{
    AccountKey, AttemptId, FillKey, InstrumentId, OrderKey, TimestampMillis,
};
use grid_core::model::market::{BookSnapshot, InstrumentRules, MarketKind};
use grid_core::model::order::OrderSide;
use grid_core::model::state::OrderStatus;
use rust_decimal::Decimal;
use std::sync::Arc;
use support::*;

fn account() -> AccountKey {
    AccountKey::new("test-exchange", "acct", MarketKind::Spot)
}

fn instrument() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}

fn key() -> OrderKey {
    OrderKey::new(account(), instrument(), "client-1", None)
}

fn px(s: &str) -> Price {
    s.parse().unwrap()
}

fn qty(s: &str) -> BaseQty {
    s.parse().unwrap()
}

fn amt(s: &str) -> QuoteAmount {
    s.parse().unwrap()
}

fn rules() -> InstrumentRules {
    InstrumentRules {
        min_price: None,
        max_price: None,
        price_tick: px("0.01"),
        qty_step: qty("0.001"),
        min_qty: qty("0.001"),
        max_qty: qty("1000"),
        min_quote_amount: amt("1"),
        max_quote_amount: amt("100000"),
    }
}

fn book() -> BookSnapshot {
    BookSnapshot {
        instrument: instrument(),
        best_bid: px("100"),
        best_ask: px("101"),
        received_at: TimestampMillis(1000),
    }
}

fn balance() -> BalanceSnapshot {
    BalanceSnapshot {
        asset: "USDT".to_owned(),
        free: amt("150"),
        locked: amt("50"),
    }
}

fn fee_estimate() -> FeeEstimate {
    FeeEstimate {
        side: OrderSide::Sell,
        asset: FeeAsset::Quote,
        conservative_rate: Decimal::new(1, 3),
        valid_until: TimestampMillis(2000),
    }
}

fn actual_fee() -> ActualFee {
    ActualFee {
        asset: FeeAsset::Quote,
        amount: Decimal::new(1, 4),
        valuation: None,
        recovered: false,
    }
}

fn draft() -> OrderDraft {
    OrderDraft {
        instrument: instrument(),
        side: OrderSide::Sell,
        price: px("101"),
        qty: qty("0.1"),
    }
}

fn prepared() -> PreparedOrder {
    PreparedOrder {
        draft: draft(),
        client_order_id: "client-1".to_owned(),
        attempt_id: AttemptId::new("attempt-1"),
    }
}

fn snapshot() -> OrderSnapshot {
    OrderSnapshot {
        original_qty: "0.1".parse().unwrap(),
        side: grid_core::model::order::OrderSide::Sell,
        price: "101".parse().unwrap(),
        key: key(),
        status: OrderStatus::Filled,
        filled_qty: qty("0.1"),
        cumulative_quote: amt("10.1"),
    }
}

fn fill(fee: Option<ActualFee>) -> FillRecord {
    FillRecord {
        fill_key: FillKey::new(account(), instrument(), "client-1", "fill-1"),
        qty: qty("0.1"),
        quote: amt("10.1"),
        fee,
        at: TimestampMillis(1000),
    }
}

fn subscription() -> SubscriptionRequest {
    SubscriptionRequest {
        instruments: vec![instrument()],
        private_stream: true,
    }
}

fn all_capabilities_mock(symbol: &str) -> MockAdapter {
    MockAdapter::new(Capabilities::all(), symbol)
}

// ---------------------------------------------------------------- 对象安全与动态分发

#[test]
fn object_safety_send_sync_and_arc_dispatch() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Arc<dyn ExchangeAdapter>>();

    let mock = all_capabilities_mock("BTCUSDT");
    mock.arrange_balances(Ok(vec![balance()]));
    let adapter: Arc<dyn ExchangeAdapter> = Arc::new(mock);
    assert!(adapter.capabilities().maker_only);
    assert_eq!(block_on(adapter.balances()).unwrap(), vec![balance()]);
}

#[test]
fn capabilities_are_explicit_and_missing_maker_is_detectable() {
    let all = Capabilities::all();
    assert!(
        all.maker_only
            && all.client_id_query
            && all.final_order_status
            && all.fill_fees
            && all.fresh_book
            && all.balances
            && all.healthy_private_stream
    );
    assert!(!Capabilities::without_maker().maker_only);
}

#[test]
fn missing_maker_capability_is_rejected_not_faked() {
    let mock = MockAdapter::new(Capabilities::without_maker(), "BTCUSDT");
    // 即使排了"成功"，也不能伪造能力。
    mock.arrange_validation(Ok(ValidationResult::Allowed));
    mock.arrange_submit(Ok(SubmitObservation::Accepted { key: key() }));
    assert_eq!(
        block_on(mock.validate_order(&draft())).unwrap(),
        ValidationResult::Rejected(ValidationReason::Unsupported)
    );
    assert_eq!(
        block_on(mock.place_maker(&prepared())),
        Err(AdapterError::Unsupported)
    );
}

// ---------------------------------------------------------------- 契约语义

#[test]
fn place_maker_keeps_original_price_qty_and_identifiers() {
    let mock = all_capabilities_mock("BTCUSDT");
    let expected_key = key();
    mock.arrange_submit(Ok(SubmitObservation::Accepted {
        key: expected_key.clone(),
    }));
    let request = prepared();
    let got = block_on(mock.place_maker(&request)).unwrap();
    assert_eq!(got, SubmitObservation::Accepted { key: expected_key });

    let calls = mock.calls();
    let recorded = calls
        .iter()
        .find_map(|c| match c {
            Call::PlaceMaker { request } => Some(request.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(recorded.draft.price, px("101"), "Adapter 不改价");
    assert_eq!(recorded.draft.qty, qty("0.1"), "Adapter 不改量");
    assert_eq!(recorded.draft.side, OrderSide::Sell);
    assert_eq!(recorded.client_order_id, "client-1");
    assert_eq!(recorded.attempt_id, AttemptId::new("attempt-1"));
    assert_eq!(recorded.draft.instrument, instrument());
}

#[test]
fn incomplete_fill_page_and_missing_fee_are_reported() {
    let mock = all_capabilities_mock("BTCUSDT");
    let page = FillPage {
        fills: vec![fill(None)],
        next_cursor: Some("cursor-2".to_owned()),
        complete: false,
    };
    mock.arrange_fills(Ok(page.clone()));
    let query = OrderFillQuery {
        key: key(),
        cursor: None,
    };
    let got = block_on(mock.order_fills(&query)).unwrap();
    assert_eq!(got, page);
    assert!(!got.complete, "分页未完整，不能据此完成费用结算");
    assert_eq!(got.next_cursor, Some("cursor-2".to_owned()));
    assert!(got.fills[0].fee.is_none(), "fee 缺失如实上报");
    assert_eq!(
        mock.calls()[0],
        Call::OrderFills {
            query: query.clone()
        }
    );
}

#[test]
fn private_stream_disconnect_health_event_is_delivered() {
    let mock = all_capabilities_mock("BTCUSDT");
    mock.arrange_stream(Ok(vec![
        AdapterEvent::Health { connected: false },
        AdapterEvent::Book(book()),
    ]));
    let mut stream = block_on(mock.subscribe(subscription())).unwrap();
    assert_eq!(
        stream.next_event(),
        Some(AdapterEvent::Health { connected: false })
    );
    assert_eq!(stream.next_event(), Some(AdapterEvent::Book(book())));
    assert_eq!(stream.next_event(), None);
}

#[test]
fn single_not_found_is_not_a_submit_failure() {
    let mock = all_capabilities_mock("BTCUSDT");
    mock.arrange_query(Ok(QueryObservation::NotFound));
    assert_eq!(
        block_on(mock.query_order(&key())).unwrap(),
        QueryObservation::NotFound,
        "一次未查到不是明确拒单"
    );
    mock.arrange_query(Ok(QueryObservation::Found(Box::new(snapshot()))));
    assert!(matches!(
        block_on(mock.query_order(&key())).unwrap(),
        QueryObservation::Found(_)
    ));
    // 结果未知的下单观察保留原 AttemptId，不能被当成明确拒绝。
    mock.arrange_submit(Ok(SubmitObservation::OutcomeUnknown {
        attempt_id: AttemptId::new("attempt-1"),
    }));
    assert_eq!(
        block_on(mock.place_maker(&prepared())).unwrap(),
        SubmitObservation::OutcomeUnknown {
            attempt_id: AttemptId::new("attempt-1")
        }
    );
}

#[test]
fn adapter_error_variants_are_distinct() {
    let errors = vec![
        AdapterError::MakerWouldTake,
        AdapterError::InsufficientFunds,
        AdapterError::RateLimited {
            retry_after_ms: 1000,
        },
        AdapterError::InvalidOrder("invalid".to_owned()),
        AdapterError::Unauthorized,
        AdapterError::Unavailable("down".to_owned()),
        AdapterError::OutcomeUnknown,
        AdapterError::Unsupported,
    ];
    for i in 0..errors.len() {
        for j in (i + 1)..errors.len() {
            assert_ne!(errors[i], errors[j], "错误分型必须可区分");
        }
    }
    let mock = all_capabilities_mock("BTCUSDT");
    for e in &errors {
        mock.arrange_balances(Err(e.clone()));
    }
    for e in &errors {
        assert_eq!(block_on(mock.balances()), Err(e.clone()));
    }
}

#[test]
fn exhausted_queue_returns_explicit_test_error_not_fake_success() {
    let mock = all_capabilities_mock("BTCUSDT");
    assert_eq!(
        block_on(mock.balances()),
        Err(AdapterError::Unavailable(
            "mock queue exhausted: balances".to_owned()
        ))
    );
}

#[test]
fn calls_capture_request_shape_and_query_or_cancel_targets() {
    let mock = all_capabilities_mock("BTCUSDT");
    mock.arrange_rules(Ok(rules()));
    mock.arrange_submit(Ok(SubmitObservation::Accepted { key: key() }));
    mock.arrange_query(Ok(QueryObservation::NotFound));
    mock.arrange_cancel(Ok(CancelObservation::Canceled {
        key: key(),
        final_filled_qty: qty("0"),
    }));
    block_on(mock.instrument_rules(&instrument())).unwrap();
    block_on(mock.place_maker(&prepared())).unwrap();
    block_on(mock.query_order(&key())).unwrap();
    block_on(mock.cancel_order(&key())).unwrap();

    let calls = mock.calls();
    assert_eq!(calls.len(), 4);
    assert_eq!(
        calls[0],
        Call::InstrumentRules {
            instrument: instrument()
        }
    );
    assert!(matches!(&calls[1], Call::PlaceMaker { request }
        if request.draft.price == px("101") && request.draft.qty == qty("0.1")));
    assert_eq!(calls[2], Call::QueryOrder { key: key() });
    assert_eq!(calls[3], Call::CancelOrder { key: key() });
}

#[test]
fn native_symbol_mapping_does_not_change_standard_request() {
    let first = all_capabilities_mock("BTCUSDT");
    let second = all_capabilities_mock("BTC_USDT_SPOT");
    for mock in [&first, &second] {
        mock.arrange_submit(Ok(SubmitObservation::Accepted { key: key() }));
        block_on(mock.place_maker(&prepared())).unwrap();
    }
    // 同一套标准请求，调用记录不含交易所名称/原生交易对字符串。
    assert_eq!(first.calls(), second.calls());
    assert_ne!(first.native_symbol, second.native_symbol);
    assert!(!format!("{:?}", first.calls()).contains(&first.native_symbol));
}

#[test]
fn every_interface_method_returns_standard_contract_types() {
    let mock = all_capabilities_mock("BTCUSDT");
    mock.arrange_rules(Ok(rules()));
    mock.arrange_book(Ok(book()));
    mock.arrange_balances(Ok(vec![balance()]));
    mock.arrange_fees(Ok(fee_estimate()));
    mock.arrange_validation(Ok(ValidationResult::Allowed));
    mock.arrange_submit(Ok(SubmitObservation::Accepted { key: key() }));
    mock.arrange_query(Ok(QueryObservation::Found(Box::new(snapshot()))));
    mock.arrange_cancel(Ok(CancelObservation::Canceled {
        key: key(),
        final_filled_qty: qty("0.1"),
    }));
    mock.arrange_fills(Ok(FillPage {
        fills: vec![fill(Some(actual_fee()))],
        next_cursor: None,
        complete: true,
    }));
    mock.arrange_stream(Ok(vec![AdapterEvent::Health { connected: true }]));

    assert_eq!(mock.capabilities(), Capabilities::all());
    assert_eq!(
        block_on(mock.instrument_rules(&instrument())).unwrap(),
        rules()
    );
    assert_eq!(block_on(mock.best_book(&instrument())).unwrap(), book());
    assert_eq!(block_on(mock.balances()).unwrap(), vec![balance()]);
    assert_eq!(
        block_on(mock.estimate_fees(&draft())).unwrap(),
        fee_estimate()
    );
    assert_eq!(
        block_on(mock.validate_order(&draft())).unwrap(),
        ValidationResult::Allowed
    );
    assert_eq!(
        block_on(mock.place_maker(&prepared())).unwrap(),
        SubmitObservation::Accepted { key: key() }
    );
    assert_eq!(
        block_on(mock.query_order(&key())).unwrap(),
        QueryObservation::Found(Box::new(snapshot()))
    );
    assert_eq!(
        block_on(mock.cancel_order(&key())).unwrap(),
        CancelObservation::Canceled {
            key: key(),
            final_filled_qty: qty("0.1")
        }
    );
    let page = block_on(mock.order_fills(&OrderFillQuery {
        key: key(),
        cursor: None,
    }))
    .unwrap();
    assert!(page.complete && page.fills[0].fee.is_some());
    let mut stream = block_on(mock.subscribe(subscription())).unwrap();
    assert_eq!(
        stream.next_event(),
        Some(AdapterEvent::Health { connected: true })
    );
    assert_eq!(mock.calls().len(), 10);
}

#[test]
fn balances_returns_all_assets_for_multi_asset_account() {
    let mock = MockAdapter::new(Capabilities::all(), "BTCUSDT");
    let base = BalanceSnapshot {
        asset: "BTC".to_owned(),
        free: QuoteAmount::new(Decimal::new(1, 0)).unwrap(),
        locked: QuoteAmount::new(Decimal::ZERO).unwrap(),
    };
    let quote = BalanceSnapshot {
        asset: "USDT".to_owned(),
        free: QuoteAmount::new(Decimal::new(1000, 0)).unwrap(),
        locked: QuoteAmount::new(Decimal::ZERO).unwrap(),
    };
    mock.arrange_balances(Ok(vec![base.clone(), quote.clone()]));
    assert_eq!(block_on(mock.balances()).unwrap(), vec![base, quote]);
}
