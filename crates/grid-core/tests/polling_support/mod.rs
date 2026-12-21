#![allow(dead_code)]
use grid_core::model::ids::*;
use grid_core::model::market::*;
use grid_core::polling::*;

pub fn rules() -> InstrumentRules {
    InstrumentRules {
        min_price: None,
        max_price: None,
        price_tick: "0.01".parse().unwrap(),
        qty_step: "0.001".parse().unwrap(),
        min_qty: "0.001".parse().unwrap(),
        max_qty: "100".parse().unwrap(),
        min_quote_amount: "1".parse().unwrap(),
        max_quote_amount: "1000000".parse().unwrap(),
    }
}
pub fn config() -> PollingConfig {
    PollingConfig {
        grid_quote_amount: "100".parse().unwrap(),
        sell_ratio: "0.99".parse().unwrap(),
        strategy_budget: "1000".parse().unwrap(),
        initial_buy_levels: 2,
        reprice_wait_ms: 60000,
    }
}
pub fn state() -> PollingState {
    PollingState {
        account: AccountKey::new("mock", "account", MarketKind::Spot),
        strategy_id: StrategyId::new("grid"),
        instrument: InstrumentId::new("BTC", "USDT", MarketKind::Spot),
        config_fingerprint: "fixed-config".into(),
        prices: ["900", "910", "920", "930", "940", "950", "960"]
            .into_iter()
            .map(|s| s.parse().unwrap())
            .collect(),
        stopped: false,
        sequence: OrderSequence {
            prefix: "grid-".into(),
            next: 1,
        },
        initialized: false,
        lowest_buy_index: None,
        cells: vec![PollingCell::default(); 6],
        orders: vec![],
        batches: vec![],
    }
}
pub fn book(s: &PollingState, bid: &str, ask: &str) -> BookSnapshot {
    BookSnapshot {
        instrument: s.instrument.clone(),
        best_bid: bid.parse().unwrap(),
        best_ask: ask.parse().unwrap(),
        received_at: TimestampMillis(100000),
    }
}

pub fn initial() -> CyclePlan {
    let s = state();
    plan_cycle(
        &s,
        &config(),
        &rules(),
        &CycleObservation {
            open_orders: vec![],
            known_orders: vec![],
            book: book(&s, "945", "946"),
            now: TimestampMillis(100000),
        },
    )
    .unwrap()
}
pub fn observe(s: &PollingState) -> CycleObservation {
    CycleObservation {
        open_orders: s
            .orders
            .iter()
            .filter(|o| !o.status.is_terminal())
            .map(|o| observed(o, PollingStatus::Open, "0", "0", vec![], false))
            .collect(),
        known_orders: vec![],
        book: book(s, "945", "946"),
        now: TimestampMillis(100000),
    }
}
pub fn observed(
    o: &PollingOrder,
    status: PollingStatus,
    qty: &str,
    quote: &str,
    fills: Vec<RawFill>,
    complete: bool,
) -> ObservedOrder {
    ObservedOrder {
        key: o.key.clone(),
        status,
        cumulative_qty: qty.parse().unwrap(),
        cumulative_quote: quote.parse().unwrap(),
        fills,
        details_complete: complete,
    }
}
pub fn terminal(
    o: &PollingOrder,
    status: PollingStatus,
    qty: &str,
    quote: &str,
    fee_asset: &str,
    fee: &str,
) -> ObservedOrder {
    let fills = if qty == "0" {
        vec![]
    } else {
        vec![RawFill {
            key: FillKey::new(
                o.key.account.clone(),
                o.key.instrument.clone(),
                &o.key.client_order_id,
                "trade",
            ),
            qty: qty.parse().unwrap(),
            quote: quote.parse().unwrap(),
            fee: Some(RawFee {
                asset: fee_asset.into(),
                amount: fee.parse().unwrap(),
            }),
        }]
    };
    observed(o, status, qty, quote, fills, true)
}
pub fn replace_observation(obs: &mut CycleObservation, o: ObservedOrder) {
    obs.open_orders
        .retain(|x| x.key.client_order_id != o.key.client_order_id);
    obs.known_orders.push(o);
}
pub fn buy_filled() -> CyclePlan {
    let first = initial();
    let mut obs = observe(&first.state);
    obs.book = book(&first.state, "945", "970");
    let buy = &first.state.orders[0];
    replace_observation(
        &mut obs,
        terminal(
            buy,
            PollingStatus::Filled,
            &buy.qty.to_string(),
            &notional(buy.price, buy.qty).unwrap().to_string(),
            "BTC",
            "0.0001",
        ),
    );
    plan_cycle(&first.state, &config(), &rules(), &obs).unwrap()
}

pub fn observe_with_book(s: &PollingState, bid: &str, ask: &str) -> CycleObservation {
    let mut obs = observe(s);
    obs.book = book(s, bid, ask);
    obs
}
