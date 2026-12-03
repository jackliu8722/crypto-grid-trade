mod polling_support;
use grid_core::model::ids::*;
use grid_core::model::order::OrderSide;
use grid_core::polling::*;
use polling_support::*;

fn places(p: &CyclePlan, side: OrderSide) -> Vec<&PollingOrder> {
    p.actions
        .iter()
        .filter_map(|a| match a {
            PollingAction::Place { order, .. } if order.side == side => Some(order),
            _ => None,
        })
        .collect()
}
#[test]
fn a03_startup_selects_nearest_lower_points_and_persists_intents() {
    let p = initial();
    let buys = places(&p, OrderSide::Buy);
    assert_eq!(buys.len(), 2);
    assert_eq!(buys[0].price, "940".parse().unwrap());
    assert_eq!(buys[1].price, "930".parse().unwrap());
    assert_ne!(buys[0].qty, buys[1].qty);
    assert!(places(&p, OrderSide::Sell).is_empty());
    let restored: PollingState =
        serde_json::from_str(&serde_json::to_string(&p.state).unwrap()).unwrap();
    assert_eq!(restored, p.state);
    let again = plan_cycle(
        &restored,
        &config(),
        &rules(),
        &CycleObservation {
            open_orders: vec![],
            known_orders: vec![],
            book: book(&restored, "945", "946"),
            now: TimestampMillis(100001),
        },
    )
    .unwrap();
    assert!(again.actions.is_empty()); // 未核实占位不因空列表消失。
}
#[test]
fn a04_a05_a23_all_fills_are_merged_before_one_deficit_calculation() {
    let s = state();
    let mut cfg = config();
    cfg.initial_buy_levels = 3;
    let first = plan_cycle(&s, &cfg, &rules(), &observe_with_book(&s, "945", "946")).unwrap();
    let mut obs = observe(&first.state);
    // 两笔同时成交，保留一笔活动买单作为已定义的最低参照。
    for o in first.state.orders.iter().take(2) {
        replace_observation(
            &mut obs,
            terminal(
                o,
                PollingStatus::Filled,
                &o.qty.to_string(),
                &notional(o.price, o.qty).unwrap().to_string(),
                "BTC",
                "0",
            ),
        );
    }
    let p = plan_cycle(&first.state, &cfg, &rules(), &obs).unwrap();
    assert_eq!(places(&p, OrderSide::Sell).len(), 2);
    assert_eq!(places(&p, OrderSide::Buy).len(), 2);
    assert!(
        places(&p, OrderSide::Buy)
            .iter()
            .all(|o| o.price < "930".parse().unwrap())
    );
    let mut cfg = config();
    cfg.initial_buy_levels = 1;
    let mut obs = observe(&first.state);
    let o = &first.state.orders[0];
    replace_observation(
        &mut obs,
        terminal(
            o,
            PollingStatus::Filled,
            &o.qty.to_string(),
            &notional(o.price, o.qty).unwrap().to_string(),
            "USDT",
            "0",
        ),
    );
    let p = plan_cycle(&first.state, &cfg, &rules(), &obs).unwrap();
    assert_eq!(places(&p, OrderSide::Sell).len(), 1);
    assert!(places(&p, OrderSide::Buy).is_empty());
}
#[test]
fn incomplete_fills_or_fees_keep_buy_slot_and_cost_until_completed() {
    let first = initial();
    for missing in ["page", "fee", "quantity"] {
        let o = &first.state.orders[0];
        let mut final_obs = terminal(
            o,
            PollingStatus::Filled,
            &o.qty.to_string(),
            &notional(o.price, o.qty).unwrap().to_string(),
            "BTC",
            "0.0001",
        );
        match missing {
            "page" => final_obs.details_complete = false,
            "fee" => final_obs.fills[0].fee = None,
            _ => final_obs.fills.clear(),
        }
        let mut obs = observe(&first.state);
        replace_observation(&mut obs, final_obs);
        let p = plan_cycle(&first.state, &config(), &rules(), &obs).unwrap();
        assert!(places(&p, OrderSide::Sell).is_empty());
        assert!(p.state.batches.is_empty());
        let mut obs = observe(&p.state);
        replace_observation(
            &mut obs,
            terminal(
                o,
                PollingStatus::Filled,
                &o.qty.to_string(),
                &notional(o.price, o.qty).unwrap().to_string(),
                "BTC",
                "0.0001",
            ),
        );
        let completed = plan_cycle(&p.state, &config(), &rules(), &obs).unwrap();
        assert_eq!(places(&completed, OrderSide::Sell).len(), 1);
        assert_eq!(completed.state.orders[0].gross_qty().unwrap(), o.qty);
    }
}
#[test]
fn a06_sell_completion_rebuys_original_cell_once_across_restart() {
    let bought = buy_filled();
    let sell = places(&bought, OrderSide::Sell)[0];
    let mut obs = observe(&bought.state);
    replace_observation(
        &mut obs,
        terminal(
            sell,
            PollingStatus::Filled,
            &sell.qty.to_string(),
            &notional(sell.price, sell.qty).unwrap().to_string(),
            "USDT",
            "0",
        ),
    );
    let p = plan_cycle(&bought.state, &config(), &rules(), &obs).unwrap();
    let buys = places(&p, OrderSide::Buy);
    assert_eq!(buys.len(), 1);
    assert_eq!(buys[0].price, "940".parse().unwrap());
    assert!(p.state.batches[0].complete);
    let restored = serde_json::from_str(&serde_json::to_string(&p.state).unwrap()).unwrap();
    let mut again_obs = observe(&restored);
    again_obs.known_orders = obs.known_orders.clone();
    let again = plan_cycle(&restored, &config(), &rules(), &again_obs).unwrap();
    assert!(places(&again, OrderSide::Buy).is_empty());
}
#[test]
fn a07_a18_manual_cancel_is_skipped_and_foreign_orders_never_adopted() {
    let first = initial();
    let mut obs = observe(&first.state);
    let o = &first.state.orders[0];
    replace_observation(
        &mut obs,
        terminal(o, PollingStatus::Canceled, "0", "0", "BTC", "0"),
    );
    let mut manual = obs.open_orders[0].clone();
    manual.key.client_order_id = "manual".into();
    obs.open_orders.push(manual);
    let p = plan_cycle(&first.state, &config(), &rules(), &obs).unwrap();
    assert_eq!(places(&p, OrderSide::Buy).len(), 1);
    assert_eq!(places(&p, OrderSide::Buy)[0].price, "920".parse().unwrap());
    assert!(p.state.cells[4].manual_cancelled);
    assert!(
        !p.state
            .orders
            .iter()
            .any(|o| o.key.client_order_id == "manual")
    );
}
#[test]
fn a11_a12_cancel_only_then_replace_next_cycle_without_multiplying_ratio_again() {
    let bought = buy_filled();
    let sell = places(&bought, OrderSide::Sell)[0];
    let mut obs = observe(&bought.state);
    obs.now = TimestampMillis(160000);
    obs.book = book(&bought.state, "935", "940");
    let canceled = plan_cycle(&bought.state, &config(), &rules(), &obs).unwrap();
    assert_eq!(
        canceled
            .actions
            .iter()
            .filter(|a| matches!(a, PollingAction::Cancel { .. }))
            .count(),
        1
    );
    assert!(places(&canceled, OrderSide::Sell).is_empty());
    let waiting = plan_cycle(&canceled.state, &config(), &rules(), &obs).unwrap();
    assert!(places(&waiting, OrderSide::Sell).is_empty());
    let mut obs2 = observe(&canceled.state);
    obs2.now = obs.now;
    obs2.book = obs.book.clone();
    replace_observation(
        &mut obs2,
        terminal(
            sell,
            PollingStatus::Canceled,
            "0.030",
            "28.38",
            "USDT",
            "0.01",
        ),
    );
    let replaced = plan_cycle(&canceled.state, &config(), &rules(), &obs2).unwrap();
    let replacement = places(&replaced, OrderSide::Sell)[0];
    assert_eq!(
        replacement.qty,
        sell.qty.checked_sub("0.030".parse().unwrap()).unwrap()
    );
    assert_eq!(replacement.price, "950".parse().unwrap());
    assert_eq!(replacement.listed_at, obs2.now);
    for (ask, now) in [("970", 160000), ("980", 160000), ("940", 159999)] {
        let mut obs = observe(&bought.state);
        obs.book = book(&bought.state, "935", ask);
        obs.now = TimestampMillis(now);
        let p = plan_cycle(&bought.state, &config(), &rules(), &obs).unwrap();
        assert!(
            !p.actions
                .iter()
                .any(|a| matches!(a, PollingAction::Cancel { .. }))
        );
    }
}
#[test]
fn a17_a19_budget_and_out_of_range_block_only_buys() {
    let first = initial();
    let o = &first.state.orders[0];
    let mut obs = observe(&first.state);
    replace_observation(
        &mut obs,
        terminal(
            o,
            PollingStatus::Filled,
            &o.qty.to_string(),
            &notional(o.price, o.qty).unwrap().to_string(),
            "BNB",
            "0.001",
        ),
    );
    for outside in [false, true] {
        let mut cfg = config();
        cfg.strategy_budget = "1".parse().unwrap();
        if outside {
            obs.book = book(&first.state, "1200", "1201");
        }
        let p = plan_cycle(&first.state, &cfg, &rules(), &obs).unwrap();
        assert!(places(&p, OrderSide::Buy).is_empty());
        assert_eq!(places(&p, OrderSide::Sell).len(), 1);
    }
}
#[test]
fn a22_actions_are_fixed_to_the_single_snapshot_and_tick_ceiling() {
    let first = initial();
    let o = &first.state.orders[0];
    let mut obs = observe(&first.state);
    obs.book = book(&first.state, "945", "950.001");
    replace_observation(
        &mut obs,
        terminal(
            o,
            PollingStatus::Filled,
            &o.qty.to_string(),
            &notional(o.price, o.qty).unwrap().to_string(),
            "BTC",
            "0",
        ),
    );
    let p = plan_cycle(&first.state, &config(), &rules(), &obs).unwrap();
    assert_eq!(
        places(&p, OrderSide::Sell)[0].price,
        "950.01".parse().unwrap()
    );
    obs.book.best_ask = "999".parse().unwrap();
    assert_eq!(
        places(&p, OrderSide::Sell)[0].price,
        "950.01".parse().unwrap()
    );
}
#[test]
fn stopped_partial_dust_and_pending_cancel_preserve_sources() {
    let first = initial();
    let o = &first.state.orders[0];
    let mut obs = observe(&first.state);
    replace_observation(
        &mut obs,
        terminal(o, PollingStatus::Canceled, "0.001", "0.94", "BTC", "0.0001"),
    );
    let mut stopped = first.state.clone();
    stopped.stopped = true;
    let p = plan_cycle(&stopped, &config(), &rules(), &obs).unwrap();
    assert!(places(&p, OrderSide::Sell).is_empty());
    assert!(places(&p, OrderSide::Buy).is_empty());
    assert_eq!(p.state.batches.len(), 1);
    assert_eq!(p.state.cells[4].phase, GridPhase::AwaitingSell);
    let mut active = p.state;
    active.stopped = false;
    let next = plan_cycle(&active, &config(), &rules(), &observe(&active)).unwrap();
    assert!(places(&next, OrderSide::Sell).is_empty());
    assert!(!next.state.batches[0].complete);
}
#[test]
fn startup_zero_candidates_is_waiting_and_does_not_reject_static_grid() {
    let s = state();
    let mut obs = observe(&s);
    obs.book = book(&s, "900", "901");
    let p = plan_cycle(&s, &config(), &rules(), &obs).unwrap();
    assert!(p.actions.is_empty());
    obs.book = book(&s, "915", "916");
    let p = plan_cycle(&p.state, &config(), &rules(), &obs).unwrap();
    assert_eq!(places(&p, OrderSide::Buy).len(), 2);
}

