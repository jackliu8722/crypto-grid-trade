//! Task 6 行为测试：纯状态转换、买卖闭环、去重与最低数量维护。
//!
//! 时间及新标识由测试驱动器显式注入；断言外部可观察的动作与状态不变量，
//! 不复制被测求解函数。

mod support;

use grid_core::model::CoreError;
use grid_core::model::amount::{BaseQty, Price};
use grid_core::model::event::{
    ActionKey, ActionKind, ActionOutcome, BuyPoint, ControlCommand, DomainEventKind,
    EnvironmentChange, EventId, ExternalAction, InputEvent, Observation,
};
use grid_core::model::ids::{
    GridId, OrderKey, RoundId, RunId, SliceId, StrategyId, TimestampMillis,
};
use grid_core::model::market::{BookSnapshot, InstrumentRules};
use grid_core::model::order::{OrderSide, StatusObservation};
use grid_core::model::state::{AccountState, OrderStatus, WaitReason};
use grid_core::strategy::{Transition, decide};
use rust_decimal::Decimal;
use support::*;

const PRICES: [&str; 9] = [
    "920", "930", "940", "950", "960", "970", "980", "990", "1000",
];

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

fn ak(g: &str, r: &str, action: ActionKind) -> ActionKey {
    ActionKey {
        run_id: run(),
        grid_id: gid(g),
        round_id: rid(r),
        action,
    }
}

fn obs(
    client: &str,
    g: &str,
    r: &str,
    status: OrderStatus,
    cum: Option<&str>,
) -> StatusObservation {
    StatusObservation {
        key: order_key(client),
        status,
        cumulative_qty: cum.map(qty),
        action_key: ak(g, r, ActionKind::NewBuy),
    }
}

fn prices() -> Vec<Price> {
    PRICES.iter().map(|p| px(p)).collect()
}

fn start(points: &[(&str, &str)], levels: u32) -> InputEvent {
    InputEvent::Start {
        rules: test_rules(),
        grid_quote_amount: "99".parse().unwrap(),
        event_id: ev("ev-start"),
        strategy: strat(),
        run_id: run(),
        instrument: instrument("BTC"),
        prices: prices(),
        initial_buy_levels: levels,
        buy_points: points
            .iter()
            .map(|(p, c)| BuyPoint {
                price: px(p),
                qty: qty("0.1"),
                client_order_id: (*c).to_string(),
            })
            .collect(),
    }
}

fn base() -> AccountState {
    empty_state()
}

fn apply(state: &AccountState, input: &InputEvent) -> Transition {
    decide(state, input, TimestampMillis(1000)).unwrap()
}

fn started(points: &[(&str, &str)], levels: u32) -> AccountState {
    apply(&base(), &start(points, levels)).next
}

fn buy_prices(t: &Transition) -> Vec<String> {
    t.actions
        .iter()
        .filter_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                price,
                ..
            } => Some(price.get().to_string()),
            _ => None,
        })
        .collect()
}

fn sell_prices(t: &Transition) -> Vec<String> {
    t.actions
        .iter()
        .filter_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Sell,
                price,
                ..
            } => Some(price.get().to_string()),
            _ => None,
        })
        .collect()
}

fn order_obs(
    eid: &str,
    client: &str,
    g: &str,
    status: OrderStatus,
    cum: Option<&str>,
) -> InputEvent {
    InputEvent::Observation {
        event_id: ev(eid),
        strategy: strat(),
        observation: Observation::Order(obs(client, g, "r-1", status, cum)),
    }
}

fn filled(eid: &str, client: &str, g: &str) -> InputEvent {
    order_obs(eid, client, g, OrderStatus::Filled, Some("0.1"))
}

fn manual_cancel(eid: &str, g: &str, all: bool) -> InputEvent {
    InputEvent::ManualCancel {
        event_id: ev(eid),
        strategy: strat(),
        grid_id: gid(g),
        has_asset: false,
        all_buys_canceled: all,
    }
}

fn sell_identity(state: &AccountState, g: &str) -> (RoundId, OrderKey, BaseQty) {
    let round = state.strategies[&strat()].runtime.cells[&gid(g)]
        .round
        .as_ref()
        .unwrap();
    (
        round.round_id.clone(),
        round.sell_key.clone().unwrap(),
        round.batch_qty,
    )
}

fn terminal(state: &AccountState, g: &str, eid: &str) -> InputEvent {
    let (round_id, order_key, final_filled_qty) = sell_identity(state, g);
    InputEvent::Observation {
        event_id: ev(eid),
        strategy: strat(),
        observation: Observation::SellTerminal {
            run_id: run(),
            grid_id: gid(g),
            round_id,
            order_key,
            final_filled_qty,
            residual: qty("0"),
        },
    }
}

