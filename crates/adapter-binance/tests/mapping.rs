//! Task 2：纯映射与错误分类的 fixture 测试（无网络）。

use adapter_binance::error::ErrorClass;
use adapter_binance::mapping::classify_code_msg;
use adapter_binance::mapping::{
    client_order_id_valid, fee_asset, instrument_from_symbol, order_status,
    reject_reason_from_stream, symbol,
};
use grid_core::fees::FeeAsset;
use grid_core::model::ids::InstrumentId;
use grid_core::model::market::MarketKind;
use grid_core::model::state::OrderStatus;

fn btc() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}

#[test]
fn identifiers_are_mapped_both_ways() {
    assert_eq!(symbol(&btc()), "BTCUSDT");
    assert_eq!(instrument_from_symbol("btcusdt", &[btc()]), Some(btc()));
    assert_eq!(instrument_from_symbol("ETHUSDT", &[btc()]), None);
}

#[test]
fn client_order_id_is_conservatively_validated() {
    assert!(client_order_id_valid("buy-5-run-1-920-2"));
    assert!(client_order_id_valid("sell-replace-5-run-1-920-2"));
    assert!(!client_order_id_valid(""));
    assert!(!client_order_id_valid(&"x".repeat(37)));
    assert!(!client_order_id_valid("bad id"));
    assert!(!client_order_id_valid("bad&id"));
}

#[test]
fn order_status_table_is_exhaustive_and_does_not_guess() {
    let cases = [
        ("NEW", OrderStatus::Open),
        ("PENDING_NEW", OrderStatus::Open),
        ("PARTIALLY_FILLED", OrderStatus::PartiallyFilled),
        ("FILLED", OrderStatus::Filled),
        ("CANCELED", OrderStatus::Canceled),
        ("PENDING_CANCEL", OrderStatus::Open),
        ("EXPIRED", OrderStatus::Expired),
        ("EXPIRED_IN_MATCH", OrderStatus::Expired),
        ("REJECTED", OrderStatus::Rejected),
    ];
    for (raw, expected) in cases {
        assert_eq!(order_status(raw), Some(expected));
    }
    assert_eq!(order_status("UNKNOWN_FUTURE_STATUS"), None);
}

#[test]
fn fee_asset_is_reported_faithfully() {
    assert_eq!(fee_asset(Some("USDT"), &btc()), Some(FeeAsset::Quote));
    assert_eq!(fee_asset(Some("BTC"), &btc()), Some(FeeAsset::Base));
    assert_eq!(
        fee_asset(Some("BNB"), &btc()),
        Some(FeeAsset::Third("BNB".to_owned()))
    );
    assert_eq!(fee_asset(None, &btc()), None);
    assert_eq!(fee_asset(Some(""), &btc()), None);
}

#[test]
fn stream_reject_reasons_are_machine_readable() {
    assert_eq!(
        reject_reason_from_stream("WOULD_MATCH_IMMEDIATELY"),
        Some(adapter_binance::error::ErrorClass::MakerWouldTake)
    );
    assert_eq!(
        reject_reason_from_stream("INSUFFICIENT_BALANCES"),
        Some(adapter_binance::error::ErrorClass::InsufficientFunds)
    );
    assert_eq!(reject_reason_from_stream("NONE"), None);
}

#[test]
fn numeric_error_codes_are_classified_before_message_text() {
    assert_eq!(
        classify_code_msg(Some(-2013), "Order does not exist."),
        ErrorClass::NotFound
    );
    assert_eq!(
        classify_code_msg(Some(-2026), "Order was archived."),
        ErrorClass::NotFound
    );
    assert_eq!(
        classify_code_msg(Some(-1007), "Timeout waiting for response"),
        ErrorClass::OutcomeUnknown
    );
    assert_eq!(
        classify_code_msg(Some(-1021), "Timestamp outside recvWindow"),
        ErrorClass::Unavailable("timestamp outside recvWindow".to_owned())
    );
    assert_eq!(
        classify_code_msg(Some(-2015), "Invalid API-key"),
        ErrorClass::Unauthorized
    );
    assert_eq!(
        classify_code_msg(Some(-1003), "Too many requests"),
        ErrorClass::RateLimited { retry_after_ms: 0 }
    );
    assert_eq!(
        classify_code_msg(Some(-1111), "BAD_PRECISION"),
        ErrorClass::DefinitivelyRejected
    );
}

#[test]
fn matching_engine_rejects_use_only_documented_fixed_text() {
    assert_eq!(
        classify_code_msg(Some(-2010), "Order would immediately match and take."),
        ErrorClass::MakerWouldTake
    );
    assert_eq!(
        classify_code_msg(
            Some(-2010),
            "Account has insufficient balance for requested action."
        ),
        ErrorClass::InsufficientFunds
    );
    // 未知文本不猜原因，也不驱动交易重试。
    assert_eq!(
        classify_code_msg(Some(-2010), "Some new engine message"),
        ErrorClass::DefinitivelyRejected
    );
    assert_eq!(
        classify_code_msg(None, "request timed out"),
        ErrorClass::OutcomeUnknown
    );
}

#[test]
fn unstructured_connector_failures_are_unknown_and_do_not_echo_raw_details() {
    let class = classify_code_msg(
        None,
        "Failed to get response bytes: fake-key fake-secret signature=secret",
    );
    assert_eq!(class, ErrorClass::OutcomeUnknown);
    assert!(!format!("{class:?}").contains("fake-key"));
    let io_error = std::io::Error::other("connection closed: signature=secret");
    assert_eq!(
        adapter_binance::mapping::classify_anyhow(&io_error),
        ErrorClass::OutcomeUnknown
    );
}
