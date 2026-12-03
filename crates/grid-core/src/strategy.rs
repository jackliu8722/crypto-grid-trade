//! 纯状态转换与买卖闭环。
//!
//! `decide` 接收当前状态、显式输入与显式时间，返回候选状态、领域事件及待执行动作；
//! 不修改传入状态，不执行 IO，失败时不产生部分生效的转换。

use crate::fees::{ActualFee, FeeAsset};
use crate::model::CoreError;
use crate::model::amount::{BaseQty, Price, align_price_up, align_qty_down};
use crate::model::event::{
    ActionKey, ActionKind, ActionOutcome, ControlCommand, DomainEvent, DomainEventKind,
    EnvironmentChange, EventId, ExternalAction, InputEvent, Observation,
};
use crate::model::ids::{
    AccountKey, FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, TimestampMillis,
};
use crate::model::market::InstrumentRules;
use crate::model::order::{OrderSide, RejectedIntent, RepriceContext, RepriceState, SellProgress};
use crate::model::state::{
    AccountState, ArchivedRound, ArchivedRun, CellBuy, CellRound, GridCell, Lifecycle, OrderStatus,
    PendingBuy, PendingTrust, ProtectedAssets, RestrictionReason, SellAttempt, SellSlice,
    StrategyBarrier, StrategyRuntime, StrategyState, WaitReason,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

/// 候选状态与动作只在调用方接受本结构后生效。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    pub next: AccountState,
    pub events: Vec<DomainEvent>,
    pub actions: Vec<ExternalAction>,
}

#[derive(Default)]
struct ReplenishPlan {
    run: bool,
    force_bottom: bool,
    /// 原位返买：（价格表索引, 轮次），轮次用于与启动意图区分幂等键。
    rebuy: Vec<(usize, RoundId)>,
}

pub fn decide(
    current: &AccountState,
    input: &InputEvent,
    now: TimestampMillis,
) -> Result<Transition, CoreError> {
    let strategy = input.strategy().clone();
    let event_id = input.event_id().clone();
    let mut next = current.clone();

    if let InputEvent::Start {
        run_id, instrument, ..
    } = input
    {
        if next.strategies.contains_key(&strategy) {
            return Err(CoreError::StateConflict(
                "strategy already started".to_owned(),
            ));
        }
        next.strategies.insert(
            strategy.clone(),
            StrategyState {
                instrument: instrument.clone(),
                run_id: run_id.clone(),
                lifecycle: Lifecycle::Starting,
                restrictions: BTreeSet::new(),
                protected: zero_protected()?,
                runtime: StrategyRuntime::default(),
                barrier: StrategyBarrier::default(),
                archived_runs: Vec::new(),
            },
        );
    }

    let st = next
        .strategies
        .get(&strategy)
        .ok_or_else(|| CoreError::StateConflict("strategy state missing".to_owned()))?;
    if st.runtime.processed_events.contains(&event_id) {
        return Ok(Transition {
            next: current.clone(),
            events: Vec::new(),
            actions: Vec::new(),
        });
    }

    let account = current.account.clone();
    let mut events = Vec::new();
    let mut actions = Vec::new();
    let mut plan = ReplenishPlan::default();

    {
        let st = next
            .strategies
            .get_mut(&strategy)
            .ok_or_else(|| CoreError::StateConflict("strategy state missing".to_owned()))?;
        st.runtime.last_observed_ms = now.0;
        // 处理事件前保存最低活动/占位买点参照；全部撤单后仍沿用保存值。
        let computed = compute_bottom_index(&st.runtime);
        if computed.is_some() {
            st.runtime.bottom_index = computed;
        }
        let observation_run = match input {
            InputEvent::Observation {
                observation:
                    Observation::SellTerminal { run_id, .. }
                    | Observation::SettlementCompleted { run_id, .. }
                    | Observation::FeeCompleted { run_id, .. },
                ..
            } => Some(run_id),
            _ => None,
        };
        if observation_run.is_some_and(|run_id| *run_id != st.run_id) {
            st.runtime.processed_events.insert(event_id.clone());
            return Ok(Transition {
                next,
                events,
                actions,
            });
        }
        dispatch(
            st,
            input,
            now,
            &account,
            &mut events,
            &mut actions,
            &mut plan,
        )?;
        let resumed = current
            .strategies
            .get(&strategy)
            .is_some_and(|old| old.lifecycle != Lifecycle::Running)
            && st.lifecycle == Lifecycle::Running
            && !st.barrier.stop
            && !st.barrier.journal_failure;
        if resumed {
            restore_missing_sells(st, &account, &event_id, &mut events, &mut actions);
        }
        // 只有本次允许输出的卖单才登记发送身份；恢复时重新生成实际身份。
        for action in &actions {
            if let ExternalAction::PlaceMakerOrder {
                action_key,
                side: OrderSide::Sell,
                price,
                qty,
                client_order_id,
                ..
            } = action
                && st.lifecycle == Lifecycle::Running
                && !st.barrier.stop
                && !st.barrier.journal_failure
            {
                st.runtime.emitted_actions.insert(action_key.clone());
                if !st.runtime.reprice.contains_key(&action_key.grid_id) {
                    register_sell_attempt(
                        &mut st.runtime,
                        action_key,
                        *price,
                        *qty,
                        client_order_id,
                        &account,
                        &st.instrument,
                    )?;
                }
            }
        }
        // Task 7：卖单追价状态机在闭环转换之后、合并补买之前运行，
        // 完全成交产生的轮次关闭可进入同批次的返买合并。
        reprice_transition(st, input, now, &mut events, &mut actions, &mut plan)?;
        // 屏障内完成的事实已经保存；显式恢复到 Running 时补齐关闭与唯一返买。
        if resumed {
            let grids: Vec<_> = st.runtime.cells.keys().cloned().collect();
            for grid in grids {
                maybe_close_round(
                    &mut st.runtime,
                    &st.run_id,
                    &grid,
                    &event_id,
                    &mut events,
                    &mut plan,
                    true,
                );
            }
        }
    }

    // 停止/错误屏障：状态事实照常记录，但不输出新增交易动作、不跑合并补买。
    // 闸门在 dispatch 之后判定，能覆盖本次输入刚置位屏障的情形（如 Stop）。
    let orders_blocked = {
        let st = next
            .strategies
            .get(&strategy)
            .ok_or_else(|| CoreError::StateConflict("strategy state missing".to_owned()))?;
        st.lifecycle != Lifecycle::Running || st.barrier.stop || st.barrier.journal_failure
    };
    if orders_blocked {
        plan = ReplenishPlan::default();
        actions.retain(|a| !matches!(a, ExternalAction::PlaceMakerOrder { .. }));
    }

    if plan.run {
        let st = next
            .strategies
            .get_mut(&strategy)
            .ok_or_else(|| CoreError::StateConflict("strategy state missing".to_owned()))?;
        replenish(st, &event_id, plan, &mut events, &mut actions)?;
    }

    let st = next
        .strategies
        .get_mut(&strategy)
        .ok_or_else(|| CoreError::StateConflict("strategy state missing".to_owned()))?;
    st.runtime.processed_events.insert(event_id);

    Ok(Transition {
        next,
        events,
        actions,
    })
}

