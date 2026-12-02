//! Task 2：exchangeInfo 规则映射与本地动态校验（纯函数，无网络）。

use adapter_binance::models::SymbolInfo;
use adapter_binance::rules::{rules_from_symbol, validate_with_rules};
use exchange_api::{OrderDraft, ValidationReason, ValidationResult};
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::ids::{InstrumentId, TimestampMillis};
use grid_core::model::market::{BookSnapshot, MarketKind};
use grid_core::model::order::OrderSide;
use serde_json::json;

fn btc() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}

fn symbol_info(value: serde_json::Value) -> SymbolInfo {
    serde_json::from_value(value).unwrap()
}

fn exchange_info() -> SymbolInfo {
    symbol_info(json!({
        "symbol": "BTCUSDT",
        "status": "TRADING",
        "baseAsset": "BTC",
        "quoteAsset": "USDT",
        "orderTypes": ["LIMIT", "LIMIT_MAKER"],
        "permissions": ["SPOT"],
        "filters": [
            {"filterType":"PRICE_FILTER","minPrice":"0.01000000","maxPrice":"1000000.00000000","tickSize":"0.01000000"},
            {"filterType":"LOT_SIZE","minQty":"0.00100000","maxQty":"1000.00000000","stepSize":"0.00100000"},
            {"filterType":"NOTIONAL","minNotional":"10.00000000","maxNotional":"1000000.00000000","applyMinToMarket":false,"applyMaxToMarket":false}
        ]
    }))
}

fn draft(price: &str, qty: &str, side: OrderSide) -> OrderDraft {
    OrderDraft {
        instrument: btc(),
        side,
        price: price.parse::<Price>().unwrap(),
        qty: qty.parse::<BaseQty>().unwrap(),
    }
}

#[test]
fn exchange_info_filters_map_to_domain_rules() {
    let rules = rules_from_symbol(&exchange_info(), &btc()).unwrap();
    assert_eq!(rules.price_tick, "0.01".parse::<Price>().unwrap());
    assert_eq!(rules.qty_step, "0.001".parse::<BaseQty>().unwrap());
    assert_eq!(rules.min_qty, "0.001".parse::<BaseQty>().unwrap());
    assert_eq!(rules.max_qty, "1000".parse::<BaseQty>().unwrap());
    assert_eq!(rules.min_quote_amount, "10".parse::<QuoteAmount>().unwrap());
    assert_eq!(
        rules.max_quote_amount,
        "1000000".parse::<QuoteAmount>().unwrap()
    );
}

#[test]
fn unsupported_symbols_are_rejected_before_startup() {
    let mut info = exchange_info();
    info.status = "HALT".to_owned();
    assert!(rules_from_symbol(&info, &btc()).is_err());
    let mut info = exchange_info();
    info.order_types = vec!["LIMIT".to_owned()];
    assert!(rules_from_symbol(&info, &btc()).is_err());
    let mut info = exchange_info();
    info.permissions = vec!["MARGIN".to_owned()];
    assert!(rules_from_symbol(&info, &btc()).is_err());
    let mut info = exchange_info();
    info.filters.retain(|f| f.filter_type != "PRICE_FILTER");
    assert!(rules_from_symbol(&info, &btc()).is_err());
    let mut info = exchange_info();
    for f in &mut info.filters {
        if f.filter_type == "PRICE_FILTER" {
            f.values.insert("tickSize".to_owned(), json!("0"));
        }
    }
    assert!(rules_from_symbol(&info, &btc()).is_err());
}

#[test]
fn local_validation_checks_steps_bounds_and_notional() {
    let rules = rules_from_symbol(&exchange_info(), &btc()).unwrap();
    assert_eq!(
        validate_with_rules(&rules, &draft("920.00", "0.100", OrderSide::Buy), None),
        ValidationResult::Allowed
    );
    assert_eq!(
        validate_with_rules(&rules, &draft("920.005", "0.100", OrderSide::Buy), None),
        ValidationResult::Rejected(ValidationReason::PriceStep)
    );
    assert_eq!(
        validate_with_rules(&rules, &draft("920.00", "0.1005", OrderSide::Buy), None),
        ValidationResult::Rejected(ValidationReason::QtyStep)
    );
    assert_eq!(
        validate_with_rules(&rules, &draft("1.00", "0.100", OrderSide::Buy), None),
        ValidationResult::Rejected(ValidationReason::BelowMinimum)
    );
    assert_eq!(
        validate_with_rules(&rules, &draft("1000000.00", "1000", OrderSide::Buy), None),
        ValidationResult::Rejected(ValidationReason::AboveMaximum)
    );
}

#[test]
fn local_maker_precheck_is_advisory_and_uses_received_book() {
    let rules = rules_from_symbol(&exchange_info(), &btc()).unwrap();
    let book = BookSnapshot {
        instrument: btc(),
        best_bid: "919".parse().unwrap(),
        best_ask: "921".parse().unwrap(),
        received_at: TimestampMillis(1_000),
    };
    assert_eq!(
        validate_with_rules(
            &rules,
            &draft("921.00", "0.100", OrderSide::Buy),
            Some(&book)
        ),
        ValidationResult::Rejected(ValidationReason::MakerWouldTake),
        "buy at or above best ask would cross"
    );
    assert_eq!(
        validate_with_rules(
            &rules,
            &draft("919.00", "0.100", OrderSide::Sell),
            Some(&book)
        ),
        ValidationResult::Rejected(ValidationReason::MakerWouldTake),
        "sell at or below best bid would cross"
    );
    assert_eq!(
        validate_with_rules(
            &rules,
            &draft("920.00", "0.100", OrderSide::Buy),
            Some(&book)
        ),
        ValidationResult::Allowed
    );
}
