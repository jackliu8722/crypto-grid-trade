//! 第四轮独立复核：以真实发出的订单身份覆盖迟到回报及成交边界。

mod support;

use grid_core::model::CoreError;
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{
    ActionKey, ActionOutcome, BuyPoint, ControlCommand, EnvironmentChange, EventId, ExternalAction,
    InputEvent, Observation,
};
use grid_core::model::ids::{
    AttemptId, GridId, OrderKey, RoundId, RunId, SliceId, StrategyId, TimestampMillis,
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
        min_price: None,
        max_price: None,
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
            order_key: key.clone(),
            slice_id: SliceId::new("slice-1"),
            qty: qty("0.1"),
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
            order_key: key.clone(),
            slice_id: SliceId::new("slice-1"),
            qty: qty("0.1"),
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
            order_key: order_identity(&sell).1,
            final_filled_qty: qty("0.1"),
            residual: qty("0"),
        },
        Observation::FeeCompleted {
            run_id: RunId::new("run-1"),
            grid_id: action_key.grid_id.clone(),
            round_id: action_key.round_id.clone(),
            order_key: order_identity(&sell).1,
            slice_id: SliceId::new("slice-1"),
            qty: qty("0.1"),
        },
        Observation::SettlementCompleted {
            run_id: RunId::new("run-1"),
            grid_id: action_key.grid_id.clone(),
            round_id: action_key.round_id.clone(),
            order_key: order_identity(&sell).1,
            slice_id: SliceId::new("slice-1"),
            qty: qty("0.1"),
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
            order_key: order_identity(&sell).1,
            slice_id: SliceId::new("slice-1"),
            qty: qty("0.04"),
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

#[test]
fn probe_replacement_must_not_inherit_completed_old_slice() {
    let (state, sell) = first_sell();
    let state = apply(&state, &listed("probe-listed", &sell, 0, 0), 0).next;
    let state = apply(&state, &book("probe-lower", "100.5", 60_000), 60_000).next;
    let state = apply(
        &state,
        &environment(
            "probe-timeout",
            EnvironmentChange::Time(TimestampMillis(60_000)),
        ),
        60_000,
    )
    .next;
    let (original_action, original_key) = order_identity(&sell);
    let replaced = apply(
        &state,
        &observe(
            "probe-canceled",
            Observation::CancelOutcome {
                order_key: original_key,
                grid_id: original_action.grid_id.clone(),
                round_id: original_action.round_id.clone(),
                terminal: true,
                final_filled_qty: qty("0.04"),
                fees_complete: true,
            },
        ),
        60_001,
    );
    let replacement = placed_sell(&replaced);
    let state = apply(
        &replaced.next,
        &observe(
            "probe-old-settlement",
            Observation::SettlementCompleted {
                run_id: RunId::new("run-1"),
                grid_id: original_action.grid_id.clone(),
                round_id: original_action.round_id.clone(),
                order_key: order_identity(&sell).1,
                slice_id: SliceId::new("slice-1"),
                qty: qty("0.04"),
            },
        ),
        60_002,
    )
    .next;
    let state = apply(
        &state,
        &observe(
            "probe-old-fee",
            Observation::FeeCompleted {
                run_id: RunId::new("run-1"),
                grid_id: original_action.grid_id.clone(),
                round_id: original_action.round_id.clone(),
                order_key: order_identity(&sell).1,
                slice_id: SliceId::new("slice-1"),
                qty: qty("0.04"),
            },
        ),
        60_003,
    )
    .next;
    let (replacement_action, replacement_key) = order_identity(&replacement);
    let result = apply(
        &state,
        &order_status(
            "probe-replacement-filled",
            &replacement_action,
            &replacement_key,
            OrderStatus::Filled,
            "0.06",
        ),
        60_004,
    );
    assert!(
        result.next.strategies[&strategy()].runtime.cells[&GridId::new("95")]
            .round
            .is_some(),
        "replacement fee and settlement have not arrived; got {:?}",
        result.actions
    );
}

#[test]
fn probe_recovery_filtered_sell_identity_must_not_block_actual_sell() {
    let (state, initial) = started();
    let state = apply(
        &state,
        &control("probe-recover", ControlCommand::ManualRecover),
        1000,
    )
    .next;
    let (buy_action, buy_key) = order_identity(&initial);
    let canceled = apply(
        &state,
        &order_status(
            "probe-partial-canceled",
            &buy_action,
            &buy_key,
            OrderStatus::Canceled,
            "0.04",
        ),
        1001,
    );
    assert_eq!(sell_count(&canceled), 0);
    let recovered = apply(
        &canceled.next,
        &control("probe-recovered", ControlCommand::RecoverComplete),
        1002,
    );
    let actual_sell = placed_sell(&recovered);
    let acknowledged = apply(
        &recovered.next,
        &listed("probe-actual-listed", &actual_sell, 0, 1003),
        1003,
    );
    let context = &acknowledged.next.strategies[&strategy()].runtime.reprice[&GridId::new("95")];
    assert_eq!(
        context.old_order_key,
        order_identity(&actual_sell).1,
        "filtered identity has survived instead of actual action"
    );
    assert_eq!(context.state, grid_core::model::order::RepriceState::Idle);
}

#[test]
fn probe_late_confirmation_of_previous_sell_attempt_is_harmless() {
    let (state, original) = first_sell();
    let state = apply(&state, &listed("probe-late-listed", &original, 0, 0), 0).next;
    let state = apply(&state, &book("probe-late-lower", "100.5", 60_000), 60_000).next;
    let state = apply(
        &state,
        &environment(
            "probe-late-timeout",
            EnvironmentChange::Time(TimestampMillis(60_000)),
        ),
        60_000,
    )
    .next;
    let (original_action, original_key) = order_identity(&original);
    let replaced = apply(
        &state,
        &observe(
            "probe-late-cancel",
            Observation::CancelOutcome {
                order_key: original_key,
                grid_id: original_action.grid_id.clone(),
                round_id: original_action.round_id.clone(),
                terminal: true,
                final_filled_qty: qty("0.04"),
                fees_complete: true,
            },
        ),
        60_001,
    );
    let result = decide(
        &replaced.next,
        &action_result(
            "probe-late-original-ack",
            &original,
            ActionOutcome::Confirmed,
        ),
        TimestampMillis(60_002),
    );
    assert!(
        result.is_ok(),
        "known old attempt confirmation should not be an asset anomaly: {result:?}"
    );
}

#[test]
fn reviewer_pending_fill_before_submit_ack_is_preserved() {
    let (state, _) = first_sell();
    let (buy_action_key, pending) = state.strategies[&strategy()]
        .runtime
        .pending_buys
        .iter()
        .next()
        .unwrap();
    let buy_action_key = buy_action_key.clone();
    let pending = pending.clone();
    let key = OrderKey::new(
        account(),
        instrument("BTC"),
        &pending.client_order_id,
        Some("ex-fast".to_owned()),
    );
    let done = apply(
        &state,
        &order_status(
            "fast-ws-fill",
            &buy_action_key,
            &key,
            OrderStatus::Filled,
            &pending.qty.to_string(),
        ),
        1000,
    );
    let confirmed = apply(
        &done.next,
        &control(
            "slow-rest-ack",
            ControlCommand::ActionResult {
                action_key: buy_action_key.clone(),
                order_key: key,
                outcome: ActionOutcome::Confirmed,
            },
        ),
        1001,
    );
    assert!(
        confirmed.next.strategies[&strategy()].runtime.cells[&buy_action_key.grid_id]
            .round
            .is_some(),
        "WS FILLED cannot be discarded by a later REST ACK"
    );
}
#[test]
fn reviewer_partial_fill_before_submit_ack_is_preserved() {
    let (state, _) = first_sell();
    let (buy_action_key, pending) = state.strategies[&strategy()]
        .runtime
        .pending_buys
        .iter()
        .next()
        .unwrap();
    let buy_action_key = buy_action_key.clone();
    let pending = pending.clone();
    let key = OrderKey::new(account(), instrument("BTC"), &pending.client_order_id, None);
    let input = observe(
        "fast-ws-trade",
        Observation::Fill(fill(
            &pending.client_order_id,
            "fast-trade",
            "0.04",
            "3.6",
            "0",
        )),
    );
    let partial = apply(&state, &input, 1000);
    let confirmed = apply(
        &partial.next,
        &control(
            "rest-ack",
            ControlCommand::ActionResult {
                action_key: buy_action_key.clone(),
                order_key: key,
                outcome: ActionOutcome::Confirmed,
            },
        ),
        1001,
    );
    let buy = confirmed.next.strategies[&strategy()].runtime.cells[&buy_action_key.grid_id]
        .buy
        .as_ref()
        .unwrap();
    assert_eq!(buy.filled_qty, qty("0.04"), "early trade must survive ACK");
}
#[test]
fn reviewer_ack_after_partial_fill_does_not_lose_quantity() {
    let (state, initial) = started();
    let (action_key, key) = order_identity(&initial);
    let partial = apply(
        &state,
        &order_status(
            "partial",
            &action_key,
            &key,
            OrderStatus::PartiallyFilled,
            "0.04",
        ),
        1000,
    );
    let confirmed = apply(
        &partial.next,
        &control(
            "ack",
            ControlCommand::ActionResult {
                action_key,
                order_key: key,
                outcome: ActionOutcome::Confirmed,
            },
        ),
        1001,
    );
    assert_eq!(
        confirmed.next.strategies[&strategy()].runtime.cells[&GridId::new("95")]
            .buy
            .as_ref()
            .unwrap()
            .filled_qty,
        qty("0.04")
    );
}

#[test]
fn completion_slices_are_idempotent_and_require_every_individual_fee() {
    let (state, sell) = first_sell();
    let (action, key) = order_identity(&sell);
    let mut state = apply(
        &state,
        &order_status("slice-filled", &action, &key, OrderStatus::Filled, "0.1"),
        1,
    )
    .next;
    let completion = |fee, id: &str, quantity: &str| {
        if fee {
            Observation::FeeCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new(id),
                qty: qty(quantity),
            }
        } else {
            Observation::SettlementCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new(id),
                qty: qty(quantity),
            }
        }
    };
    for (index, observation) in [
        completion(false, "a", "0.04"),
        completion(false, "a", "0.04"),
        completion(true, "a", "0.04"),
        completion(false, "b", "0.06"),
    ]
    .into_iter()
    .enumerate()
    {
        let next = apply(&state, &observe(&format!("slice-{index}"), observation), 2);
        assert!(
            next.next.strategies[&strategy()]
                .runtime
                .archived_rounds
                .is_empty()
        );
        assert!(!next.actions.iter().any(|a| matches!(
            a,
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                ..
            }
        )));
        state = next.next;
    }
    let round = state.strategies[&strategy()].runtime.cells[&action.grid_id]
        .round
        .as_ref()
        .unwrap();
    assert_eq!((round.slices_total, round.slices_settled), (2, 2));
    let invalid = observe("conflicting-slice", completion(true, "b", "0.05"));
    assert!(matches!(
        decide(&state, &invalid, TimestampMillis(3)),
        Err(CoreError::AssetAnomaly(_))
    ));
    let next = apply(
        &state,
        &observe("last-fee", completion(true, "b", "0.06")),
        4,
    );
    assert_eq!(
        next.next.strategies[&strategy()]
            .runtime
            .archived_rounds
            .len(),
        1
    );
    assert_eq!(
        next.actions
            .iter()
            .filter(|a| matches!(
                a,
                ExternalAction::PlaceMakerOrder {
                    side: OrderSide::Buy,
                    ..
                }
            ))
            .count(),
        1
    );
}