fn dispatch(
    st: &mut StrategyState,
    input: &InputEvent,
    now: TimestampMillis,
    account: &AccountKey,
    events: &mut Vec<DomainEvent>,
    actions: &mut Vec<ExternalAction>,
    plan: &mut ReplenishPlan,
) -> Result<(), CoreError> {
    let run = st.run_id.clone();
    let instr = st.instrument.clone();
    let event_id = input.event_id();
    let r0 = || RoundId::new("r-0");
    // 转换前的屏障状态：用于本批次内是否产生新订单/关闭轮次。
    let orders_blocked =
        st.lifecycle != Lifecycle::Running || st.barrier.stop || st.barrier.journal_failure;

    match input {
        InputEvent::Start {
            rules,
            grid_quote_amount,
            event_id,
            run_id,
            prices,
            initial_buy_levels,
            buy_points,
            ..
        } => {
            let first = prices
                .first()
                .ok_or_else(|| CoreError::RuleViolation("empty price table".to_owned()))?;
            if prices.windows(2).any(|w| w[1] <= w[0]) {
                return Err(CoreError::RuleViolation(
                    "price table must be strictly increasing".to_owned(),
                ));
            }
            st.lifecycle = Lifecycle::Running;
            let rt = &mut st.runtime;
            rt.prices = prices.clone();
            rt.initial_buy_levels = *initial_buy_levels;
            rt.rules = Some(rules.clone());
            if grid_quote_amount.get() <= Decimal::ZERO {
                return Err(CoreError::RuleViolation(
                    "grid quote amount must be positive".to_owned(),
                ));
            }
            rt.buy_notional = Some(*grid_quote_amount);
            rt.client_id_namespace = run_id.as_str().to_owned();
            rt.cells = BTreeMap::new();
            for (i, p) in prices.iter().enumerate() {
                let g = grid_id_of(*p);
                rt.cells.insert(
                    g.clone(),
                    GridCell {
                        index: i,
                        grid_id: g,
                        price: *p,
                        buy: None,
                        round: None,
                    },
                );
            }
            let mut min_index: Option<usize> = None;
            for bp in buy_points {
                let idx = prices
                    .iter()
                    .position(|x| *x == bp.price)
                    .ok_or_else(|| CoreError::RuleViolation("buy point not on grid".to_owned()))?;
                let g = grid_id_of(bp.price);
                let key = OrderKey::new(
                    account.clone(),
                    instr.clone(),
                    bp.client_order_id.clone(),
                    None,
                );
                let cell = rt
                    .cells
                    .get_mut(&g)
                    .ok_or_else(|| CoreError::RuleViolation("grid cell missing".to_owned()))?;
                cell.buy = Some(CellBuy {
                    key,
                    status: OrderStatus::Open,
                    planned_qty: bp.qty,
                    filled_qty: zero_qty()?,
                    fill_cumulative: zero_qty()?,
                    status_cumulative: None,
                    base_fee_qty: None,
                });
                min_index = Some(min_index.map_or(idx, |m| m.min(idx)));
                let akey = key_of(run_id, &g, &r0(), ActionKind::NewBuy);
                rt.emitted_actions.insert(akey.clone());
                emit(events, event_id, &akey, DomainEventKind::BuyIntentCreated);
                actions.push(ExternalAction::PlaceMakerOrder {
                    action_key: akey,
                    side: OrderSide::Buy,
                    price: bp.price,
                    qty: bp.qty,
                    client_order_id: bp.client_order_id.clone(),
                    maker_only: true,
                });
            }
            rt.bottom_index = min_index;
            emit(
                events,
                event_id,
                &key_of(run_id, &grid_id_of(*first), &r0(), ActionKind::NewBuy),
                DomainEventKind::Started,
            );
        }

        InputEvent::Observation { observation, .. } => {
            match observation {
                Observation::Order(o) => {
                    let rt = &mut st.runtime;
                    materialize_pending_buy(rt, &o.key, account, &instr)?;
                    let mut found: Option<GridId> = None;
                    for cell in rt.cells.values() {
                        if let Some(buy) = &cell.buy
                            && buy.key.matches(&o.key)
                        {
                            found = Some(cell.grid_id.clone());
                            break;
                        }
                    }
                    let Some(grid) = found else {
                        // 陌生订单、仅有相似前缀的订单、已终结订单的迟到通知都不认领。
                        let kind = if o.status.is_terminal() {
                            DomainEventKind::StaleObservation
                        } else {
                            DomainEventKind::UnknownOrderIgnored
                        };
                        emit(events, event_id, &o.action_key, kind);
                        return Ok(());
                    };
                    if let Some(buy) = rt.cells.get_mut(&grid).and_then(|cell| cell.buy.as_mut()) {
                        buy.key = merge_order_key(&buy.key, &o.key)?;
                    }
                    let prices = rt.prices.clone();
                    match o.status {
                        OrderStatus::Filled => {
                            let (idx, cell_price, batch_qty) = {
                                let cell = rt.cells.get(&grid).ok_or_else(|| {
                                    CoreError::StateConflict("grid cell missing".to_owned())
                                })?;
                                let buy = cell.buy.as_ref().ok_or_else(|| {
                                    CoreError::StateConflict("buy order missing".to_owned())
                                })?;
                                if cell.round.is_some() {
                                    emit(
                                        events,
                                        event_id,
                                        &o.action_key,
                                        DomainEventKind::StaleObservation,
                                    );
                                    return Ok(());
                                }
                                // 乱序/倒退报告不能减少本地已确认累计成交；
                                // 超过计划量的报告必须拒绝，避免挂出超卖单。
                                let reported = o.cumulative_qty.unwrap_or(buy.planned_qty);
                                let confirmed = reported.max(buy.filled_qty);
                                if confirmed > buy.planned_qty {
                                    return Err(CoreError::AssetAnomaly(
                                        "reported cumulative quantity exceeds planned quantity"
                                            .to_owned(),
                                    ));
                                }
                                // 扣基础币的买入手续费从毛成交量扣除，卖单来源按净到账。
                                let net = confirmed
                                    .checked_sub(buy.base_fee_qty.unwrap_or(zero_qty()?))
                                    .map_err(|_| {
                                        CoreError::AssetAnomaly(
                                            "base fee exceeds confirmed buy quantity".to_owned(),
                                        )
                                    })?;
                                (cell.index, cell.price, net)
                            };
                            let target = prices.get(idx + 1).copied().unwrap_or(cell_price);
                            // 初次挂单价取 max(原网格目标卖价, 新鲜卖一)，向上对齐 tick；
                            // 未注入盘口/规则时保持原网格目标价（Task 6 行为不变）。
                            let sell_price = match (rt.best_ask, rt.rules.as_ref()) {
                                (Some(ask), Some(rules)) => {
                                    sell_candidate(target, ask, rules.price_tick)?
                                }
                                _ => target,
                            };
                            let round_id = o.action_key.round_id.clone();
                            let sell_client = next_client_id(rt, "sell", &grid);
                            let sell_key = OrderKey::new(
                                account.clone(),
                                instr.clone(),
                                sell_client.clone(),
                                None,
                            );
                            {
                                let cell = rt.cells.get_mut(&grid).ok_or_else(|| {
                                    CoreError::StateConflict("grid cell missing".to_owned())
                                })?;
                                cell.buy = None;
                                cell.round = Some(CellRound {
                                    round_id: round_id.clone(),
                                    batch_qty,
                                    remaining_qty: batch_qty,
                                    sell_price,
                                    sell_key: Some(sell_key),
                                    sell_terminal: false,
                                    fee_complete: false,
                                    slices_total: 0,
                                    slices_settled: 0,
                                    sell_attempts: BTreeMap::new(),
                                    residual: zero_qty()?,
                                    closed: false,
                                    rebuy_emitted: false,
                                });
                            }
                            // 停止/错误屏障期间只记录批次事实：不发卖单、不占已发意图键，
                            // 恢复完成后由 RecoverComplete 补齐缺失的闭环动作。
                            if !orders_blocked {
                                let sell_akey =
                                    key_of(&run, &grid, &round_id, ActionKind::SourceSell);
                                rt.emitted_actions.insert(sell_akey.clone());
                                emit(
                                    events,
                                    event_id,
                                    &sell_akey,
                                    DomainEventKind::SellIntentCreated,
                                );
                                emit(
                                    events,
                                    event_id,
                                    &key_of(&run, &grid, &round_id, ActionKind::NewBuy),
                                    DomainEventKind::BuyFilled,
                                );
                                actions.push(ExternalAction::PlaceMakerOrder {
                                    action_key: sell_akey,
                                    side: OrderSide::Sell,
                                    price: sell_price,
                                    qty: batch_qty,
                                    client_order_id: sell_client,
                                    maker_only: true,
                                });
                                // 卖出与底部补买是两个独立任务，不互相等待资金。
                                plan.run = true;
                                plan.force_bottom = true;
                            }
                        }
                        OrderStatus::PartiallyFilled => {
                            let cell = rt.cells.get_mut(&grid).ok_or_else(|| {
                                CoreError::StateConflict("grid cell missing".to_owned())
                            })?;
                            if let Some(buy) = &mut cell.buy {
                                if let Some(c) = o.cumulative_qty {
                                    merge_status_cumulative(buy, c)?;
                                }
                                buy.status = OrderStatus::PartiallyFilled;
                            }
                            emit(
                                events,
                                event_id,
                                &o.action_key,
                                DomainEventKind::BuyPartiallyFilled,
                            );
                        }
                        OrderStatus::Canceled | OrderStatus::Expired | OrderStatus::Rejected => {
                            let round_id = o.action_key.round_id.clone();
                            let residual = {
                                let cell = rt.cells.get_mut(&grid).ok_or_else(|| {
                                    CoreError::StateConflict("grid cell missing".to_owned())
                                })?;
                                let r = if let Some(buy) = cell.buy.as_mut() {
                                    if let Some(c) = o.cumulative_qty {
                                        merge_status_cumulative(buy, c)?;
                                    }
                                    Some(
                                        buy.filled_qty
                                            .checked_sub(buy.base_fee_qty.unwrap_or(zero_qty()?))
                                            .map_err(|_| {
                                                CoreError::AssetAnomaly(
                                                    "base fee exceeds residual quantity".to_owned(),
                                                )
                                            })?,
                                    )
                                } else {
                                    None
                                };
                                cell.buy = None;
                                r
                            };
                            emit(
                                events,
                                event_id,
                                &key_of(&run, &grid, &round_id, ActionKind::Cancel),
                                DomainEventKind::BuyCanceled,
                            );
                            if let Some(rq) = residual
                                && rq.get() > Decimal::ZERO
                            {
                                let (sell_price, sell_client) = create_residual_round(
                                    rt, &grid, &round_id, rq, account, &instr, &prices,
                                )?;
                                let skey = key_of(&run, &grid, &round_id, ActionKind::SourceSell);
                                emit(events, event_id, &skey, DomainEventKind::SellIntentCreated);
                                actions.push(ExternalAction::PlaceMakerOrder {
                                    action_key: skey,
                                    side: OrderSide::Sell,
                                    price: sell_price,
                                    qty: rq,
                                    client_order_id: sell_client,
                                    maker_only: true,
                                });
                            }
                            plan.run = true;
                        }
                        _ => {
                            let cell = rt.cells.get_mut(&grid).ok_or_else(|| {
                                CoreError::StateConflict("grid cell missing".to_owned())
                            })?;
                            if let Some(buy) = &mut cell.buy {
                                buy.status = o.status;
                            }
                            emit(
                                events,
                                event_id,
                                &o.action_key,
                                DomainEventKind::Waiting(WaitReason::QueryOutcome),
                            );
                        }
                    }
                }
                Observation::Fill(f) => {
                    let rt = &mut st.runtime;
                    let qkey = key_of(&run, &GridId::new("g-fill"), &r0(), ActionKind::Query);
                    if rt.seen_fills.contains(&f.fill_key) {
                        emit(events, event_id, &qkey, DomainEventKind::StaleObservation);
                    } else {
                        materialize_pending_buy(
                            rt,
                            &OrderKey::new(
                                f.fill_key.account.clone(),
                                f.fill_key.instrument.clone(),
                                f.fill_key.client_order_id.clone(),
                                None,
                            ),
                            account,
                            &instr,
                        )?;
                        rt.seen_fills.insert(f.fill_key.clone());
                        let base_fee = buy_base_fee(f)?;
                        for cell in rt.cells.values_mut() {
                            if let Some(buy) = &mut cell.buy
                                && buy.key.client_order_id == f.fill_key.client_order_id
                                && buy.key.account == f.fill_key.account
                                && buy.key.instrument == f.fill_key.instrument
                            {
                                if let Some(fee) = base_fee {
                                    let accumulated = buy
                                        .base_fee_qty
                                        .unwrap_or(zero_qty()?)
                                        .checked_add(fee)
                                        .map_err(|_| {
                                            CoreError::AssetAnomaly(
                                                "base fee accumulation overflow".to_owned(),
                                            )
                                        })?;
                                    buy.base_fee_qty = Some(accumulated);
                                }
                                merge_fill(buy, f.qty)?;
                            }
                        }
                        emit(events, event_id, &qkey, DomainEventKind::FillObserved);
                        actions.push(ExternalAction::QueryFillDetails {
                            action_key: qkey,
                            fill: f.fill_key.clone(),
                        });
                    }
                }
                Observation::BuyPartiallyFilled {
                    grid_id,
                    filled_qty,
                } => {
                    let rt = &mut st.runtime;
                    let cell = rt
                        .cells
                        .get_mut(grid_id)
                        .ok_or_else(|| CoreError::StateConflict("grid cell missing".to_owned()))?;
                    if let Some(buy) = &mut cell.buy {
                        merge_status_cumulative(buy, *filled_qty)?;
                        buy.status = OrderStatus::PartiallyFilled;
                    }
                    emit(
                        events,
                        event_id,
                        &key_of(&run, grid_id, &r0(), ActionKind::NewBuy),
                        DomainEventKind::BuyPartiallyFilled,
                    );
                    // 仍挂单的部分买入只记录批次：不卖、不触发完全买入补单。
                }
                Observation::SellTerminal {
                    grid_id,
                    round_id,
                    order_key,
                    final_filled_qty,
                    residual,
                    ..
                } => {
                    let rt = &mut st.runtime;
                    if let Some(ctx) = rt
                        .reprice
                        .get_mut(grid_id)
                        .filter(|ctx| ctx.round_id == *round_id)
                        && ctx
                            .order_progress
                            .get(&order_key.client_order_id)
                            .is_some_and(|p| p.order_key.matches(order_key))
                    {
                        merge_sell_progress(
                            ctx,
                            &order_key.client_order_id,
                            *final_filled_qty,
                            false,
                        )?;
                        if ctx.old_order_key.matches(order_key) {
                            ctx.state = RepriceState::TerminalConfirmed;
                        }
                    }
                    let Some(round) = rt
                        .cells
                        .get_mut(grid_id)
                        .and_then(|c| c.round.as_mut())
                        .filter(|r| r.round_id == *round_id)
                    else {
                        return Ok(());
                    };
                    let Some(attempt) = round
                        .sell_attempts
                        .get_mut(&order_key.client_order_id)
                        .filter(|a| a.order_key.matches(order_key))
                    else {
                        return Ok(());
                    };
                    attempt.order_key = merge_order_key(&attempt.order_key, order_key)?;
                    if *final_filled_qty > attempt.planned_qty {
                        return Err(CoreError::AssetAnomaly(
                            "sell terminal exceeds attempt quantity".to_owned(),
                        ));
                    }
                    attempt.filled_qty = attempt.filled_qty.max(*final_filled_qty);
                    let filled = round
                        .sell_attempts
                        .values()
                        .try_fold(zero_qty()?, |sum, a| sum.checked_add(a.filled_qty))?;
                    if filled > round.batch_qty {
                        return Err(CoreError::AssetAnomaly(
                            "sell terminal exceeds batch quantity".to_owned(),
                        ));
                    }
                    round.remaining_qty = round.batch_qty.checked_sub(filled)?;
                    // 只有整批已售完或当前代次终结且余量确为残余时才记录整轮终结。
                    if round
                        .sell_key
                        .as_ref()
                        .is_some_and(|k| k.matches(order_key))
                    {
                        if *residual != round.remaining_qty {
                            return Err(CoreError::AssetAnomaly(
                                "sell residual does not match remaining quantity".to_owned(),
                            ));
                        }
                        round.sell_terminal = true;
                        round.residual = *residual;
                    }
                    refresh_round_completion(round)?;
                    emit(
                        events,
                        event_id,
                        &key_of(&run, grid_id, round_id, ActionKind::SourceSell),
                        DomainEventKind::SellTerminal,
                    );
                    plan.run = true;
                    maybe_close_round(rt, &run, grid_id, event_id, events, plan, !orders_blocked);
                }
                Observation::SettlementCompleted {
                    grid_id,
                    round_id,
                    order_key,
                    slice_id,
                    qty,
                    ..
                }
                | Observation::FeeCompleted {
                    grid_id,
                    round_id,
                    order_key,
                    slice_id,
                    qty,
                    ..
                } => {
                    let rt = &mut st.runtime;
                    let Some(round) = rt
                        .cells
                        .get_mut(grid_id)
                        .and_then(|c| c.round.as_mut())
                        .filter(|r| r.round_id == *round_id)
                    else {
                        return Ok(());
                    };
                    let Some(attempt) = round
                        .sell_attempts
                        .get_mut(&order_key.client_order_id)
                        .filter(|a| a.order_key.matches(order_key))
                    else {
                        return Ok(());
                    };
                    attempt.order_key = merge_order_key(&attempt.order_key, order_key)?;
                    if qty.get() <= Decimal::ZERO {
                        return Err(CoreError::AssetAnomaly(
                            "completion slice quantity must be positive".to_owned(),
                        ));
                    }
                    let slice = attempt.slices.entry(slice_id.clone()).or_insert(SellSlice {
                        qty: *qty,
                        fee_complete: false,
                        settled: false,
                    });
                    if slice.qty != *qty {
                        return Err(CoreError::AssetAnomaly(
                            "completion slice quantity conflict".to_owned(),
                        ));
                    }
                    let fee = matches!(observation, Observation::FeeCompleted { .. });
                    if fee {
                        slice.fee_complete = true;
                    } else {
                        slice.settled = true;
                    }
                    // 完成事实可先于状态/成交到达，但不能超过该代次计划量。
                    let total = attempt
                        .slices
                        .values()
                        .try_fold(zero_qty()?, |sum, x| sum.checked_add(x.qty))?;
                    if total > attempt.planned_qty {
                        return Err(CoreError::AssetAnomaly(
                            "completion slices exceed attempt quantity".to_owned(),
                        ));
                    }
                    refresh_round_completion(round)?;
                    emit(
                        events,
                        event_id,
                        &key_of(&run, grid_id, round_id, ActionKind::SourceSell),
                        if fee {
                            DomainEventKind::FeeCompleted
                        } else {
                            DomainEventKind::SettlementCompleted
                        },
                    );
                    plan.run = true;
                    maybe_close_round(rt, &run, grid_id, event_id, events, plan, !orders_blocked);
                }
                // Task 7 的挂单确认与撤单结果由 reprice_transition 处理；此处只登记观察。
                Observation::SellListed {
                    grid_id, round_id, ..
                }
                | Observation::CancelOutcome {
                    grid_id, round_id, ..
                } => emit(
                    events,
                    event_id,
                    &key_of(&run, grid_id, round_id, ActionKind::ReplaceSell),
                    DomainEventKind::EnvironmentObserved,
                ),
            }
        }

        InputEvent::Environment { change, .. } => match change {
            EnvironmentChange::Book(book) => {
                if book.received_at <= now {
                    st.restrictions.remove(&RestrictionReason::StaleBook);
                } else {
                    st.restrictions.insert(RestrictionReason::StaleBook);
                }
                emit(
                    events,
                    event_id,
                    &key_of(&run, &GridId::new("g-env"), &r0(), ActionKind::Query),
                    DomainEventKind::EnvironmentObserved,
                );
            }
            EnvironmentChange::Health { healthy } => {
                if *healthy {
                    st.restrictions
                        .remove(&RestrictionReason::PrivateStreamUnverified);
                } else {
                    st.restrictions
                        .insert(RestrictionReason::PrivateStreamUnverified);
                }
                emit(
                    events,
                    event_id,
                    &key_of(&run, &GridId::new("g-env"), &r0(), ActionKind::Query),
                    DomainEventKind::EnvironmentObserved,
                );
            }
            EnvironmentChange::Balance => {
                let akey = key_of(&run, &GridId::new("g-env"), &r0(), ActionKind::Query);
                actions.push(ExternalAction::RefreshBalance {
                    action_key: akey.clone(),
                    account: account.clone(),
                });
                emit(
                    events,
                    event_id,
                    &akey,
                    DomainEventKind::EnvironmentObserved,
                );
            }
            EnvironmentChange::Rules(rules) => {
                st.runtime.rules = Some(rules.clone());
                plan.run = true;
                emit(
                    events,
                    event_id,
                    &key_of(&run, &GridId::new("g-env"), &r0(), ActionKind::Query),
                    DomainEventKind::EnvironmentObserved,
                );
            }
            EnvironmentChange::Time(_) => emit(
                events,
                event_id,
                &key_of(&run, &GridId::new("g-env"), &r0(), ActionKind::Query),
                DomainEventKind::EnvironmentObserved,
            ),
        },

        InputEvent::Control { command, .. } => match command {
            ControlCommand::Stop => {
                if matches!(
                    st.lifecycle,
                    Lifecycle::Stopping | Lifecycle::Stopped | Lifecycle::Ended
                ) {
                    return Err(CoreError::StateConflict(
                        "strategy is already stopping, stopped or ended".to_owned(),
                    ));
                }
                st.lifecycle = Lifecycle::Stopping;
                st.barrier.stop = true;
                st.barrier.pending_verification = true;
                let rt = &mut st.runtime;
                // 待买意图失效：Prepared 移除，结果未知的保留待核实。
                let invalidated: Vec<ActionKey> = rt
                    .pending_buys
                    .iter()
                    .filter(|(_, p)| p.trust == PendingTrust::Prepared)
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in invalidated {
                    rt.pending_buys.remove(&k);
                    rt.manual_invalidated.insert(k);
                }
                // 停止旧追价与拒单重试，但保留订单进度、身份和成交去重。
                // 本次会对仍有效的卖单输出撤单，后续终态仍须归并。
                for (grid, ctx) in &mut rt.reprice {
                    ctx.maker_rejected = false;
                    ctx.rejected_at_ms = None;
                    ctx.replacement_after_stop = true;
                    if rt
                        .cells
                        .get(grid)
                        .and_then(|c| c.round.as_ref())
                        .is_some_and(|round| !round.sell_terminal)
                        && !matches!(
                            ctx.state,
                            RepriceState::TerminalConfirmed | RepriceState::ReadyToReplace
                        )
                    {
                        ctx.state = RepriceState::CancelPrepared;
                    }
                }
                rt.rejected_intents.clear();
                // 只撤本地可证明归属的买单与有效卖单。
                let mut cancels: Vec<(GridId, OrderKey)> = Vec::new();
                for c in rt.cells.values() {
                    if let Some(b) = &c.buy {
                        cancels.push((c.grid_id.clone(), b.key.clone()));
                    }
                    if let Some(r) = &c.round
                        && !r.closed
                        && !r.sell_terminal
                        && let Some(k) = &r.sell_key
                        && rt.reprice.get(&c.grid_id).is_none_or(|ctx| {
                            !matches!(
                                ctx.state,
                                RepriceState::TerminalConfirmed | RepriceState::ReadyToReplace
                            )
                        })
                    {
                        cancels.push((c.grid_id.clone(), k.clone()));
                    }
                }
                for (g, key) in cancels {
                    actions.push(ExternalAction::CancelOrder {
                        action_key: key_of(&run, &g, &r0(), ActionKind::Cancel),
                        key,
                    });
                }
                emit(
                    events,
                    event_id,
                    &key_of(&run, &GridId::new("g-ctrl"), &r0(), ActionKind::Cancel),
                    DomainEventKind::LifecycleChanged(Lifecycle::Stopping),
                );
            }
            ControlCommand::StopProgress {
                all_orders_terminal,
                no_unknown_requests,
            } => {
                if st.lifecycle != Lifecycle::Stopping {
                    return Err(CoreError::StateConflict(
                        "strategy is not stopping".to_owned(),
                    ));
                }
                if *all_orders_terminal && *no_unknown_requests {
                    st.lifecycle = Lifecycle::Stopped;
                    st.barrier.pending_verification = false;
                    emit(
                        events,
                        event_id,
                        &key_of(&run, &GridId::new("g-ctrl"), &r0(), ActionKind::Query),
                        DomainEventKind::LifecycleChanged(Lifecycle::Stopped),
                    );
                } else {
                    // 撤单失败或结果未知：保持停止处理中，不宣称全部订单已撤销。
                    emit(
                        events,
                        event_id,
                        &key_of(&run, &GridId::new("g-ctrl"), &r0(), ActionKind::Query),
                        DomainEventKind::Waiting(WaitReason::QueryOutcome),
                    );
                }
            }
            ControlCommand::Resume => match st.lifecycle {
                Lifecycle::Stopped => {
                    st.lifecycle = Lifecycle::Running;
                    st.barrier.stop = false;
                    st.barrier.pending_verification = false;
                    emit(
                        events,
                        event_id,
                        &key_of(&run, &GridId::new("g-ctrl"), &r0(), ActionKind::Query),
                        DomainEventKind::LifecycleChanged(Lifecycle::Running),
                    );
                }
                Lifecycle::Error => {
                    if st.barrier.journal_failure {
                        return Err(CoreError::StateConflict(
                            "journal barrier requires repair before resume".to_owned(),
                        ));
                    }
                    st.lifecycle = Lifecycle::Running;
                    emit(
                        events,
                        event_id,
                        &key_of(&run, &GridId::new("g-ctrl"), &r0(), ActionKind::Query),
                        DomainEventKind::LifecycleChanged(Lifecycle::Running),
                    );
                }
                _ => {
                    return Err(CoreError::StateConflict(
                        "explicit resume is not allowed in the current lifecycle".to_owned(),
                    ));
                }
            },
            ControlCommand::ManualRecover => {
                // 主动 Stopped/Ended 不自动恢复；仅异常停机前仍在运行的策略进入 Recovering。
                if !matches!(st.lifecycle, Lifecycle::Running | Lifecycle::Recovering) {
                    return Err(CoreError::StateConflict(
                        "stopped/ended strategies do not auto-recover".to_owned(),
                    ));
                }
                st.lifecycle = Lifecycle::Recovering;
                let rt = &mut st.runtime;
                // 查询已知订单终态；有效卖单保留，不生成撤单动作。
                let mut queries: Vec<(GridId, OrderKey)> = Vec::new();
                for c in rt.cells.values() {
                    if let Some(b) = &c.buy {
                        queries.push((c.grid_id.clone(), b.key.clone()));
                    }
                    if let Some(r) = &c.round
                        && !r.closed
                        && let Some(k) = &r.sell_key
                    {
                        queries.push((c.grid_id.clone(), k.clone()));
                    }
                }
                for (g, key) in queries {
                    actions.push(ExternalAction::QueryOrder {
                        action_key: key_of(&run, &g, &r0(), ActionKind::Query),
                        key,
                    });
                }
                // 已终结但费用/结算未完成的已知订单，按需查询成交明细，不扩展为全账户扫描。
                let mut missing_fees = Vec::new();
                for cell in rt.cells.values() {
                    let Some(round) = &cell.round else {
                        continue;
                    };
                    for attempt in round.sell_attempts.values() {
                        let complete = attempt
                            .slices
                            .values()
                            .filter(|s| s.fee_complete && s.settled)
                            .try_fold(Decimal::ZERO, |sum, s| sum.checked_add(s.qty.get()));
                        if complete != Some(attempt.filled_qty.get())
                            || (round
                                .sell_key
                                .as_ref()
                                .is_some_and(|key| key.matches(&attempt.order_key))
                                && !round.sell_terminal)
                        {
                            missing_fees.push((
                                cell.grid_id.clone(),
                                round.round_id.clone(),
                                attempt.order_key.client_order_id.clone(),
                            ));
                        }
                    }
                }
                for (g, rid, cid) in missing_fees {
                    let fill = FillKey::new(
                        account.clone(),
                        instr.clone(),
                        cid,
                        format!("fee-{}", rid.as_str()),
                    );
                    actions.push(ExternalAction::QueryFillDetails {
                        action_key: key_of(&run, &g, &rid, ActionKind::Query),
                        fill,
                    });
                }
                emit(
                    events,
                    event_id,
                    &key_of(&run, &GridId::new("g-ctrl"), &r0(), ActionKind::Query),
                    DomainEventKind::Waiting(WaitReason::QueryOutcome),
                );
            }
            ControlCommand::RecoverComplete => {
                if st.lifecycle != Lifecycle::Recovering {
                    return Err(CoreError::StateConflict(
                        "strategy is not recovering".to_owned(),
                    ));
                }
                st.lifecycle = Lifecycle::Running;
                // 按当前盘口合并返买/初始候选，只补当前缺口。
                plan.run = true;
                emit(
                    events,
                    event_id,
                    &key_of(&run, &GridId::new("g-ctrl"), &r0(), ActionKind::Query),
                    DomainEventKind::LifecycleChanged(Lifecycle::Running),
                );
            }
            ControlCommand::JournalFault { repaired } => {
                if *repaired {
                    st.barrier.journal_failure = false;
                    st.restrictions.remove(&RestrictionReason::JournalFailure);
                } else {
                    st.lifecycle = Lifecycle::Error;
                    st.barrier.journal_failure = true;
                    st.restrictions.insert(RestrictionReason::JournalFailure);
                }
                emit(
                    events,
                    event_id,
                    &key_of(&run, &GridId::new("g-ctrl"), &r0(), ActionKind::Query),
                    DomainEventKind::LifecycleChanged(Lifecycle::Error),
                );
            }
            ControlCommand::EndAndRebuild {
                grid_quote_amount,
                run_id,
                prices,
                initial_buy_levels,
            } => {
                if grid_quote_amount.get() <= Decimal::ZERO
                    || *run_id == st.run_id
                    || st
                        .archived_runs
                        .iter()
                        .any(|archived| archived.run_id == *run_id)
                    || prices.is_empty()
                    || prices.windows(2).any(|w| w[1] <= w[0])
                {
                    return Err(CoreError::RuleViolation(
                        "unused run id, positive grid amount and increasing prices required"
                            .to_owned(),
                    ));
                }
                // 先核实旧订单及未知请求全部终结。
                let (exited, unsettled_fees, unresolved_slices) = {
                    let rt = &st.runtime;
                    let has_active = rt.cells.values().any(|c| {
                        c.buy.is_some()
                            || c.round.as_ref().is_some_and(|r| {
                                // 未闭环批次是资产事实，不是活动订单；只有未终结的卖单才算。
                                r.sell_key.is_some() && !r.sell_terminal && !r.closed
                            })
                    });
                    let has_unknown = rt
                        .pending_buys
                        .values()
                        .any(|p| p.trust == PendingTrust::SentUnknown)
                        || st.barrier.pending_verification;
                    if has_active || has_unknown {
                        return Err(CoreError::StateConflict(
                            "old orders and unknown requests must be settled first".to_owned(),
                        ));
                    }
                    let mut exited = Decimal::ZERO;
                    let mut unsettled_fees = 0u32;
                    let mut unresolved_slices = 0u32;
                    for c in rt.cells.values() {
                        if let Some(b) = &c.buy {
                            exited += b.filled_qty.get();
                        }
                        if let Some(r) = &c.round {
                            // 按剩余待售数量归档，不按买入总量重复计入已卖出的币。
                            exited += r.remaining_qty.get();
                            if !r.fee_complete {
                                unsettled_fees += 1;
                            }
                            unresolved_slices += r.slices_total.saturating_sub(r.slices_settled);
                        }
                    }
                    for archived in &rt.archived_rounds {
                        let r = &archived.round;
                        exited += r.remaining_qty.get();
                        if !r.fee_complete {
                            unsettled_fees += 1;
                        }
                        unresolved_slices += r.slices_total.saturating_sub(r.slices_settled);
                    }
                    (exited, unsettled_fees, unresolved_slices)
                };
                // 归档旧运行：旧持币退出管理，未结算项如实保留，不计为已完成收益。
                let exited_qty = BaseQty::new(exited)?;
                st.protected.exited_managed =
                    st.protected.exited_managed.checked_add(exited_qty)?;
                st.archived_runs.push(ArchivedRun {
                    run_id: st.run_id.clone(),
                    exited_base_qty: exited_qty,
                    unsettled_fee_records: unsettled_fees,
                    unresolved_slices,
                });
                // 新运行：新 run_id、全新 runtime，只使用计价币，旧意图不继承。
                st.run_id = run_id.clone();
                st.lifecycle = Lifecycle::Running;
                st.barrier.stop = false;
                st.barrier.journal_failure = false;
                st.barrier.pending_verification = false;
                st.restrictions.clear();
                let mut fresh = StrategyRuntime {
                    buy_notional: Some(*grid_quote_amount),
                    client_id_namespace: run_id.as_str().to_owned(),
                    prices: prices.clone(),
                    initial_buy_levels: *initial_buy_levels,
                    rules: st.runtime.rules.clone(),
                    ..Default::default()
                };
                for (i, p) in prices.iter().enumerate() {
                    let g = grid_id_of(*p);
                    fresh.cells.insert(
                        g.clone(),
                        GridCell {
                            index: i,
                            grid_id: g,
                            price: *p,
                            buy: None,
                            round: None,
                        },
                    );
                }
                if !prices.is_empty() {
                    fresh.bottom_index = Some(prices.len() - 1);
                }
                st.runtime = fresh;
                plan.run = true;
                emit(
                    events,
                    event_id,
                    &key_of(run_id, &GridId::new("g-ctrl"), &r0(), ActionKind::NewBuy),
                    DomainEventKind::LifecycleChanged(Lifecycle::Ended),
                );
                emit(
                    events,
                    event_id,
                    &key_of(run_id, &GridId::new("g-ctrl"), &r0(), ActionKind::NewBuy),
                    DomainEventKind::LifecycleChanged(Lifecycle::Running),
                );
            }
            ControlCommand::ActionResult {
                action_key,
                outcome,
                order_key,
            } => {
                if action_key.run_id != run {
                    emit(
                        events,
                        event_id,
                        action_key,
                        DomainEventKind::StaleObservation,
                    );
                    return Ok(());
                }
                let rt = &mut st.runtime;
                {
                    let actual = order_key;
                    if *outcome == ActionOutcome::Confirmed
                        && matches!(
                            action_key.action,
                            ActionKind::SourceSell | ActionKind::ReplaceSell
                        )
                        && let Some(ctx) = rt.reprice.get_mut(&action_key.grid_id)
                        && ctx.round_id == action_key.round_id
                        && ctx.client_order_id != actual.client_order_id
                        && let Some(progress) = ctx.order_progress.get_mut(&actual.client_order_id)
                        && progress.order_key.matches(actual)
                    {
                        progress.order_key = merge_order_key(&progress.order_key, actual)?;
                        if let Some(attempt) = rt
                            .cells
                            .get_mut(&action_key.grid_id)
                            .and_then(|c| c.round.as_mut())
                            .and_then(|r| r.sell_attempts.get_mut(&actual.client_order_id))
                        {
                            attempt.order_key = merge_order_key(&attempt.order_key, actual)?;
                        }
                        return Ok(());
                    }
                    let expected = rt
                        .pending_buys
                        .get(action_key)
                        .map(|pending| {
                            OrderKey::new(
                                account.clone(),
                                instr.clone(),
                                pending.client_order_id.clone(),
                                None,
                            )
                        })
                        .or_else(|| {
                            if action_key.action == ActionKind::NewBuy {
                                rt.cells
                                    .get(&action_key.grid_id)
                                    .and_then(|cell| cell.buy.as_ref())
                                    .map(|buy| buy.key.clone())
                            } else {
                                rt.reprice
                                    .get(&action_key.grid_id)
                                    .filter(|ctx| ctx.round_id == action_key.round_id)
                                    .map(|ctx| ctx.old_order_key.clone())
                            }
                        });
                    if expected.is_none() {
                        emit(
                            events,
                            event_id,
                            action_key,
                            DomainEventKind::StaleObservation,
                        );
                        return Ok(());
                    }
                    if expected.is_some_and(|expected| !expected.matches(actual)) {
                        if *outcome == ActionOutcome::Confirmed {
                            return Err(CoreError::AssetAnomaly(
                                "confirmed order key does not match intent".to_owned(),
                            ));
                        }
                        emit(
                            events,
                            event_id,
                            action_key,
                            DomainEventKind::StaleObservation,
                        );
                        return Ok(());
                    }
                }
                match outcome {
                    ActionOutcome::Confirmed => {
                        if let Some(p) = rt.pending_buys.remove(action_key) {
                            let idx = rt.prices.iter().position(|x| *x == p.price).unwrap_or(0);
                            let key = order_key.clone();
                            let cell =
                                rt.cells
                                    .entry(p.grid_id.clone())
                                    .or_insert_with(|| GridCell {
                                        index: idx,
                                        grid_id: p.grid_id.clone(),
                                        price: p.price,
                                        buy: None,
                                        round: None,
                                    });
                            cell.buy = Some(CellBuy {
                                key,
                                status: OrderStatus::Open,
                                planned_qty: p.qty,
                                filled_qty: zero_qty()?,
                                fill_cumulative: zero_qty()?,
                                status_cumulative: None,
                                base_fee_qty: None,
                            });
                        } else {
                            let actual = order_key;
                            if let Some(buy) = rt
                                .cells
                                .get_mut(&action_key.grid_id)
                                .and_then(|c| c.buy.as_mut())
                                && action_key.action == ActionKind::NewBuy
                            {
                                if !buy.key.matches(actual) {
                                    return Err(CoreError::AssetAnomaly(
                                        "confirmed order key does not match intent".to_owned(),
                                    ));
                                }
                                buy.key = merge_order_key(&buy.key, actual)?;
                            } else if matches!(
                                action_key.action,
                                ActionKind::SourceSell | ActionKind::ReplaceSell
                            ) {
                                if let Some(round) = rt
                                    .cells
                                    .get_mut(&action_key.grid_id)
                                    .and_then(|c| c.round.as_mut())
                                    && round.round_id == action_key.round_id
                                    && let Some(expected) = &round.sell_key
                                {
                                    if !expected.matches(actual) {
                                        return Err(CoreError::AssetAnomaly(
                                            "confirmed sell key does not match intent".to_owned(),
                                        ));
                                    }
                                    round.sell_key = Some(merge_order_key(expected, actual)?);
                                }
                                if let Some(ctx) = rt.reprice.get_mut(&action_key.grid_id) {
                                    if !ctx.old_order_key.matches(actual) {
                                        return Err(CoreError::AssetAnomaly(
                                            "confirmed sell key does not match attempt".to_owned(),
                                        ));
                                    }
                                    ctx.old_order_key =
                                        merge_order_key(&ctx.old_order_key, actual)?;
                                    if let Some(progress) =
                                        ctx.order_progress.get_mut(&actual.client_order_id)
                                    {
                                        progress.order_key =
                                            merge_order_key(&progress.order_key, actual)?;
                                    }
                                }
                            }
                        }
                    }
                    ActionOutcome::DefinitivelyRejected => {
                        // 买单明确拒单：等待新鲜盘口后按原价、原量、maker-only 重试。
                        // 补买/底补/返买占位只在 pending_buys；初始买单已确认落在 cell.buy。
                        // 两条路径都必须保存真实数量与原幂等键，否则重试会挂出 0 数量单。
                        let intent = if let Some(p) = rt.pending_buys.remove(action_key) {
                            Some(RejectedIntent {
                                grid_id: p.grid_id.clone(),
                                side: OrderSide::Buy,
                                price: p.price,
                                qty: p.qty,
                                client_order_id: p.client_order_id.clone(),
                                action_key: action_key.clone(),
                                rejected_at_ms: now.0,
                            })
                        } else if rt.reprice.contains_key(&action_key.grid_id) {
                            // 卖单追价上下文：由 reprice_transition 记录 maker 拒单标志，
                            // 不在此登记买单重试意图。
                            None
                        } else {
                            rt.cells.get(&action_key.grid_id).and_then(|cell| {
                                cell.buy.as_ref().map(|b| RejectedIntent {
                                    grid_id: cell.grid_id.clone(),
                                    side: OrderSide::Buy,
                                    price: cell.price,
                                    qty: b.planned_qty,
                                    client_order_id: b.key.client_order_id.clone(),
                                    action_key: key_of(
                                        &run,
                                        &cell.grid_id,
                                        &r0(),
                                        ActionKind::NewBuy,
                                    ),
                                    rejected_at_ms: now.0,
                                })
                            })
                        };
                        if let Some(intent) = intent {
                            if let Some(cell) = rt.cells.get_mut(&intent.grid_id) {
                                cell.buy = None;
                            }
                            rt.rejected_intents.insert(intent.grid_id.clone(), intent);
                        }
                    }
                    ActionOutcome::SentUnknown | ActionOutcome::StillNotFound => {
                        if let Some(p) = rt.pending_buys.get_mut(action_key) {
                            p.trust = PendingTrust::SentUnknown;
                        }
                    }
                }
                emit(
                    events,
                    event_id,
                    action_key,
                    DomainEventKind::Waiting(WaitReason::QueryOutcome),
                );
            }
            ControlCommand::CheckMinimum => {
                plan.run = true;
                emit(
                    events,
                    event_id,
                    &key_of(&run, &GridId::new("g-ctrl"), &r0(), ActionKind::Query),
                    DomainEventKind::EnvironmentObserved,
                );
            }
        },

        InputEvent::ManualCancel {
            grid_id,
            has_asset,
            all_buys_canceled,
            ..
        } => {
            let rt = &mut st.runtime;
            let prices = rt.prices.clone();
            let round_id = RoundId::new(event_id.as_str());
            let mut canceled: Vec<(GridId, Option<BaseQty>)> = Vec::new();
            if *all_buys_canceled {
                let gs: Vec<GridId> = rt
                    .cells
                    .values()
                    .filter(|c| c.buy.is_some())
                    .map(|c| c.grid_id.clone())
                    .collect();
                for g in gs {
                    let residual = rt
                        .cells
                        .get(&g)
                        .and_then(|c| c.buy.as_ref())
                        .map(|b| b.filled_qty);
                    if let Some(cell) = rt.cells.get_mut(&g) {
                        cell.buy = None;
                    }
                    canceled.push((g, residual));
                }
            } else {
                let residual = rt
                    .cells
                    .get(grid_id)
                    .and_then(|c| c.buy.as_ref())
                    .map(|b| b.filled_qty);
                if let Some(cell) = rt.cells.get_mut(grid_id) {
                    cell.buy = None;
                }
                canceled.push((grid_id.clone(), residual));
            }
            for (g, residual) in canceled {
                let ikey = key_of(&run, &g, &r0(), ActionKind::NewBuy);
                rt.manual_invalidated.insert(ikey.clone());
                emit(events, event_id, &ikey, DomainEventKind::IntentInvalidated);
                emit(
                    events,
                    event_id,
                    &key_of(&run, &g, &r0(), ActionKind::Cancel),
                    DomainEventKind::BuyCanceled,
                );
                // 部分买单撤销后有资产：生成残余闭环，不额外触发一次完全买入补单。
                if let Some(rq) = residual
                    && *has_asset
                    && rq.get() > Decimal::ZERO
                {
                    let (sell_price, sell_client) =
                        create_residual_round(rt, &g, &round_id, rq, account, &instr, &prices)?;
                    let skey = key_of(&run, &g, &round_id, ActionKind::SourceSell);
                    emit(events, event_id, &skey, DomainEventKind::SellIntentCreated);
                    actions.push(ExternalAction::PlaceMakerOrder {
                        action_key: skey,
                        side: OrderSide::Sell,
                        price: sell_price,
                        qty: rq,
                        client_order_id: sell_client,
                        maker_only: true,
                    });
                }
            }
            plan.run = true;
        }

        InputEvent::UnknownOrder { .. } => emit(
            events,
            event_id,
            &key_of(&run, &GridId::new("g-unknown"), &r0(), ActionKind::Query),
            DomainEventKind::UnknownOrderIgnored,
        ),
    }
    Ok(())
}

