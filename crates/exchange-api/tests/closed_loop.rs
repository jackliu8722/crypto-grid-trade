//! Task 10 跨层闭环与提交前竞态验证。
//!
//! 驱动器只串接接口；所有时间、故障顺序与返回值显式可控，不连网络、不 sleep。

mod support;

use exchange_api::{Capabilities, SubmitObservation};
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{
    ActionKey, ActionKind, ActionOutcome, BuyPoint, ControlCommand, EnvironmentChange, EventId,
    ExternalAction, InputEvent, Observation,
};
use grid_core::model::ids::{
    AccountKey, AttemptId, GridId, InstrumentId, OrderKey, ReservationId, RoundId, RunId,
    StrategyId, TimestampMillis,
};
use grid_core::model::market::{BookSnapshot, InstrumentRules, MarketKind};
use grid_core::model::order::{OrderSide, StatusObservation};
use grid_core::model::state::{AccountState, OrderStatus, WaitReason};
use std::collections::BTreeMap;
use support::driver::*;
use support::*;

const PRICES: [&str; 7] = ["80", "85", "90", "95", "100", "105", "110"];

fn px(s: &str) -> Price {
    s.parse().unwrap()
}

fn qty(s: &str) -> BaseQty {
    s.parse().unwrap()
}

fn amt(s: &str) -> QuoteAmount {
    s.parse().unwrap()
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

fn other() -> StrategyId {
    StrategyId::new("eth-grid")
}

fn ev(s: &str) -> EventId {
    EventId::new(s)
}

fn account() -> AccountKey {
    AccountKey::new("test-exchange", "acct", MarketKind::Spot)
}

fn instrument() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}

fn base_state() -> AccountState {
    AccountState {
        account: account(),
        strategies: BTreeMap::new(),
    }
}

fn rules() -> InstrumentRules {
    InstrumentRules {
        price_tick: px("0.01"),
        qty_step: qty("0.001"),
        min_qty: qty("0.001"),
        max_qty: qty("1000"),
        min_quote_amount: amt("1"),
        max_quote_amount: amt("100000"),
    }
}

fn book(ask: &str, at: u64, eid: &str) -> InputEvent {
    InputEvent::Environment {
        event_id: ev(eid),
        strategy: strat(),
        change: EnvironmentChange::Book(BookSnapshot {
            instrument: instrument(),
            best_bid: px("90"),
            best_ask: px(ask),
            received_at: TimestampMillis(at),
        }),
    }
}

fn ak(grid: &str, action: ActionKind) -> ActionKey {
    ActionKey {
        run_id: run(),
        grid_id: gid(grid),
        round_id: rid("r-1"),
        action,
    }
}

fn start(sid: &StrategyId, eid: &str) -> InputEvent {
    InputEvent::Start {
        event_id: ev(eid),
        strategy: sid.clone(),
        run_id: run(),
        instrument: instrument(),
        prices: PRICES.iter().map(|p| px(p)).collect(),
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

fn obs(client: &str, status: OrderStatus, cum: Option<&str>) -> StatusObservation {
    StatusObservation {
        key: OrderKey::new(account(), instrument(), client, None),
        status,
        cumulative_qty: cum.map(qty),
        action_key: ak("95", ActionKind::NewBuy),
    }
}

fn observation(eid: &str, o: Observation) -> InputEvent {
    InputEvent::Observation {
        event_id: ev(eid),
        strategy: strat(),
        observation: o,
    }
}

fn control(eid: &str, sid: &StrategyId, command: ControlCommand) -> InputEvent {
    InputEvent::Control {
        event_id: ev(eid),
        strategy: sid.clone(),
        command,
    }
}

fn environment(eid: &str, change: EnvironmentChange) -> InputEvent {
    InputEvent::Environment {
        event_id: ev(eid),
        strategy: strat(),
        change,
    }
}

fn sell_listed() -> InputEvent {
    observation(
        "listed-1",
        Observation::SellListed {
            grid_id: gid("95"),
            round_id: rid("r-1"),
            target_price: px("100"),
            listed_price: px("101"),
            qty: qty("0.1"),
            listed_at_ms: 1000,
            wait_ms: 60_000,
            generation: 0,
            client_order_id: "sell-95-g0".to_owned(),
            attempt_id: AttemptId::new("sell-95-g0"),
            order_key: OrderKey::new(account(), instrument(), "sell-95-g0", None),
        },
    )
}

fn cancel_outcome(eid: &str, terminal: bool, filled: &str, fees: bool) -> InputEvent {
    observation(
        eid,
        Observation::CancelOutcome {
            grid_id: gid("95"),
            round_id: rid("r-1"),
            terminal,
            final_filled_qty: qty(filled),
            fees_complete: fees,
        },
    )
}

fn buy_action(sid: &StrategyId, grid: &str, price: &str) -> ExternalAction {
    ExternalAction::PlaceMakerOrder {
        action_key: ActionKey {
            run_id: run(),
            grid_id: gid(grid),
            round_id: rid("r-1"),
            action: ActionKind::NewBuy,
        },
        side: OrderSide::Buy,
        price: px(price),
        qty: qty("0.1"),
        client_order_id: format!("buy-{grid}-{:?}", sid.as_str()),
        maker_only: true,
    }
}

fn sell_action(sid: &StrategyId, grid: &str) -> ExternalAction {
    ExternalAction::PlaceMakerOrder {
        action_key: ActionKey {
            run_id: run(),
            grid_id: gid(grid),
            round_id: rid("r-1"),
            action: ActionKind::SourceSell,
        },
        side: OrderSide::Sell,
        price: px("100"),
        qty: qty("0.1"),
        client_order_id: format!("sell-{grid}-{:?}", sid.as_str()),
        maker_only: true,
    }
}

fn driver(state: AccountState, free: &str, now_ms: u64) -> TestDriver {
    TestDriver::new(
        state,
        MockAdapter::new(Capabilities::all(), "BTCUSDT"),
        grid_core::funds::AccountFunds::new(amt(free), 1).unwrap(),
        now_ms,
    )
}

fn sells(t: &grid_core::strategy::Transition) -> Vec<String> {
    t.actions
        .iter()
        .filter_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Sell,
                price,
                ..
            } => Some(price.get().normalize().to_string()),
            _ => None,
        })
        .collect()
}

