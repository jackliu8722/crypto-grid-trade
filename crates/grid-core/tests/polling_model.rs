use grid_core::model::ids::*;
use grid_core::model::market::MarketKind;
use grid_core::model::order::OrderSide;
use grid_core::polling::*;

fn order() -> PollingOrder {
    PollingOrder::prepared(
        OrderKey::new(
            AccountKey::new("mock", "account", MarketKind::Spot),
            InstrumentId::new("BTC", "USDT", MarketKind::Spot),
            "grid-1",
            None,
        ),
        OrderSide::Buy,
        "920".parse().unwrap(),
        "920".parse().unwrap(),
        "0.100".parse().unwrap(),
        TimestampMillis(10),
    )
}
fn fill(o: &PollingOrder, fee: Option<RawFee>) -> RawFill {
    RawFill {
        key: FillKey::new(
            o.key.account.clone(),
            o.key.instrument.clone(),
            &o.key.client_order_id,
            "trade-1",
        ),
        qty: "0.100".parse().unwrap(),
        quote: "92".parse().unwrap(),
        fee,
    }
}
fn fee(asset: &str, amount: &str) -> RawFee {
    RawFee {
        asset: asset.into(),
        amount: amount.parse().unwrap(),
    }
}

#[test]
fn missing_fee_can_be_completed_without_counting_quantity_twice() {
    let mut o = order();
    o.merge_fill(&fill(&o, None)).unwrap();
    assert_eq!(o.gross_qty().unwrap(), "0.100".parse().unwrap());
    assert_eq!(o.actual_received().unwrap(), None);
    o.merge_fill(&fill(&o, Some(fee("BTC", "0.0001")))).unwrap();
    o.merge_fill(&fill(&o, Some(fee("BTC", "0.0001")))).unwrap();
    assert_eq!(o.gross_qty().unwrap(), "0.100".parse().unwrap());
    assert_eq!(
        o.actual_received().unwrap(),
        Some("0.0999".parse().unwrap())
    );
    assert_eq!(o.actual_quote().unwrap(), "92".parse().unwrap());
}

#[test]
fn raw_third_asset_fee_survives_json_after_order_is_done() {
    let mut o = order();
    o.merge_fill(&fill(&o, Some(fee("BNB", "0.0002")))).unwrap();
    o.status = PollingStatus::Filled;
    o.successor_prepared = true;
    let json = serde_json::to_string(&o).unwrap();
    let restored: PollingOrder = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, o);
    assert_eq!(
        restored.actual_received().unwrap(),
        Some("0.100".parse().unwrap())
    );
    assert!(json.contains("BNB"));
    assert!(json.contains("0.0002"));
}

#[test]
fn conflicting_foreign_or_excess_fills_are_rejected_without_mutation() {
    let mut o = order();
    let f = fill(&o, Some(fee("USDT", "0.02")));
    o.merge_fill(&f).unwrap();
    let original = o.clone();
    let mut conflicting = f.clone();
    conflicting.quote = "93".parse().unwrap();
    assert!(o.merge_fill(&conflicting).is_err());
    conflicting = f.clone();
    conflicting.fee = Some(fee("BTC", "0.0001"));
    assert!(o.merge_fill(&conflicting).is_err());
    conflicting = f.clone();
    conflicting.key.exchange_fill_id = "extra".into();
    assert!(o.merge_fill(&conflicting).is_err());
    conflicting = f;
    conflicting.key.client_order_id = "manual".into();
    assert!(o.merge_fill(&conflicting).is_err());
    assert_eq!(o, original);
}

#[test]
fn fee_above_source_is_rejected_and_pending_cancel_is_not_terminal() {
    let mut o = order();
    assert!(o.merge_fill(&fill(&o, Some(fee("BTC", "0.101")))).is_err());
    assert!(o.fills.is_empty());
    assert!(!PollingStatus::PendingCancel.is_terminal());
    assert!(PollingStatus::Canceled.is_terminal());
}

#[test]
fn persisted_sequence_never_restarts_and_fits_protocol_length() {
    let mut seq = OrderSequence {
        prefix: "my-grid-".into(),
        next: 1,
    };
    assert_eq!(seq.allocate().unwrap(), "my-grid-1");
    let mut restored: OrderSequence =
        serde_json::from_str(&serde_json::to_string(&seq).unwrap()).unwrap();
    assert_eq!(restored.allocate().unwrap(), "my-grid-2");
    assert_ne!(seq.allocate().unwrap(), restored.allocate().unwrap());
    let mut bad = OrderSequence {
        prefix: "x".repeat(36),
        next: u64::MAX,
    };
    assert!(bad.allocate().is_err());
    assert!(
        OrderSequence {
            prefix: "".into(),
            next: 1
        }
        .allocate()
        .is_err()
    );
    assert!(
        OrderSequence {
            prefix: "bad prefix".into(),
            next: 1
        }
        .allocate()
        .is_err()
    );
}

#[test]
fn new_receipt_round_trips_and_older_orders_without_receipt_remain_readable() {
    let mut o = order();
    o.last_receipt = Some(PollingReceipt::CancelConfirmed {
        filled_qty: "0.02".parse().unwrap(),
    });
    let json = serde_json::to_string(&o).unwrap();
    assert_eq!(serde_json::from_str::<PollingOrder>(&json).unwrap(), o);
    let mut value = serde_json::to_value(&o).unwrap();
    value.as_object_mut().unwrap().remove("last_receipt");
    let old: PollingOrder = serde_json::from_value(value).unwrap();
    assert_eq!(old.last_receipt, None);
    assert_eq!(old.key, o.key);
}