#[test]
fn definitive_buy_rejection_retries_same_grid_next_cycle_with_new_snapshot() {
    let first = initial();
    let rejected = &first.state.orders[0];
    let mut obs = observe(&first.state);
    replace_observation(
        &mut obs,
        terminal(rejected, PollingStatus::Rejected, "0", "0", "BTC", "0"),
    );
    let p = plan_cycle(&first.state, &config(), &rules(), &obs).unwrap();
    let buys = places(&p, OrderSide::Buy);
    assert_eq!(buys.len(), 1);
    assert_eq!(buys[0].price, rejected.price);
    assert_ne!(buys[0].key.client_order_id, rejected.key.client_order_id);
}

#[test]
fn sell_history_is_counted_once_across_multiple_replacements() {
    let bought = buy_filled();
    let sell = places(&bought, OrderSide::Sell)[0];
    let mut obs = observe(&bought.state);
    replace_observation(
        &mut obs,
        terminal(
            sell,
            PollingStatus::Canceled,
            "0.030",
            "29.1",
            "USDT",
            "0.01",
        ),
    );
    let replaced = plan_cycle(&bought.state, &config(), &rules(), &obs).unwrap();
    let next_sell = places(&replaced, OrderSide::Sell)[0];
    let mut obs2 = observe(&replaced.state);
    obs2.known_orders = obs.known_orders;
    replace_observation(
        &mut obs2,
        terminal(
            next_sell,
            PollingStatus::Filled,
            &next_sell.qty.to_string(),
            &notional(next_sell.price, next_sell.qty)
                .unwrap()
                .to_string(),
            "USDT",
            "0",
        ),
    );
    let done = plan_cycle(&replaced.state, &config(), &rules(), &obs2).unwrap();
    assert!(done.state.batches[0].complete);
    assert_eq!(
        done.state.batches[0].sold_qty,
        done.state.batches[0].planned_sell
    );
    assert_eq!(places(&done, OrderSide::Buy).len(), 1);
    assert_eq!(done.state.batches[0].sell_order_ids.len(), 2);
}