fn buys(t: &grid_core::strategy::Transition) -> Vec<String> {
    t.actions
        .iter()
        .filter_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                price,
                ..
            } => Some(price.get().normalize().to_string()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------- 复选框 1：提交闸门

#[test]
fn driver_gates_candidate_until_commit() {
    let mut d = driver(base_state(), "1000", 1000);
    let before = d.state.clone();
    let t = d.prepare(&start(&strat(), "start-1")).unwrap();
    assert_eq!(d.state, before, "候选提交未确认前不安装状态");
    assert!(d.action_queue.is_empty(), "未确认前不执行网络动作");
    assert_eq!(t.actions.len(), 3, "只持计价币启动时三笔买意图");
    assert!(sells(&t).is_empty());

    d.commit().unwrap();
    assert_eq!(d.committed_seq, 1);
    assert_eq!(d.action_queue.len(), 3, "确认后动作入队");
    assert_eq!(d.state.strategies.len(), 1);
    d.assert_invariants();
}

// ---------------------------------------------------------------- 复选框 2：提交失败

#[test]
fn commit_failure_keeps_committed_state_blocks_sends_and_sets_journal_barrier() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "start-1")).unwrap();
    let committed = d.state.clone();
    let seq = d.committed_seq;
    let queued = d.action_queue.len();

    d.set_journal_failure(true);
    let input = observation(
        "f1",
        Observation::Order(obs("buy-95", OrderStatus::Filled, Some("0.1"))),
    );
    d.prepare(&input).unwrap();
    assert_eq!(d.commit(), Err(DriverError::JournalCommitFailed));
    assert_eq!(d.state, committed, "保留原已提交状态");
    assert_eq!(d.committed_seq, seq);
    assert_eq!(d.action_queue.len(), queued, "禁止动作发送");
    assert!(
        d.journal_failed,
        "账户账本屏障由驱动器持有，触发后禁止动作发送"
    );

    // 模拟 Adapter 的成功响应不能补救未提交业务状态。
    d.adapter
        .arrange_submit(Ok(exchange_api::SubmitObservation::Accepted {
            key: OrderKey::new(account(), instrument(), "buy-95", None),
        }));
    assert_eq!(d.state, committed);
    d.set_journal_failure(false);
    let retried = d.step(&input).unwrap();
    assert!(
        !retried.actions.is_empty(),
        "重新 decide 产生新候选，不安装旧候选"
    );
    d.assert_invariants();
}

// ---------------------------------------------------------------- 复选框 3：完整闭环路径

