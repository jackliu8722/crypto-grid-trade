use grid_core::fees::{ConversionLeg, FeeAsset, FeeEstimate, FeeWait, value_third_fee};
use grid_core::model::CoreError;
use grid_core::model::amount::{BaseQty, Price, QuoteAmount, RetentionRatio};
use grid_core::model::ids::TimestampMillis;
use grid_core::model::order::OrderSide;
use grid_core::settlement::{
    FillAllocator, SellEstimateInput, SliceInput, SliceOutcome, estimate_sell, settle_slice,
};
use rust_decimal::Decimal;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn qty(s: &str) -> BaseQty {
    BaseQty::new(dec(s)).unwrap()
}

fn amt(s: &str) -> QuoteAmount {
    QuoteAmount::new(dec(s)).unwrap()
}

fn px(s: &str) -> Price {
    Price::new(dec(s)).unwrap()
}

fn ratio(s: &str) -> RetentionRatio {
    RetentionRatio::new(dec(s)).unwrap()
}

/// 费用三元组：(基础币费 b, 计价币费 u, 第三币费计价币估值 v)。
fn slice(q: &str, c: &str, s: &str, fees: (&str, &str, &str), p: &str, a: &str) -> SliceInput {
    SliceInput {
        source_qty: qty(q),
        cost: amt(c),
        sell_qty: qty(s),
        base_fee: qty(fees.0),
        quote_fee: amt(fees.1),
        third_fee_quote: amt(fees.2),
        price: px(p),
        retention: ratio(a),
    }
}

fn estimate(q: &str, c: &str, p: &str, a: &str, f: &str, step: Option<&str>) -> SellEstimateInput {
    SellEstimateInput {
        source_qty: qty(q),
        cost: amt(c),
        price: px(p),
        retention: ratio(a),
        quote_fee_rate: dec(f),
        qty_step: step.map(qty),
    }
}

/// 独立资产等式：不复制求解函数，只核对守恒与会计恒等式。
fn assert_conservation(i: &SliceInput, o: &SliceOutcome) {
    let q = i.source_qty.get();
    let c = i.cost.get();
    let s = i.sell_qty.get();
    let b = i.base_fee.get();
    let u = i.quote_fee.get();
    let v = i.third_fee_quote.get();
    let p = i.price.get();
    let r = o.retained.get();

    assert_eq!(
        q,
        s + b + r + o.remaining_qty.get(),
        "quantity conservation"
    );
    assert_eq!(
        c,
        o.used_cost.get() + o.remaining_cost.get(),
        "cost conservation"
    );

    let k = c / q;
    let e = p * s - u - v + p * r - k * (s + b + r);
    assert_eq!(o.net_surplus.get(), e, "net surplus identity");

    // 已结算留币不能再进入待售来源
    assert_eq!(o.remaining_qty.get(), q - s - b - r);

    // 未被 clamp 且比例非零时，p*r = a*E；Decimal 为 28 位定点，除法尾差以内部精度为界。
    if o.bias == Decimal::ZERO && i.retention.get() > Decimal::ZERO && r > Decimal::ZERO {
        let lhs = p * r;
        let rhs = i.retention.get() * e;
        let tolerance = dec("0.000000000000000000000001");
        assert!(
            (lhs - rhs).abs() <= tolerance,
            "p*r = a*E within decimal precision: {lhs} vs {rhs}"
        );
    }
}

#[test]
fn no_fee_precise_samples() {
    let cases = [
        ("0", "1", "0", "1250"),
        ("0.5", "0.9", "0.1", "1125"),
        ("1", "0.8", "0.2", "1000"),
    ];
    for (a, expected_s, expected_r, proceeds) in cases {
        let est = estimate_sell(&estimate("1", "1000", "1250", a, "0", None)).unwrap();
        assert_eq!(est.ideal_sell, dec(expected_s), "S for a={a}");
        assert_eq!(est.planned_sell.get(), dec(expected_s));
        assert_eq!(est.planned_retained.get(), dec(expected_r));
        assert_eq!(est.estimated_net.get(), dec("250"));
        assert_eq!(px("1250").get() * est.planned_sell.get(), dec(proceeds));
        assert_eq!(
            px("1250").get() * est.planned_retained.get(),
            ratio(a).get() * est.estimated_net.get()
        );
    }
}

#[test]
fn user_1010_sample_exposes_quantization_bias() {
    let est = estimate_sell(&estimate("1", "1000", "1010", "1", "0", Some("0.00000001"))).unwrap();
    assert!(est.ideal_sell > dec("0.990099") && est.ideal_sell < dec("0.9901"));
    assert!(
        est.planned_sell.get() <= qty("1").get(),
        "must not oversell the source"
    );
    assert_eq!(
        est.planned_retained.get(),
        qty("1").get() - est.planned_sell.get()
    );
    assert_eq!(
        est.quantization_bias,
        (est.ideal_sell - est.planned_sell.get()).abs()
    );
    assert!(est.quantization_bias >= Decimal::ZERO);
    let proceeds = px("1010").get() * est.planned_sell.get();
    assert!(
        (proceeds - dec("1000")).abs() < dec("0.001"),
        "recovery bias is recorded, not claimed exact"
    );
}