#[test]
fn pending_cancel_and_missing_terminal_details_never_create_replacement() {
    let bought = buy_filled();
    let sell = places(&bought, OrderSide::Sell)[0];
    let mut obs = observe(&bought.state);
    replace_observation(
        &mut obs,
        observed(sell, PollingStatus::PendingCancel, "0", "0", vec![], false),
    );
    let p = plan_cycle(&bought.state, &config(), &rules(), &obs).unwrap();
    assert!(places(&p, OrderSide::Sell).is_empty());
    let mut obs2 = observe(&p.state);
    replace_observation(
        &mut obs2,
        observed(
            sell,
            PollingStatus::Canceled,
            "0.030",
            "29.1",
            vec![],
            false,
        ),
    );
    let waiting = plan_cycle(&p.state, &config(), &rules(), &obs2).unwrap();
    assert!(places(&waiting, OrderSide::Sell).is_empty());
    assert!(!waiting.state.batches[0].complete);
}

#[test]
fn foreign_identity_and_excess_terminal_facts_fail_without_mutating_input() {
    let first = initial();
    let before = first.state.clone();
    let mut obs = observe(&first.state);
    obs.open_orders[0].key.exchange_order_id = Some("one".into());
    obs.open_orders[0].cumulative_qty = "999".parse().unwrap();
    assert!(plan_cycle(&first.state, &config(), &rules(), &obs).is_err());
    assert_eq!(first.state, before);
}

