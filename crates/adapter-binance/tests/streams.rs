//! Task 4：行情/私有流映射、健康门控、本地 WS 模拟端点。

mod support;

use std::time::{Duration, Instant};

use adapter_binance::BinanceAdapter;
use adapter_binance::config::{BinanceConfig, Clock, Credentials, Endpoints};
use adapter_binance::streams::{map_book_ticker, map_user_event};
use exchange_api::{AdapterEvent, ExchangeAdapter, SubscriptionRequest};
use grid_core::fees::FeeAsset;
use grid_core::model::ids::{AccountKey, InstrumentId};
use grid_core::model::market::MarketKind;
use grid_core::model::state::OrderStatus;
use serde_json::json;
use support::MockWs;

fn btc() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}

fn account() -> AccountKey {
    AccountKey::new("binance", "sim-account", MarketKind::Spot)
}

fn config(ws_streams: &str, ws_api: &str) -> BinanceConfig {
    BinanceConfig {
        account: account(),
        endpoints: Endpoints {
            rest: "http://127.0.0.1:9".to_owned(),
            ws_streams: ws_streams.to_owned(),
            ws_api: ws_api.to_owned(),
        },
        credentials: Credentials {
            api_key: "fake-key".to_owned(),
            api_secret: "fake-secret".to_owned(),
        },
        clock: Clock::fixed(1_700_000_000_000),
    }
}

fn collect_until(
    stream: &mut exchange_api::AdapterEventStream,
    mut accept: impl FnMut(&AdapterEvent) -> bool,
) -> Vec<AdapterEvent> {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut found = Vec::new();
    while Instant::now() < deadline {
        if let Some(event) = stream.next_event() {
            let matched = accept(&event);
            found.push(event);
            if matched {
                return found;
            }
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    found
}

fn execution_report(commission_asset: &str) -> serde_json::Value {
    json!({
        "subscriptionId": 0,
        "event": {
            "e": "executionReport", "E": 1700000000000u64, "s": "BTCUSDT",
            "c": "buy-920", "S": "BUY", "o": "LIMIT_MAKER", "f": "GTC",
            "q": "0.10000000", "p": "920.00000000", "x": "TRADE", "X": "FILLED",
            "r": "NONE", "i": 42, "l": "0.10000000", "z": "0.10000000",
            "L": "920.00000000", "n": "0.0001", "N": commission_asset,
            "T": 1700000000000u64, "t": 7, "Z": "92.00000000", "Y": "92.00000000"
        }
    })
}

#[test]
fn book_ticker_uses_local_receive_time_and_known_instrument() {
    let raw = json!({"u": 1, "s": "BTCUSDT", "b": "919.00", "B": "1.0", "a": "921.00", "A": "2.0"});
    let event = map_book_ticker(&raw, &[btc()], &Clock::fixed(1_234)).unwrap();
    let AdapterEvent::Book(book) = event else {
        panic!("expected book");
    };
    assert_eq!(book.instrument, btc());
    assert_eq!(book.best_bid.get().to_string(), "919.00");
    assert_eq!(book.received_at.0, 1_234);
    assert!(map_book_ticker(&raw, &[], &Clock::fixed(1)).is_none());
}

#[test]
fn execution_report_produces_order_and_fill_with_real_fee_asset() {
    for (asset, expected) in [
        ("USDT", FeeAsset::Quote),
        ("BTC", FeeAsset::Base),
        ("BNB", FeeAsset::Third("BNB".to_owned())),
    ] {
        let events = map_user_event(
            &execution_report(asset),
            &account(),
            &[btc()],
            &Clock::fixed(1),
        );
        assert_eq!(events.len(), 2);
        let AdapterEvent::Order(order) = &events[0] else {
            panic!("expected order event");
        };
        assert_eq!(order.status, OrderStatus::Filled);
        assert_eq!(order.key.exchange_order_id.as_deref(), Some("42"));
        let AdapterEvent::Fill(fill) = &events[1] else {
            panic!("expected fill event");
        };
        assert_eq!(fill.fee.as_ref().unwrap().asset, expected);
        assert_eq!(fill.fill_key.exchange_fill_id, "7");
    }
}

#[test]
fn account_balance_termination_and_foreign_symbol() {
    let position = json!({
        "subscriptionId": 0,
        "event": {"e":"outboundAccountPosition","E":1,"u":1,"B":[{"a":"USDT","f":"1000","l":"92"}]}
    });
    let events = map_user_event(&position, &account(), &[btc()], &Clock::fixed(1));
    assert_eq!(events.len(), 1);
    assert!(matches!(&events[0], AdapterEvent::Balance(b) if b.asset == "USDT"));

    let terminated = json!({"event":{"e":"eventStreamTerminated","E":1}});
    assert!(matches!(
        map_user_event(&terminated, &account(), &[btc()], &Clock::fixed(1)).as_slice(),
        [AdapterEvent::Health { connected: false }]
    ));

    let foreign = execution_report("USDT");
    let mut foreign = foreign;
    foreign["event"]["s"] = json!("ETHUSDT");
    assert!(map_user_event(&foreign, &account(), &[btc()], &Clock::fixed(1)).is_empty());
}

#[test]
fn empty_subscription_reports_healthy_without_any_connection() {
    let adapter = BinanceAdapter::new(config("ws://127.0.0.1:9", "ws://127.0.0.1:9")).unwrap();
    let mut stream = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(adapter.subscribe(SubscriptionRequest {
            instruments: vec![],
            private_stream: false,
        }))
        .unwrap();
    let events = collect_until(&mut stream, |e| {
        matches!(e, AdapterEvent::Health { connected: true })
    });
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AdapterEvent::Health { connected: true }))
    );
}

#[test]
fn failed_private_connection_reports_unhealthy() {
    let adapter = BinanceAdapter::new(config("ws://127.0.0.1:9", "ws://127.0.0.1:9")).unwrap();
    let mut stream = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(adapter.subscribe(SubscriptionRequest {
            instruments: vec![],
            private_stream: true,
        }))
        .unwrap();
    let events = collect_until(&mut stream, |e| {
        matches!(e, AdapterEvent::Health { connected: false })
    });
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AdapterEvent::Health { connected: false })),
        "connection failure must not be reported as healthy: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AdapterEvent::Health { connected: true }))
    );
}

#[test]
fn local_ws_mock_drives_logon_subscribe_and_event_delivery() {
    let frame = execution_report("BTC").to_string();
    let api = MockWs::start(vec![frame.clone()]);
    let streams = MockWs::start(vec![]);
    let adapter = BinanceAdapter::new(config(&streams.url, &api.url)).unwrap();
    let mut stream = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(adapter.subscribe(SubscriptionRequest {
            instruments: vec![btc()],
            private_stream: true,
        }))
        .unwrap();
    let events = collect_until(&mut stream, |e| matches!(e, AdapterEvent::Fill(_)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AdapterEvent::Health { connected: true })),
        "healthy only after logon and subscribe: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(e, AdapterEvent::Order(_))),
        "executionReport becomes an order observation: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(e, AdapterEvent::Fill(_))),
        "trade becomes a fill with fee: {events:?}"
    );
}