#[test]
fn quote_fee_sample_quantizes_without_exact_recovery_claim() {
    let est = estimate_sell(&estimate(
        "1",
        "1000",
        "1250",
        "1",
        "0.001",
        Some("0.00000001"),
    ))
    .unwrap();
    let ideal = dec("1000") / dec("1248.75");
    assert!((est.ideal_sell - ideal).abs() < dec("0.0000000000000000000000001"));
    assert!(
        est.planned_sell.get() <= qty("1").get(),
        "must not oversell the source"
    );
    assert_eq!(
        est.fee_reserve.get(),
        px("1250").get() * est.planned_sell.get() * dec("0.001")
    );
    let net = px("1250").get() * est.planned_sell.get() * (Decimal::ONE - dec("0.001"));
    assert!(
        (net - dec("1000")).abs() < dec("0.001"),
        "quantized recovery has a recorded bias"
    );
}

#[test]
fn legal_step_selection_is_nearest_and_never_oversells() {
    // ideal S = 0.9；step=0.25 时候选 0.75 / 1.0，取更接近 0.9 且不超卖的 1.0
    let near = estimate_sell(&estimate("1", "1000", "1250", "0.5", "0", Some("0.25"))).unwrap();
    assert_eq!(near.ideal_sell, dec("0.9"));
    assert_eq!(near.planned_sell.get(), dec("1"));
    assert!(near.planned_sell.get() <= qty("1").get());

    // step=0.4 时下一合法步长 1.2 超过来源，被排除，只能取 0.8
    let clamped = estimate_sell(&estimate("1", "1000", "1250", "0.5", "0", Some("0.4"))).unwrap();
    assert_eq!(clamped.planned_sell.get(), dec("0.8"));
    assert_eq!(clamped.quantization_bias, dec("0.1"));
}

#[test]
fn complete_fee_table_conserves_assets() {
    // 买入费体现为 (净到账 q, 成本 c)：基础币扣费 / 计价币扣费 / 第三币扣费估值
    let buys = [("0.999", "1000"), ("1", "1001"), ("1", "1001")];
    // 卖出费体现为 (基础币费 b, 计价币费 u, 第三币费计价币估值 v)
    let sells = [("0.001", "0", "0"), ("0", "1.25", "0"), ("0", "0", "1.25")];
    for (q, c) in buys {
        for (b, u, v) in sells {
            for a in ["0", "0.5", "1"] {
                let s = (dec(q) - dec(b)) * dec("0.8");
                let input = slice(q, c, &s.to_string(), (b, u, v), "1250", a);
                let out = settle_slice(&input).unwrap();
                assert_conservation(&input, &out);
            }
        }
    }
}

#[test]
fn partial_fill_then_reprice_only_recomputes_remaining() {
    let mut alloc = FillAllocator::new(qty("1"), amt("1000"), qty("0.8")).unwrap();

    let first = alloc.take(qty("0.3"), false).unwrap();
    assert_eq!(first.source_qty.get(), dec("0.375"));
    assert_eq!(first.cost.get(), dec("375"));
    assert_eq!(first.sell_qty.get(), dec("0.3"));

    let in1 = SliceInput {
        source_qty: first.source_qty,
        cost: first.cost,
        sell_qty: first.sell_qty,
        base_fee: qty("0"),
        quote_fee: amt("0"),
        third_fee_quote: amt("0"),
        price: px("1250"),
        retention: ratio("0.5"),
    };
    let out1 = settle_slice(&in1).unwrap();
    assert_conservation(&in1, &out1);

    // 纯函数：重复旧成交或补算估值不改变已结算结果
    assert_eq!(settle_slice(&in1).unwrap(), out1);

    // 最后一笔只吸收算术尾差
    let last = alloc.take(qty("0.5"), true).unwrap();
    assert_eq!(last.source_qty.get(), dec("0.625"));
    assert_eq!(last.cost.get(), dec("625"));

    // 新单按低价重估，只承接剩余来源与成本，不沿用旧价卖量
    let reprice = estimate_sell(&SellEstimateInput {
        source_qty: out1.remaining_qty,
        cost: out1.remaining_cost,
        price: px("1100"),
        retention: ratio("0.5"),
        quote_fee_rate: dec("0"),
        qty_step: None,
    })
    .unwrap();
    assert!(reprice.planned_sell.get() > Decimal::ZERO);
    assert!(reprice.planned_sell.get() <= out1.remaining_qty.get());
    assert_ne!(reprice.ideal_sell, dec("0.3"));
    assert_ne!(reprice.ideal_sell, dec("0.5"));
}

