mod support;

use grid_core::model::CoreError;
use grid_core::model::state::OrderStatus;
use support::*;

#[test]
fn fill_keys_are_scoped_by_instrument() {
    let a = fill_key("client-1", "fill-X", "BTC");
    let b = fill_key("client-1", "fill-X", "ETH");
    assert_ne!(a, b);
    assert_eq!(a, fill_key("client-1", "fill-X", "BTC"));
}

#[test]
fn duplicate_fill_is_counted_once() {
    let mut order = buy_order("1.0");
    let f = fill("client-1", "fill-X", "0.4", "396", "0.4");
    assert!(order.apply_fill(&f).unwrap());
    assert!(!order.apply_fill(&f).unwrap());
    assert_eq!(order.filled_qty.to_string(), "0.4");
    assert_eq!(order.filled_quote.to_string(), "396");
    assert_eq!(order.fee.to_string(), "0.4");
    assert_eq!(order.seen_fills.len(), 1);
}

#[test]
fn repeated_terminal_event_emits_no_new_action() {
    let mut order = buy_order("1.0");
    let key = order_key("grid-run-1-g10-buy-1");
    let first = order
        .apply_status(&status(key.clone(), OrderStatus::Filled, Some("1.0")))
        .unwrap();
    let second = order
        .apply_status(&status(key, OrderStatus::Filled, Some("1.0")))
        .unwrap();
    assert_eq!(first.len(), 1);
    assert!(second.is_empty());
    assert_eq!(order.terminal_actions.len(), 1);
}

#[test]
fn late_open_does_not_revive_terminal_order_but_missing_fill_can_be_recorded() {
    let mut order = buy_order("1.0");
    let key = order_key("grid-run-1-g10-buy-1");
    order
        .apply_status(&status(key.clone(), OrderStatus::Filled, Some("0.4")))
        .unwrap();
    // 晚到的旧 Open 不复活终结订单
    order
        .apply_status(&status(key, OrderStatus::Open, Some("0.4")))
        .unwrap();
    assert_eq!(order.status, OrderStatus::Filled);
    // 终结后遗漏的真实成交仍可补录
    let missing = fill("client-1", "fill-late", "0.1", "99", "0.1");
    assert!(order.apply_fill(&missing).unwrap());
    assert_eq!(order.filled_qty.to_string(), "0.5");
    assert_eq!(order.status, OrderStatus::Filled);
}

#[test]
fn unknown_and_similar_prefix_orders_are_not_claimed() {
    let mut order = buy_order("1.0");
    assert!(order.key.matches(&order_key("grid-run-1-g10-buy-1")));
    // 相似前缀不能认领
    assert!(!order.key.matches(&order_key("grid-run-1-g10-buy-1-extra")));
    assert!(!order.key.matches(&order_key("grid-run-1-g10-buy")));
    // 陌生订单不能认领
    assert!(!order.key.matches(&order_key("manual-order-77")));
    let foreign = status(
        order_key("manual-order-77"),
        OrderStatus::Filled,
        Some("1.0"),
    );
    assert!(matches!(
        order.apply_status(&foreign),
        Err(CoreError::AssetAnomaly(_))
    ));
}

#[test]
fn regressing_cumulative_value_does_not_override_confirmed() {
    let mut order = buy_order("1.0");
    let key = order_key("grid-run-1-g10-buy-1");
    order
        .apply_fill(&fill("client-1", "fill-X", "0.6", "594", "0.6"))
        .unwrap();
    // 观察方报告的累计值倒退时，不覆盖本地已确认值
    order
        .apply_status(&status(key, OrderStatus::PartiallyFilled, Some("0.3")))
        .unwrap();
    assert_eq!(order.filled_qty.to_string(), "0.6");
}

#[test]
fn fill_beyond_planned_quantity_is_asset_anomaly() {
    let mut order = buy_order("1.0");
    let f = fill("client-1", "fill-too-big", "1.1", "1089", "1.1");
    assert!(matches!(
        order.apply_fill(&f),
        Err(CoreError::AssetAnomaly(_))
    ));
    assert_eq!(order.filled_qty.to_string(), "0");
    assert!(order.seen_fills.is_empty());
}