#[test]
fn completion_before_status_is_preserved_without_early_closure() {
    let (mut state, sell) = first_sell();
    let (action, key) = order_identity(&sell);
    for (id, observation) in [
        (
            "early-fee",
            Observation::FeeCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("one"),
                qty: qty("0.1"),
            },
        ),
        (
            "early-settle",
            Observation::SettlementCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("one"),
                qty: qty("0.1"),
            },
        ),
    ] {
        let next = apply(&state, &observe(id, observation), 1);
        assert!(
            next.next.strategies[&strategy()]
                .runtime
                .archived_rounds
                .is_empty()
        );
        state = next.next;
    }
    let next = apply(
        &state,
        &order_status("late-status", &action, &key, OrderStatus::Filled, "0.1"),
        2,
    );
    assert_eq!(
        next.next.strategies[&strategy()]
            .runtime
            .archived_rounds
            .len(),
        1
    );
}

#[test]
fn terminal_partial_sell_replacement_opens_a_new_active_attempt() {
    let (state, sell) = first_sell();
    let state = apply(&state, &listed("terminal-listed", &sell, 0, 0), 0).next;
    let state = apply(&state, &book("terminal-lower", "100.5", 60_000), 60_000).next;
    let state = apply(
        &state,
        &environment(
            "terminal-timeout",
            EnvironmentChange::Time(TimestampMillis(60_000)),
        ),
        60_000,
    )
    .next;
    let (action, key) = order_identity(&sell);
    let terminal = apply(
        &state,
        &observe(
            "terminal-partial",
            Observation::SellTerminal {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                final_filled_qty: qty("0.04"),
                residual: qty("0.06"),
            },
        ),
        60_001,
    );
    let next = apply(
        &terminal.next,
        &observe(
            "terminal-fees",
            Observation::FeeCompleted {
                run_id: action.run_id,
                grid_id: action.grid_id.clone(),
                round_id: action.round_id,
                order_key: key,
                slice_id: SliceId::new("partial"),
                qty: qty("0.04"),
            },
        ),
        60_002,
    );
    assert_eq!(sell_count(&next), 1);
    let round = next.next.strategies[&strategy()].runtime.cells[&action.grid_id]
        .round
        .as_ref()
        .unwrap();
    assert!(!round.sell_terminal, "replacement is an active sell order");
    assert_eq!(round.residual, qty("0"));
}