fn create_residual_round(
    rt: &mut StrategyRuntime,
    grid: &GridId,
    round_id: &RoundId,
    residual_qty: BaseQty,
    account: &AccountKey,
    instrument: &InstrumentId,
    prices: &[Price],
) -> Result<(Price, String), CoreError> {
    let cell = rt
        .cells
        .get(grid)
        .ok_or_else(|| CoreError::StateConflict("grid cell missing".to_owned()))?;
    let idx = cell.index;
    let cell_price = cell.price;
    let sell_price = prices.get(idx + 1).copied().unwrap_or(cell_price);
    let sell_client = next_client_id(rt, "sell-residual", grid);
    let sell_key = OrderKey::new(
        account.clone(),
        instrument.clone(),
        sell_client.clone(),
        None,
    );
    {
        let cell = rt
            .cells
            .get_mut(grid)
            .ok_or_else(|| CoreError::StateConflict("grid cell missing".to_owned()))?;
        cell.round = Some(CellRound {
            round_id: round_id.clone(),
            batch_qty: residual_qty,
            remaining_qty: residual_qty,
            sell_price,
            sell_key: Some(sell_key),
            sell_terminal: false,
            fee_complete: false,
            slices_total: 0,
            slices_settled: 0,
            sell_attempts: BTreeMap::new(),
            residual: zero_qty()?,
            closed: false,
            rebuy_emitted: false,
        });
    }
    Ok((sell_price, sell_client))
}

