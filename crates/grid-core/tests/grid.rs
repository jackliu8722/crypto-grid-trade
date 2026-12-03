use grid_core::fees::{FeeAsset, FeeEstimate, FeeWait};
use grid_core::grid::{
    BuySelection, GridMode, GridParams, StaticCheckInput, StaticVerdict, check_static_profit,
    generate_grid, select_initial_buys,
};
use grid_core::model::CoreError;
use grid_core::model::amount::{BaseQty, Price, QuoteAmount, RetentionRatio};
use grid_core::model::ids::{InstrumentId, TimestampMillis};
use grid_core::model::market::{BookSnapshot, InstrumentRules, MarketKind};
use grid_core::model::order::OrderSide;
use rust_decimal::Decimal;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn px(s: &str) -> Price {
    Price::new(dec(s)).unwrap()
}

fn qty(s: &str) -> BaseQty {
    BaseQty::new(dec(s)).unwrap()
}

fn amt(s: &str) -> QuoteAmount {
    QuoteAmount::new(dec(s)).unwrap()
}

fn ratio(s: &str) -> RetentionRatio {
    RetentionRatio::new(dec(s)).unwrap()
}

fn rules(tick: &str) -> InstrumentRules {
    InstrumentRules {
        min_price: None,
        max_price: None,
        price_tick: px(tick),
        qty_step: qty("0.001"),
        min_qty: qty("0.001"),
        max_qty: qty("1000"),
        min_quote_amount: amt("1"),
        max_quote_amount: amt("1000000"),
    }
}

fn book(bid: &str) -> BookSnapshot {
    BookSnapshot {
        instrument: InstrumentId::new("BTC", "USDT", MarketKind::Spot),
        best_bid: px(bid),
        best_ask: px(bid),
        received_at: TimestampMillis(1000),
    }
}

fn arithmetic_params() -> GridParams {
    GridParams {
        mode: GridMode::Arithmetic,
        lower: px("900"),
        upper: px("1100"),
        grid_count: 20,
    }
}

fn fee(rate: &str) -> FeeEstimate {
    FeeEstimate {
        side: OrderSide::Sell,
        asset: FeeAsset::Quote,
        conservative_rate: dec(rate),
        valid_until: TimestampMillis(2000),
    }
}

#[test]
fn arithmetic_grid_and_initial_buy_selection() {
    let r = rules("1");
    let def = generate_grid(&arithmetic_params(), &r).unwrap();
    assert_eq!(def.prices.len(), 21);
    assert_eq!(def.prices[0], px("900"));
    assert_eq!(def.prices[10], px("1000"));
    assert_eq!(def.prices[20], px("1100"));

    // 买一 1000，目标 3 笔：严格低于买一的最近空闲买点
    let sel = select_initial_buys(&def, &book("1000"), 3).unwrap();
    assert_eq!(sel.prices, vec![px("990"), px("980"), px("970")]);
    assert_eq!(sel.gap, 0);
    assert!(sel.in_range);

    // 买一在边界：区间内判断成立，但没有严格低于它的买点
    let at_lower = select_initial_buys(&def, &book("900"), 3).unwrap();
    assert!(at_lower.in_range);
    assert!(at_lower.prices.is_empty());
    assert_eq!(at_lower.gap, 3);

    // 区间外禁止新增买入
    for bid in ["899", "1101"] {
        let out = select_initial_buys(&def, &book(bid), 3).unwrap();
        assert!(!out.in_range, "bid {bid} must be out of range");
        assert!(out.prices.is_empty());
    }

    // 候选不足时只挂可用数量并显示缺口
    let partial = select_initial_buys(&def, &book("1000"), 25).unwrap();
    assert_eq!(partial.prices.len(), 10);
    assert_eq!(partial.gap, 15);
    assert!(partial.in_range);
}

#[test]
fn geometric_grid_and_rejections() {
    let r = rules("0.01");
    let def = generate_grid(
        &GridParams {
            mode: GridMode::Geometric,
            lower: px("100"),
            upper: px("121"),
            grid_count: 2,
        },
        &r,
    )
    .unwrap();
    assert_eq!(def.prices, vec![px("100"), px("110"), px("121")]);
    // 端点直接取 L/U，不由累乘漂移
    assert_eq!(def.prices[0], px("100"));
    assert_eq!(def.prices[2], px("121"));

    // tick 过大导致内部点对齐后越界 → 拒绝
    let coarse = rules("100");
    assert!(
        generate_grid(
            &GridParams {
                mode: GridMode::Geometric,
                lower: px("100"),
                upper: px("121"),
                grid_count: 2,
            },
            &coarse,
        )
        .is_err()
    );

    // 非法边界 / 区间数 → 拒绝
    assert!(
        generate_grid(
            &GridParams {
                mode: GridMode::Arithmetic,
                lower: px("100"),
                upper: px("50"),
                grid_count: 10,
            },
            &r,
        )
        .is_err()
    );
    assert!(
        generate_grid(
            &GridParams {
                mode: GridMode::Arithmetic,
                lower: px("100"),
                upper: px("100"),
                grid_count: 10,
            },
            &r,
        )
        .is_err()
    );
    assert!(
        generate_grid(
            &GridParams {
                mode: GridMode::Arithmetic,
                lower: px("100"),
                upper: px("200"),
                grid_count: 0,
            },
            &r,
        )
        .is_err()
    );

    // 极小 tick 使 checked 运算溢出 / 根不可在 tick 边界确认 → 拒绝
    let tiny = rules("0.000000000000000000000000001");
    assert!(
        generate_grid(
            &GridParams {
                mode: GridMode::Geometric,
                lower: px("100"),
                upper: px("121"),
                grid_count: 3,
            },
            &tiny,
        )
        .is_err()
    );
}