#[test]
fn fee_before_canceled_status_still_allows_remaining_replacement() {
    let (state, sell) = first_sell();
    let state = apply(&state, &listed("fee-first-listed", &sell, 0, 0), 0).next;
    let state = apply(&state, &book("fee-first-lower", "100.5", 60_000), 60_000).next;
    let state = apply(
        &state,
        &environment(
            "fee-first-timeout",
            EnvironmentChange::Time(TimestampMillis(60_000)),
        ),
        60_000,
    )
    .next;
    let (action, key) = order_identity(&sell);
    let state = apply(
        &state,
        &observe(
            "fee-before-cancel",
            Observation::FeeCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("first"),
                qty: qty("0.04"),
            },
        ),
        60_001,
    )
    .next;
    let next = apply(
        &state,
        &order_status(
            "canceled-after-fee",
            &action,
            &key,
            OrderStatus::Canceled,
            "0.04",
        ),
        60_002,
    );
    assert_eq!(sell_count(&next), 1);
    assert!(
        matches!(placed_sell(&next), ExternalAction::PlaceMakerOrder{qty: quantity, ..} if quantity == qty("0.06"))
    );
}

#[test]
fn completion_identity_cannot_be_overwritten_by_conflicting_ack() {
    let (state, sell) = first_sell();
    let (action, mut key) = order_identity(&sell);
    key.exchange_order_id = Some("first-known-id".to_owned());
    let state = apply(
        &state,
        &observe(
            "identity-completed",
            Observation::FeeCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("first"),
                qty: qty("0.04"),
            },
        ),
        1,
    )
    .next;
    key.exchange_order_id = Some("conflicting-id".to_owned());
    assert!(matches!(
        decide(
            &state,
            &control(
                "conflicting-ack",
                ControlCommand::ActionResult {
                    action_key: action,
                    order_key: key,
                    outcome: ActionOutcome::Confirmed,
                }
            ),
            TimestampMillis(2)
        ),
        Err(CoreError::AssetAnomaly(_))
    ));
}