#[test]
fn terminal_buy_waiting_for_details_keeps_source_but_not_active_buy_count() {
    let first = initial();
    let o = &first.state.orders[0];
    let mut obs = observe(&first.state);
    let mut filled = terminal(
        o,
        PollingStatus::Filled,
        &o.qty.to_string(),
        &notional(o.price, o.qty).unwrap().to_string(),
        "BTC",
        "0",
    );
    filled.details_complete = false;
    replace_observation(&mut obs, filled);
    let p = plan_cycle(&first.state, &config(), &rules(), &obs).unwrap();
    assert!(places(&p, OrderSide::Sell).is_empty());
    assert_eq!(places(&p, OrderSide::Buy).len(), 1);
    assert_eq!(places(&p, OrderSide::Buy)[0].price, "920".parse().unwrap());
    assert_eq!(p.state.cells[4].phase, GridPhase::BuyOpen);
    assert!(p.state.batches.is_empty());
}

#[test]
fn persisted_state_with_invalid_references_or_reused_ids_returns_error() {
    let first = buy_filled();
    let mut broken = first.state.clone();
    broken.cells[4].batch_index = Some(999);
    assert!(plan_cycle(&broken, &config(), &rules(), &observe(&broken)).is_err());
    let mut broken = initial().state;
    broken.orders.push(broken.orders[0].clone());
    assert!(plan_cycle(&broken, &config(), &rules(), &observe(&broken)).is_err());
    let mut broken = initial().state;
    broken.sequence.next = 1;
    let mut obs = observe(&broken);
    let o = &broken.orders[0];
    replace_observation(
        &mut obs,
        terminal(
            o,
            PollingStatus::Filled,
            &o.qty.to_string(),
            &notional(o.price, o.qty).unwrap().to_string(),
            "BTC",
            "0",
        ),
    );
    assert!(plan_cycle(&broken, &config(), &rules(), &obs).is_err());
}

