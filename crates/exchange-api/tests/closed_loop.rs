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
    AccountKey, AttemptId, FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, SliceId,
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
        min_price: None,
        max_price: None,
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
        rules: rules(),
        grid_quote_amount: "9.5".parse().unwrap(),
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
            client_order_id: "sell-5-run-1-95-1".to_owned(),
            attempt_id: AttemptId::new("sell-5-run-1-95-1"),
            order_key: OrderKey::new(account(), instrument(), "sell-5-run-1-95-1", None),
        },
    )
}

fn cancel_outcome(eid: &str, terminal: bool, filled: &str, fees: bool) -> InputEvent {
    observation(
        eid,
        Observation::CancelOutcome {
            order_key: OrderKey::new(
                account(),
                instrument(),
                "placeholder-resolved-before-step",
                None,
            ),
            grid_id: gid("95"),
            round_id: rid("r-1"),
            terminal,
            final_filled_qty: qty(filled),
            fees_complete: fees,
        },
    )
}

fn resolve_order_identity(d: &TestDriver, input: &InputEvent) -> InputEvent {
    let mut input = input.clone();
    if let InputEvent::Observation { observation, .. } = &mut input {
        match observation {
            Observation::SellListed {
                grid_id,
                client_order_id,
                attempt_id,
                order_key,
                ..
            } => {
                let ctx = &d.state.strategies[&strat()].runtime.reprice[grid_id];
                *client_order_id = ctx.client_order_id.clone();
                *attempt_id = ctx.attempt_id.clone();
                *order_key = ctx.old_order_key.clone();
            }
            Observation::Order(order) if order.key.client_order_id == "active-sell" => {
                order.key = d.state.strategies[&strat()].runtime.reprice[&order.action_key.grid_id]
                    .old_order_key
                    .clone();
            }
            Observation::CancelOutcome {
                grid_id, order_key, ..
            } => {
                *order_key = d.state.strategies[&strat()].runtime.reprice[grid_id]
                    .old_order_key
                    .clone();
            }
            _ => {}
        }
    }
    input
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
    ];
    let mut filled_step = None;
    let mut timeout_step = None;
    for (i, input) in steps.iter().enumerate() {
        let input = resolve_order_identity(&d, input);
        if i >= 5 {
            d.advance_time(61_000);
        }
        let t = d.step(&input).unwrap();
        match i {
            3 => filled_step = Some(t),
            6 => timeout_step = Some(t),
            _ => {}
        }
        d.assert_invariants();
    }
    let old_order = d.state.strategies[&strat()].runtime.reprice[&gid("95")]
        .old_order_key
        .clone();
    let cancel = resolve_order_identity(&d, &cancel_outcome("cancel-1", true, "0.04", true));
    let replacement = d.step(&cancel).unwrap();
    let replacement_order = d.state.strategies[&strat()].runtime.reprice[&gid("95")]
        .old_order_key
        .clone();
    assert_ne!(old_order.client_order_id, replacement_order.client_order_id);
    for (eid, fact) in [
        (
            "settle-old",
            Observation::SettlementCompleted {
                run_id: run(),
                grid_id: gid("95"),
                round_id: rid("r-1"),
                order_key: old_order.clone(),
                slice_id: SliceId::new("old-fill"),
                qty: qty("0.04"),
            },
        ),
        (
            "fee-old",
            Observation::FeeCompleted {
                run_id: run(),
                grid_id: gid("95"),
                round_id: rid("r-1"),
                order_key: old_order,
                slice_id: SliceId::new("old-fill"),
                qty: qty("0.04"),
            },
        ),
        (
            "replacement-filled",
            Observation::Order(StatusObservation {
                key: replacement_order.clone(),
                status: OrderStatus::Filled,
                cumulative_qty: Some(qty("0.06")),
                action_key: ak("95", ActionKind::SourceSell),
            }),
        ),
        (
            "replacement-fee",
            Observation::FeeCompleted {
                run_id: run(),
                grid_id: gid("95"),
                round_id: rid("r-1"),
                order_key: replacement_order.clone(),
                slice_id: SliceId::new("replacement-fill"),
                qty: qty("0.06"),
            },
        ),
    ] {
        let t = d.step(&observation(eid, fact)).unwrap();
        assert!(buys(&t).is_empty(), "替换单自己的份额未完成结算前不能返买");
        assert!(
            d.state.strategies[&strat()].runtime.cells[&gid("95")]
                .round
                .is_some()
        );
        d.assert_invariants();
    }
    let final_t = d
        .step(&observation(
            "replacement-settle",
            Observation::SettlementCompleted {
                run_id: run(),
                grid_id: gid("95"),
                round_id: rid("r-1"),
                order_key: replacement_order,
                slice_id: SliceId::new("replacement-fill"),
                qty: qty("0.06"),
            },
        ))
        .unwrap();

    // 买入完全成交：对应卖单与底部补买是两个独立任务，不互相等待资金。
    let filled = filled_step.unwrap();
    assert_eq!(sells(&filled).len(), 1, "一笔对应卖单");
    assert_eq!(buys(&filled).len(), 1, "一笔独立底部补买");
    let timeout = timeout_step.unwrap();
    assert_eq!(
        timeout
            .actions
            .iter()
            .filter(|a| matches!(a, ExternalAction::CancelOrder { .. }))
            .count(),
        1
    );
    assert_eq!(sells(&replacement).len(), 1, "剩余份额重新估量后一笔卖单");
    assert!(replacement.actions.iter().all(|a| match a {
        ExternalAction::PlaceMakerOrder { maker_only, .. } => *maker_only,
        _ => true,
    }));
    assert!(sells(&final_t).is_empty(), "轮次完成后不再新卖");
    assert_eq!(
        buys(&final_t),
        vec!["95"],
        "全部订单的份额完成后唯一原位返买"
    );
    d.assert_invariants();
}

