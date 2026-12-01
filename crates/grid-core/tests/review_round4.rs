//! 第四轮独立复核：以真实发出的订单身份覆盖迟到回报及成交边界。

mod support;

use grid_core::model::CoreError;
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{
    ActionKey, ActionOutcome, BuyPoint, ControlCommand, EnvironmentChange, EventId, ExternalAction,
    InputEvent, Observation,
};
use grid_core::model::ids::{
    AttemptId, GridId, OrderKey, RoundId, RunId, StrategyId, TimestampMillis,
};
use grid_core::model::market::{BookSnapshot, InstrumentRules};
use grid_core::model::order::{OrderSide, StatusObservation};
use grid_core::model::state::{AccountState, OrderStatus};
use grid_core::strategy::{Transition, decide};
use support::{account, empty_state, fill, instrument};

fn strategy() -> StrategyId {
    StrategyId::new("btc-grid")
}

fn price(value: &str) -> Price {
    value.parse().unwrap()
}

fn qty(value: &str) -> BaseQty {
    value.parse().unwrap()
}

fn amount(value: &str) -> QuoteAmount {
    value.parse().unwrap()
}

fn prices() -> Vec<Price> {
    ["85", "90", "95", "100", "105", "110"]
        .into_iter()
        .map(price)
        .collect()
}

fn apply(state: &AccountState, input: &InputEvent, now: u64) -> Transition {
    decide(state, input, TimestampMillis(now)).unwrap()
}

fn control(event: &str, command: ControlCommand) -> InputEvent {
    InputEvent::Control {
        event_id: EventId::new(event),
        strategy: strategy(),
        command,
    }
}

fn observe(event: &str, observation: Observation) -> InputEvent {
    InputEvent::Observation {
        event_id: EventId::new(event),
        strategy: strategy(),
        observation,
    }
}

fn environment(event: &str, change: EnvironmentChange) -> InputEvent {
    InputEvent::Environment {
        event_id: EventId::new(event),
        strategy: strategy(),
        change,
    }
}

fn book(event: &str, ask: &str, now: u64) -> InputEvent {
    environment(
        event,
        EnvironmentChange::Book(BookSnapshot {
            instrument: instrument("BTC"),
            best_bid: price("90"),
            best_ask: price(ask),
            received_at: TimestampMillis(now),
        }),
    )
}

fn placed_sell(transition: &Transition) -> ExternalAction {
    transition
        .actions
        .iter()
        .find(|action| {
            matches!(
                action,
                ExternalAction::PlaceMakerOrder {
                    side: OrderSide::Sell,
                    ..
                }
            )
        })
        .unwrap()
        .clone()
}

fn sell_count(transition: &Transition) -> usize {
    transition
        .actions
        .iter()
        .filter(|action| {
            matches!(
                action,
                ExternalAction::PlaceMakerOrder {
                    side: OrderSide::Sell,
                    ..
                }
            )
        })
        .count()
}

fn order_identity(action: &ExternalAction) -> (ActionKey, OrderKey) {
    let ExternalAction::PlaceMakerOrder {
        action_key,
        client_order_id,
        ..
    } = action
    else {
        panic!("expected placed order");
    };
    (
        action_key.clone(),
        OrderKey::new(account(), instrument("BTC"), client_order_id, None),
    )
}

fn order_status(
    event: &str,
    action_key: &ActionKey,
    key: &OrderKey,
    status: OrderStatus,
    cumulative: &str,
) -> InputEvent {
    observe(
        event,
        Observation::Order(StatusObservation {
            key: key.clone(),
            status,
            cumulative_qty: Some(qty(cumulative)),
            action_key: action_key.clone(),
        }),
    )
}