fn fee_completed(state: &AccountState, g: &str, eid: &str) -> InputEvent {
    let (round_id, order_key, qty) = sell_identity(state, g);
    InputEvent::Observation {
        event_id: ev(eid),
        strategy: strat(),
        observation: Observation::FeeCompleted {
            run_id: run(),
            grid_id: gid(g),
            round_id,
            order_key,
            slice_id: SliceId::new(format!("sell-fill-{g}")),
            qty,
        },
    }
}

fn settlement_completed(state: &AccountState, g: &str, eid: &str) -> InputEvent {
    let (round_id, order_key, qty) = sell_identity(state, g);
    InputEvent::Observation {
        event_id: ev(eid),
        strategy: strat(),
        observation: Observation::SettlementCompleted {
            run_id: run(),
            grid_id: gid(g),
            round_id,
            order_key,
            slice_id: SliceId::new(format!("sell-fill-{g}")),
            qty,
        },
    }
}

fn close_round(state: &AccountState, g: &str, eid: &str) -> Transition {
    let terminal = apply(state, &terminal(state, g, eid));
    assert!(
        buy_prices(&terminal).is_empty(),
        "终态本身不证明费用和结算完成"
    );
    let fee = apply(
        &terminal.next,
        &fee_completed(state, g, &format!("{eid}-fee")),
    );
    assert!(buy_prices(&fee).is_empty(), "费用齐全仍须等待对应份额结算");
    apply(
        &fee.next,
        &settlement_completed(state, g, &format!("{eid}-settle")),
    )
}

fn control(eid: &str, command: ControlCommand) -> InputEvent {
    InputEvent::Control {
        event_id: ev(eid),
        strategy: strat(),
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

// ---------------------------------------------------------------- 启动与身份

#[test]
fn start_creates_three_buys_and_no_sell() {
    let t = apply(
        &base(),
        &start(
            &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
            3,
        ),
    );
    assert_eq!(buy_prices(&t).len(), 3, "quote-only start places only buys");
    assert!(sell_prices(&t).is_empty(), "no sell without a filled batch");
    assert_eq!(t.next.strategies.len(), 1);
    assert!(
        t.events.iter().all(|e| {
            e.run_id == run()
                && !e.grid_id.as_str().is_empty()
                && !e.round_id.as_str().is_empty()
                && e.action_key.run_id == run()
        }),
        "events carry run/grid/round/action key"
    );
}

// ---------------------------------------------------------------- 闭环

#[test]
fn filled_observation_rejects_cumulative_beyond_planned_quantity() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let before = s.clone();
    let input = order_obs(
        "ev-over",
        "buy-990",
        "990",
        OrderStatus::Filled,
        Some("0.2"),
    );
    let result = decide(&s, &input, TimestampMillis(1000));
    assert!(
        matches!(result, Err(CoreError::AssetAnomaly(_))),
        "超计划累计成交必须拒绝，否则会挂出超卖单"
    );
    assert_eq!(s, before, "失败转换不部分修改原状态");
}

#[test]
fn late_filled_observation_never_reduces_confirmed_quantity() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let s = apply(
        &s,
        &InputEvent::Observation {
            event_id: ev("ev-partial"),
            strategy: strat(),
            observation: Observation::BuyPartiallyFilled {
                grid_id: gid("990"),
                filled_qty: qty("0.08"),
            },
        },
    )
    .next;
    let t = apply(
        &s,
        &order_obs(
            "ev-filled-late",
            "buy-990",
            "990",
            OrderStatus::Filled,
            Some("0.05"),
        ),
    );
    let sell_qty = t.actions.iter().find_map(|a| match a {
        ExternalAction::PlaceMakerOrder {
            side: OrderSide::Sell,
            qty,
            ..
        } => Some(qty.get().normalize().to_string()),
        _ => None,
    });
    assert_eq!(
        sell_qty,
        Some("0.08".to_owned()),
        "乱序倒退报告不能减少本地已确认成交"
    );
}

#[test]
fn buy_filled_creates_sell_and_one_bottom_buy() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let t = apply(&s, &filled("ev-f1", "buy-990", "990"));

    assert_eq!(sell_prices(&t), vec!["1000"], "sell at the next grid up");
    assert_eq!(buy_prices(&t), vec!["960"], "one bottom replenishment");
    assert!(
        t.actions.iter().any(|a| matches!(
            a,
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Sell,
                ..
            }
        )),
        "sell and bottom buy are two independent actions"
    );
}