#[test]
fn zero_active_buys_continue_below_persisted_reference() {
    let first = initial();
    let mut obs = observe(&first.state);
    for o in &first.state.orders {
        replace_observation(
            &mut obs,
            terminal(
                o,
                PollingStatus::Filled,
                &o.qty.to_string(),
                &notional(o.price, o.qty).unwrap().to_string(),
                "BTC",
                "0",
            ),
        );
    }
    let p = plan_cycle(&first.state, &config(), &rules(), &obs).unwrap();
    // 用户确认：没有活动买单时沿用持久化最低买点，不重新按盘口铺单。
    assert_eq!(places(&p, OrderSide::Sell).len(), 2);
    let buys = places(&p, OrderSide::Buy);
    assert_eq!(
        buys.iter().map(|o| o.price).collect::<Vec<_>>(),
        vec!["920".parse().unwrap(), "910".parse().unwrap()]
    );
    assert_eq!(p.state.lowest_buy_index, Some(1));
}

#[test]
fn duplicated_batch_source_or_historical_sell_identity_is_rejected() {
    let first = buy_filled();
    let mut broken = first.state.clone();
    broken.cells[0].phase = GridPhase::AwaitingSell;
    broken.cells[0].batch_index = Some(0);
    assert!(plan_cycle(&broken, &config(), &rules(), &observe(&broken)).is_err());
    let mut broken = first.state;
    let sell_id = broken.batches[0].sell_order_ids[0].clone();
    broken.batches[0].sell_order_ids.push(sell_id);
    assert!(plan_cycle(&broken, &config(), &rules(), &observe(&broken)).is_err());
}

#[test]
fn zero_active_reference_survives_json_restart_and_changed_book() {
    let first = initial();
    let mut obs = observe(&first.state);
    for o in &first.state.orders {
        replace_observation(
            &mut obs,
            terminal(
                o,
                PollingStatus::Filled,
                &o.qty.to_string(),
                &notional(o.price, o.qty).unwrap().to_string(),
                "BTC",
                "0",
            ),
        );
    }
    // 预算本轮不够补买，仍记录成交和原来的最低买点。
    let mut cfg = config();
    cfg.strategy_budget = "1".parse().unwrap();
    let waiting = plan_cycle(&first.state, &cfg, &rules(), &obs).unwrap();
    assert!(places(&waiting, OrderSide::Buy).is_empty());
    assert_eq!(waiting.state.lowest_buy_index, Some(3));
    let restored: PollingState =
        serde_json::from_str(&serde_json::to_string(&waiting.state).unwrap()).unwrap();
    let mut obs = observe(&restored);
    obs.book = book(&restored, "955", "956");
    let resumed = plan_cycle(&restored, &config(), &rules(), &obs).unwrap();
    assert_eq!(
        places(&resumed, OrderSide::Buy)
            .iter()
            .map(|o| o.price)
            .collect::<Vec<_>>(),
        vec!["920".parse().unwrap(), "910".parse().unwrap()]
    );
    let again = plan_cycle(
        &resumed.state,
        &config(),
        &rules(),
        &observe(&resumed.state),
    )
    .unwrap();
    assert!(places(&again, OrderSide::Buy).is_empty());
}

#[test]
fn all_buys_manually_canceled_continue_lower_and_stop_at_grid_bottom() {
    let first = initial();
    let mut obs = observe(&first.state);
    for o in &first.state.orders {
        replace_observation(
            &mut obs,
            terminal(o, PollingStatus::Canceled, "0", "0", "BTC", "0"),
        );
    }
    let lower = plan_cycle(&first.state, &config(), &rules(), &obs).unwrap();
    assert_eq!(
        places(&lower, OrderSide::Buy)
            .iter()
            .map(|o| o.price)
            .collect::<Vec<_>>(),
        vec!["920".parse().unwrap(), "910".parse().unwrap()]
    );
    let mut obs = observe(&lower.state);
    for o in lower
        .state
        .orders
        .iter()
        .filter(|o| !o.status.is_terminal())
    {
        replace_observation(
            &mut obs,
            terminal(o, PollingStatus::Canceled, "0", "0", "BTC", "0"),
        );
    }
    let bottom = plan_cycle(&lower.state, &config(), &rules(), &obs).unwrap();
    assert_eq!(places(&bottom, OrderSide::Buy).len(), 1);
    assert_eq!(
        places(&bottom, OrderSide::Buy)[0].price,
        "900".parse().unwrap()
    );
    let mut obs = observe(&bottom.state);
    let o = places(&bottom, OrderSide::Buy)[0];
    replace_observation(
        &mut obs,
        terminal(o, PollingStatus::Canceled, "0", "0", "BTC", "0"),
    );
    let exhausted = plan_cycle(&bottom.state, &config(), &rules(), &obs).unwrap();
    assert!(places(&exhausted, OrderSide::Buy).is_empty());
    assert_eq!(exhausted.state.lowest_buy_index, Some(0));
}