fn started() -> (AccountState, ExternalAction) {
    let rules = InstrumentRules {
        price_tick: price("0.01"),
        qty_step: qty("0.001"),
        min_qty: qty("0.001"),
        max_qty: qty("1000"),
        min_quote_amount: amount("0.1"),
        max_quote_amount: amount("100000"),
    };
    let start = InputEvent::Start {
        rules,
        grid_quote_amount: amount("9.5"),
        event_id: EventId::new("start"),
        strategy: strategy(),
        run_id: RunId::new("run-1"),
        instrument: instrument("BTC"),
        prices: prices(),
        initial_buy_levels: 1,
        buy_points: vec![BuyPoint {
            price: price("95"),
            qty: qty("0.1"),
            client_order_id: "initial-buy".to_owned(),
        }],
    };
    let transition = apply(&empty_state(), &start, 0);
    let initial = transition.actions[0].clone();
    (
        apply(&transition.next, &book("initial-book", "101", 0), 0).next,
        initial,
    )
}

fn first_sell() -> (AccountState, ExternalAction) {
    let (state, initial) = started();
    let (action_key, key) = order_identity(&initial);
    let transition = apply(
        &state,
        &order_status("buy-filled", &action_key, &key, OrderStatus::Filled, "0.1"),
        0,
    );
    let sell = placed_sell(&transition);
    (transition.next, sell)
}

fn listed(event: &str, action: &ExternalAction, generation: u32, now: u64) -> InputEvent {
    let ExternalAction::PlaceMakerOrder {
        action_key,
        price,
        qty,
        client_order_id,
        ..
    } = action
    else {
        panic!("expected placed order");
    };
    observe(
        event,
        Observation::SellListed {
            grid_id: action_key.grid_id.clone(),
            round_id: action_key.round_id.clone(),
            target_price: "100".parse().unwrap(),
            listed_price: *price,
            qty: *qty,
            listed_at_ms: now,
            wait_ms: 60_000,
            generation,
            client_order_id: client_order_id.clone(),
            attempt_id: AttemptId::new(client_order_id),
            order_key: order_identity(action).1,
        },
    )
}

fn action_result(event: &str, action: &ExternalAction, outcome: ActionOutcome) -> InputEvent {
    let (action_key, order_key) = order_identity(action);
    control(
        event,
        ControlCommand::ActionResult {
            action_key,
            outcome,
            order_key,
        },
    )
}

#[test]
fn stale_run_action_result_does_not_retry_current_sell() {
    let (state, sell) = first_sell();
    let (mut action_key, order_key) = order_identity(&sell);
    action_key.run_id = RunId::new("previous-run");
    let stale = control(
        "old-run-rejection",
        ControlCommand::ActionResult {
            action_key,
            outcome: ActionOutcome::DefinitivelyRejected,
            order_key,
        },
    );
    let state = apply(&state, &stale, 1000).next;
    let next = apply(&state, &book("fresh-book", "100.5", 2000), 2000);
    assert_eq!(sell_count(&next), 0);
}

#[test]
fn conflicting_exchange_order_id_does_not_count_as_sell_fill() {
    let (state, sell) = first_sell();
    let (action_key, mut key) = order_identity(&sell);
    key.exchange_order_id = Some("expected-exchange-id".to_owned());
    let state = apply(
        &state,
        &control(
            "accepted",
            ControlCommand::ActionResult {
                action_key: action_key.clone(),
                outcome: ActionOutcome::Confirmed,
                order_key: key.clone(),
            },
        ),
        1000,
    )
    .next;
    key.exchange_order_id = Some("other-exchange-id".to_owned());
    let next = apply(
        &state,
        &order_status(
            "foreign-fill",
            &action_key,
            &key,
            OrderStatus::PartiallyFilled,
            "0.04",
        ),
        1000,
    );
    assert_eq!(
        next.next.strategies[&strategy()].runtime.reprice[&GridId::new("95")].confirmed_filled_qty,
        qty("0")
    );
    assert_eq!(sell_count(&next), 0);
}