#[test]
fn partial_fill_records_without_sell_or_replenishment() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let t = apply(
        &s,
        &InputEvent::Observation {
            event_id: ev("ev-partial"),
            strategy: strat(),
            observation: Observation::BuyPartiallyFilled {
                grid_id: gid("990"),
                filled_qty: qty("0.05"),
            },
        },
    );

    assert!(
        t.actions.is_empty(),
        "still-open partial buy triggers no action"
    );
    assert!(buy_prices(&t).is_empty() && sell_prices(&t).is_empty());
    let st = t.next.strategies.get(&strat()).unwrap();
    let cell = st.runtime.cells.get(&gid("990")).unwrap();
    assert_eq!(cell.buy.as_ref().unwrap().filled_qty, qty("0.05"));
}

#[test]
fn duplicate_fill_event_is_idempotent() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let input = InputEvent::Observation {
        event_id: ev("ev-fill-1"),
        strategy: strat(),
        observation: Observation::Fill(fill("buy-990", "f-1", "0.05", "49.5", "0")),
    };
    let t1 = apply(&s, &input);
    assert!(
        t1.actions
            .iter()
            .any(|a| matches!(a, ExternalAction::QueryFillDetails { .. }))
    );

    let t2 = apply(&t1.next, &input);
    assert!(
        t2.actions.is_empty(),
        "same event id produces no second action"
    );
    assert!(t2.events.is_empty());
    assert_eq!(
        t2.next, t1.next,
        "failed/replayed transition changes nothing"
    );
}

#[test]
fn duplicate_terminal_observation_does_not_replay_round() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let t1 = apply(&s, &filled("ev-f1", "buy-990", "990"));
    let t2 = apply(&t1.next, &filled("ev-f2", "buy-990", "990"));
    assert!(
        t2.actions.is_empty(),
        "a second Filled on a terminal order is ignored"
    );
    assert!(
        t2.events
            .iter()
            .all(|e| e.kind != DomainEventKind::BuyFilled)
    );
}

#[test]
fn sell_terminal_without_fee_does_not_rebuy() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let t1 = apply(&s, &filled("ev-f1", "buy-990", "990"));
    let t2 = apply(&t1.next, &terminal(&t1.next, "990", "ev-t1"));
    assert!(
        buy_prices(&t2).is_empty(),
        "unknown fee blocks closing the round"
    );
}

#[test]
fn full_settlement_closes_round_with_unique_rebuy() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let t1 = apply(&s, &filled("ev-f1", "buy-990", "990"));
    let t2 = close_round(&t1.next, "990", "ev-t1");
    assert_eq!(buy_prices(&t2), vec!["990"], "one in-place rebuy at P[i]");
    assert!(
        t2.events
            .iter()
            .any(|e| e.kind == DomainEventKind::RoundClosed)
    );
}

#[test]
fn repeated_settlement_and_fee_events_do_not_open_second_round() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let t1 = apply(&s, &filled("ev-f1", "buy-990", "990"));
    let t2 = close_round(&t1.next, "990", "ev-t1");
    let t3 = apply(
        &t2.next,
        &settlement_completed(&t1.next, "990", "ev-settle"),
    );
    let t4 = apply(&t3.next, &fee_completed(&t1.next, "990", "ev-fee"));
    let t5 = apply(&t4.next, &terminal(&t1.next, "990", "ev-t2"));
    for t in [&t3, &t4, &t5] {
        assert!(
            buy_prices(t).is_empty(),
            "closed round never emits a second rebuy"
        );
    }
    assert_eq!(buy_prices(&t2), vec!["990"]);
}

// ---------------------------------------------------------------- 数量维护表

#[test]
fn maintenance_cancel_at_or_above_minimum_adds_nothing() {
    let s = started(
        &[
            ("990", "buy-990"),
            ("980", "buy-980"),
            ("970", "buy-970"),
            ("960", "buy-960"),
        ],
        3,
    );
    let t = apply(&s, &manual_cancel("ev-c1", "990", false));
    assert!(buy_prices(&t).is_empty(), "4 -> 3 still meets the minimum");
}

#[test]
fn maintenance_cancel_below_minimum_buys_bottom() {
    let s = started(
        &[("980", "buy-980"), ("970", "buy-970"), ("960", "buy-960")],
        3,
    );
    let t = apply(&s, &manual_cancel("ev-c1", "980", false));
    assert_eq!(buy_prices(&t), vec!["950"], "3 -> 2 fills one bottom slot");
}

#[test]
fn maintenance_full_buy_uses_one_shared_candidate() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let t = apply(&s, &filled("ev-f1", "buy-990", "990"));
    assert_eq!(sell_prices(&t), vec!["1000"]);
    assert_eq!(buy_prices(&t), vec!["960"], "gap is not replenished twice");
}

