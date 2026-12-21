use grid_core::model::amount::{
    AmountError, AssetAmount, BaseQty, Price, QuoteAmount, SellRatio, align_price_up,
    align_qty_down,
};
use rust_decimal::Decimal;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

#[test]
fn decimal_addition_is_exact() {
    let a = Price::from_str("0.1").unwrap();
    let b = Price::from_str("0.2").unwrap();
    assert_eq!(a.checked_add(b).unwrap().to_string(), "0.3");
}

#[test]
fn construction_rules() {
    assert_eq!(
        Price::new(Decimal::ZERO),
        Err(AmountError::NonPositivePrice)
    );
    assert_eq!(Price::new(dec("-1")), Err(AmountError::NonPositivePrice));
    assert_eq!(Price::new(dec("1")).unwrap().to_string(), "1");

    assert_eq!(
        BaseQty::new(dec("-0.0001")),
        Err(AmountError::NegativeQuantity)
    );
    assert_eq!(BaseQty::new(Decimal::ZERO).unwrap().to_string(), "0");
    assert_eq!(
        QuoteAmount::new(dec("-1")),
        Err(AmountError::NegativeQuantity)
    );
    assert_eq!(
        AssetAmount::new(dec("-0.1")),
        Err(AmountError::NegativeQuantity)
    );
    assert_eq!(AssetAmount::new(Decimal::ZERO).unwrap().to_string(), "0");
}

#[test]
fn sell_ratio_bounds() {
    assert_eq!(
        SellRatio::new(Decimal::ZERO),
        Err(AmountError::RatioOutOfRange)
    );
    assert_eq!(SellRatio::new(dec("0.99")).unwrap().to_string(), "0.99");
    assert_eq!(SellRatio::new(Decimal::ONE).unwrap().to_string(), "1");
    assert_eq!(
        SellRatio::new(dec("-0.01")),
        Err(AmountError::RatioOutOfRange)
    );
    assert_eq!(
        SellRatio::new(dec("1.01")),
        Err(AmountError::RatioOutOfRange)
    );
}

#[test]
fn checked_ops_reject_division_by_zero_and_overflow() {
    let one = Price::new(Decimal::ONE).unwrap();
    assert_eq!(
        one.checked_div(Decimal::ZERO),
        Err(AmountError::InvalidDivisor)
    );
    assert_eq!(one.checked_div(dec("-1")), Err(AmountError::InvalidDivisor));

    let max = Price::new(Decimal::MAX).unwrap();
    assert_eq!(max.checked_add(one), Err(AmountError::Overflow));
}

#[test]
fn serde_uses_strings_and_rejects_numeric_tokens() {
    let price = Price::from_str("100.01").unwrap();
    assert_eq!(serde_json::to_string(&price).unwrap(), "\"100.01\"");
    assert_eq!(serde_json::from_str::<Price>("\"100.01\"").unwrap(), price);

    // JSON 数值 token 必须拒绝
    assert!(serde_json::from_str::<Price>("100.01").is_err());
    assert!(serde_json::from_str::<BaseQty>("1").is_err());
    assert!(serde_json::from_str::<SellRatio>("0.5").is_err());

    // 非法字符串也拒绝
    assert!(serde_json::from_str::<Price>("\"abc\"").is_err());
    assert_eq!(
        Price::from_str("abc"),
        Err(AmountError::InvalidDecimal("abc".to_owned()))
    );
}

#[test]
fn all_newtypes_serialize_as_strings() {
    assert_eq!(
        serde_json::to_string(&BaseQty::from_str("1.230").unwrap()).unwrap(),
        "\"1.230\""
    );
    assert_eq!(
        serde_json::to_string(&QuoteAmount::from_str("100").unwrap()).unwrap(),
        "\"100\""
    );
    assert_eq!(
        serde_json::to_string(&AssetAmount::from_str("0.001").unwrap()).unwrap(),
        "\"0.001\""
    );
    assert_eq!(
        serde_json::to_string(&SellRatio::new(dec("0.5")).unwrap()).unwrap(),
        "\"0.5\""
    );
}

#[test]
fn price_alignment_uses_step_not_decimal_places() {
    let tick = Price::from_str("0.05").unwrap();
    assert_eq!(
        align_price_up(Price::from_str("100.01").unwrap(), tick)
            .unwrap()
            .to_string(),
        "100.05"
    );
    // 小数位数比步长多，仍按步长对齐
    assert_eq!(
        align_price_up(Price::from_str("100.001").unwrap(), tick)
            .unwrap()
            .to_string(),
        "100.05"
    );
    // 已对齐时保持不变
    assert_eq!(
        align_price_up(Price::from_str("100.05").unwrap(), tick)
            .unwrap()
            .to_string(),
        "100.05"
    );
}

#[test]
fn quantity_alignment_floors_to_step() {
    let step = BaseQty::from_str("0.005").unwrap();
    assert_eq!(
        align_qty_down(BaseQty::from_str("1.234").unwrap(), step)
            .unwrap()
            .to_string(),
        "1.230"
    );
    assert_eq!(
        align_qty_down(BaseQty::from_str("1.239").unwrap(), step)
            .unwrap()
            .to_string(),
        "1.235"
    );
}

#[test]
fn zero_step_is_rejected() {
    let qty = BaseQty::from_str("1.2").unwrap();
    let zero_step = BaseQty::new(Decimal::ZERO).unwrap();
    assert_eq!(
        align_qty_down(qty, zero_step),
        Err(AmountError::InvalidDivisor)
    );
}