#[test]
fn recovery_queries_unfinished_historical_sell_attempt() {
    let (state, original) = first_sell();
    let state = apply(&state, &listed("history-listed", &original, 0, 0), 0).next;
    let state = apply(&state, &book("history-lower", "100.5", 60_000), 60_000).next;
    let state = apply(
        &state,
        &environment(
            "history-timeout",
            EnvironmentChange::Time(TimestampMillis(60_000)),
        ),
        60_000,
    )
    .next;
    let (action, key) = order_identity(&original);
    let replaced = apply(
        &state,
        &observe(
            "history-cancel",
            Observation::CancelOutcome {
                order_key: key.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                terminal: true,
                final_filled_qty: qty("0.04"),
                fees_complete: true,
            },
        ),
        60_001,
    );
    let replacement = placed_sell(&replaced);
    let (new_action, new_key) = order_identity(&replacement);
    let mut state = apply(
        &replaced.next,
        &order_status(
            "history-new-filled",
            &new_action,
            &new_key,
            OrderStatus::Filled,
            "0.06",
        ),
        60_002,
    )
    .next;
    for (event, obs) in [
        (
            "history-new-fees",
            Observation::FeeCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: new_key.clone(),
                slice_id: SliceId::new("new"),
                qty: qty("0.06"),
            },
        ),
        (
            "history-new-settled",
            Observation::SettlementCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: new_key,
                slice_id: SliceId::new("new"),
                qty: qty("0.06"),
            },
        ),
    ] {
        state = apply(&state, &observe(event, obs), 60_003).next;
    }
    let next = apply(
        &state,
        &control("history-recover", ControlCommand::ManualRecover),
        60_004,
    );
    assert!(next.actions.iter().any(|a| matches!(a, ExternalAction::QueryFillDetails {fill, ..} if fill.client_order_id == key.client_order_id)));
}

#[test]
fn early_sell_status_binds_identity_before_completion() {
    let (state, sell) = first_sell();
    let (action, mut key) = order_identity(&sell);
    key.exchange_order_id = Some("ws-known-id".to_owned());
    let state = apply(
        &state,
        &order_status("ws-before-ack", &action, &key, OrderStatus::Filled, "0.1"),
        1,
    )
    .next;
    let original_round = state.strategies[&strategy()].runtime.cells[&action.grid_id]
        .round
        .clone();
    key.exchange_order_id = Some("foreign-id".to_owned());
    let mut state = state;
    for (id, observation) in [
        (
            "foreign-fee",
            Observation::FeeCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("one"),
                qty: qty("0.1"),
            },
        ),
        (
            "foreign-settled",
            Observation::SettlementCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key,
                slice_id: SliceId::new("one"),
                qty: qty("0.1"),
            },
        ),
    ] {
        let next = apply(&state, &observe(id, observation), 2);
        assert_eq!(
            next.next.strategies[&strategy()].runtime.cells[&action.grid_id].round,
            original_round
        );
        assert!(next.actions.is_empty());
        state = next.next;
    }
}

#[test]
fn round6_recovery_complete_must_close_already_completed_round() {
    let (state, sell) = first_sell();
    let (action, key) = order_identity(&sell);
    let mut state = apply(
        &state,
        &control("r6-recover", ControlCommand::ManualRecover),
        1,
    )
    .next;
    for (id, observation) in [
        (
            "r6-terminal",
            Observation::SellTerminal {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                final_filled_qty: qty("0.1"),
                residual: qty("0"),
            },
        ),
        (
            "r6-fee",
            Observation::FeeCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("one"),
                qty: qty("0.1"),
            },
        ),
        (
            "r6-settle",
            Observation::SettlementCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("one"),
                qty: qty("0.1"),
            },
        ),
    ] {
        state = apply(&state, &observe(id, observation), 2).next;
    }
    let before = &state.strategies[&strategy()].runtime.cells[&action.grid_id]
        .round
        .as_ref()
        .unwrap();
    assert!(before.sell_terminal && before.fee_complete && before.remaining_qty == qty("0"));
    assert_eq!((before.slices_total, before.slices_settled), (1, 1));
    let mut done = apply(
        &state,
        &control("r6-done", ControlCommand::RecoverComplete),
        3,
    );
    assert_eq!(
        done.actions
            .iter()
            .filter(|a| matches!(a,
        ExternalAction::PlaceMakerOrder { action_key, side: OrderSide::Buy, .. }
        if action_key.grid_id == action.grid_id))
            .count(),
        1,
        "恢复时立即生成一次原位返买"
    );
    for (index, event) in [
        book("r6-fresh", "101", 4),
        control("r6-minimum", ControlCommand::CheckMinimum),
    ]
    .iter()
    .enumerate()
    {
        done = apply(&done.next, event, 4 + index as u64);
        assert!(
            !done.actions.iter().any(|a| matches!(a,
            ExternalAction::PlaceMakerOrder { action_key, .. }
            if action_key.grid_id == action.grid_id)),
            "普通后续输入不重复返买"
        );
    }
    assert_eq!(
        done.next.strategies[&strategy()]
            .runtime
            .archived_rounds
            .len(),
        1,
        "all actual sell slices completed during recovery, yet finished round remains permanently occupied"
    );
}

#[test]
fn round6_stopped_sell_status_must_still_record_final_fill() {
    let (state, sell) = first_sell();
    let (action, key) = order_identity(&sell);
    let state = apply(&state, &control("r6-stop", ControlCommand::Stop), 1).next;
    let filled = apply(
        &state,
        &order_status("r6-stop-fill", &action, &key, OrderStatus::Filled, "0.1"),
        2,
    );
    assert!(
        filled
            .actions
            .iter()
            .all(|a| !matches!(a, ExternalAction::PlaceMakerOrder { .. }))
    );
    let round = filled.next.strategies[&strategy()].runtime.cells[&action.grid_id]
        .round
        .as_ref()
        .unwrap();
    assert_eq!(
        round.remaining_qty,
        qty("0"),
        "stop must still account the final fill of its known sell order"
    );
    assert!(round.sell_terminal);
}

