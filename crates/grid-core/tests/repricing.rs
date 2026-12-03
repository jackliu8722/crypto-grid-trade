//! Task 7 行为测试：maker 价格、卖单超时追价、撤改状态机与竞态。
//!
//! 时间、价格、规则与新标识全部由测试驱动器显式注入；不 sleep、不连网络。

mod support;

use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{
    ActionKey, ActionKind, ActionOutcome, ControlCommand, DomainEventKind, EnvironmentChange,
    EventId, ExternalAction, InputEvent, Observation,
};
use grid_core::model::ids::{
    AttemptId, GridId, OrderKey, RoundId, RunId, SliceId, StrategyId, TimestampMillis,
};
use grid_core::model::market::{BookSnapshot, InstrumentRules};
use grid_core::model::order::{OrderSide, RepriceState, StatusObservation};
use grid_core::model::state::{AccountState, Lifecycle, OrderStatus, WaitReason};
use grid_core::strategy::{Transition, decide};
use support::*;

const PRICES: [&str; 7] = ["80", "85", "90", "95", "100", "105", "110"];

fn px(s: &str) -> Price {
    Price::new(dec(s)).unwrap()
}

fn qty(s: &str) -> BaseQty {
    BaseQty::new(dec(s)).unwrap()
}

fn amt(s: &str) -> QuoteAmount {
    QuoteAmount::new(dec(s)).unwrap()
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

fn rules(max_notional: &str) -> InstrumentRules {
    InstrumentRules {
        min_price: None,
        max_price: None,
        price_tick: px("0.01"),
        qty_step: qty("0.001"),
        min_qty: qty("0.001"),
        max_qty: qty("1000"),
        min_quote_amount: amt("1"),
        max_quote_amount: amt(max_notional),
    }
}

fn start() -> InputEvent {
    InputEvent::Start {
        rules: test_rules(),
        grid_quote_amount: "9.5".parse().unwrap(),
        event_id: ev("ev-start"),
        strategy: strat(),
        run_id: run(),
        instrument: instrument("BTC"),
        prices: prices(),
        initial_buy_levels: 3,
        buy_points: vec![
            grid_core::model::event::BuyPoint {
                price: px("95"),
                qty: qty("0.1"),
                client_order_id: "buy-95".to_owned(),
            },
            grid_core::model::event::BuyPoint {
                price: px("90"),
                qty: qty("0.1"),
                client_order_id: "buy-90".to_owned(),
            },
            grid_core::model::event::BuyPoint {
                price: px("85"),
                qty: qty("0.1"),
                client_order_id: "buy-85".to_owned(),
            },
        ],
    }
}

fn base() -> AccountState {
    empty_state()
}

fn apply(state: &AccountState, input: &InputEvent) -> Transition {
    decide(state, input, TimestampMillis(1000)).unwrap()
}

fn apply_at(state: &AccountState, input: &InputEvent, at: u64) -> Transition {
    decide(state, input, TimestampMillis(at)).unwrap()
}

fn started() -> AccountState {
    apply(&base(), &start()).next
}

fn obs(client: &str, status: OrderStatus, cum: Option<&str>) -> StatusObservation {
    StatusObservation {
        key: order_key(client),
        status,
        cumulative_qty: cum.map(qty),
        action_key: ak("95", ActionKind::NewBuy),
    }
}

fn filled(eid: &str) -> InputEvent {
    InputEvent::Observation {
        event_id: ev(eid),
        strategy: strat(),
        observation: Observation::Order(obs("buy-95", OrderStatus::Filled, Some("0.1"))),
    }
}

fn book(ask: &str, at: u64, eid: &str) -> InputEvent {
    InputEvent::Environment {
        event_id: ev(eid),
        strategy: strat(),
        change: EnvironmentChange::Book(BookSnapshot {
            instrument: instrument("BTC"),
            best_bid: px("90"),
            best_ask: px(ask),
            received_at: TimestampMillis(at),
        }),
    }
}

fn rules_input(max_notional: &str, eid: &str) -> InputEvent {
    InputEvent::Environment {
        event_id: ev(eid),
        strategy: strat(),
        change: EnvironmentChange::Rules(rules(max_notional)),
    }
}

fn time(at: u64) -> InputEvent {
    InputEvent::Environment {
        event_id: ev(&format!("time-{at}")),
        strategy: strat(),
        change: EnvironmentChange::Time(TimestampMillis(at)),
    }
}

fn sell_listed(price: &str, at: u64, generation: u32, client: &str) -> InputEvent {
    InputEvent::Observation {
        event_id: ev(&format!("listed-{at}-{generation}")),
        strategy: strat(),
        observation: Observation::SellListed {
            grid_id: gid("95"),
            round_id: rid("r-1"),
            target_price: px("100"),
            listed_price: px(price),
            qty: qty("0.1"),
            listed_at_ms: at,
            wait_ms: 60_000,
            generation,
            client_order_id: client.to_owned(),
            attempt_id: AttemptId::new(client),
            order_key: OrderKey::new(account(), instrument("BTC"), client, None),
        },
    }
}

fn cancel(eid: &str, terminal: bool, filled_qty: &str, fees: bool) -> InputEvent {
    InputEvent::Observation {
        event_id: ev(eid),
        strategy: strat(),
        observation: Observation::CancelOutcome {
            order_key: order_key("sell-5-run-1-95-1"),
            grid_id: gid("95"),
            round_id: rid("r-1"),
            terminal,
            final_filled_qty: qty(filled_qty),
            fees_complete: fees,
        },
    }
}

fn fee_completed(eid: &str) -> InputEvent {
    InputEvent::Observation {
        event_id: ev(eid),
        strategy: strat(),
        observation: Observation::FeeCompleted {
            run_id: run(),
            grid_id: gid("95"),
            round_id: rid("r-1"),
            order_key: order_key("sell-5-run-1-95-1"),
            slice_id: SliceId::new("original-sell-fill"),
            qty: qty("0.04"),
        },
    }
}

fn action_result(eid: &str, outcome: ActionOutcome) -> InputEvent {
    InputEvent::Control {
        event_id: ev(eid),
        strategy: strat(),
        command: ControlCommand::ActionResult {
            order_key: order_key("sell-5-run-1-95-1"),
            action_key: ak("95", ActionKind::ReplaceSell),
            outcome,
        },
    }
}

/// 测试驱动器显式构造非 Running 生命周期，保留 reprice/拒单上下文以验证守卫本身。
/// 不调用 ControlCommand::Stop，因为停止会按需求使待卖意图失效。
fn not_running(mut s: AccountState, lifecycle: Lifecycle) -> AccountState {
    s.strategies.get_mut(&strat()).unwrap().lifecycle = lifecycle;
    s
}

fn sell_prices(t: &Transition) -> Vec<String> {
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

fn all_maker_only(t: &Transition) -> bool {
    t.actions.iter().all(|a| match a {
        ExternalAction::PlaceMakerOrder { maker_only, .. } => *maker_only,
        _ => true,
    })
}

fn with_context(price: &str, ask: &str, at: u64) -> AccountState {
    let s = started();
    let s = apply(&s, &rules_input("100000", "r1")).next;
    let s = apply_at(&s, &book(ask, at, "b1"), at).next;
    // 完全买入建立 CellRound，使完全成交可转整轮结算。
    let s = apply_at(&s, &filled("f0"), at).next;
    apply_at(&s, &sell_listed(price, at, 0, "sell-5-run-1-95-1"), at).next
}

// ---------------------------------------------------------------- 价格与 maker

#[test]
fn initial_sell_price_is_max_of_target_and_fresh_ask() {
    // 无盘口/规则时保持网格目标卖价 100。
    let plain = apply(&started(), &filled("f1"));
    assert_eq!(sell_prices(&plain), vec!["100"]);

    // 注入规则与卖一 101 后，初次挂单价为 max(100, 101) = 101。
    let s = apply(&started(), &rules_input("100000", "r1")).next;
    let s = apply_at(&s, &book("101", 1000, "b1"), 1000).next;
    let t = apply_at(&s, &filled("f2"), 1000);
    assert_eq!(sell_prices(&t), vec!["101"]);
    assert!(all_maker_only(&t));
}

#[test]
fn buy_orders_always_use_grid_price_and_are_maker_only() {
    let t = apply(&base(), &start());
    let buys: Vec<String> = t
        .actions
        .iter()
        .filter_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                price,
                ..
            } => Some(price.get().to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(buys, vec!["95", "90", "85"]);
    assert!(all_maker_only(&t));
    // 盘口远高于网格价也不改买单价格。
    let s = apply(&t.next, &rules_input("100000", "r1")).next;
    let t2 = apply_at(&s, &book("200", 1000, "b1"), 1000);
    assert!(
        t2.actions
            .iter()
            .all(|a| !matches!(a, ExternalAction::PlaceMakerOrder { .. }))
    );
}

// ---------------------------------------------------------------- 计时与超时

#[test]
fn no_reprice_before_wait_elapsed() {
    let s = with_context("101", "101", 0);
    let t = apply_at(&s, &time(30_000), 30_000);
    assert_eq!(cancel_count(&t), 0, "60 秒前不追价");
    assert!(sell_prices(&t).is_empty());
}

#[test]
fn replacement_is_blocked_when_not_running() {
    // (a) CancelOutcome 在 Stopping 下仍如实核实为 ReadyToReplace，但不输出替换单。
    let base = with_context("101", "101", 0);
    let s = apply_at(&base, &book("100.5", 60_000, "b2"), 60_000).next;
    let s = apply_at(&s, &time(60_000), 60_000).next;
    let s = not_running(s, Lifecycle::Stopping);
    let t = apply(&s, &cancel("c1", true, "0.04", true));
    assert!(sell_prices(&t).is_empty(), "Stopping 不挂替换单");
    let ctx = t
        .next
        .strategies
        .get(&strat())
        .unwrap()
        .runtime
        .reprice
        .get(&gid("95"))
        .unwrap();
    assert_eq!(
        ctx.state,
        RepriceState::ReadyToReplace,
        "状态如实核实，只是不输出动作"
    );

    // (b) 已是 ReadyToReplace 后，Book 与 FeeCompleted 也不放行替换。
    let t2 = apply_at(&t.next, &book("100.2", 61_000, "b3"), 61_000);
    assert!(sell_prices(&t2).is_empty());
    let t3 = apply(&t2.next, &fee_completed("fee1"));
    assert!(sell_prices(&t3).is_empty());

    // (c) 费用补齐从 TerminalConfirmed 转 ReadyToReplace 时同样被拦。
    let s = apply_at(&base, &book("100.5", 60_000, "b4"), 60_000).next;
    let s = apply_at(&s, &time(60_000), 60_000).next;
    let s = apply(&s, &cancel("c2", true, "0.04", false)).next;
    let s = not_running(s, Lifecycle::Stopping);
    let t4 = apply(&s, &fee_completed("fee2"));
    assert!(sell_prices(&t4).is_empty());
}

#[test]
fn retry_rejected_is_blocked_when_not_running() {
    // 卖单 maker 拒单后停止：新鲜盘口不重试。
    let s = with_context("101", "101", 0);
    let s = apply(
        &s,
        &action_result("rej1", ActionOutcome::DefinitivelyRejected),
    )
    .next;
    let s = not_running(s, Lifecycle::Stopping);
    let t = apply_at(&s, &book("100.5", 2000, "b2"), 2000);
    assert!(sell_prices(&t).is_empty(), "Stopping 不重挂被拒卖单");

    // 买单 maker 拒单（无 reprice 上下文）后停止：新鲜盘口不重挂。
    let s = started();
    let buy_result = InputEvent::Control {
        event_id: ev("rej2"),
        strategy: strat(),
        command: ControlCommand::ActionResult {
            action_key: ak("95", ActionKind::NewBuy),
            outcome: ActionOutcome::DefinitivelyRejected,
            order_key: order_key("buy-95"),
        },
    };
    let s = apply(&s, &buy_result).next;
    assert!(
        !s.strategies
            .get(&strat())
            .unwrap()
            .runtime
            .rejected_intents
            .is_empty(),
        "初始买单拒单意图已登记，守卫测试才有意义"
    );
    let s = not_running(s, Lifecycle::Stopping);
    let t = apply_at(&s, &book("100.5", 2000, "b3"), 2000);
    assert!(
        t.actions
            .iter()
            .all(|a| !matches!(a, ExternalAction::PlaceMakerOrder { .. })),
        "Stopping 不重挂被拒买单"
    );

    // 对照：Running 下新鲜盘口仍按原价重试。
    let s = with_context("101", "101", 0);
    let s = apply(
        &s,
        &action_result("rej3", ActionOutcome::DefinitivelyRejected),
    )
    .next;
    let t = apply_at(&s, &book("100.5", 2000, "b4"), 2000);
    assert_eq!(sell_prices(&t), vec!["101"]);
}

#[test]
fn timer_does_not_reprice_when_not_running() {
    // 停止中：计时器满 60 秒且有更低合法候选，也不撤改。
    let s = not_running(with_context("101", "101", 0), Lifecycle::Stopping);
    let s = apply_at(&s, &book("100.5", 60_000, "b2"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    assert_eq!(cancel_count(&t), 0, "Stopping 不因追价计时器新增订单");
    assert!(sell_prices(&t).is_empty());
    assert!(!t.events.iter().any(|e| matches!(
        e.kind,
        DomainEventKind::RepriceRequested | DomainEventKind::CancelPrepared
    )));

    // 已停止：测试驱动器显式构造 Stopped 状态。
    let s = not_running(with_context("101", "101", 0), Lifecycle::Stopped);
    let s = apply_at(&s, &book("100.5", 60_000, "b3"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    assert_eq!(cancel_count(&t), 0, "Stopped 不因追价计时器新增订单");
    assert!(!t.events.iter().any(|e| matches!(
        e.kind,
        DomainEventKind::RepriceRequested | DomainEventKind::CancelPrepared
    )));

    // 对照：Running 下同样的输入仍按规则触发撤单。
    let s = with_context("101", "101", 0);
    let s = apply_at(&s, &book("100.5", 60_000, "b4"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    assert_eq!(cancel_count(&t), 1, "Running 仍允许超时追价");
}

#[test]
fn timeout_with_lower_ask_requests_cancel_then_replaces() {
    let s = with_context("101", "101", 0);
    let s = apply_at(&s, &book("100.5", 60_000, "b2"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    assert_eq!(cancel_count(&t), 1, "候选 100.5 低于挂价 101，先撤旧单");
    assert!(
        t.events
            .iter()
            .any(|e| e.kind == DomainEventKind::RepriceRequested)
    );
    assert!(
        t.events
            .iter()
            .any(|e| e.kind == DomainEventKind::CancelPrepared)
    );
    // 撤单未知/费用未齐/旧单仍活动时都不替换。
    let blocked = apply_at(&t.next, &time(61_000), 61_000);
    assert!(
        sell_prices(&blocked).is_empty(),
        "ReplaceSell 前必须终结确认"
    );

    let done = apply(&t.next, &cancel("c1", true, "0", true));
    assert_eq!(sell_prices(&done), vec!["100.5"], "剩余数量重新估量后改挂");
    assert!(all_maker_only(&done));
}

#[test]
fn candidate_never_below_target_price() {
    let s = with_context("100.5", "100.5", 60_000);
    let s = apply_at(&s, &book("99.8", 120_000, "b2"), 120_000).next;
    let t = apply_at(&s, &time(120_000), 120_000);
    assert_eq!(cancel_count(&t), 1);
    let done = apply(&t.next, &cancel("c1", true, "0", true));
    assert_eq!(
        sell_prices(&done),
        vec!["100"],
        "卖一 99.8 时最低挂目标价 100"
    );
}

#[test]
fn ask_equal_or_higher_than_listed_keeps_order() {
    for ask in ["101", "105"] {
        let s = with_context("101", "101", 0);
        let s = apply_at(&s, &book(ask, 60_000, "b2"), 60_000).next;
        let t = apply_at(&s, &time(60_000), 60_000);
        assert_eq!(cancel_count(&t), 0, "卖一 {ask} 不低于挂价，不撤改");
        assert!(sell_prices(&t).is_empty());
    }
}

#[test]
fn partial_fill_does_not_reset_timer() {
    let s = with_context("101", "101", 0);
    let s = apply(
        &s,
        &InputEvent::Observation {
            event_id: ev("partial"),
            strategy: strat(),
            observation: Observation::Order(StatusObservation {
                key: OrderKey::new(account(), instrument("BTC"), "sell-5-run-1-95-1", None),
                status: OrderStatus::PartiallyFilled,
                cumulative_qty: Some(qty("0.04")),
                action_key: ak("95", ActionKind::SourceSell),
            }),
        },
    )
    .next;
    // 计时仍从 0 开始：30 秒不追；卖一降到 100.5 后满 60 秒触发撤单。
    assert_eq!(cancel_count(&apply_at(&s, &time(30_000), 30_000)), 0);
    let s = apply_at(&s, &book("100.5", 60_000, "b2"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    assert_eq!(cancel_count(&t), 1, "部分成交不重置计时");
}

#[test]
fn replacement_listing_resets_timer() {
    let s = with_context("101", "101", 0);
    let s = apply_at(&s, &book("100.5", 60_000, "b2"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    let replacement = apply(&t.next, &cancel("c1", true, "0", true));
    let s = replacement.next;
    let client = s.strategies[&strat()].runtime.reprice[&gid("95")]
        .client_order_id
        .clone();
    // 新代次确认挂出时间 60_000 后重新计时。
    let s = apply_at(&s, &sell_listed("100.5", 60_000, 1, &client), 60_000).next;
    let s = apply_at(&s, &book("100.2", 90_000, "b3"), 90_000).next;
    assert_eq!(cancel_count(&apply_at(&s, &time(90_000), 90_000)), 0);
    let t2 = apply_at(&s, &time(120_000), 120_000);
    assert_eq!(cancel_count(&t2), 1, "满 60 秒后才再次追价");
}

// ---------------------------------------------------------------- 状态机闸门

#[test]
fn unknown_cancel_blocks_replacement_and_only_queries() {
    let s = with_context("101", "101", 0);
    let s = apply_at(&s, &book("100.5", 60_000, "b2"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    // 响应丢失：状态未知，禁止替换，只查询旧单。
    let unknown = apply(&t.next, &cancel("c1", false, "0", false));
    assert!(sell_prices(&unknown).is_empty());
    assert!(query_count(&unknown) > 0);
    // 后续盘口/时间也不放行替换。
    let later = apply_at(&unknown.next, &book("100.2", 61_000, "b3"), 61_000);
    assert!(sell_prices(&later).is_empty());
    assert!(all_maker_only(&later));
}

#[test]
fn missing_fees_block_replacement_until_completed() {
    let s = with_context("101", "101", 0);
    let s = apply_at(&s, &book("100.5", 60_000, "b2"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    let no_fees = apply(&t.next, &cancel("c1", true, "0.04", false));
    assert!(sell_prices(&no_fees).is_empty(), "费用缺失不替换");
    let with_fees = apply(&no_fees.next, &fee_completed("fee1"));
    assert_eq!(sell_prices(&with_fees), vec!["100.5"]);
}

#[test]
fn full_fill_closes_round_without_replacement() {
    let s = with_context("101", "101", 0);
    let s = apply_at(&s, &book("100.5", 60_000, "b2"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    let done = apply(&t.next, &cancel("c1", true, "0.1", true));
    assert!(sell_prices(&done).is_empty(), "完全成交不再挂替换单");
    assert!(
        !done
            .events
            .iter()
            .any(|e| e.kind == DomainEventKind::RoundClosed),
        "成交终结不代表结算完成"
    );
    let done = apply(
        &done.next,
        &InputEvent::Observation {
            event_id: ev("full-fee"),
            strategy: strat(),
            observation: Observation::FeeCompleted {
                run_id: run(),
                grid_id: gid("95"),
                round_id: rid("r-1"),
                order_key: order_key("sell-5-run-1-95-1"),
                slice_id: SliceId::new("full-sell-fill"),
                qty: qty("0.1"),
            },
        },
    );
    assert!(
        !done
            .events
            .iter()
            .any(|e| e.kind == DomainEventKind::RoundClosed),
        "费用齐全仍须等待对应份额结算"
    );
    let done = apply(
        &done.next,
        &InputEvent::Observation {
            event_id: ev("full-settle"),
            strategy: strat(),
            observation: Observation::SettlementCompleted {
                run_id: run(),
                grid_id: gid("95"),
                round_id: rid("r-1"),
                order_key: order_key("sell-5-run-1-95-1"),
                slice_id: SliceId::new("full-sell-fill"),
                qty: qty("0.1"),
            },
        },
    );
    assert!(
        done.events
            .iter()
            .any(|e| e.kind == DomainEventKind::RoundClosed)
    );
}

// ---------------------------------------------------------------- maker 拒单与未知结果

#[test]
fn duplicate_or_stale_sell_listed_does_not_erase_maker_rejection() {
    let s = with_context("101", "101", 0);
    let rejected = apply(
        &s,
        &action_result("rej1", ActionOutcome::DefinitivelyRejected),
    )
    .next;
    // 同代次的重复/迟到挂单确认（不同 event_id）不得覆盖上下文、抹除拒单重试意图。
    let stale = apply(&rejected, &sell_listed("101", 1, 0, "sell-5-run-1-95-1")).next;
    let fresh = apply_at(&stale, &book("100.5", 2000, "b2"), 2000);
    assert_eq!(
        sell_prices(&fresh),
        vec!["101"],
        "拒单重试意图仍生效，按原价重挂"
    );
    assert!(all_maker_only(&fresh));
}

#[test]
fn maker_rejection_waits_fresh_book_then_retries_original_price() {
    let s = with_context("101", "101", 0);
    let rejected = apply(
        &s,
        &action_result("rej1", ActionOutcome::DefinitivelyRejected),
    );
    assert!(
        sell_prices(&rejected).is_empty(),
        "明确拒单后等待，不立即重挂"
    );
    assert!(
        rejected
            .events
            .iter()
            .any(|e| e.kind == DomainEventKind::MakerRejected)
    );
    let stale = apply_at(&rejected.next, &book("100.5", 500, "b2"), 500);
    assert!(sell_prices(&stale).is_empty(), "旧盘口不放行重试");
    let fresh = apply_at(&stale.next, &book("100.5", 2000, "b3"), 2000);
    assert_eq!(sell_prices(&fresh), vec!["101"], "按原价重试，不改价");
    assert!(all_maker_only(&fresh), "不退化为 taker");
}

#[test]
fn unknown_submission_keeps_old_attempt_and_isolates_not_found() {
    let s = with_context("101", "101", 0);
    let unknown = apply(&s, &action_result("u1", ActionOutcome::SentUnknown));
    assert!(sell_prices(&unknown).is_empty(), "结果未知不创建新 ID 重发");
    assert!(query_count(&unknown) > 0, "保留旧 AttemptId 查询");
    let not_found = apply(
        &unknown.next,
        &action_result("u2", ActionOutcome::StillNotFound),
    );
    assert!(sell_prices(&not_found).is_empty(), "持续 NotFound 保持隔离");
    assert!(query_count(&not_found) > 0);
}

// ---------------------------------------------------------------- 竞态与动态规则

#[test]
fn cancel_race_uses_only_verified_remaining_quantity() {
    let s = with_context("101", "101", 0);
    let s = apply_at(&s, &book("100.5", 60_000, "b2"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    // 撤单期间又成交 0.04，剩余只按核实后的 0.06 挂单。
    let done = apply(&t.next, &cancel("c1", true, "0.04", true));
    let replacement = done.actions.iter().find(|a| {
        matches!(
            a,
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Sell,
                ..
            }
        )
    });
    let q = match replacement {
        Some(ExternalAction::PlaceMakerOrder { qty, .. }) => qty.get().to_string(),
        _ => panic!("expected a replacement sell"),
    };
    assert_eq!(q, "0.06");
    assert!(all_maker_only(&done));
}

#[test]
fn late_fill_after_cancel_is_recorded_once_without_recomputing() {
    let s = with_context("101", "101", 0);
    let s = apply_at(&s, &book("100.5", 60_000, "b2"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    let done = apply(&t.next, &cancel("c1", true, "0.04", true));
    assert_eq!(sell_prices(&done), vec!["100.5"]);

    // 最终累计已包含这笔迟到明细：只补明细，不把同一成交再次累加。
    let late = InputEvent::Observation {
        event_id: ev("late-fill"),
        strategy: strat(),
        observation: Observation::Fill(fill("sell-5-run-1-95-1", "fill-1", "0.01", "1", "0")),
    };
    let t2 = apply(&done.next, &late);
    assert!(sell_prices(&t2).is_empty());
    let t3 = apply(&t2.next, &late);
    assert!(sell_prices(&t3).is_empty());
    let ctx = t3
        .next
        .strategies
        .get(&strat())
        .unwrap()
        .runtime
        .reprice
        .get(&gid("95"))
        .unwrap();
    assert_eq!(ctx.confirmed_filled_qty, qty("0.04"));
}

#[test]
fn dynamic_rules_block_reprice_without_changing_price() {
    // max_quote_amount 很小，候选 100.5 * 0.1 = 10.05 超出上限。
    let s = apply(&started(), &rules_input("5", "r1")).next;
    let s = apply_at(&s, &book("101", 0, "b1"), 0).next;
    let s = apply_at(&s, &filled("dynamic-fill"), 0).next;
    let s = apply_at(&s, &sell_listed("101", 0, 0, "sell-5-run-1-95-1"), 0).next;
    let s = apply_at(&s, &book("100.5", 60_000, "b2"), 60_000).next;
    let t = apply_at(&s, &time(60_000), 60_000);
    assert_eq!(cancel_count(&t), 0, "动态规则不满足则不撤改");
    assert!(sell_prices(&t).is_empty(), "不私改传入价格");
    assert!(
        t.events
            .iter()
            .any(|e| e.kind == DomainEventKind::Waiting(WaitReason::Rules))
    );
}

#[test]
fn every_external_order_is_maker_only() {
    let mut s = started();
    let mut all = Vec::new();
    for (i, input) in [
        rules_input("100000", "r1"),
        book("101", 1000, "b1"),
        filled("f1"),
        sell_listed("101", 1000, 0, "sell-5-run-1-95-1"),
        book("100.5", 61_000, "b2"),
        time(61_000),
        cancel("c1", true, "0", true),
    ]
    .into_iter()
    .enumerate()
    {
        let at = if i >= 4 { 61_000 } else { 1000 };
        let t = apply_at(&s, &input, at);
        all.extend(
            t.actions
                .iter()
                .filter(|a| matches!(a, ExternalAction::PlaceMakerOrder { .. }))
                .cloned(),
        );
        s = t.next;
    }
    assert!(!all.is_empty());
    assert!(all.iter().all(|a| matches!(
        a,
        ExternalAction::PlaceMakerOrder {
            maker_only: true,
            ..
        }
    )));
    // 不存在任何非 maker 的下单动作变体。
    assert!(
        all.iter()
            .all(|a| matches!(a, ExternalAction::PlaceMakerOrder { .. }))
    );
}

// 第四轮独立复核回归。
#[test]
fn recheck_sell_retry_unknown_queries_latest_id() {
    let s = with_context("101", "101", 0);
    let rej = apply(
        &s,
        &action_result("review-rejected", ActionOutcome::DefinitivelyRejected),
    );
    let retry = apply_at(&rej.next, &book("100.5", 2000, "review-new-book"), 2000);
    let cid = retry
        .actions
        .iter()
        .find_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Sell,
                client_order_id,
                ..
            } => Some(client_order_id.clone()),
            _ => None,
        })
        .unwrap();
    let mut unknown_event = action_result("review-unknown", ActionOutcome::SentUnknown);
    if let InputEvent::Control {
        command: ControlCommand::ActionResult { order_key: key, .. },
        ..
    } = &mut unknown_event
    {
        *key = order_key(&cid);
    }
    let unknown = apply_at(&retry.next, &unknown_event, 2000);
    let queried = unknown
        .actions
        .iter()
        .find_map(|a| match a {
            ExternalAction::QueryOrder { key, .. } => Some(key.client_order_id.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        queried, cid,
        "unknown retry must query the new request, not definitively rejected previous id"
    );
}
#[test]
fn recheck_sell_status_and_fill_must_not_double_count() {
    let s = with_context("101", "101", 0);
    let status = InputEvent::Observation {
        event_id: ev("review-partial"),
        strategy: strat(),
        observation: Observation::Order(obs(
            "sell-5-run-1-95-1",
            OrderStatus::PartiallyFilled,
            Some("0.04"),
        )),
    };
    let t1 = apply(&s, &status);
    let fill_input = InputEvent::Observation {
        event_id: ev("review-fill"),
        strategy: strat(),
        observation: Observation::Fill(fill(
            "sell-5-run-1-95-1",
            "review-trade",
            "0.04",
            "4.04",
            "0",
        )),
    };
    let t2 = apply(&t1.next, &fill_input);
    assert_eq!(
        t2.next.strategies[&strat()].runtime.reprice[&gid("95")].confirmed_filled_qty,
        qty("0.04"),
        "same sell trade must not be added twice"
    );
}