// ---------------------------------------------------------------- 复选框 4：两交易对共享资金

#[test]
fn two_instruments_shared_funds_path() {
    let mut d = driver(base_state(), "5", 1000);
    d.step(&start(&strat(), "start-a")).unwrap();
    d.step(&start(&other(), "start-b")).unwrap();
    // 本用例只验证共享资金对新动作的影响：清空启动产生的挂单动作。
    let waiting_buy = d.action_queue.front().unwrap().action.clone();
    d.action_queue.clear();
    let b_before = d.state.strategies.get(&other()).unwrap().clone();

    // A 补买因共享资金不足等待。
    d.enqueue(&strat(), waiting_buy);
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::NotSent {
            reason: WaitReason::Funds,
            ..
        }
    ));

    // 来源卖单的权限不受计价币不足影响；真实下单还需来源批次，见闭环集成用例。
    assert_eq!(
        d.pre_send_check(&strat(), &ak("95", ActionKind::SourceSell), 1000, None),
        Ok(())
    );
    assert_eq!(
        d.pre_send_check(&other(), &ak("95", ActionKind::SourceSell), 1000, None),
        Ok(())
    );

    // 费用补齐只作用于依赖它的份额，不改变另一策略状态。
    d.step(&observation(
        "f-a",
        Observation::Order(obs("buy-95", OrderStatus::Filled, Some("0.1"))),
    ))
    .unwrap();
    d.step(&observation(
        "fee-a",
        Observation::FeeCompleted {
            run_id: run(),
            grid_id: gid("95"),
            round_id: rid("r-1"),
            order_key: d.state.strategies[&strat()].runtime.reprice[&gid("95")]
                .old_order_key
                .clone(),
            slice_id: SliceId::new("first-sell-fee"),
            qty: qty("0.1"),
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
                    order_key: OrderKey::new(account(), instrument(), "buy-95", None),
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
        let input = resolve_order_identity(&d, input);
        if i >= 5 {
            d.advance_time(61_000);
        }
        d.step(&input).unwrap();
        d.assert_invariants();
    }
    assert!(d.committed_seq >= inputs.len() as u64);
}

fn accept_next(d: &mut TestDriver) -> (ActionKey, String, BaseQty, Price) {
    let queued = d.action_queue.front().unwrap().clone();
    let ExternalAction::PlaceMakerOrder {
        action_key,
        client_order_id,
        qty,
        price,
        ..
    } = queued.action
    else {
        panic!("expected place")
    };
    d.adapter.arrange_submit(Ok(SubmitObservation::Accepted {
        key: OrderKey::new(
            account(),
            instrument(),
            client_order_id.clone(),
            Some(format!("ex-{client_order_id}")),
        ),
    }));
    let outcome = d.dispatch_next(&queued.strategy);
    assert!(matches!(outcome, SendOutcome::Sent { .. }), "{outcome:?}");
    (action_key, client_order_id, qty, price)
}

fn trade(
    client: &str,
    id: &str,
    qty: BaseQty,
    price: Price,
    fee: &str,
) -> exchange_api::FillRecord {
    exchange_api::FillRecord {
        fill_key: FillKey::new(account(), instrument(), client, id),
        qty,
        quote: QuoteAmount::new(qty.get() * price.get()).unwrap(),
        at: TimestampMillis(1000),
        fee: Some(grid_core::fees::ActualFee {
            asset: grid_core::fees::FeeAsset::Quote,
            amount: fee.parse().unwrap(),
            valuation: None,
            recovered: false,
        }),
    }
}

#[test]
fn driver_wires_adapter_funds_and_two_round_conservation() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "ev-start")).unwrap();
    let first_buy = accept_next(&mut d);
    accept_next(&mut d);
    accept_next(&mut d);
    assert_eq!(d.funds.occupied().unwrap(), amt("27"));
    assert_eq!(d.adapter_results.len(), 3);

    // 每轮都使用 Adapter 已接受的实际订单身份；费用必须为显式成交事实。
    let mut current_buy = first_buy;
    for round in 0..2 {
        let buy_fill = trade(
            &current_buy.1,
            &format!("buy-fill-{round}"),
            current_buy.2,
            current_buy.3,
            "0",
        );
        let mut missing_fee = buy_fill.clone();
        missing_fee.fee = None;
        let before = d.state.clone();
        let funds = d.funds.clone();
        assert_eq!(
            d.buy_fill(&strat(), &missing_fee),
            Err(DriverError::FeeMissing)
        );
        assert_eq!(d.state, before);
        assert_eq!(d.funds, funds);
        d.buy_fill(&strat(), &buy_fill).unwrap();
        d.buy_fill(&strat(), &buy_fill).unwrap(); // 相同成交不重复入账
        d.assert_invariants();
        let sell = accept_next(&mut d);
        assert_eq!(sell.0.action, ActionKind::SourceSell);
        // 底补与来源卖出独立发送；额度预占也纳入总占用。
        if d.action_queue.front().is_some_and(|q| {
            matches!(
                q.action,
                ExternalAction::PlaceMakerOrder {
                    side: OrderSide::Buy,
                    ..
                }
            )
        }) {
            accept_next(&mut d);
        }
        let sell_fill = trade(
            &sell.1,
            &format!("sell-fill-{round}"),
            sell.2,
            sell.3,
            "0.01",
        );
        let mut missing_fee = sell_fill.clone();
        missing_fee.fee = None;
        let before = d.state.clone();
        let funds = d.funds.clone();
        assert_eq!(
            d.sell_fill(
                &strat(),
                &missing_fee,
                "0".parse().unwrap(),
                "0.001".parse().unwrap()
            ),
            Err(DriverError::FeeMissing)
        );
        assert_eq!(d.state, before);
        assert_eq!(d.funds, funds);
        d.sell_fill(
            &strat(),
            &sell_fill,
            "0".parse().unwrap(),
            "0.001".parse().unwrap(),
        )
        .unwrap();
        d.sell_fill(
            &strat(),
            &sell_fill,
            "0".parse().unwrap(),
            "0.001".parse().unwrap(),
        )
        .unwrap();
        assert!(
            d.funds.strategy_costs.is_empty(),
            "逐笔来源结算后才释放本金"
        );
        assert_eq!(d.bought, d.sold + d.retained);
        assert_eq!(
            d.quote_fees,
            "0.01".parse::<rust_decimal::Decimal>().unwrap()
                * rust_decimal::Decimal::from(round + 1)
        );
        assert_eq!(d.quote_returned, d.sold * amt("100").get() - d.quote_fees);
        assert_eq!(d.quote_spent, d.bought * amt("95").get());
        d.assert_invariants();
        current_buy = accept_next(&mut d);
        assert_eq!(current_buy.0.grid_id, gid("95"));
    }
    assert_eq!(d.bought, qty("0.2").get());
    assert_eq!(d.sold, qty("0.2").get());
    assert_eq!(
        d.retained,
        rust_decimal::Decimal::ZERO,
        "本集成显式验证零留币配置，正留币公式由数值测试覆盖"
    );
    assert!(
        d.quote_returned > d.quote_spent,
        "净回款包含两笔实际卖出手续费"
    );
}