/// 首个可信订单/成交观察即可把待提交事实转成活动买单；REST ACK 不再重建数量。
fn materialize_pending_buy(
    rt: &mut StrategyRuntime,
    observed: &OrderKey,
    account: &AccountKey,
    instrument: &InstrumentId,
) -> Result<(), CoreError> {
    if observed.account != *account || observed.instrument != *instrument {
        return Ok(());
    }
    let pending_key = rt
        .pending_buys
        .iter()
        .find(|(_, p)| p.client_order_id == observed.client_order_id)
        .map(|(k, _)| k.clone());
    if let Some(key) = pending_key {
        let p = rt
            .pending_buys
            .remove(&key)
            .ok_or_else(|| CoreError::StateConflict("pending buy missing".to_owned()))?;
        let cell = rt
            .cells
            .get_mut(&p.grid_id)
            .ok_or_else(|| CoreError::StateConflict("pending buy cell missing".to_owned()))?;
        if cell.buy.is_some() || cell.round.is_some() {
            return Err(CoreError::StateConflict(
                "pending buy cell already occupied".to_owned(),
            ));
        }
        cell.buy = Some(CellBuy {
            key: observed.clone(),
            status: OrderStatus::Unconfirmed,
            planned_qty: p.qty,
            filled_qty: zero_qty()?,
            fill_cumulative: zero_qty()?,
            status_cumulative: None,
            base_fee_qty: None,
        });
    }
    Ok(())
}