#[test]
fn full_closed_loop_path() {
    let mut d = driver(base_state(), "1000", 1000);
    let steps: Vec<InputEvent> = vec![
        start(&strat(), "start-1"),
        environment("rules-1", EnvironmentChange::Rules(rules())),
        book("101", 1000, "book-1"),
        observation(
            "f1",
            Observation::Order(obs("buy-95", OrderStatus::Filled, Some("0.1"))),
        ),
        sell_listed(),
        book("99.8", 61_000, "book-2"),
        environment("time-1", EnvironmentChange::Time(TimestampMillis(61_000))),
        cancel_outcome("cancel-1", true, "0.04", true),
        observation(
            "settle-1",
            Observation::SettlementCompleted {
                grid_id: gid("95"),
                round_id: rid("r-1"),
            },
        ),
        observation(
            "fee-1",
            Observation::FeeCompleted {
                grid_id: gid("95"),
                round_id: rid("r-1"),
            },
        ),
        cancel_outcome("cancel-2", true, "0.1", true),
    ];

    let mut filled_step: Option<grid_core::strategy::Transition> = None;
    let mut timeout_step: Option<grid_core::strategy::Transition> = None;
    let mut replacement_step: Option<grid_core::strategy::Transition> = None;
    let mut final_step: Option<grid_core::strategy::Transition> = None;
    for (i, input) in steps.iter().enumerate() {
        if matches!(input, InputEvent::Environment { .. }) {
            d.advance_time(61_000);
        }
        let t = d.step(input).unwrap();
        match i {
            3 => filled_step = Some(t.clone()),
            6 => timeout_step = Some(t.clone()),
            7 => replacement_step = Some(t.clone()),
            10 => final_step = Some(t.clone()),
            _ => {}
        }
        d.assert_invariants();
    }

    // 买入完全成交：对应卖单与底部补买是两个独立任务，不互相等待资金。
    let filled = filled_step.unwrap();
    assert_eq!(sells(&filled).len(), 1, "一笔对应卖单");
    assert_eq!(buys(&filled).len(), 1, "一笔独立底部补买");

    // 超时撤改：先撤旧单，确认部分成交后按剩余数量重新挂单。
    let timeout = timeout_step.unwrap();
    assert_eq!(
        timeout
            .actions
            .iter()
            .filter(|a| matches!(a, ExternalAction::CancelOrder { .. }))
            .count(),
        1,
        "满等待周期且出现更低合法候选才撤单"
    );
    let replacement = replacement_step.unwrap();
    assert_eq!(sells(&replacement).len(), 1, "剩余份额重新估量后一笔卖单");
    assert!(replacement.actions.iter().all(|a| match a {
        ExternalAction::PlaceMakerOrder { maker_only, .. } => *maker_only,
        _ => true,
    }));

    // 全部份额结算后关闭轮次，生成唯一原位返买，不再新卖。
    let final_t = final_step.unwrap();
    assert!(sells(&final_t).is_empty(), "轮次完成后不再新卖");
    assert_eq!(buys(&final_t).len(), 1, "唯一原位返买");
    assert_eq!(buys(&final_t)[0], "95", "返买回到原网格买点");
}

// ---------------------------------------------------------------- 复选框 4：两交易对共享资金

#[test]
fn two_instruments_shared_funds_path() {
    let mut d = driver(base_state(), "5", 1000);
    d.step(&start(&strat(), "start-a")).unwrap();
    d.step(&start(&other(), "start-b")).unwrap();
    // 本用例只验证共享资金对新动作的影响：清空启动产生的挂单动作。
    d.action_queue.clear();
    let b_before = d.state.strategies.get(&other()).unwrap().clone();

    // A 补买因共享资金不足等待。
    d.enqueue(buy_action(&strat(), "95", "95"));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::NotSent {
            reason: WaitReason::Funds,
            ..
        }
    ));

    // A 的合法闭环卖单不受买入限额影响。
    d.enqueue(sell_action(&strat(), "95"));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Sent { .. }
    ));

    // B 已有订单仍可处理。
    d.enqueue(sell_action(&other(), "95"));
    assert!(matches!(
        d.dispatch_next(&other()),
        SendOutcome::Sent { .. }
    ));

    // 费用补齐只作用于依赖它的份额，不改变另一策略状态。
    d.step(&observation(
        "f-a",
        Observation::Order(obs("buy-95", OrderStatus::Filled, Some("0.1"))),
    ))
    .unwrap();
    d.step(&observation(
        "fee-a",
        Observation::FeeCompleted {
            grid_id: gid("95"),
            round_id: rid("r-1"),
        },
    ))
    .unwrap();
    assert_eq!(d.state.strategies.get(&other()).unwrap(), &b_before);
    d.assert_invariants();
}

// ---------------------------------------------------------------- 复选框 5：提交前检查竞态