#[test]
fn round6_stopped_sell_fill_and_completion_must_preserve_asset_accounting() {
    let (state, sell) = first_sell();
    let (action, key) = order_identity(&sell);
    let mut state = apply(&state, &control("r6-asset-stop", ControlCommand::Stop), 1).next;
    state = apply(
        &state,
        &order_status("r6-asset-filled", &action, &key, OrderStatus::Filled, "0.1"),
        2,
    )
    .next;
    for (id, observation) in [
        (
            "r6-asset-fee",
            Observation::FeeCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("one"),
                qty: qty("0.1"),
            },
        ),
        (
            "r6-asset-settle",
            Observation::SettlementCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("one"),
                qty: qty("0.1"),
            },
        ),
    ] {
        state = apply(&state, &observe(id, observation), 3).next;
    }
    let round = state.strategies[&strategy()].runtime.cells[&action.grid_id]
        .round
        .as_ref()
        .unwrap();
    assert_eq!(
        round.sell_attempts[&key.client_order_id].filled_qty,
        qty("0.1")
    );
}

#[test]
fn round6_error_resume_must_complete_round_finished_behind_barrier() {
    let (state, sell) = first_sell();
    let (action, key) = order_identity(&sell);
    let mut state = apply(
        &state,
        &control("r6-fault", ControlCommand::JournalFault { repaired: false }),
        1,
    )
    .next;
    state = apply(
        &state,
        &order_status("r6-error-filled", &action, &key, OrderStatus::Filled, "0.1"),
        2,
    )
    .next;
    for (id, observation) in [
        (
            "r6-error-fee",
            Observation::FeeCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("one"),
                qty: qty("0.1"),
            },
        ),
        (
            "r6-error-settle",
            Observation::SettlementCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("one"),
                qty: qty("0.1"),
            },
        ),
    ] {
        state = apply(&state, &observe(id, observation), 3).next;
    }
    state = apply(
        &state,
        &control("r6-repair", ControlCommand::JournalFault { repaired: true }),
        4,
    )
    .next;
    let resume = apply(&state, &control("r6-resume", ControlCommand::Resume), 5);
    assert_eq!(
        resume.next.strategies[&strategy()]
            .runtime
            .archived_rounds
            .len(),
        1,
        "Resume must consume already completed round and issue exactly one rebuy"
    );
    assert_eq!(
        resume
            .actions
            .iter()
            .filter(|a| matches!(a,
        ExternalAction::PlaceMakerOrder { action_key, side: OrderSide::Buy, .. }
        if action_key.grid_id == action.grid_id))
            .count(),
        1
    );
}

#[test]
fn round6_recover_must_not_duplicate_active_partial_buy_residual_sell() {
    let (state, initial) = started();
    let (buy_action, buy_key) = order_identity(&initial);
    let canceled = apply(
        &state,
        &order_status(
            "r6-partial-buy-canceled",
            &buy_action,
            &buy_key,
            OrderStatus::Canceled,
            "0.04",
        ),
        1,
    );
    let first = placed_sell(&canceled);
    let (first_action, first_key) = order_identity(&first);
    assert_eq!(sell_count(&canceled), 1);
    assert!(
        canceled.next.strategies[&strategy()]
            .runtime
            .emitted_actions
            .contains(&first_action)
    );
    let recovered = apply(
        &canceled.next,
        &control("r6-partial-manual-recover", ControlCommand::ManualRecover),
        2,
    );
    let result = decide(
        &recovered.next,
        &control("r6-partial-recover-done", ControlCommand::RecoverComplete),
        TimestampMillis(3),
    );
    assert!(
        result.is_ok(),
        "preserving existing residual sell must not fail recovery: {result:?}"
    );
    let done = result.unwrap();
    let round = done.next.strategies[&strategy()].runtime.cells[&first_action.grid_id]
        .round
        .as_ref()
        .unwrap();
    assert!(round.sell_key.as_ref().unwrap().matches(&first_key));
    assert_eq!(round.sell_attempts.len(), 1, "保留同一卖出代次");
    assert_eq!(
        sell_count(&done),
        0,
        "existing valid residual sell {} must be preserved without resending same .04 source",
        first_key.client_order_id
    );
}

#[test]
fn review_pending_ws_identity_conflict_is_rejected() {
    let (state, _) = first_sell();
    let (action, pending) = state.strategies[&strategy()]
        .runtime
        .pending_buys
        .iter()
        .next()
        .unwrap();
    let action = action.clone();
    let pending = pending.clone();
    let state = apply(
        &state,
        &observe(
            "trade-before-status",
            Observation::Fill(fill(&pending.client_order_id, "f1", "0.04", "3.6", "0")),
        ),
        1,
    )
    .next;
    let real = OrderKey::new(
        account(),
        instrument("BTC"),
        &pending.client_order_id,
        Some("real-id".to_owned()),
    );
    let state = apply(
        &state,
        &order_status(
            "known-ws",
            &action,
            &real,
            OrderStatus::PartiallyFilled,
            "0.04",
        ),
        2,
    )
    .next;
    let wrong = OrderKey::new(
        account(),
        instrument("BTC"),
        &pending.client_order_id,
        Some("wrong-id".to_owned()),
    );
    let result = decide(
        &state,
        &control(
            "conflict-rest",
            ControlCommand::ActionResult {
                action_key: action,
                order_key: wrong,
                outcome: ActionOutcome::Confirmed,
            },
        ),
        TimestampMillis(3),
    );
    assert!(
        matches!(result, Err(CoreError::AssetAnomaly(_))),
        "conflicting ACK accepted: {result:?}"
    );
}

