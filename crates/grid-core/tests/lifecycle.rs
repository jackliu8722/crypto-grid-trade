//! Task 8 行为测试：停止屏障、停止期间成交、恢复、错误屏障、主动新运行与状态往返。
//!
//! 时间、标识与全部事实由测试驱动器显式注入；不 sleep、不连网络。

mod support;

use grid_core::model::amount::{BaseQty, Price};
use grid_core::model::event::{
    ActionKey, ActionKind, ActionOutcome, BuyPoint, ControlCommand, DomainEventKind,
    EnvironmentChange, EventId, ExternalAction, InputEvent, Observation,
};
use grid_core::model::ids::{GridId, RoundId, RunId, StrategyId, TimestampMillis};
use grid_core::model::market::BookSnapshot;
use grid_core::model::order::{OrderSide, StatusObservation};
use grid_core::model::state::{
    AccountState, Lifecycle, OrderStatus, PendingTrust, StrategyState, WaitReason,
};
use grid_core::risk::{Permission, check_permission};
use grid_core::strategy::{Transition, decide};
use support::*;

const PRICES: [&str; 7] = ["80", "85", "90", "95", "100", "105", "110"];

fn px(s: &str) -> Price {
    Price::new(dec(s)).unwrap()
}

fn qty(s: &str) -> BaseQty {
    BaseQty::new(dec(s)).unwrap()
}

fn gid(s: &str) -> GridId {
    GridId::new(s)
}

fn rid(s: &str) -> RoundId {
    RoundId::new(s)
}

fn run() -> RunId {
    RunId::new("run-1")
}

fn strat() -> StrategyId {
    StrategyId::new("btc-grid")
}

fn ev(s: &str) -> EventId {
    EventId::new(s)
}

fn ak(g: &str, action: ActionKind) -> ActionKey {
    ActionKey {
        run_id: run(),
        grid_id: gid(g),
        round_id: rid("r-1"),
        action,
    }
}

fn prices() -> Vec<Price> {
    PRICES.iter().map(|p| px(p)).collect()
}

fn start_for(strategy: StrategyId, eid: &str) -> InputEvent {
    InputEvent::Start {
        rules: test_rules(),
        grid_quote_amount: "9.5".parse().unwrap(),
        event_id: ev(eid),
        strategy,
        run_id: run(),
        instrument: instrument("BTC"),
        prices: prices(),
        initial_buy_levels: 3,
        buy_points: vec![
            BuyPoint {
                price: px("95"),
                qty: qty("0.1"),
                client_order_id: "buy-95".to_owned(),
            },
            BuyPoint {
                price: px("90"),
                qty: qty("0.1"),
                client_order_id: "buy-90".to_owned(),
            },
            BuyPoint {
                price: px("85"),
                qty: qty("0.1"),
                client_order_id: "buy-85".to_owned(),
            },
        ],
    }
}

fn start() -> InputEvent {
    start_for(strat(), "ev-start")
}

fn base() -> AccountState {
    empty_state()
}

fn apply(state: &AccountState, input: &InputEvent) -> Transition {
    decide(state, input, TimestampMillis(1000)).unwrap()
}

fn started() -> AccountState {
    apply(&base(), &start()).next
}

fn control(eid: &str, command: ControlCommand) -> InputEvent {
    InputEvent::Control {
        event_id: ev(eid),
        strategy: strat(),
        command,
    }
}

fn obs(client: &str, status: OrderStatus, cum: Option<&str>) -> StatusObservation {
    StatusObservation {
        key: order_key(client),
        status,
        cumulative_qty: cum.map(qty),
        action_key: ak("95", ActionKind::NewBuy),
    }
}

fn order_obs(eid: &str, client: &str, status: OrderStatus, cum: Option<&str>) -> InputEvent {
    InputEvent::Observation {
        event_id: ev(eid),
        strategy: strat(),
        observation: Observation::Order(obs(client, status, cum)),
    }
}

fn filled(eid: &str) -> InputEvent {
    order_obs(eid, "buy-95", OrderStatus::Filled, Some("0.1"))
}

fn new_orders(t: &Transition) -> Vec<&ExternalAction> {
    t.actions
        .iter()
        .filter(|a| matches!(a, ExternalAction::PlaceMakerOrder { .. }))
        .collect()
}

fn cancel_count(t: &Transition) -> usize {
    t.actions
        .iter()
        .filter(|a| matches!(a, ExternalAction::CancelOrder { .. }))
        .count()
}