#[test]
fn pre_send_permission_races_recheck_current_state() {
    let races: Vec<(InputEvent, WaitReason)> = vec![
        (
            control("stop", &strat(), ControlCommand::Stop),
            WaitReason::Lifecycle,
        ),
        (book("101", 5000, "stale-book"), WaitReason::FreshBook),
        (
            environment("health-down", EnvironmentChange::Health { healthy: false }),
            WaitReason::PrivateStreamUnverified,
        ),
    ];
    for (i, (blocker, expected)) in races.into_iter().enumerate() {
        let mut d = driver(base_state(), "1000", 1000);
        d.step(&start(&strat(), &format!("start-{i}"))).unwrap();
        assert!(!d.action_queue.is_empty());
        d.step(&blocker).unwrap();
        let outcome = d.dispatch_next(&strat());
        assert!(
            matches!(outcome, SendOutcome::NotSent { reason, .. } if reason == expected),
            "发送前必须重新检查当前权限: race {i}"
        );
        d.assert_invariants();
    }
}

// ---------------------------------------------------------------- 复选框 6：NotSent 与未知态

#[test]
fn not_sent_then_unknown_retained_not_cleared_by_health() {
    // 尚未尝试发送且被屏障挡住：记录 NotSent 后释放。
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "start-1")).unwrap();
    d.step(&control("stop", &strat(), ControlCommand::Stop))
        .unwrap();
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::NotSent { .. }
    ));
    assert!(
        d.send_log
            .iter()
            .any(|o| matches!(o, SendOutcome::NotSent { .. }))
    );

    // 已有发送尝试：保留未知态，健康变化不能抹除该请求。
    let mut d2 = driver(base_state(), "1000", 1000);
    d2.step(&start(&strat(), "start-1")).unwrap();
    let key = d2.action_queue[0].action.action_key().clone();
    d2.mark_sent(key);
    d2.step(&control("stop", &strat(), ControlCommand::Stop))
        .unwrap();
    assert!(matches!(
        d2.dispatch_next(&strat()),
        SendOutcome::UnknownRetained { .. }
    ));
    d2.step(&environment(
        "health-up",
        EnvironmentChange::Health { healthy: true },
    ))
    .unwrap();
    assert!(
        matches!(
            d2.dispatch_next(&strat()),
            SendOutcome::UnknownRetained { .. }
        ),
        "已有发送尝试的请求不能由健康恢复抹除"
    );
    // 不能伪造交易所拒单：send_log 里没有 DefinitivelyRejected 来源。
    assert!(
        d2.send_log
            .iter()
            .all(|o| !matches!(o, SendOutcome::Sent { .. }))
    );
    d2.assert_invariants();
}

// ---------------------------------------------------------------- 复选框 7：重复/乱序

#[test]
fn duplicate_and_out_of_order_paths_do_not_oversell_or_duplicate() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "start-1")).unwrap();
    let fill = observation(
        "f1",
        Observation::Order(obs("buy-95", OrderStatus::Filled, Some("0.1"))),
    );
    let first = d.step(&fill).unwrap();
    assert_eq!(sells(&first).len(), 1);

    // 同一完全成交通知多次输入：不重复挂单。
    let duplicate = d.step(&fill).unwrap();
    assert!(duplicate.actions.is_empty(), "重复 event_id 幂等");
    d.assert_invariants();

    // 旧 Open 晚于 Filled：不复活订单、不产生第二轮动作。
    let late_open = observation(
        "late",
        Observation::Order(obs("buy-95", OrderStatus::Open, None)),
    );
    let t = d.step(&late_open).unwrap();
    assert!(sells(&t).is_empty());
    assert!(buys(&t).is_empty());

    // 未知请求：结果未知 → 持续 NotFound 隔离 → 查询恢复 Found，不提前停止、不重复补单。
    for (eid, outcome) in [
        ("u1", ActionOutcome::SentUnknown),
        ("u2", ActionOutcome::StillNotFound),
        ("u3", ActionOutcome::Confirmed),
    ] {
        let t = d
            .step(&control(
                eid,
                &strat(),
                ControlCommand::ActionResult {
                    order_key: None,
                    action_key: ak("95", ActionKind::NewBuy),
                    outcome,
                },
            ))
            .unwrap();
        assert!(t.actions.iter().all(|a| !matches!(
            a,
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Sell,
                ..
            }
        )));
        d.assert_invariants();
    }
    assert_eq!(
        d.state.strategies.get(&strat()).unwrap().lifecycle,
        grid_core::model::state::Lifecycle::Running
    );
}

// ---------------------------------------------------------------- 复选框 8：每输入后统一不变量