#[test]
fn round6_stop_preserves_partial_sell_progress_and_deduplicates_late_trades() {
    let (state, sell) = first_sell();
    let (action, key) = order_identity(&sell);
    let state = apply(
        &state,
        &order_status(
            "stop-before-partial",
            &action,
            &key,
            OrderStatus::PartiallyFilled,
            "0.04",
        ),
        1,
    )
    .next;
    let mut state = apply(&state, &control("partial-stop", ControlCommand::Stop), 2).next;
    for (event, observation) in [
        (
            "late-trade",
            Observation::Fill(fill(
                &key.client_order_id,
                "partial-trade",
                "0.04",
                "4.04",
                "0",
            )),
        ),
        (
            "duplicate-trade",
            Observation::Fill(fill(
                &key.client_order_id,
                "partial-trade",
                "0.04",
                "4.04",
                "0",
            )),
        ),
        (
            "stopped-cancel",
            Observation::CancelOutcome {
                order_key: key.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                terminal: true,
                final_filled_qty: qty("0.04"),
                fees_complete: true,
            },
        ),
    ] {
        let transition = apply(&state, &observe(event, observation), 3);
        assert!(
            !transition
                .actions
                .iter()
                .any(|a| matches!(a, ExternalAction::PlaceMakerOrder { .. }))
        );
        state = transition.next;
        let round = state.strategies[&strategy()].runtime.cells[&action.grid_id]
            .round
            .as_ref()
            .unwrap();
        assert_eq!(round.remaining_qty, qty("0.06"));
        assert_eq!(
            round.sell_attempts[&key.client_order_id].filled_qty,
            qty("0.04")
        );
    }
    let transition = apply(&state, &book("partial-stop-book", "100.5", 60_000), 60_000);
    assert!(
        !transition
            .actions
            .iter()
            .any(|a| matches!(a, ExternalAction::PlaceMakerOrder { .. }))
    );
    let transition = apply(
        &transition.next,
        &listed("late-listed-after-stop", &sell, 0, 60_001),
        60_001,
    );
    assert_ne!(
        transition.next.strategies[&strategy()].runtime.reprice[&action.grid_id].state,
        grid_core::model::order::RepriceState::Idle
    );
    assert!(
        transition.next.strategies[&strategy()]
            .runtime
            .archived_rounds
            .is_empty()
    );
}

#[test]
fn round6_stopped_completed_round_resumes_with_exactly_one_rebuy() {
    let (state, sell) = first_sell();
    let (action, key) = order_identity(&sell);
    let state = apply(&state, &control("complete-stop", ControlCommand::Stop), 1).next;
    let mut state = apply(
        &state,
        &order_status(
            "complete-stopped-fill",
            &action,
            &key,
            OrderStatus::Filled,
            "0.1",
        ),
        2,
    )
    .next;
    for (event, observation) in [
        (
            "complete-stop-fee",
            Observation::FeeCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("full"),
                qty: qty("0.1"),
            },
        ),
        (
            "complete-stop-settle",
            Observation::SettlementCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("full"),
                qty: qty("0.1"),
            },
        ),
    ] {
        let transition = apply(&state, &observe(event, observation), 3);
        assert!(
            !transition
                .actions
                .iter()
                .any(|a| matches!(a, ExternalAction::PlaceMakerOrder { .. }))
        );
        assert!(
            transition.next.strategies[&strategy()]
                .runtime
                .archived_rounds
                .is_empty()
        );
        state = transition.next;
    }
    let state = apply(
        &state,
        &control(
            "complete-stopped",
            ControlCommand::StopProgress {
                all_orders_terminal: true,
                no_unknown_requests: true,
            },
        ),
        4,
    )
    .next;
    let transition = apply(
        &state,
        &control("complete-resume", ControlCommand::Resume),
        5,
    );
    assert_eq!(
        transition.next.strategies[&strategy()]
            .runtime
            .archived_rounds
            .len(),
        1
    );
    assert_eq!(transition.actions.iter().filter(|a| matches!(a, ExternalAction::PlaceMakerOrder {action_key, side: OrderSide::Buy, ..} if action_key.grid_id == action.grid_id)).count(), 1);
    let mut state = transition.next;
    for event in [
        book("complete-resume-book", "101", 6),
        control("complete-resume-min", ControlCommand::CheckMinimum),
        observe(
            "complete-resume-duplicate-fee",
            Observation::FeeCompleted {
                run_id: action.run_id,
                grid_id: action.grid_id.clone(),
                round_id: action.round_id,
                order_key: key,
                slice_id: SliceId::new("full"),
                qty: qty("0.1"),
            },
        ),
    ] {
        let transition = apply(&state, &event, 6);
        assert!(!transition.actions.iter().any(|a| matches!(a, ExternalAction::PlaceMakerOrder {action_key, ..} if action_key.grid_id == action.grid_id)));
        assert_eq!(
            transition.next.strategies[&strategy()]
                .runtime
                .archived_rounds
                .len(),
            1
        );
        state = transition.next;
    }
}