#[test]
fn unknown_retains_reservation_and_only_queries_original_attempt() {
    let mut d = driver(base_state(), "10", 1000);
    d.step(&start(&strat(), "start-unknown")).unwrap();
    let first = d.action_queue.front().unwrap().action.clone();
    let ExternalAction::PlaceMakerOrder {
        client_order_id, ..
    } = &first
    else {
        unreachable!()
    };
    d.adapter
        .arrange_submit(Ok(SubmitObservation::OutcomeUnknown {
            attempt_id: AttemptId::new(client_order_id.clone()),
        }));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Unknown { .. }
    ));
    assert_eq!(d.funds.occupied().unwrap(), amt("9.5"));
    d.adapter
        .arrange_query(Ok(exchange_api::QueryObservation::NotFound));
    d.enqueue(&strat(), first.clone());
    for _ in 0..d.action_queue.len() {
        d.dispatch_next(&strat());
    }
    assert_eq!(
        d.adapter
            .calls()
            .iter()
            .filter(|c| matches!(c, Call::PlaceMaker { .. }))
            .count(),
        1
    );
    assert_eq!(d.funds.occupied().unwrap(), amt("9.5"));
    assert!(d.adapter.calls().iter().any(
        |call| matches!(call, Call::QueryOrder { key } if key.client_order_id == *client_order_id)
    ));
}

#[test]
fn unavailable_submit_keeps_reservation_and_queries_original_id() {
    let mut d = driver(base_state(), "10", 1000);
    d.step(&start(&strat(), "start-unavailable")).unwrap();
    d.adapter
        .arrange_submit(Err(exchange_api::AdapterError::Unavailable(
            "lost response".to_owned(),
        )));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Failed {
            error: DriverError::Adapter(exchange_api::AdapterError::Unavailable(_)),
            ..
        }
    ));
    assert_eq!(d.funds.occupied().unwrap(), amt("9.5"));
    assert_eq!(d.adapter_errors.len(), 1);
    assert!(d.action_queue.iter().any(|q| matches!(&q.action, ExternalAction::QueryOrder { key, .. } if key.client_order_id == "buy-95")));
}