#[test]
fn startup_static_profit_check() {
    let r = rules("1");
    let def = generate_grid(&arithmetic_params(), &r).unwrap();
    let normal = fee("0.001");

    let verdict = check_static_profit(&StaticCheckInput {
        grid: &def,
        rules: &r,
        grid_quote_amount: amt("1000"),
        retention: ratio("0.5"),
        fee_estimate: Some(&normal),
        now: TimestampMillis(1000),
    })
    .unwrap();
    match verdict {
        StaticVerdict::Ready { per_grid } => {
            assert_eq!(per_grid.len(), 20);
            assert_eq!(per_grid[0].buy_price, px("900"));
            assert_eq!(per_grid[0].sell_price, px("910"));
            // 买量 = floor_to_step(100/900) = 0.111
            assert_eq!(per_grid[0].buy_qty.get(), dec("1.111"));
            assert!(
                per_grid
                    .iter()
                    .all(|g| g.estimated_net.get() > Decimal::ZERO)
            );
        }
        StaticVerdict::Wait(_) => panic!("fee estimate is ready, must not wait"),
    }

    // 费用未知 → 等待远端依赖，不能当成零费率
    let missing = check_static_profit(&StaticCheckInput {
        grid: &def,
        rules: &r,
        grid_quote_amount: amt("1000"),
        retention: ratio("0.5"),
        fee_estimate: None,
        now: TimestampMillis(1000),
    })
    .unwrap();
    assert!(matches!(
        missing,
        StaticVerdict::Wait(FeeWait::EstimateMissing)
    ));

    // 过期估算同样等待
    let expired = check_static_profit(&StaticCheckInput {
        grid: &def,
        rules: &r,
        grid_quote_amount: amt("1000"),
        retention: ratio("0.5"),
        fee_estimate: Some(&normal),
        now: TimestampMillis(2001),
    })
    .unwrap();
    assert!(matches!(
        expired,
        StaticVerdict::Wait(FeeWait::EstimateExpired)
    ));

    // 费率抬高使某格净盈余不正 → 错误包含具体 GridId
    let expensive = fee("0.5");
    let err = check_static_profit(&StaticCheckInput {
        grid: &def,
        rules: &r,
        grid_quote_amount: amt("1000"),
        retention: ratio("0.5"),
        fee_estimate: Some(&expensive),
        now: TimestampMillis(1000),
    })
    .unwrap_err();
    assert!(matches!(err, CoreError::RuleViolation(_)));
    assert!(
        err.to_string().contains("grid-"),
        "error must name the grid: {err}"
    );
}

#[test]
fn static_rules_reject_configuration_not_runtime_limits() {
    let r = rules("1");
    let def = generate_grid(&arithmetic_params(), &r).unwrap();
    let f = fee("0.001");

    // 最小名义额不满足属于静态配置无效，不通过加量突破单格金额
    let strict = InstrumentRules {
        min_quote_amount: amt("10000"),
        ..rules("1")
    };
    let err = check_static_profit(&StaticCheckInput {
        grid: &def,
        rules: &strict,
        grid_quote_amount: amt("1000"),
        retention: ratio("0.5"),
        fee_estimate: Some(&f),
        now: TimestampMillis(1000),
    })
    .unwrap_err();
    assert!(matches!(err, CoreError::RuleViolation(_)));

    // 候选不足 / 零候选是选格结果，不是静态配置错误
    let sel: BuySelection = select_initial_buys(&def, &book("900"), 3).unwrap();
    assert_eq!(sel.gap, 3);
    assert!(sel.prices.is_empty());
}

#[test]
fn static_check_rejects_zero_planned_sell() {
    // 数量步长把回本卖量压到 0：静态检查不能靠「持仓按卖价估值」放行。
    let strict = InstrumentRules {
        qty_step: qty("1"),
        ..rules("1")
    };
    let def = generate_grid(
        &GridParams {
            mode: GridMode::Arithmetic,
            lower: px("100"),
            upper: px("400"),
            grid_count: 1,
        },
        &strict,
    )
    .unwrap();
    let err = check_static_profit(&StaticCheckInput {
        grid: &def,
        rules: &strict,
        grid_quote_amount: amt("100"),
        retention: ratio("1"),
        fee_estimate: Some(&fee("0.001")),
        now: TimestampMillis(1000),
    })
    .unwrap_err();
    assert!(matches!(err, CoreError::RuleViolation(_)));
    assert!(
        err.to_string().contains("grid-0"),
        "error must name the grid: {err}"
    );
}

#[test]
fn exchange_price_bounds_apply_to_grid_generation_and_order_legality() {
    let mut r = rules("0.01");
    r.min_price = Some(px("901"));
    r.max_price = Some(px("1099"));
    assert!(generate_grid(&arithmetic_params(), &r).is_err());
    assert!(!grid_core::polling::legal_order(px("900"), qty("0.1"), &r).unwrap());
    assert!(!grid_core::polling::legal_order(px("1100"), qty("0.1"), &r).unwrap());
    assert!(grid_core::polling::legal_order(px("1000"), qty("0.1"), &r).unwrap());
}

#[test]
fn legacy_rule_serialization_keeps_absent_price_bounds_absent() {
    let rules = rules("0.01");
    let value = serde_json::to_value(&rules).unwrap();
    assert!(value.get("min_price").is_none());
    assert!(value.get("max_price").is_none());
    let restored: InstrumentRules = serde_json::from_value(value).unwrap();
    assert_eq!(restored, rules);
}