fn query_count(t: &Transition) -> usize {
    t.actions
        .iter()
        .filter(|a| matches!(a, ExternalAction::QueryOrder { .. }))
        .count()
}

fn state_of(s: &AccountState) -> &StrategyState {
    s.strategies.get(&strat()).unwrap()
}

// ---------------------------------------------------------------- 复选框 1：停止转换与 Stopped 闸门

#[test]
fn stop_sets_barrier_invalidates_intents_and_cancels_only_owned_orders() {
    // 先产生一笔待买补单占位与一条卖单，供停止时验证意图失效与撤单引用。
    let s = apply(&started(), &filled("f1")).next;
    let before = state_of(&s);
    assert!(!before.runtime.pending_buys.is_empty());

    let t = apply(&s, &control("stop1", ControlCommand::Stop));
    let st = state_of(&t.next);
    assert_eq!(st.lifecycle, Lifecycle::Stopping);
    assert!(st.barrier.stop, "停止屏障显式置位");
    assert!(st.barrier.pending_verification, "未知请求/订单待核实");
    assert!(
        !st.runtime.manual_invalidated.is_empty(),
        "待买/待卖意图失效已记录"
    );
    assert!(
        st.runtime
            .pending_buys
            .values()
            .all(|p| p.trust == PendingTrust::SentUnknown),
        "Prepared 意图失效，未知在途保留待核实"
    );
    assert_eq!(
        st.runtime.reprice.len(),
        before.runtime.reprice.len(),
        "停止保留实际订单进度供后续成交核实"
    );
    assert!(
        st.runtime.reprice.values().all(|ctx| {
            !ctx.maker_rejected
                && ctx.state == grid_core::model::order::RepriceState::CancelPrepared
        }),
        "旧追价和拒单重试失效，进入本次停止撤单核实"
    );
    assert!(st.runtime.rejected_intents.is_empty());
    assert_eq!(cancel_count(&t), 3, "撤本策略 2 笔买单 + 1 笔卖单");
    assert!(new_orders(&t).is_empty(), "停止转换不新增订单");
    assert!(t.actions.iter().all(|a| match a {
        ExternalAction::CancelOrder { key, .. } => before.runtime.cells.values().any(|cell| {
            cell.buy.as_ref().is_some_and(|buy| buy.key.matches(key))
                || cell
                    .round
                    .as_ref()
                    .and_then(|round| round.sell_key.as_ref())
                    .is_some_and(|sell| sell.matches(key))
        }),
        _ => true,
    }));
    assert!(
        t.events
            .iter()
            .any(|e| e.kind == DomainEventKind::LifecycleChanged(Lifecycle::Stopping))
    );
}

#[test]
fn stop_progress_only_enters_stopped_when_all_orders_settled() {
    let s = apply(&started(), &control("stop1", ControlCommand::Stop)).next;
    let s = apply(
        &s,
        &control(
            "p1",
            ControlCommand::StopProgress {
                all_orders_terminal: false,
                no_unknown_requests: true,
            },
        ),
    )
    .next;
    assert_eq!(
        state_of(&s).lifecycle,
        Lifecycle::Stopping,
        "订单未全终结保持停止中"
    );
    let s = apply(
        &s,
        &control(
            "p2",
            ControlCommand::StopProgress {
                all_orders_terminal: true,
                no_unknown_requests: false,
            },
        ),
    )
    .next;
    assert_eq!(
        state_of(&s).lifecycle,
        Lifecycle::Stopping,
        "仍有未知请求保持停止中"
    );
    let t = apply(
        &s,
        &control(
            "p3",
            ControlCommand::StopProgress {
                all_orders_terminal: true,
                no_unknown_requests: true,
            },
        ),
    );
    let st = state_of(&t.next);
    assert_eq!(st.lifecycle, Lifecycle::Stopped);
    assert!(!st.barrier.pending_verification);
}

// ---------------------------------------------------------------- 复选框 2：停止期间成交