#[test]
fn independent_sell_query_error_retains_one_delayed_chain() {
    use exchange_api::AdapterError;

    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "independent-start")).unwrap();
    d.action_queue.truncate(1);
    let buy = accept_next(&mut d);
    d.buy_fill(
        &strat(),
        &trade(&buy.1, "independent-buy", buy.2, buy.3, "0"),
    )
    .unwrap();
    d.action_queue.retain(|queued| {
        matches!(
            queued.action,
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Sell,
                ..
            }
        )
    });
    assert_eq!(d.action_queue.len(), 1);

    d.adapter
        .arrange_submit(Err(AdapterError::Unavailable("lost sell ack".into())));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Failed {
            error: DriverError::Adapter(AdapterError::Unavailable(_)),
            ..
        }
    ));
    assert_eq!(
        d.action_queue
            .iter()
            .filter(|queued| matches!(queued.action, ExternalAction::QueryOrder { .. }))
            .count(),
        1,
        "sell unknown must retain one query chain"
    );
    assert_eq!(d.funds.source_reserved, buy.2);
    let funds = d.funds.clone();
    let original = d.action_queue.front().unwrap().clone();
    let ExternalAction::QueryOrder { action_key, key } = &original.action else {
        unreachable!()
    };
    assert_eq!(
        d.adapter
            .calls()
            .iter()
            .filter(|call| matches!(call, Call::PlaceMaker { request } if request.draft.side == OrderSide::Sell))
            .count(),
        1
    );

    for (error, delay) in [
        (AdapterError::RateLimited { retry_after_ms: 25 }, 25),
        (
            AdapterError::Unavailable("temporary query failure".into()),
            1,
        ),
        (AdapterError::RateLimited { retry_after_ms: 0 }, 1),
        (AdapterError::OutcomeUnknown, 1),
    ] {
        let failed_at = d.now.0;
        let state = d.state.clone();
        d.adapter.arrange_query(Err(error.clone()));
        assert_eq!(
            d.dispatch_next(&strat()),
            SendOutcome::Failed {
                action_key: action_key.clone(),
                error: DriverError::Adapter(error),
            }
        );
        assert_eq!(d.action_queue.len(), 1);
        assert_eq!(d.state, state);
        assert_eq!(d.funds, funds);
        let mut expected = original.clone();
        expected.ready_at_ms = failed_at + delay;
        assert_eq!(d.action_queue.front(), Some(&expected));

        // 重复业务结果会再次产生 Query，但不能重置已有的查询退避期限。
        d.step(&control(
            &format!("duplicate-sell-unknown-{failed_at}"),
            &strat(),
            ControlCommand::ActionResult {
                action_key: action_key.clone(),
                outcome: ActionOutcome::SentUnknown,
                order_key: key.clone(),
            },
        ))
        .unwrap();
        assert_eq!(d.action_queue.len(), 1);
        assert_eq!(d.action_queue.front(), Some(&expected));
        let calls = d.adapter.calls();
        assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
        d.advance_time(failed_at + delay - 1);
        assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
        assert_eq!(d.adapter.calls(), calls);
        d.advance_time(failed_at + delay);
    }

    d.adapter
        .arrange_query(Ok(exchange_api::QueryObservation::NotFound));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Unknown { .. }
    ));
    assert_eq!(d.action_queue.len(), 1);
    assert_eq!(d.funds, funds);
    assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
    d.advance_time(d.now.0 + 1);

    d.adapter
        .arrange_query(Ok(exchange_api::QueryObservation::Found(Box::new(
            exchange_api::OrderSnapshot {
                original_qty: "0.1".parse().unwrap(),
                side: grid_core::model::order::OrderSide::Sell,
                price: "100".parse().unwrap(),
                key: OrderKey::new(
                    account(),
                    instrument(),
                    key.client_order_id.clone(),
                    Some("found-original-sell".into()),
                ),
                status: OrderStatus::Open,
                filled_qty: qty("0"),
                cumulative_quote: amt("0"),
            },
        ))));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Sent { .. }
    ));
    assert!(d.action_queue.is_empty());
    assert_eq!(d.funds, funds);
    assert_eq!(
        d.state.strategies[&strat()].runtime.cells[&action_key.grid_id]
            .round
            .as_ref()
            .unwrap()
            .sell_key
            .as_ref()
            .unwrap()
            .exchange_order_id
            .as_deref(),
        Some("found-original-sell")
    );
    assert_eq!(
        d.adapter
            .calls()
            .iter()
            .filter(|call| matches!(call, Call::PlaceMaker { request } if request.draft.side == OrderSide::Sell))
            .count(),
        1
    );
    let calls = d.adapter.calls();
    let queried: Vec<_> = calls
        .iter()
        .filter_map(|call| match call {
            Call::QueryOrder { key } => Some(key),
            _ => None,
        })
        .collect();
    assert_eq!(queried.len(), 6);
    assert!(queried.iter().all(|actual| *actual == key));
    d.assert_invariants();
}

#[test]
fn unknown_query_recovers_after_temporary_failures_without_resubmitting() {
    use exchange_api::{AdapterError, OrderSnapshot, QueryObservation};

    let mut d = driver(base_state(), "10", 1000);
    d.step(&start(&strat(), "query-error-start")).unwrap();
    d.action_queue.truncate(1);
    d.adapter
        .arrange_submit(Ok(SubmitObservation::OutcomeUnknown {
            attempt_id: AttemptId::new("buy-95"),
        }));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Unknown { .. }
    ));
    let original = d.action_queue.front().unwrap().clone();
    let funds = d.funds.clone();
    assert_eq!(funds.occupied().unwrap(), amt("9.5"));
    let errors = [
        (
            AdapterError::Unavailable("temporary query failure".into()),
            1,
        ),
        (AdapterError::RateLimited { retry_after_ms: 25 }, 25),
        (AdapterError::RateLimited { retry_after_ms: 0 }, 1),
        (AdapterError::OutcomeUnknown, 1),
    ];
    for (error, delay) in errors {
        let state = d.state.clone();
        let failed_at = d.now.0;
        d.adapter.arrange_query(Err(error.clone()));
        assert_eq!(
            d.dispatch_next(&strat()),
            SendOutcome::Failed {
                action_key: original.action.action_key().clone(),
                error: DriverError::Adapter(error),
            }
        );
        assert_eq!(d.funds, funds);
        assert_eq!(d.state, state, "查询错误不能伪造订单状态");
        assert_eq!(d.action_queue.len(), 1, "查询错误必须保留原查询链");
        let mut expected = original.clone();
        expected.ready_at_ms = failed_at + delay;
        assert_eq!(d.action_queue.front(), Some(&expected));
        let calls = d.adapter.calls();
        assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
        d.advance_time(failed_at + delay - 1);
        assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
        assert_eq!(d.adapter.calls(), calls, "到期前不能重查或重发订单");
        d.advance_time(failed_at + delay);
    }

    d.adapter.arrange_query(Ok(QueryObservation::NotFound));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Unknown { .. }
    ));
    assert_eq!(d.funds, funds);
    assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
    d.advance_time(d.now.0 + 1);
    d.adapter
        .arrange_query(Err(AdapterError::Unavailable("still temporary".into())));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Failed {
            error: DriverError::Adapter(AdapterError::Unavailable(_)),
            ..
        }
    ));
    assert_eq!(d.funds, funds);
    assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
    d.advance_time(d.now.0 + 1);
    d.adapter
        .arrange_query(Ok(QueryObservation::Found(Box::new(OrderSnapshot {
            original_qty: "0.1".parse().unwrap(),
            side: grid_core::model::order::OrderSide::Buy,
            price: "95".parse().unwrap(),
            key: OrderKey::new(
                account(),
                instrument(),
                "buy-95",
                Some("found-original".into()),
            ),
            status: OrderStatus::Open,
            filled_qty: qty("0"),
            cumulative_quote: amt("0"),
        }))));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Sent { .. }
    ));
    assert!(d.action_queue.is_empty());
    assert_eq!(d.funds, funds, "Found 本身不释放未结算预占");
    assert_eq!(
        d.state.strategies[&strat()].runtime.cells[&gid("95")]
            .buy
            .as_ref()
            .unwrap()
            .key
            .exchange_order_id
            .as_deref(),
        Some("found-original")
    );
    let calls = d.adapter.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| matches!(call, Call::PlaceMaker { .. }))
            .count(),
        1
    );
    let queried: Vec<_> = calls
        .iter()
        .filter_map(|call| match call {
            Call::QueryOrder { key } => Some(key),
            _ => None,
        })
        .collect();
    let ExternalAction::QueryOrder { key, .. } = &original.action else {
        unreachable!()
    };
    assert_eq!(queried.len(), 7);
    assert!(queried.iter().all(|actual| *actual == key));
}

