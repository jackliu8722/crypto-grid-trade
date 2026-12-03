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
        "isSpotTradingAllowed": true,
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

#[test]
fn modern_permission_sets_enable_spot_without_legacy_permissions() {
    let mut value = serde_json::to_value(json!({})).unwrap();
    // Use the official current response shape rather than the deprecated list.
    value["symbol"] = json!("BTCUSDT");
    value["status"] = json!("TRADING");
    value["baseAsset"] = json!("BTC");
    value["quoteAsset"] = json!("USDT");
    value["orderTypes"] = json!(["LIMIT_MAKER"]);
    value["permissions"] = json!([]);
    value["permissionSets"] = json!([["SPOT"]]);
    value["isSpotTradingAllowed"] = json!(true);
    let mut info = symbol_info(value);
    info.filters = exchange_info().filters;
    assert!(rules_from_symbol(&info, &btc()).is_ok());
}

#[test]
fn symbol_identity_and_spot_market_must_match_requested_instrument() {
    let info = exchange_info();
    assert!(rules_from_symbol(&info, &InstrumentId::new("ETH", "USDT", MarketKind::Spot)).is_err());
    assert!(
        rules_from_symbol(
            &info,
            &InstrumentId::new("BTC", "USDT", MarketKind::Perpetual)
        )
        .is_err()
    );
}

#[test]
fn unknown_required_filters_and_disabled_quantity_rules_are_unsupported() {
    let mut info = exchange_info();
    info.filters
        .push(serde_json::from_value(json!({"filterType":"FUTURE_RULE", "limit":"1"})).unwrap());
    assert!(rules_from_symbol(&info, &btc()).is_err());
    for key in ["minQty", "maxQty", "stepSize"] {
        let mut info = exchange_info();
        info.filters
            .iter_mut()
            .find(|f| f.filter_type == "LOT_SIZE")
            .unwrap()
            .values
            .insert(key.into(), json!("0"));
        assert!(
            rules_from_symbol(&info, &btc()).is_err(),
            "disabled {key} cannot be represented"
        );
    }
}

#[test]
fn explicit_disabled_spot_permission_is_not_overridden_by_legacy_permissions() {
    let mut value = json!({"symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT","orderTypes":["LIMIT_MAKER"],"permissions":["SPOT"],"isSpotTradingAllowed":false});
    value["permissionSets"] = json!([["SPOT"]]);
    let mut info = symbol_info(value);
    info.filters = exchange_info().filters;
    assert!(rules_from_symbol(&info, &btc()).is_err());
}

#[test]
fn known_dynamic_filters_remain_exchange_enforced_but_malformed_rules_are_rejected() {
    let mut info = exchange_info();
    for value in [
        json!({"filterType":"PERCENT_PRICE","multiplierUp":"1.2","multiplierDown":"0.8","avgPriceMins":5}),
        json!({"filterType":"PERCENT_PRICE_BY_SIDE","bidMultiplierUp":"1.2","bidMultiplierDown":"0.8","askMultiplierUp":"1.2","askMultiplierDown":"0.8","avgPriceMins":5}),
        json!({"filterType":"MAX_NUM_ORDERS","maxNumOrders":200}),
        json!({"filterType":"MAX_POSITION","maxPosition":"100"}),
    ] {
        info.filters.push(serde_json::from_value(value).unwrap());
    }
    assert!(rules_from_symbol(&info, &btc()).is_ok());
    info.filters
        .last_mut()
        .unwrap()
        .values
        .insert("maxPosition".into(), json!("-1"));
    assert!(rules_from_symbol(&info, &btc()).is_err());
}

#[test]
fn both_notional_filters_apply_and_zero_or_inverted_ranges_are_unsupported() {
    let mut info = exchange_info();
    info.filters.push(
        serde_json::from_value(json!({"filterType":"MIN_NOTIONAL","minNotional":"20"})).unwrap(),
    );
    assert_eq!(
        rules_from_symbol(&info, &btc()).unwrap().min_quote_amount,
        "20".parse().unwrap()
    );
    for (key, value) in [("minNotional", "0"), ("maxNotional", "1")] {
        let mut info = exchange_info();
        info.filters
            .iter_mut()
            .find(|f| f.filter_type == "NOTIONAL")
            .unwrap()
            .values
            .insert(key.into(), json!(value));
        assert!(rules_from_symbol(&info, &btc()).is_err());
    }
}

#[test]
fn disabled_price_bounds_are_explicit_and_notional_maximum_must_be_present() {
    let mut info = exchange_info();
    let filter = info
        .filters
        .iter_mut()
        .find(|f| f.filter_type == "PRICE_FILTER")
        .unwrap();
    filter.values.insert("minPrice".into(), json!("0"));
    filter.values.insert("maxPrice".into(), json!("0"));
    let rules = rules_from_symbol(&info, &btc()).unwrap();
    assert_eq!(rules.min_price, None);
    assert_eq!(rules.max_price, None);
    let mut info = exchange_info();
    info.filters
        .iter_mut()
        .find(|f| f.filter_type == "NOTIONAL")
        .unwrap()
        .values
        .remove("maxNotional");
    assert!(rules_from_symbol(&info, &btc()).is_err());
}

#[test]
fn exchange_filter_numbers_cannot_be_silently_rounded() {
    for (filter_type, key) in [
        ("PRICE_FILTER", "minPrice"),
        ("PRICE_FILTER", "maxPrice"),
        ("PRICE_FILTER", "tickSize"),
        ("LOT_SIZE", "minQty"),
        ("LOT_SIZE", "maxQty"),
        ("LOT_SIZE", "stepSize"),
        ("NOTIONAL", "minNotional"),
        ("NOTIONAL", "maxNotional"),
    ] {
        let mut info = exchange_info();
        let filter = info
            .filters
            .iter_mut()
            .find(|filter| filter.filter_type == filter_type)
            .unwrap();
        let original = filter.values[key].as_str().unwrap();
        let excessive = format!("{original}00000000000000000000000000001");
        filter.values.insert(key.into(), json!(excessive));
        assert!(
            matches!(
                rules_from_symbol(&info, &btc()),
                Err(exchange_api::AdapterError::Unsupported)
            ),
            "{filter_type}.{key}"
        );
    }
    let mut info = exchange_info();
    info.filters.push(serde_json::from_value(json!({"filterType":"PERCENT_PRICE","multiplierUp":"1.00000000000000000000000000001","multiplierDown":"0.8","avgPriceMins":5})).unwrap());
    assert!(matches!(
        rules_from_symbol(&info, &btc()),
        Err(exchange_api::AdapterError::Unsupported)
    ));
}