fn register_round_attempt(
    rt: &mut StrategyRuntime,
    grid: &GridId,
    key: OrderKey,
    qty: BaseQty,
) -> Result<(), CoreError> {
    let round = rt
        .cells
        .get_mut(grid)
        .and_then(|c| c.round.as_mut())
        .ok_or_else(|| CoreError::StateConflict("sell round missing".to_owned()))?;
    round.sell_attempts.insert(
        key.client_order_id.clone(),
        SellAttempt {
            order_key: key,
            planned_qty: qty,
            filled_qty: zero_qty()?,
            slices: BTreeMap::new(),
        },
    );
    round.fee_complete = false;
    Ok(())
}

/// 只对已确认成交数量计算完成覆盖；不能用旧代次的完成覆盖新代次。
fn refresh_round_completion(round: &mut CellRound) -> Result<(), CoreError> {
    let mut fee_complete = !round.sell_attempts.is_empty()
        && (round.sell_terminal
            || round
                .sell_attempts
                .values()
                .any(|a| a.filled_qty.get() > Decimal::ZERO));
    let mut total = 0u32;
    let mut settled = 0u32;
    for attempt in round.sell_attempts.values() {
        let mut fee_qty = zero_qty()?;
        let mut slice_qty = zero_qty()?;
        for slice in attempt.slices.values() {
            total = total.saturating_add(1);
            slice_qty = slice_qty.checked_add(slice.qty)?;
            if slice.fee_complete {
                fee_qty = fee_qty.checked_add(slice.qty)?;
            }
            if slice.settled {
                settled = settled.saturating_add(1);
            }
        }
        fee_complete &= fee_qty == attempt.filled_qty;
        // 未收到明细的已成交数量也占一个待结算缺口；汇总字段只是展示。
        if slice_qty < attempt.filled_qty {
            total = total.saturating_add(1);
        }
    }
    round.fee_complete = fee_complete;
    round.slices_total = total;
    round.slices_settled = settled;
    Ok(())
}

fn sync_sell_attempts(rt: &mut StrategyRuntime, grid: &GridId) -> Result<(), CoreError> {
    let Some(ctx) = rt.reprice.get_mut(grid) else {
        return Ok(());
    };
    let Some(round) = rt.cells.get_mut(grid).and_then(|c| c.round.as_mut()) else {
        return Ok(());
    };
    for (client, progress) in &mut ctx.order_progress {
        if let Some(attempt) = round.sell_attempts.get_mut(client) {
            attempt.order_key = merge_order_key(&attempt.order_key, &progress.order_key)?;
            progress.order_key = attempt.order_key.clone();
            if ctx.client_order_id == *client {
                ctx.old_order_key = merge_order_key(&ctx.old_order_key, &attempt.order_key)?;
                if let Some(key) = &mut round.sell_key {
                    *key = merge_order_key(key, &attempt.order_key)?;
                }
            }
            attempt.filled_qty = attempt
                .filled_qty
                .max(progress.fill_cumulative.max(progress.status_cumulative));
        }
    }
    round.remaining_qty = round.batch_qty.checked_sub(ctx.confirmed_filled_qty)?;
    refresh_round_completion(round)
}

fn maybe_close_round(
    rt: &mut StrategyRuntime,
    run: &RunId,
    grid_id: &GridId,
    event_id: &EventId,
    events: &mut Vec<DomainEvent>,
    plan: &mut ReplenishPlan,
    allow_close: bool,
) {
    // 停止/错误屏障期间不关闭轮次、不登记返买意图；事实保留，恢复后补齐。
    if !allow_close {
        return;
    }
    let cell = match rt.cells.get_mut(grid_id) {
        Some(c) => c,
        None => return,
    };
    let idx = cell.index;
    let round = match cell.round.as_ref() {
        Some(r) => r,
        None => return,
    };
    if round.closed || round.rebuy_emitted {
        return;
    }
    let can_close = round.sell_terminal
        && round.fee_complete
        && round.slices_settled >= round.slices_total
        && round.sell_attempts.values().all(|attempt| {
            let complete = attempt
                .slices
                .values()
                .filter(|s| s.settled && s.fee_complete)
                .try_fold(Decimal::ZERO, |sum, slice| sum.checked_add(slice.qty.get()));
            complete == Some(attempt.filled_qty.get())
        })
        && round.remaining_qty.get() == Decimal::ZERO
        && round.residual.get() == Decimal::ZERO;
    if !can_close {
        return;
    }
    let round_id = round.round_id.clone();
    let Some(mut closed_round) = cell.round.take() else {
        return;
    };
    closed_round.closed = true;
    closed_round.rebuy_emitted = true;
    let key = key_of(run, grid_id, &round_id, ActionKind::NewBuy);
    emit(events, event_id, &key, DomainEventKind::RoundClosed);
    rt.reprice.remove(grid_id);
    rt.archived_rounds.push(ArchivedRound {
        run_id: run.clone(),
        grid_id: grid_id.clone(),
        round: closed_round,
    });
    // 返买开启新轮次，与已关闭轮次区分，避免复用已发送的客户端订单 ID。
    let next_round = RoundId::new(format!("r-{}", rt.archived_rounds.len().saturating_add(1)));
    plan.rebuy.push((idx, next_round));
    plan.run = true;
}

/// 合并处理：先完全买入应有的一笔底部补买与已完成轮次返买，再计算最低缺口，统一去重。
fn replenish(
    st: &mut StrategyState,
    event_id: &EventId,
    plan: ReplenishPlan,
    events: &mut Vec<DomainEvent>,
    actions: &mut Vec<ExternalAction>,
) -> Result<(), CoreError> {
    let run = st.run_id.clone();
    let rt = &mut st.runtime;
    let prices = rt.prices.clone();
    let levels = rt.initial_buy_levels as usize;
    let bottom = match rt.bottom_index {
        Some(b) => b,
        None => return Ok(()),
    };

    // 活动买单、未闭环轮次、有效意图与未知在途占位都占用格。
    let mut occupied: BTreeSet<usize> = BTreeSet::new();
    for cell in rt.cells.values() {
        if cell.buy.is_some() || cell.round.as_ref().is_some_and(|r| !r.closed) {
            occupied.insert(cell.index);
        }
    }
    for p in rt.pending_buys.values() {
        if let Some(c) = rt.cells.get(&p.grid_id) {
            occupied.insert(c.index);
        }
    }

    // 底部候选只向下查找空闲格，不向上回绕。
    let mut candidates: Vec<usize> = Vec::new();
    let mut i = bottom;
    while i > 0 {
        i -= 1;
        if !occupied.contains(&i) {
            candidates.push(i);
        }
    }
    let mut cursor = 0usize;

    let mut active_count = 0usize;
    for cell in rt.cells.values() {
        if cell.buy.is_some() {
            active_count += 1;
        }
    }
    active_count += rt.pending_buys.len();

    let mut newly: Vec<(usize, GridId, Price, RoundId, DomainEventKind)> = Vec::new();

    if plan.force_bottom {
        if let Some(&idx) = candidates.get(cursor) {
            cursor += 1;
            newly.push((
                idx,
                grid_id_of(prices[idx]),
                prices[idx],
                RoundId::new("r-0"),
                DomainEventKind::BottomBuyCreated,
            ));
            active_count += 1;
        } else {
            rt.pending_gap = rt.pending_gap.saturating_add(1);
        }
    }

    for (idx, round_id) in &plan.rebuy {
        if *idx < prices.len() && !occupied.contains(idx) && !newly.iter().any(|(i, ..)| i == idx) {
            newly.push((
                *idx,
                grid_id_of(prices[*idx]),
                prices[*idx],
                round_id.clone(),
                DomainEventKind::RebuyCreated,
            ));
            active_count += 1;
        }
    }

    let mut unfilled = 0u32;
    let gap = levels.saturating_sub(active_count);
    for _ in 0..gap {
        while cursor < candidates.len()
            && newly
                .iter()
                .any(|(i, ..)| Some(*i) == candidates.get(cursor).copied())
        {
            cursor += 1;
        }
        if let Some(&idx) = candidates.get(cursor) {
            cursor += 1;
            newly.push((
                idx,
                grid_id_of(prices[idx]),
                prices[idx],
                RoundId::new("r-0"),
                DomainEventKind::BuyIntentCreated,
            ));
            active_count += 1;
        } else {
            unfilled += 1;
            break;
        }
    }
    if unfilled > 0 {
        rt.pending_gap = rt.pending_gap.saturating_add(unfilled);
    }
    if active_count >= levels {
        rt.pending_gap = 0;
    }

    for (idx, g, price, round, kind) in newly {
        let akey = key_of(&run, &g, &round, ActionKind::NewBuy);
        if rt.emitted_actions.contains(&akey) {
            continue;
        }
        let rules = match &rt.rules {
            Some(r) => r.clone(),
            None => {
                emit(
                    events,
                    event_id,
                    &akey,
                    DomainEventKind::Waiting(WaitReason::Rules),
                );
                rt.pending_gap = rt.pending_gap.saturating_add(1);
                continue;
            }
        };
        let order_qty = buy_qty_for_price(rt, price)?;
        // 数量按步长对齐后可能为 0 或违反静态规则；此时保留缺口、给出等待原因，
        // 不输出非法买单，也不占用该格的去重标记（规则修复后可重新补买）。
        let notional = price.get().checked_mul(order_qty.get());
        let legal = order_qty.get() > Decimal::ZERO
            && order_qty.get() >= rules.min_qty.get()
            && order_qty.get() <= rules.max_qty.get()
            && notional.is_some_and(|n| {
                n >= rules.min_quote_amount.get() && n <= rules.max_quote_amount.get()
            });
        if !legal {
            rt.pending_gap = rt.pending_gap.saturating_add(1);
            emit(
                events,
                event_id,
                &akey,
                DomainEventKind::Waiting(WaitReason::Rules),
            );
            continue;
        }
        let cid = next_client_id(rt, "buy", &g);
        rt.emitted_actions.insert(akey.clone());
        rt.cells.entry(g.clone()).or_insert_with(|| GridCell {
            index: idx,
            grid_id: g.clone(),
            price,
            buy: None,
            round: None,
        });
        rt.pending_buys.insert(
            akey.clone(),
            PendingBuy {
                grid_id: g.clone(),
                price,
                qty: order_qty,
                client_order_id: cid.clone(),
                trust: PendingTrust::Prepared,
            },
        );
        emit(events, event_id, &akey, kind);
        actions.push(ExternalAction::PlaceMakerOrder {
            action_key: akey,
            side: OrderSide::Buy,
            price,
            qty: order_qty,
            client_order_id: cid,
            maker_only: true,
        });
    }
    Ok(())
}

