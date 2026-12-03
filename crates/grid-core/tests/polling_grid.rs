mod polling_support;
use grid_core::grid::*;
use grid_core::model::ids::*;
use grid_core::model::order::OrderSide;
use grid_core::polling::*;
use polling_support::*;

#[test]
fn arithmetic_geometric_and_normalization_boundaries() {
    let r = rules();
    let mut p = GridParams {
        mode: GridMode::Arithmetic,
        lower: "900".parse().unwrap(),
        upper: "1100".parse().unwrap(),
        grid_count: 20,
    };
    let g = generate_grid(&p, &r).unwrap();
    assert_eq!(g.prices.len(), 21);
    for w in g.prices.windows(2) {
        assert_eq!(w[1].get() - w[0].get(), "10".parse().unwrap());
    }
    p.mode = GridMode::Geometric;
    let g = generate_grid(&p, &r).unwrap();
    assert!(g.prices.windows(2).all(|w| w[0] < w[1]));
    p.upper = "900.01".parse().unwrap();
    assert!(generate_grid(&p, &r).is_err());
}

#[test]
fn sell_ratio_and_exact_retained_dust_split() {
    for bad in ["0", "-0.1", "1.01"] {
        assert!(bad.parse::<SellRatio>().is_err());
    }
    let sized = size_sell(
        "0.0999".parse().unwrap(),
        "0.99".parse().unwrap(),
        "0.001".parse().unwrap(),
    )
    .unwrap();
    assert_eq!(sized.planned_sell, "0.098".parse().unwrap());
    assert_eq!(sized.retained, "0.000999".parse().unwrap());
    assert_eq!(sized.dust, "0.000901".parse().unwrap());
    assert_eq!(
        sized
            .planned_sell
            .checked_add(sized.retained)
            .unwrap()
            .checked_add(sized.dust)
            .unwrap(),
        "0.0999".parse().unwrap()
    );
}

#[test]
fn startup_checks_legal_sell_without_profit_or_fee_estimates() {
    let s = state();
    let mut cfg = config();
    validate_polling_grid(&s.prices, &cfg, &rules()).unwrap();
    cfg.grid_quote_amount = "1".parse().unwrap();
    assert!(validate_polling_grid(&s.prices, &cfg, &rules()).is_err());
    cfg = config();
    cfg.sell_ratio = "0.001".parse().unwrap();
    assert!(validate_polling_grid(&s.prices, &cfg, &rules()).is_err());
}

#[test]
fn budget_counts_full_order_or_whole_batch_once_and_never_net_cost() {
    let mut s = state();
    let o = PollingOrder::prepared(
        OrderKey::new(s.account.clone(), s.instrument.clone(), "grid-0", None),
        OrderSide::Buy,
        "920".parse().unwrap(),
        "920".parse().unwrap(),
        "0.1".parse().unwrap(),
        TimestampMillis(0),
    );
    s.orders.push(o.clone());
    assert_eq!(budget_used(&s).unwrap(), "92".parse().unwrap());
    s.batches.push(PollingBatch {
        buy_order_id: o.key.client_order_id,
        gross_qty: "0.1".parse().unwrap(),
        actual_received: "0.0999".parse().unwrap(),
        actual_buy_quote: "92".parse().unwrap(),
        planned_sell: "0.098".parse().unwrap(),
        sold_qty: "0.05".parse().unwrap(),
        retained: "0.000999".parse().unwrap(),
        dust: "0.000901".parse().unwrap(),
        target_price: "930".parse().unwrap(),
        sell_order_ids: vec![],
        complete: false,
    });
    assert_eq!(budget_used(&s).unwrap(), "92".parse().unwrap());
    assert!(!can_reserve_buy(&s, "98.28".parse().unwrap(), "190.23".parse().unwrap()).unwrap());
    s.batches[0].complete = true;
    assert_eq!(budget_used(&s).unwrap(), "0".parse().unwrap());
}