#[test]
fn boundary_cases() {
    // 非正 q/c 属于资产异常
    assert!(matches!(
        settle_slice(&slice("0", "1000", "0.5", ("0", "0", "0"), "1250", "0.5")),
        Err(CoreError::AssetAnomaly(_))
    ));
    assert!(matches!(
        settle_slice(&slice("1", "0", "0.5", ("0", "0", "0"), "1250", "0.5")),
        Err(CoreError::AssetAnomaly(_))
    ));
    // 卖量 + 基础币费超过来源 → h < 0
    assert!(matches!(
        settle_slice(&slice(
            "1",
            "1000",
            "0.95",
            ("0.1", "0", "0"),
            "1250",
            "0.5"
        )),
        Err(CoreError::AssetAnomaly(_))
    ));
    // 实际费上涨导致净盈余不正 → 留币为零、记录损益
    let loss = settle_slice(&slice("1", "1000", "0.8", ("0", "900", "0"), "1250", "1")).unwrap();
    assert_eq!(loss.retained.get(), Decimal::ZERO);
    assert!(loss.net_surplus.get() < Decimal::ZERO);
    assert_conservation(
        &slice("1", "1000", "0.8", ("0", "900", "0"), "1250", "1"),
        &loss,
    );
    // 不能合法下单的残余仍占格，不能转成利润
    let residual = settle_slice(&slice("1", "1000", "0.8", ("0", "0", "0"), "1250", "0")).unwrap();
    assert_eq!(residual.retained.get(), Decimal::ZERO);
    assert!(residual.remaining_qty.get() > Decimal::ZERO);
    // 下单估算不超卖：亏损格被拒绝，不悄悄截断
    assert!(matches!(
        estimate_sell(&estimate("1", "2000", "1250", "0.5", "0", None)),
        Err(CoreError::AssetAnomaly(_))
    ));
}

#[test]
fn third_asset_valuation_prefers_direct_path_and_rejects_cycles() {
    let direct = vec![ConversionLeg {
        from_asset: "BNB".into(),
        to_asset: "USDT".into(),
        price: px("600"),
    }];
    let multi = vec![
        ConversionLeg {
            from_asset: "BNB".into(),
            to_asset: "BTC".into(),
            price: px("0.01"),
        },
        ConversionLeg {
            from_asset: "BTC".into(),
            to_asset: "USDT".into(),
            price: px("60000"),
        },
    ];
    let cyclic = vec![
        ConversionLeg {
            from_asset: "BNB".into(),
            to_asset: "BTC".into(),
            price: px("0.01"),
        },
        ConversionLeg {
            from_asset: "BTC".into(),
            to_asset: "BNB".into(),
            price: px("100"),
        },
    ];
    // 候选含多跳与直接路径，应优先直接路径
    let (value, path) =
        value_third_fee(dec("0.01"), &[multi, direct.clone()], "BNB", "USDT").unwrap();
    assert_eq!(value.get(), dec("6"));
    assert_eq!(path, vec!["BNB".to_owned(), "USDT".to_owned()]);
    // 环路 → 路径不可估值
    assert_eq!(
        value_third_fee(dec("0.01"), &[cyclic], "BNB", "USDT"),
        Err(FeeWait::ValuationPathMissing)
    );
    // 终点不是计价币 → 路径不可估值
    assert_eq!(
        value_third_fee(dec("0.01"), &[direct], "BNB", "BTC"),
        Err(FeeWait::ValuationPathMissing)
    );
}

#[test]
fn fee_readiness_returns_stable_wait_reasons() {
    use grid_core::fees::{ActualFee, check_fee_readiness};

    let est = FeeEstimate {
        side: OrderSide::Sell,
        asset: FeeAsset::Quote,
        conservative_rate: dec("0.001"),
        valid_until: TimestampMillis(100),
    };
    let quote_fee = ActualFee {
        asset: FeeAsset::Quote,
        amount: dec("1"),
        valuation: None,
        recovered: false,
    };
    let third_fee = ActualFee {
        asset: FeeAsset::Third("BNB".into()),
        amount: dec("0.01"),
        valuation: None,
        recovered: false,
    };
    assert!(!est.is_expired(TimestampMillis(100)));
    assert!(est.is_expired(TimestampMillis(101)));

    assert_eq!(
        check_fee_readiness(None, Some(&quote_fee), TimestampMillis(50)),
        Err(FeeWait::EstimateMissing)
    );
    assert_eq!(
        check_fee_readiness(Some(&est), None, TimestampMillis(50)),
        Err(FeeWait::ActualFeeMissing)
    );
    assert_eq!(
        check_fee_readiness(Some(&est), Some(&quote_fee), TimestampMillis(101)),
        Err(FeeWait::EstimateExpired)
    );
    assert_eq!(
        check_fee_readiness(Some(&est), Some(&third_fee), TimestampMillis(50)),
        Err(FeeWait::ValuationPathMissing)
    );
    assert_eq!(
        check_fee_readiness(Some(&est), Some(&quote_fee), TimestampMillis(50)),
        Ok(())
    );
}