#[test]
fn duplicate_old_cancel_outcome_does_not_replace_active_new_sell() {
    let (state, sell) = first_sell();
    let state = apply(&state, &listed("listed-original", &sell, 0, 0), 0).next;
    let state = apply(&state, &book("lower-book", "100.5", 60_000), 60_000).next;
    let timeout = apply(
        &state,
        &environment("timeout", EnvironmentChange::Time(TimestampMillis(60_000))),
        60_000,
    );
    assert!(
        timeout
            .actions
            .iter()
            .any(|action| matches!(action, ExternalAction::CancelOrder { .. }))
    );
    let (action_key, key) = order_identity(&sell);
    let canceled = |event: &str| {
        observe(
            event,
            Observation::CancelOutcome {
                order_key: key.clone(),
                grid_id: action_key.grid_id.clone(),
                round_id: action_key.round_id.clone(),
                terminal: true,
                final_filled_qty: qty("0.04"),
                fees_complete: true,
            },
        )
    };
    let replaced = apply(&timeout.next, &canceled("cancel-original"), 60_000);
    let replacement = placed_sell(&replaced);
    let state = apply(
        &replaced.next,
        &listed("listed-replacement", &replacement, 1, 60_000),
        60_000,
    )
    .next;
    let late = apply(&state, &canceled("late-old-cancel"), 60_001);
    assert_eq!(sell_count(&late), 0);
    let next = apply(
        &late.next,
        &book("even-lower-book", "100.2", 70_000),
        70_000,
    );
    assert_eq!(sell_count(&next), 0);
    let context = &next.next.strategies[&strategy()].runtime.reprice[&GridId::new("95")];
    assert_eq!(
        context.client_order_id,
        order_identity(&replacement).1.client_order_id
    );
    assert_eq!(context.confirmed_filled_qty, qty("0.04"));
}

#[test]
fn confirmation_without_exchange_id_preserves_known_identity() {
    let (state, initial) = started();
    let (action_key, mut key) = order_identity(&initial);
    key.exchange_order_id = Some("actual-id".to_owned());
    let state = apply(
        &state,
        &control(
            "accepted-with-id",
            ControlCommand::ActionResult {
                action_key,
                outcome: ActionOutcome::Confirmed,
                order_key: key,
            },
        ),
        1000,
    )
    .next;
    let next = apply(
        &state,
        &action_result("accepted-without-id", &initial, ActionOutcome::Confirmed),
        1001,
    );
    assert_eq!(
        next.next.strategies[&strategy()].runtime.cells[&GridId::new("95")]
            .buy
            .as_ref()
            .unwrap()
            .key
            .exchange_order_id
            .as_deref(),
        Some("actual-id")
    );
}

#[test]
fn rebuild_recalculates_new_budget_with_existing_quantity_step() {
    let (state, initial) = started();
    let state = apply(&state, &control("stop", ControlCommand::Stop), 1000).next;
    let (action_key, key) = order_identity(&initial);
    let state = apply(
        &state,
        &order_status(
            "buy-canceled",
            &action_key,
            &key,
            OrderStatus::Canceled,
            "0",
        ),
        1001,
    )
    .next;
    let state = apply(
        &state,
        &control(
            "stop-complete",
            ControlCommand::StopProgress {
                all_orders_terminal: true,
                no_unknown_requests: true,
            },
        ),
        1002,
    )
    .next;
    let next = apply(
        &state,
        &control(
            "rebuild",
            ControlCommand::EndAndRebuild {
                grid_quote_amount: amount("1"),
                run_id: RunId::new("run-2"),
                prices: prices(),
                initial_buy_levels: 1,
            },
        ),
        1003,
    );
    let buys: Vec<_> = next
        .actions
        .iter()
        .filter_map(|action| match action {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                price,
                qty,
                ..
            } => Some((*price, *qty)),
            _ => None,
        })
        .collect();
    assert_eq!(buys, vec![(price("105"), qty("0.009"))]);
    assert!(
        buys.iter()
            .all(|(price, qty)| price.get() * qty.get() <= amount("1").get())
    );
}