#[test]
fn stopping_records_fills_without_new_orders_and_other_strategy_continues() {
    let s = apply(&started(), &control("stop1", ControlCommand::Stop)).next;
    // 停止期间完全成交：记录批次，不新卖、不补买、不返买、不追价。
    let t1 = apply(&s, &filled("f1"));
    assert!(new_orders(&t1).is_empty(), "停止期间不新卖/不补买/不返买");
    let cell = state_of(&t1.next).runtime.cells.get(&gid("95")).unwrap();
    assert!(cell.buy.is_none(), "原买单已终结");
    assert!(cell.round.is_some(), "批次事实如实记录");

    // 逐笔成交与残余也只记录，不产生新订单。
    let t2 = apply(
        &t1.next,
        &InputEvent::Observation {
            event_id: ev("fill2"),
            strategy: strat(),
            observation: Observation::Fill(fill("buy-90", "f-2", "0.02", "1.8", "0")),
        },
    );
    assert!(new_orders(&t2).is_empty());
    let t3 = apply_at(
        &t2.next,
        &control("time1", ControlCommand::CheckMinimum),
        60_000,
    );
    assert!(new_orders(&t3).is_empty(), "停止期间最低数量维护不补买");
    let t4 = apply(
        &t3.next,
        &InputEvent::Environment {
            event_id: ev("timer1"),
            strategy: strat(),
            change: grid_core::model::event::EnvironmentChange::Time(TimestampMillis(60_000)),
        },
    );
    assert!(new_orders(&t4).is_empty(), "停止期间不追价");

    // 另一策略不受影响，继续正常闭环。
    let mut multi = apply(
        &started(),
        &start_for(StrategyId::new("eth-grid"), "ev-start-2"),
    )
    .next;
    multi = apply(&multi, &control("stop2", ControlCommand::Stop)).next;
    let other = InputEvent::Observation {
        event_id: ev("other-filled"),
        strategy: StrategyId::new("eth-grid"),
        observation: Observation::Order(StatusObservation {
            key: order_key("buy-95"),
            status: OrderStatus::Filled,
            cumulative_qty: Some(qty("0.1")),
            action_key: ak("95", ActionKind::NewBuy),
        }),
    };
    let t5 = apply(&multi, &other);
    assert!(
        !new_orders(&t5).is_empty(),
        "停止仅作用于目标策略，另一策略继续"
    );
}

fn apply_at(state: &AccountState, input: &InputEvent, at: u64) -> Transition {
    decide(state, input, TimestampMillis(at)).unwrap()
}

// ---------------------------------------------------------------- 复选框 3：普通恢复

