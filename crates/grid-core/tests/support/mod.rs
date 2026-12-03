#![allow(dead_code)]

use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{ActionKey, ActionKind};
use grid_core::model::ids::{
    AccountKey, AttemptId, BatchId, FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId,
};
use grid_core::model::market::MarketKind;
use grid_core::model::order::{
    FillObservation, OrderRecord, OrderSide, Ownership, StatusObservation,
};
use grid_core::model::state::{AccountState, OrderStatus, SubmissionTrust};
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use std::str::FromStr;

pub fn gid(s: &str) -> GridId {
    GridId::new(s)
}

pub fn rid(s: &str) -> RoundId {
    RoundId::new(s)
}

pub fn empty_state() -> AccountState {
    AccountState {
        account: account(),
        strategies: BTreeMap::new(),
    }
}

pub fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

pub fn account() -> AccountKey {
    AccountKey::new("binance", "main", MarketKind::Spot)
}

pub fn instrument(base: &str) -> InstrumentId {
    InstrumentId::new(base, "USDT", MarketKind::Spot)
}

pub fn order_key(client: &str) -> OrderKey {
    OrderKey::new(account(), instrument("BTC"), client, None)
}

pub fn fill_key(client: &str, exchange_fill: &str, base: &str) -> FillKey {
    FillKey::new(account(), instrument(base), client, exchange_fill)
}

pub fn action_key() -> ActionKey {
    ActionKey {
        run_id: RunId::new("run-1"),
        grid_id: GridId::new("g-10"),
        round_id: RoundId::new("r-1"),
        action: ActionKind::SourceSell,
    }
}

pub fn ownership() -> Ownership {
    Ownership {
        account: account(),
        instrument: instrument("BTC"),
        run_id: RunId::new("run-1"),
        batch_id: Some(BatchId::new("batch-1")),
    }
}

pub fn buy_order(planned: &str) -> OrderRecord {
    OrderRecord {
        key: order_key("grid-run-1-g10-buy-1"),
        owner: ownership(),
        side: OrderSide::Buy,
        target_price: Price::new(dec("990")).unwrap(),
        actual_price: Price::new(dec("990")).unwrap(),
        planned_qty: BaseQty::new(dec(planned)).unwrap(),
        filled_qty: BaseQty::new(Decimal::ZERO).unwrap(),
        filled_quote: QuoteAmount::new(Decimal::ZERO).unwrap(),
        fee: QuoteAmount::new(Decimal::ZERO).unwrap(),
        status: OrderStatus::Open,
        submission: SubmissionTrust::Confirmed,
        attempt_id: AttemptId::new("attempt-1"),
        seen_fills: Default::default(),
        terminal_actions: Default::default(),
    }
}

pub fn fill(
    client: &str,
    exchange_fill: &str,
    qty: &str,
    quote: &str,
    fee: &str,
) -> FillObservation {
    FillObservation {
        fill_key: fill_key(client, exchange_fill, "BTC"),
        qty: BaseQty::new(dec(qty)).unwrap(),
        quote: QuoteAmount::new(dec(quote)).unwrap(),
        fee: Some(grid_core::fees::ActualFee {
            asset: grid_core::fees::FeeAsset::Quote,
            amount: dec(fee),
            valuation: None,
            recovered: true,
        }),
    }
}

pub fn status(
    key: OrderKey,
    status: OrderStatus,
    cumulative_qty: Option<&str>,
) -> StatusObservation {
    StatusObservation {
        key,
        status,
        cumulative_qty: cumulative_qty.map(|s| BaseQty::new(dec(s)).unwrap()),
        action_key: action_key(),
    }
}

/// 测试显式提供的已核实交易规则；不是生产默认值。
pub fn test_rules() -> grid_core::model::market::InstrumentRules {
    grid_core::model::market::InstrumentRules {
        min_price: None,
        max_price: None,
        price_tick: "0.01".parse().unwrap(),
        qty_step: "0.1".parse().unwrap(),
        min_qty: "0.001".parse().unwrap(),
        max_qty: "10000".parse().unwrap(),
        min_quote_amount: "1".parse().unwrap(),
        max_quote_amount: "1000000".parse().unwrap(),
    }
}