#[test]
fn excess_fill_after_filled_status_is_an_asset_anomaly() {
    let (state, sell) = first_sell();
    let (action_key, key) = order_identity(&sell);
    let state = apply(
        &state,
        &order_status("sell-filled", &action_key, &key, OrderStatus::Filled, "0.1"),
        1000,
    )
    .next;
    let state = apply(
        &state,
        &observe(
            "fill-one",
            Observation::Fill(fill(&key.client_order_id, "trade-one", "0.06", "6.06", "0")),
        ),
        1001,
    )
    .next;
    let excess = observe(
        "fill-two",
        Observation::Fill(fill(&key.client_order_id, "trade-two", "0.05", "5.05", "0")),
    );
    assert!(matches!(
        decide(&state, &excess, TimestampMillis(1002)),
        Err(CoreError::AssetAnomaly(_))
    ));
}

#[test]
fn initial_sell_rejection_retries_before_listing_confirmation() {
    let (state, sell) = first_sell();
    let state = apply(
        &state,
        &action_result(
            "initial-rejection",
            &sell,
            ActionOutcome::DefinitivelyRejected,
        ),
        1000,
    )
    .next;
    let next = apply(&state, &book("fresh-book", "100.5", 2000), 2000);
    let retry = placed_sell(&next);
    assert_eq!(sell_count(&next), 1);
    assert_ne!(
        order_identity(&retry).1.client_order_id,
        order_identity(&sell).1.client_order_id
    );
    assert!(
        matches!(retry, ExternalAction::PlaceMakerOrder { price: p, qty: q, maker_only: true, .. } if p == price("101") && q == qty("0.1"))
    );
}

#[test]
fn filled_status_does_not_close_round_before_fees_and_settlement() {
    let (state, sell) = first_sell();
    let (action_key, key) = order_identity(&sell);
    let next = apply(
        &state,
        &order_status("sell-filled", &action_key, &key, OrderStatus::Filled, "0.1"),
        1000,
    );
    let runtime = &next.next.strategies[&strategy()].runtime;
    let round = runtime.cells[&GridId::new("95")].round.as_ref().unwrap();
    assert!(round.sell_terminal);
    assert!(!round.fee_complete);
    assert_eq!(round.slices_settled, 0);
    assert!(runtime.archived_rounds.is_empty());
    assert!(!next.actions.iter().any(|action| matches!(
        action,
        ExternalAction::PlaceMakerOrder {
            side: OrderSide::Buy,
            ..
        }
    )));
    let settled = observe(
        "settled",
        Observation::SettlementCompleted {
            run_id: RunId::new("run-1"),
            grid_id: GridId::new("95"),
            round_id: RoundId::new("r-0"),
        },
    );
    let next = apply(&next.next, &settled, 1001);
    assert!(
        next.next.strategies[&strategy()].runtime.cells[&GridId::new("95")]
            .round
            .is_some()
    );
    let fee = observe(
        "fees-complete",
        Observation::FeeCompleted {
            run_id: RunId::new("run-1"),
            grid_id: GridId::new("95"),
            round_id: RoundId::new("r-0"),
        },
    );
    let next = apply(&next.next, &fee, 1002);
    assert!(
        next.next.strategies[&strategy()].runtime.cells[&GridId::new("95")]
            .round
            .is_none()
    );
}