/// 状态观察累计与逐笔成交累计分别记录，归并取 max，避免同一笔重复计量。
fn merge_status_cumulative(buy: &mut CellBuy, c: BaseQty) -> Result<(), CoreError> {
    if c > buy.planned_qty {
        return Err(CoreError::AssetAnomaly(
            "cumulative quantity exceeds planned quantity".to_owned(),
        ));
    }
    let cumulative = buy.status_cumulative.map_or(c, |previous| previous.max(c));
    buy.status_cumulative = Some(cumulative);
    buy.filled_qty = buy.fill_cumulative.max(cumulative);
    Ok(())
}

/// 逐笔成交累计；超过计划量必须报资产异常，不得静默截断。
/// 契约 H2：买入手续费扣基础币时取出费用数量；其它扣费资产不改变基础币到账。
fn buy_base_fee(f: &crate::model::order::FillObservation) -> Result<Option<BaseQty>, CoreError> {
    match &f.fee {
        Some(ActualFee {
            asset: FeeAsset::Base,
            amount,
            ..
        }) => Ok(Some(BaseQty::new(*amount).map_err(|_| {
            CoreError::AssetAnomaly("base fee is not a valid quantity".to_owned())
        })?)),
        _ => Ok(None),
    }
}

fn merge_fill(buy: &mut CellBuy, q: BaseQty) -> Result<(), CoreError> {
    let sum = buy.fill_cumulative.checked_add(q)?;
    if sum > buy.planned_qty {
        return Err(CoreError::AssetAnomaly(
            "fill quantity exceeds planned quantity".to_owned(),
        ));
    }
    buy.fill_cumulative = sum;
    buy.filled_qty = sum.max(buy.status_cumulative.unwrap_or(zero_qty()?));
    Ok(())
}

/// 卖单代次分别累计后再汇总，同一笔成交的状态和逐笔消息只计一次。
fn merge_sell_progress(
    ctx: &mut RepriceContext,
    client: &str,
    qty: BaseQty,
    is_fill: bool,
) -> Result<(), CoreError> {
    let Some(progress) = ctx.order_progress.get_mut(client) else {
        return Ok(());
    };
    if is_fill {
        progress.fill_cumulative = progress.fill_cumulative.checked_add(qty)?;
    } else {
        progress.status_cumulative = progress.status_cumulative.max(qty);
    }
    if progress.fill_cumulative.max(progress.status_cumulative) > progress.planned_qty {
        return Err(CoreError::AssetAnomaly(
            "sell fill exceeds attempt quantity".to_owned(),
        ));
    }
    let mut total = zero_qty()?;
    for progress in ctx.order_progress.values() {
        total = total.checked_add(progress.fill_cumulative.max(progress.status_cumulative))?;
    }
    if total > ctx.planned_qty {
        return Err(CoreError::AssetAnomaly(
            "sell fills exceed source quantity".to_owned(),
        ));
    }
    ctx.confirmed_filled_qty = total;
    Ok(())
}

/// 补齐交易所身份时不允许冲突，也不让缺字段的迟到观察擦除已知身份。
fn merge_order_key(expected: &OrderKey, observed: &OrderKey) -> Result<OrderKey, CoreError> {
    if !expected.matches(observed) {
        return Err(CoreError::AssetAnomaly(
            "order identity conflict".to_owned(),
        ));
    }
    let mut merged = expected.clone();
    if observed.exchange_order_id.is_some() {
        merged.exchange_order_id = observed.exchange_order_id.clone();
    }
    Ok(merged)
}

/// 尚未确认挂出的首单不启动追价计时；等待 SellListed 的显式时间参数。
fn register_sell_attempt(
    rt: &mut StrategyRuntime,
    action: &ActionKey,
    price: Price,
    qty: BaseQty,
    client: &str,
    account: &AccountKey,
    instrument: &InstrumentId,
) -> Result<(), CoreError> {
    let cell = rt
        .cells
        .get(&action.grid_id)
        .ok_or_else(|| CoreError::StateConflict("sell cell missing".to_owned()))?;
    let target = rt.prices.get(cell.index + 1).copied().unwrap_or(cell.price);
    rt.reprice.insert(
        action.grid_id.clone(),
        RepriceContext {
            grid_id: action.grid_id.clone(),
            round_id: action.round_id.clone(),
            target_price: target,
            listed_price: price,
            listed_at_ms: 0,
            wait_ms: 0,
            last_seen_ms: 0,
            generation: 0,
            state: RepriceState::AwaitingListing,
            planned_qty: qty,
            confirmed_filled_qty: zero_qty()?,
            fees_complete: false,
            old_order_key: OrderKey::new(account.clone(), instrument.clone(), client, None),
            client_order_id: client.to_owned(),
            attempt_id: crate::model::ids::AttemptId::new(client),
            maker_rejected: false,
            rejected_at_ms: None,
            replacement_after_stop: false,
            not_found_queries: 0,
            seen_fill_keys: BTreeSet::new(),
            order_progress: BTreeMap::from([(
                client.to_owned(),
                SellProgress {
                    order_key: OrderKey::new(account.clone(), instrument.clone(), client, None),
                    planned_qty: qty,
                    fill_cumulative: zero_qty()?,
                    status_cumulative: zero_qty()?,
                },
            )]),
        },
    );
    register_round_attempt(
        rt,
        &action.grid_id,
        OrderKey::new(account.clone(), instrument.clone(), client, None),
        qty,
    )?;
    Ok(())
}

/// 在发出新代次前保存其身份；未知结果只查询该代次。
fn prepare_sell_attempt(
    rt: &mut StrategyRuntime,
    grid: &GridId,
    client: &str,
    price: Price,
    qty: BaseQty,
) -> Result<(), CoreError> {
    let ctx = rt
        .reprice
        .get_mut(grid)
        .ok_or_else(|| CoreError::StateConflict("sell context missing".to_owned()))?;
    ctx.old_order_key = OrderKey::new(
        ctx.old_order_key.account.clone(),
        ctx.old_order_key.instrument.clone(),
        client,
        None,
    );
    ctx.client_order_id = client.to_owned();
    ctx.attempt_id = crate::model::ids::AttemptId::new(client);
    ctx.replacement_after_stop = false;
    ctx.listed_price = price;
    ctx.state = RepriceState::AwaitingListing;
    ctx.order_progress.insert(
        client.to_owned(),
        SellProgress {
            order_key: ctx.old_order_key.clone(),
            planned_qty: qty,
            fill_cumulative: zero_qty()?,
            status_cumulative: zero_qty()?,
        },
    );
    if let Some(round) = rt.cells.get_mut(grid).and_then(|cell| cell.round.as_mut()) {
        round.sell_key = Some(ctx.old_order_key.clone());
        round.sell_terminal = false;
        round.residual = zero_qty()?;
    }
    let key = ctx.old_order_key.clone();
    register_round_attempt(rt, grid, key, qty)?;
    Ok(())
}

/// 每次新提交递增代次，生成唯一 client_order_id；业务意图仍由 action_key 表达。
fn fresh_seq(rt: &mut StrategyRuntime) -> u64 {
    rt.submit_seq = rt.submit_seq.saturating_add(1);
    rt.submit_seq
}

fn next_client_id(rt: &mut StrategyRuntime, prefix: &str, grid: &GridId) -> String {
    let seq = fresh_seq(rt);
    format!(
        "{prefix}-{}-{}-{grid}-{seq}",
        rt.client_id_namespace.len(),
        rt.client_id_namespace,
        grid = grid.as_str()
    )
}

fn restore_missing_sells(
    st: &mut StrategyState,
    account: &AccountKey,
    event_id: &EventId,
    events: &mut Vec<DomainEvent>,
    actions: &mut Vec<ExternalAction>,
) {
    let run = st.run_id.clone();
    let instrument = st.instrument.clone();
    let rt = &mut st.runtime;
    let missing: Vec<(GridId, Price, BaseQty, RoundId)> = rt
        .cells
        .values()
        .filter_map(|cell| {
            let round = cell.round.as_ref()?;
            if round.closed || round.sell_terminal || !round.sell_attempts.is_empty() {
                return None;
            }
            Some((
                cell.grid_id.clone(),
                round.sell_price,
                round.batch_qty,
                round.round_id.clone(),
            ))
        })
        .collect();
    for (grid, price, qty, round_id) in missing {
        let action_key = key_of(&run, &grid, &round_id, ActionKind::SourceSell);
        rt.emitted_actions.insert(action_key.clone());
        emit(
            events,
            event_id,
            &action_key,
            DomainEventKind::SellIntentCreated,
        );
        let client_order_id = next_client_id(rt, "sell-recover", &grid);
        if let Some(round) = rt.cells.get_mut(&grid).and_then(|cell| cell.round.as_mut()) {
            round.sell_key = Some(OrderKey::new(
                account.clone(),
                instrument.clone(),
                client_order_id.clone(),
                None,
            ));
        }
        actions.push(ExternalAction::PlaceMakerOrder {
            action_key,
            side: OrderSide::Sell,
            price,
            qty,
            client_order_id,
            maker_only: true,
        });
    }
}

/// 每格固定计价币金额：按候选买价与数量步长重算基础币数量。
fn buy_qty_for_price(rt: &StrategyRuntime, price: Price) -> Result<BaseQty, CoreError> {
    let notional = rt
        .buy_notional
        .ok_or_else(|| CoreError::StateConflict("grid quote amount missing".to_owned()))?;
    let rules = rt
        .rules
        .as_ref()
        .ok_or_else(|| CoreError::StateConflict("instrument rules missing".to_owned()))?;
    let raw = notional
        .get()
        .checked_div(price.get())
        .ok_or_else(|| CoreError::AssetAnomaly("buy notional division failed".to_owned()))?;
    Ok(align_qty_down(BaseQty::new(raw)?, rules.qty_step)?)
}

fn key_of(run: &RunId, grid: &GridId, round: &RoundId, action: ActionKind) -> ActionKey {
    ActionKey {
        run_id: run.clone(),
        grid_id: grid.clone(),
        round_id: round.clone(),
        action,
    }
}

fn grid_id_of(price: Price) -> GridId {
    GridId::new(price.get().to_string())
}