#[test]
fn inconsistent_persisted_cell_ownership_is_rejected_before_new_orders() {
    for case in 0..6 {
        let mut s = initial().state;
        match case {
            0 => s.cells[3].phase = GridPhase::Idle,
            1 => s.cells[3].phase = GridPhase::AwaitingRebuy,
            2 => s.cells[2] = s.cells[3].clone(),
            3 => s.orders[1].side = OrderSide::Sell,
            4 => s.orders[1].target_price = s.prices[2],
            _ => s.cells[3].phase = GridPhase::AwaitingSell,
        }
        assert!(
            plan_cycle(&s, &config(), &rules(), &observe(&s)).is_err(),
            "case {case}"
        );
    }
    for case in 0..3 {
        let mut s = buy_filled().state;
        match case {
            0 => s.cells[4].phase = GridPhase::Idle,
            1 => s.cells[4].batch_index = None,
            _ => s.batches[0].complete = true,
        }
        assert!(
            plan_cycle(&s, &config(), &rules(), &observe(&s)).is_err(),
            "batch case {case}"
        );
    }
}

#[test]
fn changed_rules_keep_known_facts_and_wait_for_legal_new_actions() {
    let first = initial();
    let mut changed = rules();
    changed.min_quote_amount = "101".parse().unwrap();
    let mut obs = observe(&first.state);
    let buy = &first.state.orders[0];
    replace_observation(
        &mut obs,
        terminal(
            buy,
            PollingStatus::Filled,
            &buy.qty.to_string(),
            &notional(buy.price, buy.qty).unwrap().to_string(),
            "BTC",
            "0",
        ),
    );
    let plan = plan_cycle(&first.state, &config(), &changed, &obs).unwrap();
    assert_eq!(plan.state.batches.len(), 1);
    assert_eq!(plan.state.cells[4].phase, GridPhase::AwaitingSell);
    assert!(plan.actions.is_empty());
    assert_eq!(plan.state.orders[0].status, PollingStatus::Filled);
    assert!(budget_used(&plan.state).unwrap().get() > rust_decimal::Decimal::ZERO);
    // The same rules must still reject a fresh configuration before any order exists.
    let fresh = state();
    assert!(plan_cycle(&fresh, &config(), &changed, &observe(&fresh)).is_err());
}

#[test]
fn awaiting_sell_cannot_hide_an_active_sell_or_a_false_completed_batch() {
    for case in 0..3 {
        let mut s = buy_filled().state;
        match case {
            0 => s.cells[4].phase = GridPhase::AwaitingSell,
            1 => {
                s.cells[4].phase = GridPhase::AwaitingRebuy;
                s.batches[0].complete = true;
            }
            _ => {
                s.batches[0].actual_received = "1".parse().unwrap();
            }
        }
        assert!(
            plan_cycle(&s, &config(), &rules(), &observe(&s)).is_err(),
            "case {case}"
        );
    }
}

#[test]
fn persisted_sold_quantity_must_cover_terminal_sell_facts_before_replacement() {
    let bought = buy_filled();
    let sell = places(&bought, OrderSide::Sell)[0];
    let mut obs = observe(&bought.state);
    replace_observation(
        &mut obs,
        terminal(sell, PollingStatus::Canceled, "0.03", "29.1", "USDT", "0"),
    );
    let mut cfg = config();
    cfg.strategy_budget = "1".parse().unwrap();
    let mut constrained = rules();
    constrained.min_qty = "0.1".parse().unwrap();
    let waiting = plan_cycle(&bought.state, &cfg, &constrained, &obs).unwrap();
    assert_eq!(waiting.state.cells[4].phase, GridPhase::AwaitingSell);
    assert_eq!(waiting.state.batches[0].sold_qty, "0.03".parse().unwrap());
    let mut corrupt = waiting.state;
    corrupt.batches[0].sold_qty = "0".parse().unwrap();
    assert!(plan_cycle(&corrupt, &cfg, &rules(), &observe(&corrupt)).is_err());
}