#[test]
fn unknown_query_permanent_error_is_reported_without_confirming_or_releasing() {
    use exchange_api::AdapterError;

    for error in [
        AdapterError::Unauthorized,
        AdapterError::InvalidOrder("invalid query".into()),
        AdapterError::Unsupported,
        AdapterError::InsufficientFunds,
        AdapterError::MakerWouldTake,
    ] {
        let mut d = driver(base_state(), "10", 1000);
        d.step(&start(&strat(), "permanent-query-error-start"))
            .unwrap();
        d.action_queue.truncate(1);
        d.adapter
            .arrange_submit(Ok(SubmitObservation::OutcomeUnknown {
                attempt_id: AttemptId::new("buy-95"),
            }));
        assert!(matches!(
            d.dispatch_next(&strat()),
            SendOutcome::Unknown { .. }
        ));
        let state = d.state.clone();
        let funds = d.funds.clone();
        let action_key = d.action_queue.front().unwrap().action.action_key().clone();
        d.adapter.arrange_query(Err(error.clone()));
        assert_eq!(
            d.dispatch_next(&strat()),
            SendOutcome::Failed {
                action_key,
                error: DriverError::Adapter(error),
            }
        );
        assert_eq!(d.state, state);
        assert_eq!(d.funds, funds);
        assert_eq!(d.funds.occupied().unwrap(), amt("9.5"));
        d.advance_time(20_000);
        assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
        assert!(matches!(
            d.send_log.last(),
            Some(SendOutcome::Failed { .. })
        ));
    }
}

#[test]
fn failed_commit_blocks_reservation_and_adapter_submission() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "start-gate")).unwrap();
    let funds = d.funds.clone();
    d.set_journal_failure(true);
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::NotSent {
            reason: WaitReason::JournalFailure,
            ..
        }
    ));
    assert_eq!(d.funds, funds);
    assert!(d.adapter.calls().is_empty());
}

// 第四轮独立复核回归。
#[test]
fn recheck_dispatch_reserves_shared_funds() {
    let mut d = driver(base_state(), "10", 1000);
    d.step(&start(&strat(), "review-start")).unwrap();
    while matches!(d.dispatch_next(&strat()), SendOutcome::Sent { .. }) {}
    let sent_total = d
        .adapter
        .calls()
        .iter()
        .filter_map(|call| match call {
            Call::PlaceMaker { request } => {
                Some(request.draft.price.get() * request.draft.qty.get())
            }
            _ => None,
        })
        .fold(rust_decimal::Decimal::ZERO, |x, y| x + y);
    assert!(
        sent_total <= amt("10").get(),
        "cannot send {sent_total} quote of buys with free=10 and no settlement"
    );
}
#[test]
fn recheck_dispatch_rejection_feeds_core() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "review-start")).unwrap();
    d.adapter
        .arrange_submit(Ok(SubmitObservation::DefinitivelyRejected {
            reason: exchange_api::RejectReason::MakerWouldTake,
        }));
    d.dispatch_next(&strat());
    assert!(
        !d.state.strategies[&strat()]
            .runtime
            .rejected_intents
            .is_empty(),
        "definite rejection must update core, not remain a log entry"
    );
    assert!(d.funds.reservations.is_empty(), "明确拒绝才释放预占");
}

#[test]
fn invalid_acceptance_preserves_reservation_and_reports_failure() {
    let mut d = driver(base_state(), "10", 1000);
    d.step(&start(&strat(), "start-wrong-key")).unwrap();
    d.adapter.arrange_submit(Ok(SubmitObservation::Accepted {
        key: OrderKey::new(account(), instrument(), "another-order", None),
    }));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Failed {
            error: DriverError::IdentityMismatch,
            ..
        }
    ));
    assert_eq!(d.funds.occupied().unwrap(), amt("9.5"));
    assert_eq!(
        d.state.strategies[&strat()].runtime.cells[&gid("95")]
            .buy
            .as_ref()
            .unwrap()
            .key
            .client_order_id,
        "buy-95"
    );
    assert!(
        !d.send_log
            .iter()
            .any(|outcome| matches!(outcome, SendOutcome::Sent { .. }))
    );
}

#[test]
fn explicit_adapter_rejection_is_fed_back_and_releases_only_its_reservation() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "start-error-reject")).unwrap();
    accept_next(&mut d);
    d.adapter
        .arrange_submit(Err(exchange_api::AdapterError::InsufficientFunds));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Rejected { .. }
    ));
    assert_eq!(d.funds.occupied().unwrap(), amt("9.5"));
    assert_eq!(
        d.adapter_errors,
        vec![exchange_api::AdapterError::InsufficientFunds]
    );
    assert!(
        d.state.strategies[&strat()]
            .runtime
            .rejected_intents
            .contains_key(&gid("90"))
    );
}