fn emit(events: &mut Vec<DomainEvent>, event_id: &EventId, key: &ActionKey, kind: DomainEventKind) {
    events.push(DomainEvent {
        event_id: event_id.clone(),
        run_id: key.run_id.clone(),
        grid_id: key.grid_id.clone(),
        round_id: key.round_id.clone(),
        action_key: key.clone(),
        kind,
    });
}

fn zero_qty() -> Result<BaseQty, CoreError> {
    Ok(BaseQty::new(Decimal::ZERO)?)
}

fn zero_protected() -> Result<ProtectedAssets, CoreError> {
    Ok(ProtectedAssets {
        retained_profit: zero_qty()?,
        dust: zero_qty()?,
        exited_managed: zero_qty()?,
    })
}

fn compute_bottom_index(rt: &StrategyRuntime) -> Option<usize> {
    let mut min: Option<usize> = None;
    for cell in rt.cells.values() {
        if cell.buy.is_some() {
            min = Some(min.map_or(cell.index, |m| m.min(cell.index)));
        }
    }
    for p in rt.pending_buys.values() {
        if let Some(cell) = rt.cells.get(&p.grid_id) {
            min = Some(min.map_or(cell.index, |m| m.min(cell.index)));
        }
    }
    min
}

// ---------------------------------------------------------------- Task 7：maker 价格与卖单撤改

/// 候选卖价 = ceil_to_tick(max(原网格目标卖价, 新鲜卖一))；可高于上界，但不低于目标价。
fn sell_candidate(target: Price, best_ask: Price, tick: Price) -> Result<Price, CoreError> {
    let raw = std::cmp::max(target.get(), best_ask.get());
    let candidate = align_price_up(Price::new(raw)?, tick)?;
    if candidate.get() < target.get() {
        return Err(CoreError::RuleViolation(
            "sell candidate below grid target price".to_owned(),
        ));
    }
    Ok(candidate)
}

/// 动态规则：候选不低于目标、单笔名义额在允许范围内；不满足则等待，不私改价格。
fn candidate_allowed(
    candidate: Price,
    target: Price,
    remaining: BaseQty,
    rules: &InstrumentRules,
) -> bool {
    if candidate.get() < target.get() {
        return false;
    }
    match candidate.get().checked_mul(remaining.get()) {
        Some(notional) => {
            notional <= rules.max_quote_amount.get() && notional >= rules.min_quote_amount.get()
        }
        None => false,
    }
}

fn remaining_qty(ctx: &RepriceContext) -> Result<BaseQty, CoreError> {
    if ctx.confirmed_filled_qty.get() >= ctx.planned_qty.get() {
        return zero_qty();
    }
    Ok(ctx.planned_qty.checked_sub(ctx.confirmed_filled_qty)?)
}

/// 超时检查：只在出现更低合法候选时请求撤单；同价或更高保留原单。
fn check_timeouts(
    rt: &mut StrategyRuntime,
    run: &RunId,
    lifecycle: Lifecycle,
    now_ms: u64,
    event_id: &EventId,
    events: &mut Vec<DomainEvent>,
    actions: &mut Vec<ExternalAction>,
) -> Result<(), CoreError> {
    // 需求第 3.8 节：停止中或已停止时不因追价计时器新增订单。
    // 保守处理：只有 Running 才允许超时追价，Starting/Recovering/Error/Ended 同样不触发。
    if lifecycle != Lifecycle::Running {
        return Ok(());
    }
    let best_ask = rt.best_ask;
    let rules = rt.rules.clone();
    let grids: Vec<GridId> = rt.reprice.keys().cloned().collect();
    for g in grids {
        let Some(ctx) = rt.reprice.get_mut(&g) else {
            continue;
        };
        if ctx.state != RepriceState::Idle || ctx.maker_rejected {
            continue;
        }
        let round_id = ctx.round_id.clone();
        let old_key = ctx.old_order_key.clone();
        // 墙钟倒退或不可信：重新等待完整周期并显示原因，不立即撤单。
        if now_ms < ctx.last_seen_ms {
            ctx.listed_at_ms = now_ms;
            ctx.last_seen_ms = now_ms;
            emit(
                events,
                event_id,
                &key_of(run, &g, &round_id, ActionKind::ReplaceSell),
                DomainEventKind::Waiting(WaitReason::FreshBook),
            );
            continue;
        }
        ctx.last_seen_ms = now_ms;
        if now_ms < ctx.listed_at_ms.saturating_add(ctx.wait_ms) {
            continue;
        }
        let (Some(ask), Some(r)) = (best_ask, rules.as_ref()) else {
            emit(
                events,
                event_id,
                &key_of(run, &g, &round_id, ActionKind::ReplaceSell),
                DomainEventKind::Waiting(WaitReason::FreshBook),
            );
            continue;
        };
        let remaining = remaining_qty(ctx)?;
        let candidate = sell_candidate(ctx.target_price, ask, r.price_tick)?;
        if candidate.get() >= ctx.listed_price.get() {
            continue;
        }
        if !candidate_allowed(candidate, ctx.target_price, remaining, r) {
            emit(
                events,
                event_id,
                &key_of(run, &g, &round_id, ActionKind::ReplaceSell),
                DomainEventKind::Waiting(WaitReason::Rules),
            );
            continue;
        }
        ctx.state = RepriceState::RepriceRequested;
        emit(
            events,
            event_id,
            &key_of(run, &g, &round_id, ActionKind::ReplaceSell),
            DomainEventKind::RepriceRequested,
        );
        ctx.state = RepriceState::CancelPrepared;
        let cancel_key = key_of(run, &g, &round_id, ActionKind::Cancel);
        emit(
            events,
            event_id,
            &cancel_key,
            DomainEventKind::CancelPrepared,
        );
        actions.push(ExternalAction::CancelOrder {
            action_key: cancel_key,
            key: old_key,
        });
    }
    Ok(())
}

/// 重新估量并挂新代次：只在 ReadyToReplace（终结、费用、剩余均已核实）时执行。
fn try_place_replacement(
    rt: &mut StrategyRuntime,
    run: &RunId,
    lifecycle: Lifecycle,
    grid: &GridId,
    event_id: &EventId,
    events: &mut Vec<DomainEvent>,
    actions: &mut Vec<ExternalAction>,
) -> Result<(), CoreError> {
    // 停止中/已停止时不新增订单；状态核实仍照常进行，只是不输出动作。
    if lifecycle != Lifecycle::Running {
        return Ok(());
    }
    let best_ask = rt.best_ask;
    let rules = rt.rules.clone();
    let Some(ctx) = rt.reprice.get(grid).cloned() else {
        return Ok(());
    };
    if ctx.state != RepriceState::ReadyToReplace {
        return Ok(());
    }
    let (Some(ask), Some(r)) = (best_ask, rules.as_ref()) else {
        emit(
            events,
            event_id,
            &key_of(run, grid, &ctx.round_id, ActionKind::ReplaceSell),
            DomainEventKind::Waiting(WaitReason::FreshBook),
        );
        return Ok(());
    };
    let remaining = remaining_qty(&ctx)?;
    if remaining.get() == Decimal::ZERO {
        return Ok(());
    }
    let candidate = sell_candidate(ctx.target_price, ask, r.price_tick)?;
    // 旧单已确认终结后，正常追价仍不主动抬价；
    // Stop 后显式恢复则按当前合法候选重新挂出剩余来源。
    if candidate.get() >= ctx.listed_price.get() && !ctx.replacement_after_stop {
        emit(
            events,
            event_id,
            &key_of(run, grid, &ctx.round_id, ActionKind::ReplaceSell),
            DomainEventKind::Waiting(WaitReason::FreshBook),
        );
        return Ok(());
    }
    if !candidate_allowed(candidate, ctx.target_price, remaining, r) {
        emit(
            events,
            event_id,
            &key_of(run, grid, &ctx.round_id, ActionKind::ReplaceSell),
            DomainEventKind::Waiting(WaitReason::Rules),
        );
        return Ok(());
    }
    let next_gen = ctx.generation.saturating_add(1);
    let akey = key_of(run, grid, &ctx.round_id, ActionKind::ReplaceSell);
    let cid = next_client_id(rt, "sell-replace", grid);
    prepare_sell_attempt(rt, grid, &cid, candidate, remaining)?;
    emit(events, event_id, &akey, DomainEventKind::ReplacementPlaced);
    actions.push(ExternalAction::PlaceMakerOrder {
        action_key: akey,
        side: OrderSide::Sell,
        price: candidate,
        qty: remaining,
        client_order_id: cid,
        maker_only: true,
    });
    if let Some(c) = rt.reprice.get_mut(grid) {
        c.state = RepriceState::AwaitingListing;
        c.generation = next_gen;
    }
    Ok(())
}

/// 明确 maker 拒单后的重试：新鲜盘口到达时按原价、原量、maker-only 重挂。
fn try_retry_rejected(
    rt: &mut StrategyRuntime,
    run: &RunId,
    lifecycle: Lifecycle,
    book_at_ms: u64,
    event_id: &EventId,
    events: &mut Vec<DomainEvent>,
    actions: &mut Vec<ExternalAction>,
) -> Result<(), CoreError> {
    // 停止中/已停止时不重挂被拒单；拒单事实保留，恢复 Running 后再按新鲜盘口重试。
    if lifecycle != Lifecycle::Running {
        return Ok(());
    }
    let ready: Vec<RejectedIntent> = rt
        .rejected_intents
        .values()
        .filter(|r| book_at_ms > r.rejected_at_ms)
        .cloned()
        .collect();
    for r in ready {
        rt.rejected_intents.remove(&r.grid_id);
        // 沿用原挂单的幂等键（业务意图），但重试是新的外部提交，须用新的客户端订单 ID。
        let akey = r.action_key.clone();
        let retry_cid = next_client_id(rt, "buy", &r.grid_id);
        // 重试发出一笔新的在途买单：恢复占位，确认后才能登记为活动买单，
        // 并让 replenish 的缺口统计计入该格，避免为同一缺口重复补买。
        rt.pending_buys.insert(
            akey.clone(),
            PendingBuy {
                grid_id: r.grid_id.clone(),
                price: r.price,
                qty: r.qty,
                client_order_id: retry_cid.clone(),
                trust: PendingTrust::Prepared,
            },
        );
        emit(
            events,
            event_id,
            &akey,
            DomainEventKind::EnvironmentObserved,
        );
        actions.push(ExternalAction::PlaceMakerOrder {
            action_key: akey,
            side: r.side,
            price: r.price,
            qty: r.qty,
            client_order_id: retry_cid,
            maker_only: true,
        });
    }
    let grids: Vec<GridId> = rt.reprice.keys().cloned().collect();
    for g in grids {
        let Some(ctx) = rt.reprice.get_mut(&g) else {
            continue;
        };
        if !ctx.maker_rejected || ctx.rejected_at_ms.is_none_or(|t| book_at_ms <= t) {
            continue;
        }
        ctx.maker_rejected = false;
        let round_id = ctx.round_id.clone();
        let price = ctx.listed_price;
        let qty = remaining_qty(ctx)?;
        if qty.get() == Decimal::ZERO {
            continue;
        }
        let akey = key_of(run, &g, &round_id, ActionKind::SourceSell);
        let client = next_client_id(rt, "sell-retry", &g);
        prepare_sell_attempt(rt, &g, &client, price, qty)?;
        emit(
            events,
            event_id,
            &akey,
            DomainEventKind::EnvironmentObserved,
        );
        actions.push(ExternalAction::PlaceMakerOrder {
            action_key: akey,
            side: OrderSide::Sell,
            price,
            qty,
            client_order_id: client,
            maker_only: true,
        });
    }
    Ok(())
}

/// 完全成交：终止追价，按整轮完成条件结算一次，不再挂替换单。
fn apply_full_fill(
    rt: &mut StrategyRuntime,
    run: &RunId,
    grid_id: &GridId,
    event_id: &EventId,
    events: &mut Vec<DomainEvent>,
    plan: &mut ReplenishPlan,
    allow_close: bool,
) -> Result<(), CoreError> {
    sync_sell_attempts(rt, grid_id)?;
    {
        let cell = rt
            .cells
            .get_mut(grid_id)
            .ok_or_else(|| CoreError::StateConflict("grid cell missing".to_owned()))?;
        let round = cell
            .round
            .as_mut()
            .ok_or_else(|| CoreError::StateConflict("no open round".to_owned()))?;
        if !round.closed {
            round.sell_terminal = true;
            // FILLED 仅证明成交终结；费用和结算必须由独立完整事实确认。
            round.residual = zero_qty()?;
            // 完全成交：买入基础币已全部卖出，不再留下退出管理的持币。
            round.remaining_qty = zero_qty()?;
        }
    }
    if let Some(ctx) = rt.reprice.get_mut(grid_id) {
        ctx.state = RepriceState::TerminalConfirmed;
    }
    maybe_close_round(rt, run, grid_id, event_id, events, plan, allow_close);
    Ok(())
}