#[test]
fn persisted_order_facts_must_be_valid_before_they_can_fund_new_actions() {
    let first = initial();
    let buy = &first.state.orders[0];
    let mut obs = observe(&first.state);
    replace_observation(
        &mut obs,
        terminal(
            buy,
            PollingStatus::Filled,
            &buy.qty.to_string(),
            &notional(buy.price, buy.qty).unwrap().to_string(),
            "BTC",
            "0",
        ),
    );
    let mut constrained = rules();
    constrained.min_qty = "0.2".parse().unwrap();
    let waiting = plan_cycle(&first.state, &config(), &constrained, &obs)
        .unwrap()
        .state;
    assert_eq!(waiting.cells[4].phase, GridPhase::AwaitingSell);
    validate_polling_state(&waiting).unwrap();
    for case in 0..4 {
        let mut corrupt = waiting.clone();
        match case {
            0 => corrupt.orders[0].qty = "0.001".parse().unwrap(),
            1 => corrupt.orders[0].fills[0].key.account.account_id = "foreign".into(),
            2 => {
                // Duplicate identities with unchanged aggregate quantities still are not two trades.
                let fill = &mut corrupt.orders[0].fills[0];
                fill.qty = "0.053".parse().unwrap();
                fill.quote = "49.82".parse().unwrap();
                let duplicate = fill.clone();
                corrupt.orders[0].fills.push(duplicate);
            }
            _ => corrupt.orders[1].final_qty = Some("1".parse().unwrap()),
        }
        assert!(validate_polling_state(&corrupt).is_err(), "case {case}");
        assert!(
            plan_cycle(&corrupt, &config(), &rules(), &observe(&corrupt)).is_err(),
            "case {case}"
        );
    }
}

#[test]
fn changed_tick_rebuy_checks_the_aligned_actual_sell_price() {
    let first = initial();
    let buy = &first.state.orders[1];
    assert_eq!(buy.price, "930".parse().unwrap());
    let mut changed = rules();
    changed.price_tick = "0.03".parse().unwrap();
    let mut obs = observe_with_book(&first.state, "935", "936");
    replace_observation(
        &mut obs,
        terminal(buy, PollingStatus::Rejected, "0", "0", "BTC", "0"),
    );
    let retried = plan_cycle(&first.state, &config(), &changed, &obs).unwrap();
    let rebuy = places(&retried, OrderSide::Buy);
    assert_eq!(rebuy.len(), 1);
    assert_eq!(rebuy[0].price, buy.price);
    let mut obs = observe_with_book(&retried.state, "935", "936");
    replace_observation(
        &mut obs,
        terminal(
            rebuy[0],
            PollingStatus::Filled,
            &rebuy[0].qty.to_string(),
            &notional(rebuy[0].price, rebuy[0].qty).unwrap().to_string(),
            "BTC",
            "0",
        ),
    );
    let sold = plan_cycle(&retried.state, &config(), &changed, &obs).unwrap();
    let sells = places(&sold, OrderSide::Sell);
    assert_eq!(sells.len(), 1);
    assert_eq!(sells[0].price, "940.02".parse().unwrap());
    assert_eq!(sells[0].target_price, "940".parse().unwrap());
    assert_eq!(sold.state.prices, first.state.prices);
}

#[test]
fn rebuy_sell_notional_uses_the_current_ask_instead_of_raw_target() {
    let first = initial();
    let buy = &first.state.orders[1];
    let mut changed = rules();
    // Buy notional is 99.51; selling at the fixed 940 target is only 98.7.
    changed.min_quote_amount = "99".parse().unwrap();
    let mut obs = observe_with_book(&first.state, "945", "960");
    replace_observation(
        &mut obs,
        terminal(buy, PollingStatus::Rejected, "0", "0", "BTC", "0"),
    );
    let retried = plan_cycle(&first.state, &config(), &changed, &obs).unwrap();
    let rebuy = places(&retried, OrderSide::Buy);
    assert_eq!(rebuy.len(), 1);
    assert_eq!(rebuy[0].price, buy.price);
}