#[test]
fn manual_recover_preserves_sell_orders_and_completes_recovery() {
    let s = apply(&started(), &filled("f1")).next;
    let t = apply(&s, &control("recover1", ControlCommand::ManualRecover));
    let st = state_of(&t.next);
    assert_eq!(st.lifecycle, Lifecycle::Recovering);
    assert!(query_count(&t) >= 1, "查询已知订单终态");
    assert!(
        t.actions
            .iter()
            .any(|a| matches!(a, ExternalAction::QueryFillDetails { .. })),
        "缺失费用/结算的已知订单按需查询成交明细"
    );
    assert_eq!(cancel_count(&t), 0, "有效卖单保留，不撤单");
    assert!(new_orders(&t).is_empty(), "恢复期间暂停新订单");
    let rt = &st.runtime;
    assert!(rt.cells.get(&gid("95")).unwrap().round.is_some());

    // 停机期间另一格完全成交：只记录批次，恢复完成后补齐缺失闭环，不虚构连续底部补单。
    let s = apply(
        &t.next,
        &order_obs("f2", "buy-90", OrderStatus::Filled, Some("0.1")),
    )
    .next;
    assert!(new_orders(&apply(&s, &filled("f3"))).is_empty());
    let done = apply(&s, &control("done1", ControlCommand::RecoverComplete));
    assert_eq!(state_of(&done.next).lifecycle, Lifecycle::Running);
    let sells: Vec<&ExternalAction> = done
        .actions
        .iter()
        .filter(|a| {
            matches!(
                a,
                ExternalAction::PlaceMakerOrder {
                    side: OrderSide::Sell,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(
        sells.len(),
        1,
        "只补齐缺失的一笔卖单，不重复、不虚构中间订单"
    );
    assert!(done.actions.iter().all(|a| match a {
        ExternalAction::PlaceMakerOrder { maker_only, .. } => *maker_only,
        _ => true,
    }));
}

#[test]
fn stopped_strategy_does_not_auto_recover() {
    let s = apply(&started(), &control("stop1", ControlCommand::Stop)).next;
    let s = apply(
        &s,
        &control(
            "p1",
            ControlCommand::StopProgress {
                all_orders_terminal: true,
                no_unknown_requests: true,
            },
        ),
    )
    .next;
    let result = decide(
        &s,
        &control("recover1", ControlCommand::ManualRecover),
        TimestampMillis(1000),
    );
    assert!(result.is_err(), "主动 Stopped 不自动恢复");
}

// ---------------------------------------------------------------- 复选框 4：屏障不被绕过

#[test]
fn lifecycle_barriers_are_not_bypassed_by_reconnect_or_normal_start() {
    // 普通启动（重复 Start）不能让 Stopped 自动运行。
    let s = apply(&started(), &control("stop1", ControlCommand::Stop)).next;
    let s = apply(
        &s,
        &control(
            "p1",
            ControlCommand::StopProgress {
                all_orders_terminal: true,
                no_unknown_requests: true,
            },
        ),
    )
    .next;
    assert!(decide(&s, &start(), TimestampMillis(1000)).is_err());
    // 显式 Resume 才恢复同记录闭环，并解除停止屏障。
    let t = apply(&s, &control("resume1", ControlCommand::Resume));
    let st = state_of(&t.next);
    assert_eq!(st.lifecycle, Lifecycle::Running);
    assert!(!st.barrier.stop);

    // 错误屏障：置位后 Resume 被拒；修复校验后显式 Resume 才放行。
    let s = apply(
        &started(),
        &control("fault1", ControlCommand::JournalFault { repaired: false }),
    )
    .next;
    let st = state_of(&s);
    assert_eq!(st.lifecycle, Lifecycle::Error);
    assert!(st.barrier.journal_failure);
    assert!(
        decide(
            &s,
            &control("resume2", ControlCommand::Resume),
            TimestampMillis(1000)
        )
        .is_err()
    );
    let s = apply(
        &s,
        &control("repair1", ControlCommand::JournalFault { repaired: true }),
    )
    .next;
    assert!(!state_of(&s).barrier.journal_failure);
    assert_eq!(
        state_of(&s).lifecycle,
        Lifecycle::Error,
        "修复校验后仍需显式 Resume"
    );
    let t = apply(&s, &control("resume3", ControlCommand::Resume));
    assert_eq!(state_of(&t.next).lifecycle, Lifecycle::Running);

    // 行情/健康恢复（普通重连）不改变停止或错误屏障；权限层也直接拒绝。
    let s = apply(&started(), &control("stop2", ControlCommand::Stop)).next;
    let mut running_with_barrier = s.clone();
    running_with_barrier
        .strategies
        .get_mut(&strat())
        .unwrap()
        .lifecycle = Lifecycle::Running;
    assert_eq!(
        check_permission(&running_with_barrier, &strat(), ActionKind::NewBuy).unwrap(),
        Permission::Denied(WaitReason::Lifecycle),
        "即使 lifecycle 被误设为 Running，停止屏障仍拒绝新增交易"
    );
    let t = apply(
        &s,
        &InputEvent::Environment {
            event_id: ev("health1"),
            strategy: strat(),
            change: grid_core::model::event::EnvironmentChange::Health { healthy: true },
        },
    );
    assert!(state_of(&t.next).barrier.stop, "普通重连不解除停止屏障");
    assert!(new_orders(&t).is_empty());
}

#[test]
fn ended_strategy_never_replays_old_intents() {
    let mut s = started();
    {
        let st = s.strategies.get_mut(&strat()).unwrap();
        st.lifecycle = Lifecycle::Ended;
        st.barrier.stop = true;
    }
    for (eid, input) in [
        ("e1", filled("e1")),
        ("e2", control("e2", ControlCommand::CheckMinimum)),
    ] {
        let t = apply(&s, &input);
        assert!(new_orders(&t).is_empty(), "Ended 不再执行旧意图: {eid}");
        s = t.next;
    }
}

// ---------------------------------------------------------------- 复选框 5：主动新运行

#[test]
fn end_and_rebuild_requires_settled_orders_then_archives_old_run() {
    // 仍有活动订单时拒绝结束。
    let s = apply(&started(), &filled("f1")).next;
    let rebuild = control(
        "rebuild-reject",
        ControlCommand::EndAndRebuild {
            grid_quote_amount: "9.5".parse().unwrap(),
            run_id: RunId::new("run-2"),
            prices: prices(),
            initial_buy_levels: 3,
        },
    );
    assert!(decide(&s, &rebuild, TimestampMillis(1000)).is_err());

    // 确认本策略订单全部终结，并保留旧批次（旧持币）。
    let s = apply(&s, &order_obs("c1", "buy-90", OrderStatus::Canceled, None)).next;
    let mut s = apply(&s, &order_obs("c2", "buy-85", OrderStatus::Canceled, None)).next;
    {
        let st = s.strategies.get_mut(&strat()).unwrap();
        let round = st
            .runtime
            .cells
            .get_mut(&gid("95"))
            .unwrap()
            .round
            .as_mut()
            .unwrap();
        round.sell_terminal = true;
        round.fee_complete = false;
        // 买入 0.1，已卖出 0.06，仍持有 0.04 才是退出管理的旧持币。
        round.remaining_qty = qty("0.04");
    }
    let t = apply(&s, &rebuild);
    let st = state_of(&t.next);
    assert_eq!(st.run_id, RunId::new("run-2"));
    assert_eq!(st.lifecycle, Lifecycle::Running, "新运行只用计价币开始");
    assert!(!st.barrier.stop);
    assert_eq!(st.archived_runs.len(), 1, "原记录留历史");
    let archived = &st.archived_runs[0];
    assert_eq!(archived.run_id, RunId::new("run-1"));
    assert_eq!(
        archived.exited_base_qty,
        qty("0.04"),
        "只把仍持有的旧币计入退出管理，不按买入总量高估"
    );
    assert_eq!(archived.unsettled_fee_records, 1, "旧费用缺失如实保留");
    assert_eq!(
        st.protected.exited_managed,
        qty("0.04"),
        "旧持币不计为已完成收益"
    );
    assert_eq!(
        st.protected.retained_profit.get(),
        rust_decimal::Decimal::ZERO
    );
    assert!(st.runtime.reprice.is_empty(), "旧追价意图不继承");
    assert!(
        st.runtime
            .emitted_actions
            .iter()
            .all(|k| k.run_id == RunId::new("run-2")),
        "旧意图不继承：去重标记只含新运行的新动作键"
    );
    assert!(
        st.runtime.cells.values().all(|c| c.round.is_none()),
        "新运行无旧批次"
    );
    assert!(
        t.actions.iter().all(|a| match a {
            ExternalAction::PlaceMakerOrder { side, .. } => *side == OrderSide::Buy,
            _ => true,
        }),
        "新运行只用计价币挂买单，不混卖旧持仓"
    );
}

#[test]
fn fully_sold_round_is_not_counted_as_exited_holdings() {
    let s = apply(&started(), &filled("f1")).next;
    let sell_key = state_of(&s).runtime.cells[&gid("95")]
        .round
        .as_ref()
        .unwrap()
        .sell_key
        .clone()
        .unwrap();
    // 卖单完全成交：剩余待售数量归零，只剩结算。
    let s = apply(
        &s,
        &InputEvent::Observation {
            event_id: ev("sell-done"),
            strategy: strat(),
            observation: Observation::SellTerminal {
                run_id: run(),
                grid_id: gid("95"),
                round_id: rid("r-1"),
                order_key: sell_key,
                final_filled_qty: qty("0.1"),
                residual: qty("0"),
            },
        },
    )
    .next;
    // 结束前确认其余买单已终结。
    let s = apply(&s, &order_obs("c1", "buy-90", OrderStatus::Canceled, None)).next;
    let s = apply(&s, &order_obs("c2", "buy-85", OrderStatus::Canceled, None)).next;
    let t = apply(
        &s,
        &control(
            "rebuild",
            ControlCommand::EndAndRebuild {
                grid_quote_amount: "9.5".parse().unwrap(),
                run_id: RunId::new("run-2"),
                prices: prices(),
                initial_buy_levels: 3,
            },
        ),
    );
    let st = state_of(&t.next);
    assert_eq!(st.archived_runs.len(), 1);
    assert_eq!(
        st.archived_runs[0].exited_base_qty,
        qty("0"),
        "已全部卖出的批次不再留下退出管理的旧持币"
    );
    assert_eq!(st.protected.exited_managed, qty("0"));
}

// ---------------------------------------------------------------- M3：拒单重试占位复现

#[test]
fn rejected_retry_restores_placeholder_and_tracks_confirmed_order() {
    // 完全买入产生一笔底部补买占位。
    let s = apply(&started(), &filled("f1")).next;
    let pending_key = state_of(&s)
        .runtime
        .pending_buys
        .keys()
        .next()
        .unwrap()
        .clone();
    let grid = pending_key.grid_id.clone();

    // 明确拒单：占位释放，意图进入 rejected_intents 等待新鲜盘口。
    let s = apply(
        &s,
        &control(
            "reject-1",
            ControlCommand::ActionResult {
                order_key: order_key(
                    &state_of(&s).runtime.pending_buys[&pending_key].client_order_id,
                ),
                action_key: pending_key.clone(),
                outcome: ActionOutcome::DefinitivelyRejected,
            },
        ),
    )
    .next;
    let rt = &state_of(&s).runtime;
    assert!(
        !rt.pending_buys.contains_key(&pending_key),
        "明确拒单释放该占位"
    );
    assert!(
        rt.rejected_intents.contains_key(&grid),
        "拒单登记为待重试意图"
    );

    // 新鲜盘口到达：模拟实现按原价重试重挂，并恢复在途占位。
    let retry = apply_at(
        &s,
        &InputEvent::Environment {
            event_id: ev("book-fresh"),
            strategy: strat(),
            change: EnvironmentChange::Book(BookSnapshot {
                instrument: instrument("BTC"),
                best_bid: px("90"),
                best_ask: px("100"),
                received_at: TimestampMillis(2000),
            }),
        },
        2000,
    );
    assert_eq!(new_orders(&retry).len(), 1, "新鲜盘口触发一笔拒单重试动作");
    let retry_qty = new_orders(&retry)
        .into_iter()
        .find_map(|a| match a {
            ExternalAction::PlaceMakerOrder { qty, .. } => Some(*qty),
            _ => None,
        })
        .unwrap();
    assert_eq!(retry_qty, qty("0.1"), "重试必须沿用原挂单数量，不得为 0");
    let rt = &state_of(&retry.next).runtime;
    assert!(!rt.rejected_intents.contains_key(&grid), "重试消费拒单意图");
    assert!(
        rt.pending_buys
            .values()
            .any(|p| p.grid_id == grid && p.qty == qty("0.1")),
        "重试必须以原数量恢复占位，否则确认后无法跟踪该在途买单"
    );

    // 再次检查最低数量：重试占位只计一次，不得为同一缺口重复挂单。
    let recheck = apply(
        &retry.next,
        &control("recheck", ControlCommand::CheckMinimum),
    );
    assert!(
        new_orders(&recheck).is_empty(),
        "重试已占名额，最低数量维护不得重复补买同一缺口"
    );
    assert!(
        state_of(&recheck.next)
            .runtime
            .pending_buys
            .values()
            .any(|p| p.grid_id == grid),
        "最低数量维护后占位仍在"
    );

    // 重试订单确认后应登记为活动买单，资产不变量闭合。
    let retry_key = new_orders(&retry)
        .into_iter()
        .find_map(|a| match a {
            ExternalAction::PlaceMakerOrder { action_key, .. } => Some(action_key.clone()),
            _ => None,
        })
        .unwrap();
    let confirmed = apply(
        &recheck.next,
        &control(
            "confirm-retry",
            ControlCommand::ActionResult {
                order_key: order_key(
                    &state_of(&recheck.next).runtime.pending_buys[&retry_key].client_order_id,
                ),
                action_key: retry_key,
                outcome: ActionOutcome::Confirmed,
            },
        ),
    );
    let cell = state_of(&confirmed.next).runtime.cells.get(&grid).unwrap();
    assert!(
        cell.buy.is_some(),
        "确认后的重试买单必须登记为活动买单，避免丢失跟踪"
    );
    assert_eq!(
        cell.buy.as_ref().unwrap().planned_qty,
        qty("0.1"),
        "确认后的活动买单数量必须与原挂单一致"
    );
}

// ---------------------------------------------------------------- 复选框 6：状态往返

#[test]
fn core_state_round_trip_preserves_barriers_intents_and_batches() {
    let mut s = apply(&started(), &filled("f1")).next;
    // 显式构造一个结果未知的在途占位：停止会保留它待核实，可验证意图往返。
    {
        let rt = &mut s.strategies.get_mut(&strat()).unwrap().runtime;
        for p in rt.pending_buys.values_mut() {
            p.trust = PendingTrust::SentUnknown;
        }
    }
    let s = apply(&s, &control("stop1", ControlCommand::Stop)).next;
    let json = serde_json::to_string(&s).unwrap();
    let restored: AccountState = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, s, "模型往返不丢失任何事实");
    let st = state_of(&restored);
    assert_eq!(st.lifecycle, Lifecycle::Stopping);
    assert!(st.barrier.stop && st.barrier.pending_verification);
    assert!(!st.runtime.pending_buys.is_empty(), "待买意图未丢失");
    assert!(!st.runtime.emitted_actions.is_empty(), "去重标记未丢失");
    assert!(!st.runtime.processed_events.is_empty(), "已处理事件未丢失");
    assert!(
        st.runtime.cells.get(&gid("95")).unwrap().round.is_some(),
        "批次未丢失"
    );
}