/// Task 7 的纯状态转换步骤：在 dispatch 之后、合并补买之前运行。
fn reprice_transition(
    st: &mut StrategyState,
    input: &InputEvent,
    now: TimestampMillis,
    events: &mut Vec<DomainEvent>,
    actions: &mut Vec<ExternalAction>,
    plan: &mut ReplenishPlan,
) -> Result<(), CoreError> {
    let event_id = input.event_id();
    let run = st.run_id.clone();
    let lifecycle = st.lifecycle;
    let orders_blocked =
        lifecycle != Lifecycle::Running || st.barrier.stop || st.barrier.journal_failure;
    let rt = &mut st.runtime;

    match input {
        InputEvent::Observation { observation, .. } => match observation {
            Observation::SellListed {
                grid_id,
                round_id,
                target_price,
                listed_price,
                qty,
                listed_at_ms,
                wait_ms,
                generation,
                client_order_id,
                attempt_id,
                order_key,
            } => {
                let Some(existing) = rt.reprice.get_mut(grid_id) else {
                    return Ok(());
                };
                if existing.round_id != *round_id
                    || existing.client_order_id != *client_order_id
                    || !existing.old_order_key.matches(order_key)
                    || existing.attempt_id != *attempt_id
                    || existing.generation != *generation
                    || existing.state != RepriceState::AwaitingListing
                    || existing.maker_rejected
                    || existing.listed_price != *listed_price
                    || existing.target_price != *target_price
                    || existing
                        .order_progress
                        .get(client_order_id)
                        .is_none_or(|progress| progress.planned_qty != *qty)
                {
                    emit(
                        events,
                        event_id,
                        &key_of(&run, grid_id, round_id, ActionKind::Query),
                        DomainEventKind::StaleObservation,
                    );
                    return Ok(());
                }
                let confirmed_key = merge_order_key(&existing.old_order_key, order_key)?;
                existing.old_order_key = confirmed_key.clone();
                existing.listed_at_ms = *listed_at_ms;
                existing.last_seen_ms = *listed_at_ms;
                existing.wait_ms = *wait_ms;
                existing.state = RepriceState::Idle;
                if let Some(progress) = existing.order_progress.get_mut(client_order_id) {
                    progress.order_key = confirmed_key.clone();
                }
                if let Some(round) = rt
                    .cells
                    .get_mut(grid_id)
                    .and_then(|cell| cell.round.as_mut())
                {
                    round.sell_key = Some(confirmed_key);
                }
            }
            Observation::CancelOutcome {
                order_key,
                grid_id,
                round_id,
                terminal,
                final_filled_qty,
                fees_complete,
            } => {
                let (fully_filled, ready) = {
                    let Some(ctx) = rt.reprice.get_mut(grid_id) else {
                        emit(
                            events,
                            event_id,
                            &key_of(&run, grid_id, round_id, ActionKind::Query),
                            DomainEventKind::StaleObservation,
                        );
                        return Ok(());
                    };
                    if ctx.round_id != *round_id
                        || !ctx.old_order_key.matches(order_key)
                        || !matches!(
                            ctx.state,
                            RepriceState::CancelPrepared
                                | RepriceState::CancelUnknown
                                | RepriceState::TerminalConfirmed
                        )
                    {
                        emit(
                            events,
                            event_id,
                            &key_of(&run, grid_id, round_id, ActionKind::Query),
                            DomainEventKind::StaleObservation,
                        );
                        return Ok(());
                    }
                    let rid = ctx.round_id.clone();
                    let old_key = ctx.old_order_key.clone();
                    if !*terminal {
                        // 撤单结果未知/响应丢失：查询旧单，禁止替换，不与替换单共享来源。
                        ctx.state = RepriceState::CancelUnknown;
                        emit(
                            events,
                            event_id,
                            &key_of(&run, grid_id, &rid, ActionKind::Query),
                            DomainEventKind::Waiting(WaitReason::CancelOutcome),
                        );
                        actions.push(ExternalAction::QueryOrder {
                            action_key: key_of(&run, grid_id, &rid, ActionKind::Query),
                            key: old_key,
                        });
                        return Ok(());
                    }
                    ctx.state = RepriceState::TerminalConfirmed;
                    let client = ctx.client_order_id.clone();
                    merge_sell_progress(ctx, &client, *final_filled_qty, false)?;
                    ctx.fees_complete = *fees_complete;
                    emit(
                        events,
                        event_id,
                        &key_of(&run, grid_id, &rid, ActionKind::Cancel),
                        DomainEventKind::Waiting(WaitReason::CancelOutcome),
                    );
                    let full = remaining_qty(ctx)?.get() == Decimal::ZERO;
                    let ready = if !full && *fees_complete {
                        ctx.state = RepriceState::ReadyToReplace;
                        true
                    } else {
                        if !full {
                            emit(
                                events,
                                event_id,
                                &key_of(&run, grid_id, &rid, ActionKind::ReplaceSell),
                                DomainEventKind::Waiting(WaitReason::FeeValuation),
                            );
                        }
                        false
                    };
                    (full, ready)
                };
                sync_sell_attempts(rt, grid_id)?;
                if fully_filled {
                    apply_full_fill(rt, &run, grid_id, event_id, events, plan, !orders_blocked)?;
                } else if ready {
                    try_place_replacement(rt, &run, lifecycle, grid_id, event_id, events, actions)?;
                }
            }
            Observation::Order(o) => {
                let matched = rt
                    .reprice
                    .iter()
                    .find(|(_, ctx)| {
                        ctx.order_progress
                            .get(&o.key.client_order_id)
                            .is_some_and(|progress| progress.order_key.matches(&o.key))
                    })
                    .map(|(g, _)| g.clone());
                if let Some(grid) = matched {
                    if let Some(ctx) = rt.reprice.get_mut(&grid)
                        && let Some(progress) = ctx.order_progress.get_mut(&o.key.client_order_id)
                    {
                        progress.order_key = merge_order_key(&progress.order_key, &o.key)?;
                    }
                    match o.status {
                        OrderStatus::Filled => {
                            if let Some(ctx) = rt.reprice.get_mut(&grid) {
                                let qty = ctx
                                    .order_progress
                                    .get(&o.key.client_order_id)
                                    .ok_or_else(|| {
                                        CoreError::StateConflict("sell attempt missing".to_owned())
                                    })?
                                    .planned_qty;
                                merge_sell_progress(
                                    ctx,
                                    &o.key.client_order_id,
                                    o.cumulative_qty.unwrap_or(qty),
                                    false,
                                )?;
                                if ctx.confirmed_filled_qty != ctx.planned_qty {
                                    sync_sell_attempts(rt, &grid)?;
                                    return Ok(());
                                }
                            }
                            apply_full_fill(
                                rt,
                                &run,
                                &grid,
                                event_id,
                                events,
                                plan,
                                !orders_blocked,
                            )?;
                        }
                        OrderStatus::PartiallyFilled => {
                            if let Some(ctx) = rt.reprice.get_mut(&grid)
                                && let Some(c) = o.cumulative_qty
                            {
                                merge_sell_progress(ctx, &o.key.client_order_id, c, false)?;
                            }
                        }
                        OrderStatus::Canceled | OrderStatus::Expired | OrderStatus::Rejected => {
                            // 先收到取消：终结确认，等待费用后再替换。
                            if let Some(ctx) = rt.reprice.get_mut(&grid) {
                                if let Some(c) = o.cumulative_qty {
                                    merge_sell_progress(ctx, &o.key.client_order_id, c, false)?;
                                }
                                // 旧代次的迟到终态不终止当前代次。
                                if ctx.client_order_id == o.key.client_order_id {
                                    ctx.state = RepriceState::TerminalConfirmed;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Observation::Fill(f) => {
                for ctx in rt.reprice.values_mut() {
                    if ctx.order_progress.contains_key(&f.fill_key.client_order_id)
                        && ctx.old_order_key.account == f.fill_key.account
                        && ctx.old_order_key.instrument == f.fill_key.instrument
                        && ctx.seen_fill_keys.insert(f.fill_key.clone())
                    {
                        merge_sell_progress(ctx, &f.fill_key.client_order_id, f.qty, true)?;
                    }
                }
            }
            _ => {}
        },
        InputEvent::Environment { change, .. } => match change {
            EnvironmentChange::Rules(r) => {
                rt.rules = Some(r.clone());
            }
            EnvironmentChange::Book(b) => {
                rt.best_ask = Some(b.best_ask);
                rt.book_at_ms = Some(b.received_at.0);
                try_retry_rejected(
                    rt,
                    &run,
                    lifecycle,
                    b.received_at.0,
                    event_id,
                    events,
                    actions,
                )?;
                let grids: Vec<GridId> = rt.reprice.keys().cloned().collect();
                for g in grids {
                    try_place_replacement(rt, &run, lifecycle, &g, event_id, events, actions)?;
                }
            }
            EnvironmentChange::Time(ts) => {
                check_timeouts(rt, &run, lifecycle, ts.0, event_id, events, actions)?;
            }
            _ => {}
        },
        InputEvent::Control {
            command:
                ControlCommand::ActionResult {
                    action_key,
                    outcome,
                    order_key,
                },
            ..
        } => {
            let grid = action_key.grid_id.clone();
            if action_key.run_id != run
                || !matches!(
                    action_key.action,
                    ActionKind::SourceSell | ActionKind::ReplaceSell
                )
                || rt.reprice.get(&grid).is_none_or(|ctx| {
                    ctx.round_id != action_key.round_id || !ctx.old_order_key.matches(order_key)
                })
            {
                return Ok(());
            }
            match outcome {
                ActionOutcome::DefinitivelyRejected => {
                    // 买单拒单意图已在 dispatch 中用完整 PendingBuy 信息登记（含数量与幂等键）；
                    // 此处只处理卖单追价上下文的 maker 拒单标志。
                    if let Some(ctx) = rt.reprice.get_mut(&grid) {
                        ctx.maker_rejected = true;
                        ctx.rejected_at_ms = Some(now.0);
                    }
                    emit(events, event_id, action_key, DomainEventKind::MakerRejected);
                    emit(
                        events,
                        event_id,
                        action_key,
                        DomainEventKind::Waiting(WaitReason::FreshBook),
                    );
                }
                ActionOutcome::SentUnknown | ActionOutcome::StillNotFound => {
                    // 结果未知/持续 NotFound：保留旧 AttemptId 查询，隔离，不创建新 ID 重发。
                    if let Some(ctx) = rt.reprice.get_mut(&grid) {
                        if *outcome == ActionOutcome::StillNotFound {
                            ctx.not_found_queries = ctx.not_found_queries.saturating_add(1);
                        }
                        let key = ctx.old_order_key.clone();
                        emit(
                            events,
                            event_id,
                            action_key,
                            DomainEventKind::Waiting(WaitReason::QueryOutcome),
                        );
                        actions.push(ExternalAction::QueryOrder {
                            action_key: action_key.clone(),
                            key,
                        });
                    } else {
                        emit(
                            events,
                            event_id,
                            action_key,
                            DomainEventKind::Waiting(WaitReason::QueryOutcome),
                        );
                    }
                }
                ActionOutcome::Confirmed => emit(
                    events,
                    event_id,
                    action_key,
                    DomainEventKind::EnvironmentObserved,
                ),
            }
        }
        _ => {}
    }
    let grids: Vec<_> = rt.reprice.keys().cloned().collect();
    for grid in grids {
        sync_sell_attempts(rt, &grid)?;
        // 费用可能先于撤单终态到达；任一顺序均以当前代次的完整覆盖推进。
        if let Some(ctx) = rt.reprice.get_mut(&grid)
            && ctx.state == RepriceState::TerminalConfirmed
            && let Some(attempt) = rt
                .cells
                .get(&grid)
                .and_then(|c| c.round.as_ref())
                .and_then(|r| r.sell_attempts.get(&ctx.client_order_id))
            && attempt
                .slices
                .values()
                .filter(|s| s.fee_complete)
                .try_fold(Decimal::ZERO, |sum, s| sum.checked_add(s.qty.get()))
                == Some(attempt.filled_qty.get())
        {
            ctx.fees_complete = true;
            ctx.state = RepriceState::ReadyToReplace;
        }
        try_place_replacement(rt, &run, lifecycle, &grid, event_id, events, actions)?;
    }
    Ok(())
}