#[test]
fn maintenance_full_buy_above_minimum_still_adds_bottom() {
    let s = started(
        &[
            ("990", "buy-990"),
            ("980", "buy-980"),
            ("970", "buy-970"),
            ("960", "buy-960"),
        ],
        3,
    );
    let t = apply(&s, &filled("ev-f1", "buy-990", "990"));
    assert_eq!(
        buy_prices(&t),
        vec!["950"],
        "forced bottom buy survives a full book"
    );
}

#[test]
fn maintenance_existing_placeholder_not_duplicated() {
    let s = started(&[("990", "buy-990"), ("980", "buy-980")], 3);
    let t1 = apply(&s, &control("ev-m1", ControlCommand::CheckMinimum));
    assert_eq!(buy_prices(&t1), vec!["970"]);

    let key = t1.actions[0].action_key().clone();
    let t2 = apply(
        &t1.next,
        &control(
            "ev-m2",
            ControlCommand::ActionResult {
                order_key: order_key(
                    &t1.next.strategies[&strat()].runtime.pending_buys[&key].client_order_id,
                ),
                action_key: key,
                outcome: ActionOutcome::SentUnknown,
            },
        ),
    );
    let t3 = apply(&t2.next, &control("ev-m3", ControlCommand::CheckMinimum));
    assert!(
        buy_prices(&t3).is_empty(),
        "valid and unknown in-flight placeholders each count once"
    );
}

#[test]
fn maintenance_all_canceled_uses_saved_bottom_reference() {
    let s = started(
        &[
            ("990", "buy-990"),
            ("980", "buy-980"),
            ("970", "buy-970"),
            ("960", "buy-960"),
        ],
        3,
    );
    let t = apply(&s, &manual_cancel("ev-c1", "960", true));
    assert_eq!(
        buy_prices(&t),
        vec!["950", "940", "930"],
        "saved bottom reference, never the canceled original prices"
    );
    for p in ["990", "980", "970", "960"] {
        assert!(!buy_prices(&t).contains(&p.to_string()));
    }
}

#[test]
fn maintenance_at_lowest_grid_keeps_gap_without_wraparound() {
    let s = started(
        &[("940", "buy-940"), ("930", "buy-930"), ("920", "buy-920")],
        3,
    );
    let t = apply(&s, &filled("ev-f1", "buy-940", "940"));
    assert_eq!(sell_prices(&t), vec!["950"]);
    assert!(
        buy_prices(&t).is_empty(),
        "no lower free grid: keep the gap"
    );
    let st = t.next.strategies.get(&strat()).unwrap();
    assert!(
        st.runtime.pending_gap > 0,
        "gap is recorded, not wrapped upward"
    );
}

// ---------------------------------------------------------------- 幂等、失效与纯函数

#[test]
fn unknown_manual_order_triggers_no_strategy_action() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let t = apply(
        &s,
        &InputEvent::UnknownOrder {
            event_id: ev("ev-unknown"),
            strategy: strat(),
            key: order_key("manual-1"),
        },
    );
    assert!(t.actions.is_empty());
    assert!(
        t.events
            .iter()
            .all(|e| e.kind == DomainEventKind::UnknownOrderIgnored)
    );

    let t2 = apply(
        &t.next,
        &order_obs("ev-strange", "manual-2", "990", OrderStatus::Open, None),
    );
    assert!(t2.actions.is_empty(), "no prefix/unknown order is claimed");
}

#[test]
fn invalidated_intent_not_revived_by_balance_or_timer() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let t1 = apply(&s, &manual_cancel("ev-c1", "990", false));
    assert_eq!(buy_prices(&t1), vec!["960"]);

    let t2 = apply(&t1.next, &environment("ev-bal", EnvironmentChange::Balance));
    let t3 = apply(
        &t2.next,
        &environment("ev-time", EnvironmentChange::Time(TimestampMillis(2000))),
    );
    assert!(buy_prices(&t2).is_empty());
    assert!(
        buy_prices(&t3).is_empty(),
        "balance/timer cannot revive a canceled intent"
    );
}