#[test]
fn rejected_initial_buy_retry_occupies_only_one_slot() {
    let (state, initial) = started();
    let state = apply(
        &state,
        &action_result(
            "buy-rejected",
            &initial,
            ActionOutcome::DefinitivelyRejected,
        ),
        1000,
    )
    .next;
    let retry = apply(&state, &book("retry-book", "100.5", 2000), 2000);
    let runtime = &retry.next.strategies[&strategy()].runtime;
    assert!(runtime.cells[&GridId::new("95")].buy.is_none());
    assert_eq!(runtime.pending_buys.len(), 1);
    assert_eq!(
        runtime.pending_buys.values().next().unwrap().grid_id,
        GridId::new("95")
    );
    let next = apply(
        &retry.next,
        &control("minimum-check", ControlCommand::CheckMinimum),
        2001,
    );
    assert!(next.actions.iter().all(|action| !matches!(
        action,
        ExternalAction::PlaceMakerOrder {
            side: OrderSide::Buy,
            ..
        }
    )));
}

#[test]
fn empty_start_candidates_preserve_budget_for_later_buy() {
    let (state, _) = started();
    let rules = state.strategies[&strategy()].runtime.rules.clone().unwrap();
    let input = InputEvent::Start {
        rules,
        grid_quote_amount: amount("1"),
        event_id: EventId::new("empty-start"),
        strategy: strategy(),
        run_id: RunId::new("run-empty"),
        instrument: instrument("BTC"),
        prices: prices(),
        initial_buy_levels: 1,
        buy_points: Vec::new(),
    };
    let next = apply(&empty_state(), &input, 0);
    assert!(next.actions.is_empty());
    assert_eq!(
        next.next.strategies[&strategy()].runtime.buy_notional,
        Some(amount("1"))
    );
    let next = apply(
        &next.next,
        &control(
            "rebuild-empty-start",
            ControlCommand::EndAndRebuild {
                grid_quote_amount: amount("1"),
                run_id: RunId::new("run-after-empty"),
                prices: prices(),
                initial_buy_levels: 1,
            },
        ),
        1000,
    );
    let buys: Vec<_> = next
        .actions
        .iter()
        .filter_map(|action| match action {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                price,
                qty,
                ..
            } => Some((*price, *qty)),
            _ => None,
        })
        .collect();
    assert_eq!(buys, vec![(price("105"), qty("0.009"))]);
}

#[test]
fn stale_run_terminal_fee_and_settlement_leave_current_round_unchanged() {
    let (mut state, sell) = first_sell();
    let (action_key, _) = order_identity(&sell);
    state.strategies.get_mut(&strategy()).unwrap().run_id = RunId::new("run-2");
    let expected = state.strategies[&strategy()].runtime.cells[&action_key.grid_id]
        .round
        .clone();
    let stale = [
        Observation::SellTerminal {
            run_id: RunId::new("run-1"),
            grid_id: action_key.grid_id.clone(),
            round_id: action_key.round_id.clone(),
            fee_complete: true,
            residual: qty("0"),
            settled_slices: 1,
        },
        Observation::FeeCompleted {
            run_id: RunId::new("run-1"),
            grid_id: action_key.grid_id.clone(),
            round_id: action_key.round_id.clone(),
        },
        Observation::SettlementCompleted {
            run_id: RunId::new("run-1"),
            grid_id: action_key.grid_id.clone(),
            round_id: action_key.round_id.clone(),
        },
    ];
    for (index, observation) in stale.into_iter().enumerate() {
        let next = apply(
            &state,
            &observe(&format!("stale-run-{index}"), observation),
            1000,
        );
        assert_eq!(
            next.next.strategies[&strategy()].runtime.cells[&action_key.grid_id].round,
            expected
        );
        assert!(next.actions.is_empty());
        state = next.next;
    }
}

