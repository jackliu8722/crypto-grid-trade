use super::*;
use crate::model::CoreError;
use crate::model::amount::{BaseQty, Price, QuoteAmount, align_price_up, align_qty_down};
use crate::model::market::InstrumentRules;
use crate::model::order::OrderSide;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollingConfig {
    pub grid_quote_amount: QuoteAmount,
    pub sell_ratio: SellRatio,
    pub strategy_budget: QuoteAmount,
    pub initial_buy_levels: usize,
    pub reprice_wait_ms: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SellSizing {
    pub planned_sell: BaseQty,
    pub retained: BaseQty,
    pub dust: BaseQty,
}

pub fn size_sell(
    received: BaseQty,
    ratio: SellRatio,
    step: BaseQty,
) -> Result<SellSizing, CoreError> {
    let raw = BaseQty::new(
        received
            .get()
            .checked_mul(ratio.get())
            .ok_or(crate::model::AmountError::Overflow)?,
    )?;
    let planned_sell = align_qty_down(raw, step)?;
    Ok(SellSizing {
        planned_sell,
        retained: received.checked_sub(raw)?,
        dust: raw.checked_sub(planned_sell)?,
    })
}
pub fn buy_qty(price: Price, quote: QuoteAmount, step: BaseQty) -> Result<BaseQty, CoreError> {
    Ok(align_qty_down(
        BaseQty::new(
            quote
                .get()
                .checked_div(price.get())
                .ok_or(crate::model::AmountError::Overflow)?,
        )?,
        step,
    )?)
}
pub fn notional(price: Price, qty: BaseQty) -> Result<QuoteAmount, CoreError> {
    Ok(QuoteAmount::new(
        price
            .get()
            .checked_mul(qty.get())
            .ok_or(crate::model::AmountError::Overflow)?,
    )?)
}
pub fn legal_order(price: Price, qty: BaseQty, rules: &InstrumentRules) -> Result<bool, CoreError> {
    let quote = notional(price, qty)?;
    Ok(rules.allows_price(price)
        && qty.get() > Decimal::ZERO
        && qty >= rules.min_qty
        && qty <= rules.max_qty
        && quote >= rules.min_quote_amount
        && quote <= rules.max_quote_amount
        && align_price_up(price, rules.price_tick)? == price
        && align_qty_down(qty, rules.qty_step)? == qty)
}
pub fn validate_polling_grid(
    prices: &[Price],
    config: &PollingConfig,
    rules: &InstrumentRules,
) -> Result<(), CoreError> {
    validate_polling_config(config)?;
    if prices.len() < 2 {
        return Err(CoreError::RuleViolation("invalid polling grid".into()));
    }
    for pair in prices.windows(2) {
        let qty = buy_qty(pair[0], config.grid_quote_amount, rules.qty_step)?;
        let sell = size_sell(qty, config.sell_ratio, rules.qty_step)?;
        if pair[0] >= pair[1]
            || !legal_order(pair[0], qty, rules)?
            || !legal_order(pair[1], sell.planned_sell, rules)?
        {
            return Err(CoreError::RuleViolation(
                "grid price, buy quantity or planned sell violates rules".into(),
            ));
        }
    }
    Ok(())
}
/// 不依赖行情或交易规则的配置校验；账户预检应在任何请求前复用。
pub fn validate_polling_config(config: &PollingConfig) -> Result<(), CoreError> {
    if config.grid_quote_amount.get() <= Decimal::ZERO
        || config.strategy_budget.get() <= Decimal::ZERO
        || config.initial_buy_levels == 0
    {
        return Err(CoreError::RuleViolation(
            "invalid polling grid configuration".into(),
        ));
    }
    Ok(())
}
/// 已有批次覆盖其买单，不双算；未核实的买单保守按原计划全额占用。
pub fn budget_used(state: &PollingState) -> Result<QuoteAmount, CoreError> {
    let mut used = QuoteAmount::new(Decimal::ZERO)?;
    for order in &state.orders {
        if order.side != OrderSide::Buy
            || state
                .batches
                .iter()
                .any(|b| b.buy_order_id == order.key.client_order_id)
        {
            continue;
        }
        let reserved = if order.request_pending || !order.status.is_terminal() {
            notional(order.price, order.qty)?
        } else {
            order.final_quote.unwrap_or(order.actual_quote()?)
        };
        used = used.checked_add(reserved)?;
    }
    for batch in &state.batches {
        if !batch.complete {
            used = used.checked_add(batch.actual_buy_quote)?;
        }
    }
    Ok(used)
}
pub fn can_reserve_buy(
    state: &PollingState,
    next: QuoteAmount,
    budget: QuoteAmount,
) -> Result<bool, CoreError> {
    Ok(budget_used(state)?.checked_add(next)? <= budget)
}