#[test]
fn partial_cancel_with_asset_creates_residual_sell_without_extra_bottom_buy() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    // 990 已有部分成交，再人工撤销其剩余部分。
    let s = apply(
        &s,
        &InputEvent::Observation {
            event_id: ev("ev-partial"),
            strategy: strat(),
            observation: Observation::BuyPartiallyFilled {
                grid_id: gid("990"),
                filled_qty: qty("0.05"),
            },
        },
    )
    .next;
    let t = apply(
        &s,
        &InputEvent::ManualCancel {
            event_id: ev("ev-cancel"),
            strategy: strat(),
            grid_id: gid("990"),
            has_asset: true,
            all_buys_canceled: false,
        },
    );
    assert_eq!(
        sell_prices(&t),
        vec!["1000"],
        "residual batch closes at the grid sell price"
    );
    // 只有最低数量维护的一笔底部补买，没有把部分终结误当成完全买入再补一笔。
    assert_eq!(buy_prices(&t), vec!["960"]);
}

#[test]
fn failed_transition_does_not_mutate_input_state() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let before = s.clone();
    let result = decide(&s, &start(&[("990", "buy-990")], 3), TimestampMillis(1000));
    assert!(result.is_err(), "duplicate Start is a state conflict");
    assert_eq!(s, before, "current state is never mutated in place");
}

#[test]
fn external_action_kinds_are_distinguished() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let bal = apply(&s, &environment("ev-e1", EnvironmentChange::Balance));
    assert!(
        bal.actions
            .iter()
            .any(|a| matches!(a, ExternalAction::RefreshBalance { .. }))
    );
    let fill = apply(
        &bal.next,
        &InputEvent::Observation {
            event_id: ev("ev-e2"),
            strategy: strat(),
            observation: Observation::Fill(fill("buy-990", "f-9", "0.01", "9.9", "0")),
        },
    );
    assert!(
        fill.actions
            .iter()
            .any(|a| matches!(a, ExternalAction::QueryFillDetails { .. }))
    );
    let recover = apply(&fill.next, &control("ev-e3", ControlCommand::ManualRecover));
    assert!(
        recover
            .actions
            .iter()
            .any(|a| matches!(a, ExternalAction::QueryOrder { .. }))
    );
    let stop = apply(&recover.next, &control("ev-e4", ControlCommand::Stop));
    assert!(
        stop.actions
            .iter()
            .any(|a| matches!(a, ExternalAction::CancelOrder { .. }))
    );
}

#[test]
fn environment_inputs_cover_book_health_and_now() {
    let s = started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    );
    let book = BookSnapshot {
        instrument: instrument("BTC"),
        best_bid: px("990"),
        best_ask: px("1000"),
        received_at: TimestampMillis(900),
    };
    let t1 = apply(&s, &environment("ev-b", EnvironmentChange::Book(book)));
    assert!(
        t1.actions
            .iter()
            .all(|a| !matches!(a, ExternalAction::PlaceMakerOrder { .. }))
    );
    let t2 = apply(
        &t1.next,
        &environment("ev-h", EnvironmentChange::Health { healthy: false }),
    );
    assert!(
        t2.actions
            .iter()
            .all(|a| !matches!(a, ExternalAction::PlaceMakerOrder { .. }))
    );
    let st = t2.next.strategies.get(&strat()).unwrap();
    assert_eq!(st.runtime.last_observed_ms, 1000);
}

// ---------------------------------------------------------------- 第三轮独立审阅回归

fn three_buys() -> AccountState {
    started(
        &[("990", "buy-990"), ("980", "buy-980"), ("970", "buy-970")],
        3,
    )
}