#[test]
fn old_round_fee_does_not_release_current_canceled_sell() {
    let (state, sell) = first_sell();
    let state = apply(&state, &listed("original-listed", &sell, 0, 0), 0).next;
    let state = apply(&state, &book("lower-book", "100.5", 60_000), 60_000).next;
    let timeout = apply(
        &state,
        &environment("timeout", EnvironmentChange::Time(TimestampMillis(60_000))),
        60_000,
    );
    let (action_key, key) = order_identity(&sell);
    let mut state = apply(
        &timeout.next,
        &observe(
            "cancel-awaiting-fees",
            Observation::CancelOutcome {
                order_key: key,
                grid_id: action_key.grid_id.clone(),
                round_id: action_key.round_id.clone(),
                terminal: true,
                final_filled_qty: qty("0.04"),
                fees_complete: false,
            },
        ),
        60_000,
    )
    .next;
    // A previous round of this same grid is already archived while the current sell awaits fees.
    let old_round = RoundId::new("previous-round");
    let mut archived = state.strategies[&strategy()].runtime.cells[&action_key.grid_id]
        .round
        .clone()
        .unwrap();
    archived.round_id = old_round.clone();
    archived.closed = true;
    state
        .strategies
        .get_mut(&strategy())
        .unwrap()
        .runtime
        .archived_rounds
        .push(grid_core::model::state::ArchivedRound {
            run_id: RunId::new("run-1"),
            grid_id: action_key.grid_id.clone(),
            round: archived,
        });
    let old_fee = observe(
        "old-round-fees",
        Observation::FeeCompleted {
            run_id: RunId::new("run-1"),
            grid_id: action_key.grid_id.clone(),
            round_id: old_round,
        },
    );
    let next = apply(&state, &old_fee, 60_001);
    assert_eq!(sell_count(&next), 0);
    assert!(!next.next.strategies[&strategy()].runtime.reprice[&action_key.grid_id].fees_complete);
    let next = apply(
        &next.next,
        &book("still-lower-book", "100.2", 70_000),
        70_000,
    );
    assert_eq!(sell_count(&next), 0);
}

#[test]
fn old_attempt_rejection_does_not_retry_new_active_sell() {
    let (state, sell) = first_sell();
    let state = apply(
        &state,
        &action_result(
            "first-rejection",
            &sell,
            ActionOutcome::DefinitivelyRejected,
        ),
        1000,
    )
    .next;
    let retry = apply(&state, &book("retry-book", "100.5", 2000), 2000);
    let current = placed_sell(&retry);
    let next = apply(
        &retry.next,
        &action_result(
            "late-old-rejection",
            &sell,
            ActionOutcome::DefinitivelyRejected,
        ),
        2001,
    );
    assert_eq!(sell_count(&next), 0);
    let next = apply(&next.next, &book("another-book", "100.2", 3000), 3000);
    assert_eq!(sell_count(&next), 0);
    assert_eq!(
        next.next.strategies[&strategy()].runtime.reprice[&GridId::new("95")].client_order_id,
        order_identity(&current).1.client_order_id
    );
}

#[test]
fn conflicting_exchange_id_rejection_does_not_remove_active_buy() {
    let (state, initial) = started();
    let (action_key, mut key) = order_identity(&initial);
    key.exchange_order_id = Some("actual-id".to_owned());
    let state = apply(
        &state,
        &control(
            "buy-confirmed",
            ControlCommand::ActionResult {
                action_key: action_key.clone(),
                outcome: ActionOutcome::Confirmed,
                order_key: key.clone(),
            },
        ),
        1000,
    )
    .next;
    key.exchange_order_id = Some("foreign-id".to_owned());
    let next = apply(
        &state,
        &control(
            "foreign-rejection",
            ControlCommand::ActionResult {
                action_key,
                outcome: ActionOutcome::DefinitivelyRejected,
                order_key: key,
            },
        ),
        1001,
    );
    assert_eq!(
        next.next.strategies[&strategy()].runtime.cells[&GridId::new("95")]
            .buy
            .as_ref()
            .map(|buy| buy.key.exchange_order_id.as_deref()),
        Some(Some("actual-id"))
    );
    let next = apply(
        &next.next,
        &book("after-foreign-rejection", "100.5", 2000),
        2000,
    );
    assert!(
        next.actions
            .iter()
            .all(|action| !matches!(action, ExternalAction::PlaceMakerOrder { .. }))
    );
}
