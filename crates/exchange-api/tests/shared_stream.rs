//! 契约 F：共享有界事件流的增量行为；既有 new(events) 不变。

use exchange_api::{AdapterEvent, AdapterEventStream, BalanceSnapshot};
use grid_core::model::amount::QuoteAmount;

fn balance() -> AdapterEvent {
    AdapterEvent::Balance(BalanceSnapshot {
        asset: "USDT".to_owned(),
        free: "100".parse::<QuoteAmount>().unwrap(),
        locked: "0".parse::<QuoteAmount>().unwrap(),
    })
}

#[test]
fn prebuilt_stream_keeps_existing_semantics() {
    let mut stream = AdapterEventStream::new(vec![balance(), balance()]);
    assert_eq!(stream.remaining(), 2);
    assert!(matches!(
        stream.next_event(),
        Some(AdapterEvent::Balance(_))
    ));
    assert!(matches!(
        stream.next_event(),
        Some(AdapterEvent::Balance(_))
    ));
    assert!(stream.next_event().is_none());
}

#[test]
fn shared_stream_delivers_events_from_background_writer() {
    let (mut stream, sender) = AdapterEventStream::shared(8);
    assert!(stream.next_event().is_none());
    assert!(sender.push(balance()));
    assert!(matches!(
        stream.next_event(),
        Some(AdapterEvent::Balance(_))
    ));
}

#[test]
fn overflow_is_reported_unhealthy_not_silently_dropped() {
    let (mut stream, sender) = AdapterEventStream::shared(1);
    assert!(sender.push(balance()));
    assert!(!sender.push(balance()), "second push must be refused");
    assert!(matches!(
        stream.next_event(),
        Some(AdapterEvent::Balance(_))
    ));
    assert!(matches!(
        stream.next_event(),
        Some(AdapterEvent::Health { connected: false })
    ));
    assert!(stream.next_event().is_none());
}