fn buy_cids(t: &Transition) -> Vec<String> {
    t.actions
        .iter()
        .filter_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                client_order_id,
                ..
            } => Some(client_order_id.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn status_and_fill_reports_are_merged_not_double_counted() {
    let s = three_buys();
    let s = apply(
        &s,
        &order_obs(
            "p1",
            "buy-990",
            "990",
            OrderStatus::PartiallyFilled,
            Some("0.04"),
        ),
    )
    .next;
    let s = apply(
        &s,
        &InputEvent::Observation {
            event_id: ev("f1"),
            strategy: strat(),
            observation: Observation::Fill(fill("buy-990", "x1", "0.04", "1", "0")),
        },
    )
    .next;
    let buy = s
        .strategies
        .get(&strat())
        .unwrap()
        .runtime
        .cells
        .get(&gid("990"))
        .unwrap()
        .buy
        .as_ref()
        .unwrap();
    assert_eq!(buy.filled_qty, qty("0.04"), "同一笔成交不能双计");
}

#[test]
fn fill_beyond_planned_quantity_is_rejected_not_truncated() {
    let s = three_buys();
    let input = InputEvent::Observation {
        event_id: ev("f-over"),
        strategy: strat(),
        observation: Observation::Fill(fill("buy-990", "x1", "0.2", "1", "0")),
    };
    assert!(
        decide(&s, &input, TimestampMillis(1000)).is_err(),
        "逐笔成交超过计划量必须报资产异常，不得静默截断"
    );
}

#[test]
fn cancel_terminal_cumulative_creates_residual_round() {
    let s = three_buys();
    let t = apply(
        &s,
        &order_obs("c1", "buy-990", "990", OrderStatus::Canceled, Some("0.05")),
    );
    assert_eq!(sell_prices(&t).len(), 1, "终态累计成交必须形成残余卖单");
    assert!(
        t.next
            .strategies
            .get(&strat())
            .unwrap()
            .runtime
            .cells
            .get(&gid("990"))
            .unwrap()
            .round
            .is_some(),
        "残余批次已建立"
    );
}

#[test]
fn rebuy_uses_a_fresh_client_order_id_and_archives_old_round() {
    let s = three_buys();
    let t1 = apply(&s, &filled("f1", "buy-990", "990"));
    let t2 = close_round(&t1.next, "990", "st1");
    let cids = buy_cids(&t2);
    assert!(!cids.is_empty(), "首轮关闭应产生返买动作");
    assert!(
        cids.iter().all(|c| c != "buy-990"),
        "返买不得复用首轮客户端订单 ID: {cids:?}"
    );
    let rt = &t2.next.strategies.get(&strat()).unwrap().runtime;
    assert_eq!(rt.archived_rounds.len(), 1, "已关闭轮次归档保留历史");
    assert!(
        rt.cells.get(&gid("990")).unwrap().round.is_none(),
        "该格可开启新轮次"
    );
}

#[test]
fn second_round_closes_the_loop_after_rebuy() {
    let s = three_buys();
    let t1 = apply(&s, &filled("f1", "buy-990", "990"));
    let t2 = close_round(&t1.next, "990", "st1");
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
    let s3 = apply(
        &t2.next,
        &control(
            "confirm1",
            ControlCommand::ActionResult {
                order_key: order_key(
                    &t2.next.strategies[&strat()].runtime.pending_buys[&rebuy].client_order_id,
                ),
                action_key: rebuy.clone(),
                outcome: ActionOutcome::Confirmed,
            },
        ),
    )
    .next;
    let key = s3
        .strategies
        .get(&strat())
        .unwrap()
        .runtime
        .cells
        .get(&gid("990"))
        .unwrap()
        .buy
        .as_ref()
        .unwrap()
        .key
        .clone();
    let second = InputEvent::Observation {
        event_id: ev("f2"),
        strategy: strat(),
        observation: Observation::Order(StatusObservation {
            key,
            status: OrderStatus::Filled,
            cumulative_qty: Some(qty("0.1")),
            action_key: rebuy,
        }),
    };
    let t3 = apply(&s3, &second);
    assert_eq!(sell_prices(&t3).len(), 1, "第二轮买入必须生成新一轮卖单");
    assert!(
        !t3.events
            .iter()
            .any(|e| e.kind == DomainEventKind::StaleObservation),
        "不得把第二轮成交误判为陈旧观察"
    );
}

#[test]
fn replenishment_recomputes_quantity_from_fixed_notional() {
    let s = three_buys();
    let rules = InstrumentRules {
        min_price: None,
        max_price: None,
        price_tick: px("0.01"),
        qty_step: qty("0.001"),
        min_qty: qty("0.001"),
        max_qty: qty("1000"),
        min_quote_amount: grid_core::model::amount::QuoteAmount::new(dec("1")).unwrap(),
        max_quote_amount: grid_core::model::amount::QuoteAmount::new(dec("100000")).unwrap(),
    };
    let s = apply(&s, &environment("r1", EnvironmentChange::Rules(rules))).next;
    let t = apply(&s, &filled("f1", "buy-990", "990"));
    let q = t
        .actions
        .iter()
        .find_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                qty,
                ..
            } => Some(*qty),
            _ => None,
        })
        .unwrap();
    assert_eq!(q, qty("0.103"), "99 USDT / 960 按 0.001 步长对齐");
}