#[test]
fn round6_buy_ws_identity_survives_ack_without_exchange_id() {
    let (state, _) = first_sell();
    let (action, pending) = state.strategies[&strategy()]
        .runtime
        .pending_buys
        .iter()
        .next()
        .unwrap();
    let action = action.clone();
    let pending = pending.clone();
    let state = apply(
        &state,
        &observe(
            "identity-first-fill",
            Observation::Fill(fill(
                &pending.client_order_id,
                "first-trade",
                "0.04",
                "3.6",
                "0",
            )),
        ),
        1,
    )
    .next;
    let real = OrderKey::new(
        account(),
        instrument("BTC"),
        &pending.client_order_id,
        Some("real-order".to_owned()),
    );
    let state = apply(
        &state,
        &order_status(
            "identity-known-ws",
            &action,
            &real,
            OrderStatus::PartiallyFilled,
            "0.04",
        ),
        2,
    )
    .next;
    let transition = apply(
        &state,
        &control(
            "identity-missing-ack",
            ControlCommand::ActionResult {
                action_key: action.clone(),
                order_key: OrderKey::new(
                    account(),
                    instrument("BTC"),
                    &pending.client_order_id,
                    None,
                ),
                outcome: ActionOutcome::Confirmed,
            },
        ),
        3,
    );
    let buy = transition.next.strategies[&strategy()].runtime.cells[&action.grid_id]
        .buy
        .as_ref()
        .unwrap();
    assert_eq!(buy.key, real);
    assert_eq!(buy.filled_qty, qty("0.04"));
}

#[test]
fn round7_stop_preserves_already_known_cancel_and_late_fees() {
    let (state, sell) = first_sell();
    let (action, key) = order_identity(&sell);
    let state = apply(&state, &listed("listed", &sell, 0, 0), 0).next;
    let state = apply(&state, &book("lower", "100.5", 60_000), 60_000).next;
    let state = apply(
        &state,
        &environment("timeout", EnvironmentChange::Time(TimestampMillis(60_000))),
        60_000,
    )
    .next;
    let state = apply(
        &state,
        &observe(
            "cancel-final",
            Observation::CancelOutcome {
                order_key: key.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                terminal: true,
                final_filled_qty: qty("0.04"),
                fees_complete: false,
            },
        ),
        60_001,
    )
    .next;
    assert_eq!(
        state.strategies[&strategy()].runtime.reprice[&action.grid_id].state,
        grid_core::model::order::RepriceState::TerminalConfirmed,
    );
    let fees = observe(
        "fees",
        Observation::FeeCompleted {
            run_id: action.run_id.clone(),
            grid_id: action.grid_id.clone(),
            round_id: action.round_id.clone(),
            order_key: key.clone(),
            slice_id: SliceId::new("partial"),
            qty: qty("0.04"),
        },
    );
    assert_eq!(sell_count(&apply(&state, &fees, 60_003)), 1);
    let stopped = apply(&state, &control("stop", ControlCommand::Stop), 60_002);
    assert!(
        !stopped
            .actions
            .iter()
            .any(|a| matches!(a, ExternalAction::CancelOrder { key: k, .. } if *k == key)),
        "已知终态不重复撤单"
    );
    let fee_done = apply(&stopped.next, &fees, 60_003);
    assert_eq!(sell_count(&fee_done), 0);
    let settled = apply(
        &fee_done.next,
        &observe(
            "settlement",
            Observation::SettlementCompleted {
                run_id: action.run_id.clone(),
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key.clone(),
                slice_id: SliceId::new("partial"),
                qty: qty("0.04"),
            },
        ),
        60_004,
    );
    assert_eq!(sell_count(&settled), 0);
    let state = apply(
        &settled.next,
        &control(
            "stopped",
            ControlCommand::StopProgress {
                all_orders_terminal: true,
                no_unknown_requests: true,
            },
        ),
        60_005,
    )
    .next;
    let resumed = apply(&state, &control("resume", ControlCommand::Resume), 60_006);
    assert_eq!(sell_count(&resumed), 1);
    let replacement = placed_sell(&resumed);
    assert!(matches!(&replacement, ExternalAction::PlaceMakerOrder {
        qty: q, price: p, maker_only: true, ..
    } if *q == qty("0.06") && *p == price("100.5")));
    assert_ne!(
        order_identity(&replacement).1.client_order_id,
        key.client_order_id
    );
    let round = resumed.next.strategies[&strategy()].runtime.cells[&action.grid_id]
        .round
        .as_ref()
        .unwrap();
    assert_eq!(
        round.sell_attempts[&key.client_order_id].filled_qty,
        qty("0.04")
    );
    let fresh = apply(&resumed.next, &book("fresh", "100.5", 60_007), 60_007);
    let minimum = apply(
        &fresh.next,
        &control("minimum", ControlCommand::CheckMinimum),
        60_008,
    );
    assert_eq!(sell_count(&fresh) + sell_count(&minimum), 0);
}