#[test]
fn dispatch_cannot_attribute_another_strategy_queue_item() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "start-owner")).unwrap();
    d.step(&start(&other(), "start-other")).unwrap();
    let count = d.action_queue.len();
    assert!(matches!(
        d.dispatch_next(&other()),
        SendOutcome::NotSent {
            reason: WaitReason::Lifecycle,
            ..
        }
    ));
    assert_eq!(d.action_queue.len(), count);
    assert!(d.funds.reservations.is_empty());
    assert!(d.adapter.calls().is_empty());
    accept_next(&mut d);
    assert_eq!(d.funds.occupied().unwrap(), amt("9.5"));
}

// 第五轮独立复核回归。
#[test]
fn review_not_found_buy_is_still_queried() {
    let mut d = driver(base_state(), "10", 1000);
    d.step(&start(&strat(), "start-review-notfound")).unwrap();
    d.adapter
        .arrange_submit(Ok(SubmitObservation::OutcomeUnknown {
            attempt_id: AttemptId::new("buy-95"),
        }));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Unknown { .. }
    ));
    d.adapter
        .arrange_query(Ok(exchange_api::QueryObservation::NotFound));
    for _ in 0..3 {
        d.dispatch_next(&strat());
    }
    assert!(d.action_queue.iter().any(|q| matches!(&q.action, ExternalAction::QueryOrder { key, .. } if key.client_order_id == "buy-95")), "unknown buy must keep a query action after NotFound");
    assert_eq!(
        d.dispatch_next(&strat()),
        SendOutcome::Empty,
        "显式时间推进前不忙循环"
    );
    for at in [1001, 1002, 20_000] {
        d.advance_time(at);
        d.adapter
            .arrange_query(Ok(exchange_api::QueryObservation::NotFound));
        assert!(matches!(
            d.dispatch_next(&strat()),
            SendOutcome::Unknown { .. }
        ));
        assert_eq!(d.funds.occupied().unwrap(), amt("9.5"));
        assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
    }
    d.step(&control(
        "stop-during-query",
        &strat(),
        ControlCommand::Stop,
    ))
    .unwrap();
    d.action_queue
        .retain(|queued| matches!(queued.action, ExternalAction::QueryOrder { .. }));
    d.advance_time(20_001);
    d.adapter
        .arrange_query(Ok(exchange_api::QueryObservation::Found(Box::new(
            exchange_api::OrderSnapshot {
                original_qty: "0.1".parse().unwrap(),
                side: grid_core::model::order::OrderSide::Buy,
                price: "95".parse().unwrap(),
                key: OrderKey::new(
                    account(),
                    instrument(),
                    "buy-95",
                    Some("found-original".to_owned()),
                ),
                status: OrderStatus::Open,
                filled_qty: qty("0"),
                cumulative_quote: amt("0"),
            },
        ))));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Sent { .. }
    ));
    assert!(
        !d.action_queue
            .iter()
            .any(|queued| matches!(queued.action, ExternalAction::QueryOrder { .. }))
    );
    assert_eq!(
        d.funds.occupied().unwrap(),
        amt("9.5"),
        "Found本身不释放未结算预占"
    );
    assert_eq!(
        d.state.strategies[&strat()].runtime.cells[&gid("95")]
            .buy
            .as_ref()
            .unwrap()
            .key
            .exchange_order_id
            .as_deref(),
        Some("found-original")
    );
    let calls = d.adapter.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| matches!(call, Call::PlaceMaker { .. }))
            .count(),
        1
    );
    let queried: Vec<_> = calls
        .iter()
        .filter_map(|call| match call {
            Call::QueryOrder { key } => Some(key),
            _ => None,
        })
        .collect();
    assert_eq!(queried.len(), 5);
    assert!(queried.iter().all(|key| key.client_order_id == "buy-95"));
}

#[test]
fn review_full_fill_ids_are_scoped_by_order() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "start-review-fillid")).unwrap();
    let buy1 = accept_next(&mut d);
    let buy2 = accept_next(&mut d);
    accept_next(&mut d);
    d.buy_fill(
        &strat(),
        &trade(&buy1.1, "same-trade-id", buy1.2, buy1.3, "0"),
    )
    .unwrap();
    d.buy_fill(
        &strat(),
        &trade(&buy2.1, "same-trade-id", buy2.2, buy2.3, "0"),
    )
    .unwrap();
    d.assert_invariants();
    let cell = &d.state.strategies[&strat()].runtime.cells[&buy2.0.grid_id];
    assert!(
        cell.buy.is_none() && cell.round.is_some(),
        "a different order's complete fill must be installed in core even if trade ID repeats"
    );
}

#[test]
fn review_presend_funds_wait_can_resume() {
    let mut d = driver(base_state(), "5", 1000);
    d.step(&start(&strat(), "start-review-funds")).unwrap();
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::NotSent {
            reason: WaitReason::Funds,
            ..
        }
    ));
    // 资金等待不留在立即可执行队列，重复 dispatch 不触及 Adapter。
    while !matches!(d.dispatch_next(&strat()), SendOutcome::Empty) {}
    assert!(d.adapter.calls().is_empty());
    d.funds.free = amt("1000");
    d.step(&environment(
        "balance-recovered",
        EnvironmentChange::Balance,
    ))
    .unwrap();
    assert!(d.action_queue.iter().any(|q| matches!(&q.action, ExternalAction::PlaceMakerOrder { client_order_id, .. } if client_order_id == "buy-95")), "NotSent must retain or restore the original unsent intent");
    let accepted = accept_next(&mut d);
    assert_eq!(accepted.1, "buy-95");
    assert_eq!(accepted.2, qty("0.1"));
    assert_eq!(accepted.3, px("95"));
    assert_eq!(d.funds.occupied().unwrap(), amt("9.5"));
}