#[test]
fn confirmed_action_result_preserves_exchange_order_identity() {
    let s = three_buys();
    let t1 = apply(&s, &filled("f1", "buy-990", "990"));
    let rt = &t1.next.strategies.get(&strat()).unwrap().runtime;
    let pending_key = rt.pending_buys.keys().next().unwrap().clone();
    let cid = rt
        .pending_buys
        .get(&pending_key)
        .unwrap()
        .client_order_id
        .clone();
    let real = OrderKey::new(
        account(),
        instrument("BTC"),
        cid.clone(),
        Some("exchange-42".to_owned()),
    );
    let t2 = apply(
        &t1.next,
        &InputEvent::Control {
            event_id: ev("confirm-real"),
            strategy: strat(),
            command: ControlCommand::ActionResult {
                action_key: pending_key.clone(),
                outcome: ActionOutcome::Confirmed,
                order_key: real,
            },
        },
    );
    let installed = t2
        .next
        .strategies
        .get(&strat())
        .unwrap()
        .runtime
        .cells
        .iter()
        .find_map(|(_, c)| c.buy.as_ref().map(|b| b.key.clone()))
        .unwrap();
    assert_eq!(installed.exchange_order_id, Some("exchange-42".to_owned()));

    let wrong = OrderKey::new(
        account(),
        instrument("BTC"),
        "unrelated-client".to_owned(),
        None,
    );
    let rejected = decide(
        &t1.next,
        &InputEvent::Control {
            event_id: ev("confirm-wrong"),
            strategy: strat(),
            command: ControlCommand::ActionResult {
                action_key: pending_key,
                outcome: ActionOutcome::Confirmed,
                order_key: wrong,
            },
        },
        TimestampMillis(1000),
    );
    assert!(rejected.is_err(), "订单身份不匹配必须报错");
}

// 第四轮独立复核回归。
#[test]
fn recheck_archived_round_is_scoped_to_grid() {
    let s = three_buys();
    let filled_at = |eid: &str, client: &str, g: &str| InputEvent::Observation {
        event_id: ev(eid),
        strategy: strat(),
        observation: Observation::Order(obs(client, g, "r-0", OrderStatus::Filled, Some("0.1"))),
    };
    let t1 = apply(&s, &filled_at("review-fill-990", "buy-990", "990"));
    let t2 = apply(&t1.next, &filled_at("review-fill-980", "buy-980", "980"));
    let t3 = close_round(&t2.next, "990", "review-close-990");
    let t4 = close_round(&t3.next, "980", "review-close-980");
    assert!(
        buy_prices(&t4).contains(&"980".to_owned()),
        "another grid with same round id must close; got {:?}",
        t4.events
    );
}
#[test]
fn recheck_cumulative_cannot_regress_before_cancel() {
    let s = three_buys();
    let t1 = apply(
        &s,
        &order_obs(
            "review-new",
            "buy-990",
            "990",
            OrderStatus::PartiallyFilled,
            Some("0.08"),
        ),
    );
    let t2 = apply(
        &t1.next,
        &order_obs(
            "review-old",
            "buy-990",
            "990",
            OrderStatus::PartiallyFilled,
            Some("0.04"),
        ),
    );
    let t3 = apply(
        &t2.next,
        &order_obs(
            "review-cancel",
            "buy-990",
            "990",
            OrderStatus::Canceled,
            Some("0.04"),
        ),
    );
    assert_eq!(
        t3.next.strategies[&strat()].runtime.cells[&gid("990")]
            .round
            .as_ref()
            .unwrap()
            .batch_qty,
        qty("0.08"),
        "confirmed bought asset must not decrease"
    );
}
#[test]
fn recheck_initial_accepted_keeps_exchange_id() {
    let s = three_buys();
    let t = apply(
        &s,
        &control(
            "review-confirm",
            ControlCommand::ActionResult {
                action_key: ak("990", "r-0", ActionKind::NewBuy),
                outcome: ActionOutcome::Confirmed,
                order_key: OrderKey::new(
                    account(),
                    instrument("BTC"),
                    "buy-990",
                    Some("exchange-42".to_owned()),
                ),
            },
        ),
    );
    assert_eq!(
        t.next.strategies[&strat()].runtime.cells[&gid("990")]
            .buy
            .as_ref()
            .unwrap()
            .key
            .exchange_order_id,
        Some("exchange-42".to_owned())
    );
}
#[test]
fn recheck_client_id_includes_run_namespace() {
    let make = |run_name: &str| {
        let mut input = start(&[("990", "initial")], 1);
        if let InputEvent::Start { run_id, .. } = &mut input {
            *run_id = RunId::new(run_name);
        }
        let s = apply(&base(), &input).next;
        let mut f = order_obs(
            "review-fill",
            "initial",
            "990",
            OrderStatus::Filled,
            Some("0.1"),
        );
        if let InputEvent::Observation {
            observation: Observation::Order(o),
            ..
        } = &mut f
        {
            o.action_key.run_id = RunId::new(run_name);
        }
        apply(&s, &f)
            .actions
            .into_iter()
            .find_map(|a| match a {
                ExternalAction::PlaceMakerOrder {
                    side: OrderSide::Sell,
                    client_order_id,
                    ..
                } => Some(client_order_id),
                _ => None,
            })
            .unwrap()
    };
    assert_ne!(
        make("run-1"),
        make("run-2"),
        "same account's new run must not reuse a sent id"
    );
}
#[test]
fn recheck_fixed_budget_is_not_rounded_notional() {
    // Configured 100 quote, price 3, qty step 1: initial qty 33; next price 2 requires 50.
    let input = InputEvent::Start {
        rules: test_rules(),
        grid_quote_amount: "100".parse().unwrap(),
        event_id: ev("review-start"),
        strategy: strat(),
        run_id: run(),
        instrument: instrument("BTC"),
        prices: vec![px("2"), px("3"), px("4")],
        initial_buy_levels: 1,
        buy_points: vec![BuyPoint {
            price: px("3"),
            qty: qty("33"),
            client_order_id: "buy-3".to_owned(),
        }],
    };
    let s = apply(&base(), &input).next;
    let r = InstrumentRules {
        min_price: None,
        max_price: None,
        price_tick: px("1"),
        qty_step: qty("1"),
        min_qty: qty("1"),
        max_qty: qty("1000"),
        min_quote_amount: "1".parse().unwrap(),
        max_quote_amount: "1000000".parse().unwrap(),
    };
    let s = apply(
        &s,
        &environment("review-rules", EnvironmentChange::Rules(r)),
    )
    .next;
    let t = apply(
        &s,
        &order_obs(
            "review-filled",
            "buy-3",
            "3",
            OrderStatus::Filled,
            Some("33"),
        ),
    );
    let q = t
        .actions
        .iter()
        .find_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                qty,
                ..
            } => Some(*qty),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        q,
        qty("50"),
        "configured quote budget must survive initial quantity rounding"
    );
}

