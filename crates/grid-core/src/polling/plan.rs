use super::*;
use crate::model::CoreError;
use crate::model::amount::{BaseQty, QuoteAmount, align_price_up};
use crate::model::ids::{OrderKey, TimestampMillis};
use crate::model::market::{BookSnapshot, InstrumentRules};
use crate::model::order::OrderSide;
use rust_decimal::Decimal;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedOrder {
    pub key: OrderKey,
    pub status: PollingStatus,
    pub cumulative_qty: BaseQty,
    pub cumulative_quote: QuoteAmount,
    pub fills: Vec<RawFill>,
    pub details_complete: bool,
}
/// 调用方必须先完成挂单、已知订单和成交分页查询，然后提供唯一盘口。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CycleObservation {
    pub open_orders: Vec<ObservedOrder>,
    pub known_orders: Vec<ObservedOrder>,
    pub book: BookSnapshot,
    pub now: TimestampMillis,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PollingAction {
    Cancel {
        key: OrderKey,
    },
    /// 参数在规划时固定；安装并持久化 state 后才可执行。
    Place {
        cell_index: usize,
        order: PollingOrder,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CyclePlan {
    pub state: PollingState,
    pub actions: Vec<PollingAction>,
}

/// 纯函数：失败不改变输入状态，不依赖执行阶段的盘口或请求结果。
pub fn plan_cycle(
    state: &PollingState,
    config: &PollingConfig,
    rules: &InstrumentRules,
    observation: &CycleObservation,
) -> Result<CyclePlan, CoreError> {
    plan_cycle_with_manual_cells(state, config, rules, observation, &BTreeSet::new())
}

/// 人工处理的旧格只合并事实、保留成本，不自动撤改卖单或创建后继。
/// 此集合由运行时的本次启动边界提供，不写入策略持久化状态。
pub fn plan_cycle_with_manual_cells(
    state: &PollingState,
    config: &PollingConfig,
    rules: &InstrumentRules,
    observation: &CycleObservation,
    manual_cells: &BTreeSet<usize>,
) -> Result<CyclePlan, CoreError> {
    validate_polling_config(config)?;
    // 启动静态校验只适用于首次铺单，当前新单限制不能阻断旧单事实和停止撤单。
    if state.orders.is_empty() && !state.stopped {
        validate_polling_grid(&state.prices, config, rules)?;
    }
    if state.cells.len() + 1 != state.prices.len()
        || observation.book.instrument != state.instrument
        || observation.book.best_bid >= observation.book.best_ask
        || observation.book.received_at > observation.now
    {
        return Err(CoreError::StateConflict(
            "invalid state or cycle book".into(),
        ));
    }
    validate_polling_state(state)?;
    let mut state = state.clone();
    for seen in observation
        .open_orders
        .iter()
        .chain(&observation.known_orders)
    {
        let Some(order) = state
            .orders
            .iter_mut()
            .find(|o| o.key.client_order_id == seen.key.client_order_id)
        else {
            continue;
        };
        merge_observation(order, seen)?;
    }
    for i in 0..state.cells.len() {
        reconcile_cell(&mut state, i, config, rules, manual_cells.contains(&i))?;
    }
    let mut actions = vec![];
    // 撤旧永远只生成撤单动作，不在本轮假设旧单已经结束。
    let manual_sell_ids: BTreeSet<_> = manual_cells
        .iter()
        .filter_map(|i| state.cells.get(*i).and_then(|c| c.batch_index))
        .flat_map(|bi| state.batches[bi].sell_order_ids.iter().cloned())
        .collect();
    for order in &mut state.orders {
        if !state.stopped && manual_sell_ids.contains(&order.key.client_order_id) {
            continue;
        }
        if order.status.is_terminal() || order.request_pending || order.cancel_pending {
            continue;
        }
        let reprice = if !state.stopped && order.side == OrderSide::Sell {
            let candidate = align_price_up(
                order.target_price.max(observation.book.best_ask),
                rules.price_tick,
            )?;
            candidate < order.price
        } else {
            false
        };
        let elapsed = observation.now.0.saturating_sub(order.listed_at.0);
        if state.stopped
            || (order.side == OrderSide::Sell && elapsed >= config.reprice_wait_ms && reprice)
        {
            order.cancel_pending = true;
            actions.push(PollingAction::Cancel {
                key: order.key.clone(),
            });
        }
    }
    if state.stopped {
        return Ok(CyclePlan { state, actions });
    }
    // 先规划全部有来源的卖单，再统一决定买单缺口。
    for i in 0..state.cells.len() {
        if manual_cells.contains(&i) || state.cells[i].phase != GridPhase::AwaitingSell {
            continue;
        }
        let Some(bi) = state.cells[i].batch_index else {
            continue;
        };
        let batch = &state.batches[bi];
        let remaining = batch.planned_sell.checked_sub(batch.sold_qty)?;
        let price = align_price_up(
            batch.target_price.max(observation.book.best_ask),
            rules.price_tick,
        )?;
        if !legal_order(price, remaining, rules)? || price <= observation.book.best_bid {
            continue;
        }
        let order = prepare_order(
            &mut state,
            OrderSide::Sell,
            i,
            price,
            remaining,
            observation.now,
        )?;
        state.batches[bi]
            .sell_order_ids
            .push(order.key.client_order_id.clone());
        state.cells[i].phase = GridPhase::SellOpen;
        actions.push(PollingAction::Place {
            cell_index: i,
            order,
        });
    }
    let in_range = observation.book.best_bid >= state.prices[0]
        && observation.book.best_bid <= state.prices[state.prices.len() - 1];
    if !in_range {
        return Ok(CyclePlan { state, actions });
    }
    // 返买独立于最低数量目标；失败时保留 AwaitingRebuy，不丢后继动作。
    for i in 0..state.cells.len() {
        if !manual_cells.contains(&i) && state.cells[i].phase == GridPhase::AwaitingRebuy {
            try_buy(&mut state, i, config, rules, observation, &mut actions)?;
        }
    }
    let count = state.cells.iter().filter(|c| active_buy(&state, c)).count();
    let mut deficit = config.initial_buy_levels.saturating_sub(count);
    if !state.initialized {
        for i in (0..state.cells.len()).rev() {
            if deficit == 0 {
                break;
            }
            if !manual_cells.contains(&i)
                && state.prices[i] < observation.book.best_bid
                && try_buy(&mut state, i, config, rules, observation, &mut actions)?
            {
                deficit -= 1;
            }
        }
        if state.cells.iter().any(|c| c.phase == GridPhase::BuyOpen) {
            state.initialized = true;
        }
    } else {
        // 活动买单全部终结后沿用持久化最低买点，不重新按当前盘口铺网格。
        let reference = state
            .cells
            .iter()
            .position(|c| active_buy(&state, c))
            .or(state.lowest_buy_index);
        if let Some(reference) = reference {
            for i in (0..reference).rev() {
                if deficit == 0 {
                    break;
                }
                if !manual_cells.contains(&i)
                    && try_buy(&mut state, i, config, rules, observation, &mut actions)?
                {
                    deficit -= 1;
                }
            }
        }
    }
    Ok(CyclePlan { state, actions })
}

fn merge_observation(order: &mut PollingOrder, seen: &ObservedOrder) -> Result<(), CoreError> {
    if !order.key.matches(&seen.key) || seen.cumulative_qty > order.qty {
        return Err(CoreError::AssetAnomaly(
            "order identity or cumulative quantity conflict".into(),
        ));
    }
    if order.status.is_terminal() && !seen.status.is_terminal() {
        return Ok(());
    }
    if let Some(final_qty) = order.final_qty
        && seen.status.is_terminal()
        && (Some(seen.cumulative_quote) != order.final_quote
            || final_qty != seen.cumulative_qty
            || seen.status != order.status)
    {
        return Err(CoreError::AssetAnomaly(
            "conflicting final order fact".into(),
        ));
    }
    if seen.status == PollingStatus::Filled && seen.cumulative_qty != order.qty {
        return Err(CoreError::AssetAnomaly(
            "filled status has incomplete cumulative quantity".into(),
        ));
    }
    if order.key.exchange_order_id.is_none() {
        order.key.exchange_order_id = seen.key.exchange_order_id.clone();
    }
    order.status = seen.status;
    order.request_pending = false;
    if seen.status.is_terminal() {
        order.cancel_pending = false;
        order.final_qty = Some(seen.cumulative_qty);
        order.final_quote = Some(seen.cumulative_quote);
    }
    for fill in &seen.fills {
        order.merge_fill(fill)?;
    }
    order.details_complete |= seen.details_complete;
    if order.gross_qty()? > seen.cumulative_qty || order.actual_quote()? > seen.cumulative_quote {
        return Err(CoreError::AssetAnomaly(
            "trade facts exceed cumulative execution".into(),
        ));
    }
    Ok(())
}

fn reconcile_cell(
    state: &mut PollingState,
    i: usize,
    config: &PollingConfig,
    rules: &InstrumentRules,
    manual: bool,
) -> Result<(), CoreError> {
    if state.cells[i].phase == GridPhase::BuyOpen {
        let cid = state.cells[i]
            .buy_order_id
            .as_deref()
            .ok_or_else(|| CoreError::StateConflict("buy cell missing order".into()))?;
        let oi = state
            .orders
            .iter()
            .position(|o| o.key.client_order_id == cid)
            .ok_or_else(|| CoreError::StateConflict("unknown cell order".into()))?;
        let buy = &state.orders[oi];
        if buy.successor_prepared || !buy.facts_complete()? {
            return Ok(());
        }
        let received = buy
            .actual_received()?
            .ok_or_else(|| CoreError::StateConflict("missing fees".into()))?;
        if buy.gross_qty()?.get() == Decimal::ZERO {
            state.cells[i].manual_cancelled = buy.status != PollingStatus::Rejected;
            state.cells[i].phase = if buy.status == PollingStatus::Rejected {
                GridPhase::AwaitingRebuy
            } else {
                GridPhase::Idle
            };
        } else {
            let sized = size_sell(received, config.sell_ratio, rules.qty_step)?;
            state.batches.push(PollingBatch {
                buy_order_id: cid.to_owned(),
                gross_qty: buy.gross_qty()?,
                actual_received: received,
                actual_buy_quote: buy.actual_quote()?,
                planned_sell: sized.planned_sell,
                sold_qty: BaseQty::new(Decimal::ZERO)?,
                retained: sized.retained,
                dust: sized.dust,
                target_price: state.prices[i + 1],
                sell_order_ids: vec![],
                complete: false,
            });
            state.cells[i].batch_index = Some(state.batches.len() - 1);
            state.cells[i].phase = GridPhase::AwaitingSell;
        }
        state.orders[oi].successor_prepared = true;
    }
    if state.cells[i].phase == GridPhase::SellOpen {
        let bi = state.cells[i]
            .batch_index
            .ok_or_else(|| CoreError::StateConflict("sell cell missing batch".into()))?;
        let mut sold = BaseQty::new(Decimal::ZERO)?;
        let mut all_terminal = true;
        for cid in &state.batches[bi].sell_order_ids {
            let order = state
                .orders
                .iter()
                .find(|o| &o.key.client_order_id == cid)
                .ok_or_else(|| CoreError::StateConflict("unknown sell order".into()))?;
            sold = sold.checked_add(order.final_qty.unwrap_or(order.gross_qty()?))?;
            all_terminal &= order.facts_complete()?;
        }
        if sold > state.batches[bi].planned_sell || sold > state.batches[bi].actual_received {
            return Err(CoreError::AssetAnomaly(
                "sell execution exceeds batch source".into(),
            ));
        }
        state.batches[bi].sold_qty = sold;
        if all_terminal && !manual {
            for cid in &state.batches[bi].sell_order_ids {
                if let Some(order) = state
                    .orders
                    .iter_mut()
                    .find(|o| &o.key.client_order_id == cid)
                {
                    order.successor_prepared = true;
                }
            }
            if sold == state.batches[bi].planned_sell {
                state.batches[bi].complete = true;
                state.cells[i].phase = GridPhase::AwaitingRebuy;
            } else {
                state.cells[i].phase = GridPhase::AwaitingSell;
            }
        }
    }
    Ok(())
}

fn prepare_order(
    state: &mut PollingState,
    side: OrderSide,
    i: usize,
    price: crate::model::amount::Price,
    qty: BaseQty,
    at: TimestampMillis,
) -> Result<PollingOrder, CoreError> {
    let id = state.sequence.allocate()?;
    if state.orders.iter().any(|o| o.key.client_order_id == id) {
        return Err(CoreError::StateConflict(
            "order sequence reuses an existing ID".into(),
        ));
    }
    let key = OrderKey::new(state.account.clone(), state.instrument.clone(), id, None);
    let target = state.prices[i + usize::from(side == OrderSide::Sell)];
    let order = PollingOrder::prepared(key, side, target, price, qty, at);
    state.orders.push(order.clone());
    Ok(order)
}
fn try_buy(
    state: &mut PollingState,
    i: usize,
    config: &PollingConfig,
    rules: &InstrumentRules,
    obs: &CycleObservation,
    actions: &mut Vec<PollingAction>,
) -> Result<bool, CoreError> {
    let cell = &state.cells[i];
    if !matches!(cell.phase, GridPhase::Idle | GridPhase::AwaitingRebuy) || cell.manual_cancelled {
        return Ok(false);
    }
    let price = state.prices[i];
    let qty = buy_qty(price, config.grid_quote_amount, rules.qty_step)?;
    let sell = size_sell(qty, config.sell_ratio, rules.qty_step)?;
    let sell_price = align_price_up(state.prices[i + 1].max(obs.book.best_ask), rules.price_tick)?;
    if price >= obs.book.best_ask
        || !legal_order(price, qty, rules)?
        || !legal_order(sell_price, sell.planned_sell, rules)?
        || !can_reserve_buy(state, notional(price, qty)?, config.strategy_budget)?
    {
        return Ok(false);
    }
    let order = prepare_order(state, OrderSide::Buy, i, price, qty, obs.now)?;
    state.cells[i].buy_order_id = Some(order.key.client_order_id.clone());
    state.cells[i].batch_index = None;
    state.cells[i].phase = GridPhase::BuyOpen;
    state.lowest_buy_index = Some(state.lowest_buy_index.map_or(i, |old| old.min(i)));
    actions.push(PollingAction::Place {
        cell_index: i,
        order,
    });
    Ok(true)
}

// 网格占用与活动名额不同：终态待明细仍占格/成本，不再计入活动买单。
fn active_buy(state: &PollingState, cell: &PollingCell) -> bool {
    cell.phase == GridPhase::BuyOpen
        && cell.buy_order_id.as_ref().is_some_and(|id| {
            state
                .orders
                .iter()
                .any(|o| &o.key.client_order_id == id && !o.status.is_terminal())
        })
}

/// 校验持久化占用关系，不依赖当前交易规则或行情。
pub fn validate_polling_state(state: &PollingState) -> Result<(), CoreError> {
    if state.prices.len() < 2
        || state.cells.len() + 1 != state.prices.len()
        || state.prices.windows(2).any(|p| p[0] >= p[1])
    {
        return Err(CoreError::StateConflict("invalid persisted grid".into()));
    }
    state.sequence.clone().allocate()?;
    use std::collections::BTreeSet;
    let mut ids = BTreeSet::new();
    for order in &state.orders {
        order.validate_persisted_facts()?;
        if order.key.account != state.account
            || order.key.instrument != state.instrument
            || !order
                .key
                .client_order_id
                .starts_with(&state.sequence.prefix)
            || !ids.insert(&order.key.client_order_id)
        {
            return Err(CoreError::StateConflict(
                "invalid or duplicate persisted order identity".into(),
            ));
        }
    }
    if state
        .lowest_buy_index
        .is_some_and(|i| i >= state.cells.len())
    {
        return Err(CoreError::StateConflict(
            "invalid persisted lowest buy point".into(),
        ));
    }
    let mut held_batches = BTreeSet::new();
    let mut held_buys = BTreeSet::new();
    for (i, cell) in state.cells.iter().enumerate() {
        if let Some(batch) = cell.batch_index
            && !held_batches.insert(batch)
        {
            return Err(CoreError::StateConflict(
                "batch is held by multiple cells".into(),
            ));
        }
        if cell.batch_index.is_some_and(|i| i >= state.batches.len())
            || cell
                .buy_order_id
                .as_ref()
                .is_some_and(|id| !ids.contains(id))
        {
            return Err(CoreError::StateConflict(
                "invalid persisted cell reference".into(),
            ));
        }
        let buy = cell
            .buy_order_id
            .as_ref()
            .and_then(|id| state.orders.iter().find(|o| &o.key.client_order_id == id));
        let batch = cell.batch_index.map(|bi| &state.batches[bi]);
        if let Some(buy) = buy
            && (buy.side != OrderSide::Buy
                || buy.target_price != state.prices[i]
                || !held_buys.insert(&buy.key.client_order_id))
        {
            return Err(CoreError::StateConflict(
                "invalid cell buy ownership".into(),
            ));
        }
        if let Some(batch) = batch
            && (buy.is_none_or(|b| b.key.client_order_id != batch.buy_order_id)
                || batch.target_price != state.prices[i + 1])
        {
            return Err(CoreError::StateConflict(
                "invalid cell batch ownership".into(),
            ));
        }
        let zero_buy_complete = if let Some(buy) = buy {
            buy.facts_complete()? && buy.successor_prepared && buy.gross_qty()?.get().is_zero()
        } else {
            false
        };
        let valid = match cell.phase {
            GridPhase::Idle => batch.is_none() && (buy.is_none() || zero_buy_complete),
            GridPhase::BuyOpen => batch.is_none() && buy.is_some_and(|b| !b.successor_prepared),
            GridPhase::AwaitingSell | GridPhase::SellOpen => {
                buy.is_some_and(|b| b.successor_prepared)
                    && batch.is_some_and(|b| !b.complete)
                    && (cell.phase != GridPhase::SellOpen
                        || batch.is_some_and(|b| !b.sell_order_ids.is_empty()))
            }
            GridPhase::AwaitingRebuy => batch.map_or(zero_buy_complete, |b| b.complete),
        };
        if !valid {
            return Err(CoreError::StateConflict(
                "cell phase conflicts with persisted ownership".into(),
            ));
        }
    }
    let mut sell_ids = BTreeSet::new();
    let mut buy_ids = BTreeSet::new();
    for (bi, batch) in state.batches.iter().enumerate() {
        if !batch.complete && !held_batches.contains(&bi) {
            return Err(CoreError::StateConflict("unheld incomplete batch".into()));
        }
        if !buy_ids.insert(&batch.buy_order_id)
            || batch.sell_order_ids.iter().any(|id| !sell_ids.insert(id))
        {
            return Err(CoreError::StateConflict(
                "batch source or sell identity is duplicated".into(),
            ));
        }
        if !ids.contains(&batch.buy_order_id)
            || batch.sell_order_ids.iter().any(|id| !ids.contains(id))
            || batch.sold_qty > batch.planned_sell
            || batch
                .planned_sell
                .checked_add(batch.retained)?
                .checked_add(batch.dust)?
                > batch.actual_received
        {
            return Err(CoreError::StateConflict(
                "invalid persisted batch source".into(),
            ));
        }
        let buy = state
            .orders
            .iter()
            .find(|o| o.key.client_order_id == batch.buy_order_id)
            .ok_or_else(|| CoreError::StateConflict("missing batch buy".into()))?;
        if buy.side != OrderSide::Buy
            || !buy.successor_prepared
            || !buy.facts_complete()?
            || buy.gross_qty()? != batch.gross_qty
            || buy.actual_received()? != Some(batch.actual_received)
            || buy.actual_quote()? != batch.actual_buy_quote
            || batch
                .planned_sell
                .checked_add(batch.retained)?
                .checked_add(batch.dust)?
                != batch.actual_received
        {
            return Err(CoreError::StateConflict(
                "batch conflicts with buy facts".into(),
            ));
        }
        let mut sold = BaseQty::new(Decimal::ZERO)?;
        let mut all_terminal = true;
        for id in &batch.sell_order_ids {
            let sell = state
                .orders
                .iter()
                .find(|o| &o.key.client_order_id == id)
                .ok_or_else(|| CoreError::StateConflict("missing batch sell".into()))?;
            if sell.side != OrderSide::Sell || sell.target_price != batch.target_price {
                return Err(CoreError::StateConflict(
                    "invalid batch sell ownership".into(),
                ));
            }
            sold = sold.checked_add(sell.final_qty.unwrap_or(sell.gross_qty()?))?;
            all_terminal &= sell.facts_complete()?;
        }
        let awaiting_sell = state
            .cells
            .iter()
            .any(|c| c.batch_index == Some(bi) && c.phase == GridPhase::AwaitingSell);
        if sold != batch.sold_qty
            || sold > batch.planned_sell
            || (awaiting_sell && !all_terminal)
            || (batch.complete && (!all_terminal || sold != batch.planned_sell))
        {
            return Err(CoreError::StateConflict(
                "batch phase conflicts with sell facts".into(),
            ));
        }
    }
    for order in &state.orders {
        let owned = match order.side {
            OrderSide::Buy => {
                held_buys.contains(&order.key.client_order_id)
                    || buy_ids.contains(&order.key.client_order_id)
                    || (order.successor_prepared
                        && order.facts_complete()?
                        && order.gross_qty()?.get().is_zero()
                        && state.prices[..state.cells.len()].contains(&order.target_price))
            }
            OrderSide::Sell => sell_ids.contains(&order.key.client_order_id),
        };
        if !owned {
            return Err(CoreError::StateConflict("unowned persisted order".into()));
        }
    }
    Ok(())
}