#[test]
fn funds_wait_past_action_age_requires_fresh_book_before_original_send() {
    let mut d = driver(base_state(), "5", 1000);
    d.step(&start(&strat(), "aged-funds-start")).unwrap();
    let original = d.action_queue.front().unwrap().action.clone();
    while !matches!(d.dispatch_next(&strat()), SendOutcome::Empty) {}
    d.advance_time(7000);
    d.funds.free = amt("1000");
    d.step(&environment(
        "aged-funds-balance",
        EnvironmentChange::Balance,
    ))
    .unwrap();
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::NotSent {
            reason: WaitReason::FreshBook,
            ..
        }
    ));
    d.action_queue
        .retain(|queued| !matches!(queued.action, ExternalAction::RefreshBalance { .. }));
    while !matches!(d.dispatch_next(&strat()), SendOutcome::Empty) {}
    assert!(d.adapter.calls().is_empty());
    d.step(&book("101", 1000, "stale-recovery-book")).unwrap();
    assert_eq!(
        d.dispatch_next(&strat()),
        SendOutcome::Empty,
        "旧盘口不能更新验证时间"
    );
    d.step(&book("101", 7000, "fresh-recovery-book")).unwrap();
    assert_eq!(d.action_queue.front().unwrap().action, original);
    let sent = accept_next(&mut d);
    assert_eq!(sent.1, "buy-95");
    assert_eq!(sent.2, qty("0.1"));
    assert_eq!(sent.3, px("95"));
}

#[test]
fn unknown_query_blocked_by_journal_retains_chain_without_busy_loop() {
    let mut d = driver(base_state(), "10", 1000);
    d.step(&start(&strat(), "blocked-query-start")).unwrap();
    d.adapter
        .arrange_submit(Ok(SubmitObservation::OutcomeUnknown {
            attempt_id: AttemptId::new("buy-95"),
        }));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Unknown { .. }
    ));
    d.action_queue
        .retain(|queued| matches!(queued.action, ExternalAction::QueryOrder { .. }));
    d.set_journal_failure(true);
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::UnknownRetained {
            reason: WaitReason::JournalFailure,
            ..
        }
    ));
    assert_eq!(
        d.dispatch_next(&strat()),
        SendOutcome::Empty,
        "账本屏障不造成即时重查循环"
    );
    d.set_journal_failure(false);
    d.advance_time(1001);
    d.adapter
        .arrange_query(Ok(exchange_api::QueryObservation::NotFound));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Unknown { .. }
    ));
    assert_eq!(d.funds.occupied().unwrap(), amt("9.5"));
}

#[test]
fn fresh_book_wakeup_rechecks_original_order_against_rules_and_maker_price() {
    for changed_rules in [false, true] {
        let mut d = driver(base_state(), "5", 1000);
        d.step(&start(&strat(), "book-revalidate-start")).unwrap();
        let original = d.action_queue.front().unwrap().action.clone();
        d.action_queue.truncate(1);
        assert!(matches!(
            d.dispatch_next(&strat()),
            SendOutcome::NotSent {
                reason: WaitReason::Funds,
                ..
            }
        ));
        d.advance_time(7000);
        d.funds.free = amt("1000");
        d.step(&environment(
            "book-revalidate-balance",
            EnvironmentChange::Balance,
        ))
        .unwrap();
        assert!(matches!(
            d.dispatch_next(&strat()),
            SendOutcome::NotSent {
                reason: WaitReason::FreshBook,
                ..
            }
        ));
        d.action_queue.clear();
        if changed_rules {
            let mut restricted = rules();
            restricted.max_qty = qty("0.05");
            d.step(&environment(
                "restricted-rule",
                EnvironmentChange::Rules(restricted),
            ))
            .unwrap();
        }
        d.step(&book(
            if changed_rules { "101" } else { "95" },
            7000,
            "book-revalidate-first",
        ))
        .unwrap();
        assert!(
            matches!(d.dispatch_next(&strat()), SendOutcome::NotSent { reason, .. }
            if reason == if changed_rules { WaitReason::Rules } else { WaitReason::FreshBook })
        );
        assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
        assert!(d.adapter.calls().is_empty());
        if changed_rules {
            d.step(&environment(
                "restored-rule",
                EnvironmentChange::Rules(rules()),
            ))
            .unwrap();
        }
        d.advance_time(7001);
        d.step(&book("101", 7001, "book-revalidate-next")).unwrap();
        assert_eq!(
            d.action_queue.front().unwrap().action,
            original,
            "不修改原价原量或换新ID"
        );
        assert_eq!(accept_next(&mut d).1, "buy-95");
    }
}

#[test]
fn recovery_query_without_local_attempt_survives_precheck_blocker() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "query-no-attempt-start")).unwrap();
    d.action_queue.clear();
    let key = OrderKey::new(account(), instrument(), "buy-95", None);
    d.enqueue(
        &strat(),
        ExternalAction::QueryOrder {
            action_key: ak("95", ActionKind::NewBuy),
            key: key.clone(),
        },
    );
    d.set_journal_failure(true);
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::UnknownRetained {
            reason: WaitReason::JournalFailure,
            ..
        }
    ));
    assert_eq!(d.dispatch_next(&strat()), SendOutcome::Empty);
    d.set_journal_failure(false);
    d.advance_time(1001);
    d.adapter
        .arrange_query(Ok(exchange_api::QueryObservation::NotFound));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::Unknown { .. }
    ));
    assert_eq!(d.adapter.calls(), vec![Call::QueryOrder { key }]);
}

#[test]
fn review_invalidated_queued_order_is_never_sent() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "start-review-invalidated"))
        .unwrap();
    d.step(&InputEvent::ManualCancel {
        event_id: ev("manual-cancel-95"),
        strategy: strat(),
        grid_id: gid("95"),
        has_asset: false,
        all_buys_canceled: false,
    })
    .unwrap();
    assert!(
        d.state.strategies[&strat()].runtime.cells[&gid("95")]
            .buy
            .is_none()
    );
    d.adapter.arrange_submit(Ok(SubmitObservation::Accepted {
        key: OrderKey::new(
            account(),
            instrument(),
            "buy-95",
            Some("exchange-95".into()),
        ),
    }));
    assert!(matches!(
        d.dispatch_next(&strat()),
        SendOutcome::NotSent {
            reason: WaitReason::Lifecycle,
            ..
        }
    ));
    assert!(
        d.adapter.calls().is_empty(),
        "cancelled/ineligible queued action must not reach Adapter"
    );
}