// ---------------------------------------------------------------- 审查修复：补买数量合法性

#[test]
fn replenishment_does_not_place_zero_quantity_buy() {
    let mut rules = test_rules();
    rules.qty_step = qty("1"); // 大步长：99 / 960 对齐后为 0
    let start = InputEvent::Start {
        rules,
        grid_quote_amount: "99".parse().unwrap(),
        event_id: ev("ev-start"),
        strategy: strat(),
        run_id: run(),
        instrument: instrument("BTC"),
        prices: prices(),
        initial_buy_levels: 3,
        buy_points: vec![
            BuyPoint {
                price: px("990"),
                qty: qty("0.1"),
                client_order_id: "buy-990".to_owned(),
            },
            BuyPoint {
                price: px("980"),
                qty: qty("0.1"),
                client_order_id: "buy-980".to_owned(),
            },
            BuyPoint {
                price: px("970"),
                qty: qty("0.1"),
                client_order_id: "buy-970".to_owned(),
            },
        ],
    };
    let s = apply(&base(), &start).next;
    let t = apply(
        &s,
        &order_obs("f1", "buy-990", "990", OrderStatus::Filled, Some("0.1")),
    );
    let zero_qty_orders: Vec<_> = t
        .actions
        .iter()
        .filter(|a| {
            matches!(
                a,
                ExternalAction::PlaceMakerOrder {
                    side: OrderSide::Buy,
                    qty,
                    ..
                } if qty.get() == Decimal::ZERO
            )
        })
        .collect();
    assert!(
        zero_qty_orders.is_empty(),
        "不得输出 0 数量的买单动作: {zero_qty_orders:?}"
    );
    let rt = &t.next.strategies.get(&strat()).unwrap().runtime;
    assert!(
        !rt.pending_buys
            .values()
            .any(|p| p.qty.get() == Decimal::ZERO),
        "不得留下 0 数量的待提交占位"
    );
    assert!(
        t.events
            .iter()
            .any(|e| e.kind == DomainEventKind::Waiting(WaitReason::Rules)),
        "规则不满足时应给出等待原因，而不是静默挂单"
    );
    assert!(rt.pending_gap > 0, "规则不满足应保留缺口而非记为已补齐");

    // 规则修复后可重新补买：之前的失败不能占用去重标记。
    // Rules 事件本身会触发一轮补买（dispatch 中 plan.run = true）。
    let fixed = apply(
        &t.next,
        &InputEvent::Environment {
            event_id: ev("rules-fixed"),
            strategy: strat(),
            change: EnvironmentChange::Rules(test_rules()),
        },
    );
    let restored: Vec<_> = fixed
        .actions
        .iter()
        .filter_map(|a| match a {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                qty,
                ..
            } => Some(*qty),
            _ => None,
        })
        .collect();
    assert!(
        !restored.is_empty() && restored.iter().all(|q| q.get() > Decimal::ZERO),
        "规则修复后应重新输出合法数量的补买: {restored:?}"
    );
}