#[test]
fn round7_stopped_cancelled_target_sell_must_resume_its_batch() {
    for ask in ["100", "101", "99.99"] {
        let (state, initial) = started();
        let state = apply(&state, &book("target-book", "100", 1), 1).next;
        let (buy_action, buy_key) = order_identity(&initial);
        let bought = apply(
            &state,
            &order_status(
                "buy-at-target",
                &buy_action,
                &buy_key,
                OrderStatus::Filled,
                "0.1",
            ),
            2,
        );
        let sell = placed_sell(&bought);
        let (action, key) = order_identity(&sell);
        let state = apply(&bought.next, &listed("listed-target", &sell, 0, 3), 3).next;
        let stop = apply(&state, &control("stop-target", ControlCommand::Stop), 4);
        assert!(
            stop.actions
                .iter()
                .any(|a| matches!(a, ExternalAction::CancelOrder { key: k, .. } if *k == key))
        );
        let canceled = apply(
            &stop.next,
            &observe(
                "cancel-target",
                Observation::CancelOutcome {
                    grid_id: action.grid_id.clone(),
                    round_id: action.round_id.clone(),
                    order_key: key.clone(),
                    terminal: true,
                    final_filled_qty: qty("0"),
                    fees_complete: true,
                },
            ),
            5,
        );
        assert_eq!(sell_count(&canceled), 0);
        let state = apply(
            &canceled.next,
            &control(
                "stopped-target",
                ControlCommand::StopProgress {
                    all_orders_terminal: true,
                    no_unknown_requests: true,
                },
            ),
            6,
        )
        .next;
        let before_resume = apply(&state, &book("resume-book", ask, 7), 7);
        assert_eq!(sell_count(&before_resume), 0);
        let resume = apply(
            &before_resume.next,
            &control("resume-target", ControlCommand::Resume),
            8,
        );
        assert_eq!(sell_count(&resume), 1, "旧单已撤，卖一 {ask} 应恢复卖出");
        let replacement = placed_sell(&resume);
        assert!(
            !resume.next.strategies[&strategy()].runtime.reprice[&action.grid_id]
                .replacement_after_stop,
            "新代次不能继承停止恢复例外"
        );
        assert!(matches!(&replacement, ExternalAction::PlaceMakerOrder {
            price: p, qty: q, maker_only: true, ..
        } if *p == price(ask).max(price("100")) && *q == qty("0.1")));
        assert_ne!(
            order_identity(&replacement).1.client_order_id,
            key.client_order_id
        );
        let fresh = apply(&resume.next, &book("future-book", ask, 9), 9);
        assert_eq!(sell_count(&fresh), 0);
        assert_eq!(
            fresh.next.strategies[&strategy()].runtime.cells[&action.grid_id]
                .round
                .as_ref()
                .unwrap()
                .remaining_qty,
            qty("0.1")
        );
    }
}

#[test]
fn round7_buy_filled_while_stopping_must_get_sell_on_resume() {
    for (status, filled) in [
        (OrderStatus::Filled, "0.1"),
        (OrderStatus::Canceled, "0.04"),
    ] {
        let (state, initial) = started();
        let stop = apply(
            &state,
            &control("stop-before-buy-fill", ControlCommand::Stop),
            1,
        );
        let (action, key) = order_identity(&initial);
        let bought = apply(
            &stop.next,
            &order_status("race-buy-filled", &action, &key, status, filled),
            2,
        );
        assert_eq!(sell_count(&bought), 0);
        let state = apply(
            &bought.next,
            &control(
                "race-stop-done",
                ControlCommand::StopProgress {
                    all_orders_terminal: true,
                    no_unknown_requests: true,
                },
            ),
            3,
        )
        .next;
        let resumed = apply(&state, &control("race-resume", ControlCommand::Resume), 4);
        assert_eq!(sell_count(&resumed), 1);
        assert!(
            matches!(placed_sell(&resumed), ExternalAction::PlaceMakerOrder {
            qty: q, maker_only: true, ..
        } if q == qty(filled))
        );
        let fresh = apply(&resumed.next, &book("race-new-book", "101", 5), 5);
        let min = apply(
            &fresh.next,
            &control("race-min", ControlCommand::CheckMinimum),
            6,
        );
        assert_eq!(sell_count(&fresh) + sell_count(&min), 0);
        let recovering = apply(
            &min.next,
            &control("race-recover", ControlCommand::ManualRecover),
            7,
        );
        let recovered = apply(
            &recovering.next,
            &control("race-recovered", ControlCommand::RecoverComplete),
            8,
        );
        assert_eq!(sell_count(&recovered), 0, "重复恢复不能重复卖同一来源");
    }
}

#[test]
fn round7_reprice_context_without_resume_flag_remains_readable() {
    let (state, sell) = first_sell();
    let (action, _) = order_identity(&sell);
    let ctx = &state.strategies[&strategy()].runtime.reprice[&action.grid_id];
    let mut legacy = serde_json::to_value(ctx).unwrap();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("replacement_after_stop");
    let restored = serde_json::from_value::<grid_core::model::order::RepriceContext>(legacy);
    assert!(restored.is_ok(), "缺少新增标记的状态仍须可读: {restored:?}");
    assert!(!restored.unwrap().replacement_after_stop);
}

#[test]
fn round7_normal_reprice_still_waits_when_ask_rises_during_cancel() {
    let (state, sell) = first_sell();
    let (action, key) = order_identity(&sell);
    let state = apply(&state, &listed("normal-listed", &sell, 0, 0), 0).next;
    let state = apply(&state, &book("normal-lower", "100.5", 60_000), 60_000).next;
    let cancel = apply(
        &state,
        &environment(
            "normal-timeout",
            EnvironmentChange::Time(TimestampMillis(60_000)),
        ),
        60_000,
    );
    assert!(
        cancel
            .actions
            .iter()
            .any(|a| matches!(a, ExternalAction::CancelOrder { .. }))
    );
    let state = apply(&cancel.next, &book("normal-risen", "102", 60_001), 60_001).next;
    let confirmed = apply(
        &state,
        &observe(
            "normal-cancel-done",
            Observation::CancelOutcome {
                grid_id: action.grid_id.clone(),
                round_id: action.round_id.clone(),
                order_key: key,
                terminal: true,
                final_filled_qty: qty("0"),
                fees_complete: true,
            },
        ),
        60_002,
    );
    assert_eq!(sell_count(&confirmed), 0, "普通追价不主动抬价");
    let lower = apply(
        &confirmed.next,
        &book("normal-lower-again", "100.5", 60_003),
        60_003,
    );
    assert_eq!(sell_count(&lower), 1);
}