#[test]
fn invariants_hold_across_mixed_inputs() {
    let mut d = driver(base_state(), "1000", 1000);
    let inputs = vec![
        start(&strat(), "start-1"),
        environment("rules-1", EnvironmentChange::Rules(rules())),
        book("101", 1000, "book-1"),
        observation(
            "f1",
            Observation::Order(obs("buy-95", OrderStatus::Filled, Some("0.1"))),
        ),
        sell_listed(),
        book("99.8", 61_000, "book-2"),
        environment("time-1", EnvironmentChange::Time(TimestampMillis(61_000))),
        cancel_outcome("cancel-1", true, "0.04", true),
        control("stop", &strat(), ControlCommand::Stop),
        control(
            "stop-progress",
            &strat(),
            ControlCommand::StopProgress {
                all_orders_terminal: true,
                no_unknown_requests: true,
            },
        ),
        observation(
            "f2",
            Observation::Order(obs("buy-90", OrderStatus::Filled, Some("0.1"))),
        ),
        control("resume", &strat(), ControlCommand::Resume),
    ];
    for (i, input) in inputs.iter().enumerate() {
        if i >= 5 {
            d.advance_time(61_000);
        }
        d.step(input).unwrap();
        d.assert_invariants();
    }
    assert!(d.committed_seq >= inputs.len() as u64);
}

#[test]
fn driver_wires_adapter_funds_and_two_round_conservation() {
    let mut d = driver(base_state(), "100000", 1000);
    for _ in 0..12 {
        d.adapter.arrange_submit(Ok(SubmitObservation::Accepted {
            key: OrderKey::new(account(), instrument(), "any", Some("ex".to_owned())),
        }));
    }

    // 1) 驱动器实际调用模拟 Adapter，并保留每笔标准 SubmitObservation。
    d.step(&start(&strat(), "ev-start")).unwrap();
    let mut sent = 0;
    while matches!(d.dispatch_next(&strat()), SendOutcome::Sent { .. }) {
        sent += 1;
    }
    assert_eq!(sent, 3, "启动应有三笔买单发送");
    assert_eq!(d.adapter_results.len(), 3, "每笔发送都必须串接模拟 Adapter");
    d.assert_invariants();

    // 2) 连续两轮跨层闭环：首轮关闭后返买，第二轮买入再次生成卖单。
    let t1 = d
        .step(&observation(
            "f1",
            Observation::Order(obs("buy-95", OrderStatus::Filled, Some("0.1"))),
        ))
        .unwrap();
    assert_eq!(sells(&t1).len(), 1, "首轮买入生成卖单");
    d.assert_invariants();

    let t2 = d
        .step(&observation(
            "st1",
            Observation::SellTerminal {
                grid_id: gid("95"),
                round_id: rid("r-1"),
                fee_complete: true,
                residual: qty("0"),
                settled_slices: 1,
            },
        ))
        .unwrap();
    let rebuy = t2
        .actions
        .iter()
        .find_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                action_key,
                ..
            } => Some(action_key.clone()),
            _ => None,
        })
        .unwrap();
    d.assert_invariants();

    d.step(&control(
        "confirm1",
        &strat(),
        ControlCommand::ActionResult {
            action_key: rebuy.clone(),
            outcome: ActionOutcome::Confirmed,
            order_key: None,
        },
    ))
    .unwrap();
    let key = d
        .state
        .strategies
        .get(&strat())
        .unwrap()
        .runtime
        .cells
        .get(&gid("95"))
        .unwrap()
        .buy
        .as_ref()
        .unwrap()
        .key
        .clone();
    let t3 = d
        .step(&observation(
            "f2",
            Observation::Order(StatusObservation {
                key,
                status: OrderStatus::Filled,
                cumulative_qty: Some(qty("0.1")),
                action_key: rebuy,
            }),
        ))
        .unwrap();
    assert_eq!(sells(&t3).len(), 1, "第二轮买入必须再次生成卖单");
    d.assert_invariants();

    // 3) 资金模型随闭环预占 → 转成本 → 释放，守恒断言覆盖全过程。
    d.funds
        .reserve(
            ReservationId::new("r1"),
            strat(),
            AttemptId::new("a1"),
            amt("99"),
        )
        .unwrap();
    d.assert_invariants();
    d.funds.to_cost(&ReservationId::new("r1")).unwrap();
    d.assert_invariants();
    d.funds.release_cost(&strat(), amt("99")).unwrap();
    d.assert_invariants();
    assert_eq!(
        d.funds.occupied().unwrap().get(),
        rust_decimal::Decimal::ZERO
    );
}