#[test]
fn funds_wait_does_not_revive_stopped_or_manually_cancelled_orders() {
    for stopped in [false, true] {
        let mut d = driver(base_state(), "5", 1000);
        d.step(&start(&strat(), "wait-invalidated-start")).unwrap();
        assert!(matches!(
            d.dispatch_next(&strat()),
            SendOutcome::NotSent {
                reason: WaitReason::Funds,
                ..
            }
        ));
        if stopped {
            d.step(&control("stop-wait", &strat(), ControlCommand::Stop))
                .unwrap();
            d.step(&control(
                "stop-complete",
                &strat(),
                ControlCommand::StopProgress {
                    all_orders_terminal: true,
                    no_unknown_requests: true,
                },
            ))
            .unwrap();
            d.step(&control("resume-wait", &strat(), ControlCommand::Resume))
                .unwrap();
        } else {
            d.step(&InputEvent::ManualCancel {
                event_id: ev("cancel-wait"),
                strategy: strat(),
                grid_id: gid("95"),
                has_asset: false,
                all_buys_canceled: false,
            })
            .unwrap();
        }
        d.funds.free = amt("1000");
        d.step(&environment(
            "wait-balance-recovered",
            EnvironmentChange::Balance,
        ))
        .unwrap();
        assert!(matches!(
            d.dispatch_next(&strat()),
            SendOutcome::NotSent {
                reason: WaitReason::Lifecycle,
                ..
            }
        ));
        assert!(d.adapter.calls().is_empty());
        assert!(d.funds.reservations.is_empty());
    }
}

#[test]
fn sell_fill_ids_are_scoped_by_order() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "sell-identity-start")).unwrap();
    let buy1 = accept_next(&mut d);
    let buy2 = accept_next(&mut d);
    accept_next(&mut d);
    for (buy, fill_id) in [(&buy1, "buy-first"), (&buy2, "buy-second")] {
        d.buy_fill(&strat(), &trade(&buy.1, fill_id, buy.2, buy.3, "0"))
            .unwrap();
    }
    let mut sell_orders = Vec::new();
    while !d.action_queue.is_empty() {
        let accepted = accept_next(&mut d);
        if accepted.0.action == ActionKind::SourceSell {
            sell_orders.push(accepted);
        }
    }
    assert_eq!(sell_orders.len(), 2);
    for sell in &sell_orders {
        let fill = trade(&sell.1, "same-sell-trade", sell.2, sell.3, "0.01");
        d.sell_fill(
            &strat(),
            &fill,
            "0".parse().unwrap(),
            "0.001".parse().unwrap(),
        )
        .unwrap();
        d.sell_fill(
            &strat(),
            &fill,
            "0".parse().unwrap(),
            "0.001".parse().unwrap(),
        )
        .unwrap();
        assert!(
            d.state.strategies[&strat()].runtime.cells[&sell.0.grid_id]
                .round
                .is_none()
        );
        d.assert_invariants();
    }
    assert_eq!(d.sold, qty("0.2").get());
    assert_eq!(d.quote_fees, amt("0.02").get());
}

#[test]
fn assembled_source_invariants_detect_core_quantity_divergence() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "invariant-start")).unwrap();
    let buy = accept_next(&mut d);
    d.buy_fill(
        &strat(),
        &trade(&buy.1, "invariant-fill", buy.2, buy.3, "0"),
    )
    .unwrap();
    d.assert_invariants();
    d.state
        .strategies
        .get_mut(&strat())
        .unwrap()
        .runtime
        .cells
        .get_mut(&buy.0.grid_id)
        .unwrap()
        .round
        .as_mut()
        .unwrap()
        .remaining_qty = qty("0.09");
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| d.assert_invariants())).is_err()
    );
}

#[test]
fn assembled_sell_completion_failure_preserves_committed_state_and_funds() {
    let mut d = driver(base_state(), "1000", 1000);
    d.step(&start(&strat(), "atomic-sell-start")).unwrap();
    let buy = accept_next(&mut d);
    accept_next(&mut d);
    accept_next(&mut d);
    d.buy_fill(&strat(), &trade(&buy.1, "atomic-buy", buy.2, buy.3, "0"))
        .unwrap();
    let sell = accept_next(&mut d);
    d.step(&observation(
        "separate-completion",
        Observation::FeeCompleted {
            run_id: sell.0.run_id.clone(),
            grid_id: sell.0.grid_id.clone(),
            round_id: sell.0.round_id.clone(),
            order_key: OrderKey::new(account(), instrument(), sell.1.clone(), None),
            slice_id: SliceId::new("different-slice"),
            qty: sell.2,
        },
    ))
    .unwrap();
    let state = d.state.clone();
    let funds = d.funds.clone();
    let queue = d.action_queue.clone();
    let events = d.events.clone();
    let seq = d.committed_seq;
    assert!(matches!(
        d.sell_fill(
            &strat(),
            &trade(&sell.1, "atomic-sell", sell.2, sell.3, "0.01"),
            "0".parse().unwrap(),
            "0.001".parse().unwrap()
        ),
        Err(DriverError::Core(_))
    ));
    assert_eq!(d.state, state, "后续完成观察失败不得安装先前终态");
    assert_eq!(d.funds, funds);
    assert_eq!(d.action_queue, queue);
    assert_eq!(d.events, events);
    assert_eq!(d.committed_seq, seq);
    assert_eq!(d.sold, qty("0").get());
    d.assert_invariants();
}
