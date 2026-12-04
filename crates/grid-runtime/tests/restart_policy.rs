#[path = "../../grid-core/tests/polling_support/mod.rs"]
mod domain;
mod support;

use exchange_api::{FillPage, FillRecord, OrderSnapshot, QueryObservation, SubmitObservation};
use grid_core::model::ids::{FillKey, TimestampMillis};
use grid_core::model::order::OrderSide;
use grid_core::model::state::OrderStatus;
use grid_core::polling::{
    GridPhase, PollingOrder, PollingState, PollingStatus, budget_used, notional,
};
use grid_runtime::executor::PollingRuntime;
use grid_runtime::poller::PairPollingConfig;
use grid_store::state_file::{AccountState, StateFile};
use std::collections::BTreeMap;
use std::future::Future;
use support::{MockAdapter, mock_adapter::Call, polling_disk as disk};

fn run(future: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(future);
}
fn active(mut state: PollingState) -> PollingState {
    for order in state.orders.iter_mut().filter(|o| !o.status.is_terminal()) {
        order.status = PollingStatus::Open;
        order.request_pending = false;
    }
    state
}
fn configs() -> BTreeMap<String, PairPollingConfig> {
    BTreeMap::from([(
        "BTC-USDT".into(),
        PairPollingConfig {
            instrument: domain::state().instrument,
            config_fingerprint: "fixed-config".into(),
            strategy: domain::config(),
            poll_interval_ms: 3000,
            request_timeout_ms: 50,
            book_max_age_ms: 5000,
        },
    )])
}
fn initialize(dir: &disk::TestDir, state: &PollingState) -> StateFile {
    StateFile::initialize(
        dir.path(),
        disk::identity(),
        &AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), state.clone())]),
            100000,
        ),
    )
    .unwrap()
}
fn snapshot(order: &PollingOrder) -> OrderSnapshot {
    OrderSnapshot {
        key: order.key.clone(),
        original_qty: order.qty,
        side: order.side,
        price: order.price.get(),
        status: OrderStatus::Open,
        filled_qty: "0".parse().unwrap(),
        cumulative_quote: "0".parse().unwrap(),
    }
}
fn observe(adapter: &MockAdapter, state: &PollingState, now: u64, done: Option<&str>) {
    adapter.set_rules(domain::rules());
    let mut book = domain::book(state, "945", "950");
    book.received_at = TimestampMillis(now);
    adapter.set_book(book);
    adapter.push_open(Ok(state
        .orders
        .iter()
        .filter(|o| !o.status.is_terminal() && Some(o.key.client_order_id.as_str()) != done)
        .map(snapshot)
        .collect()));
}
fn filled(adapter: &MockAdapter, order: &PollingOrder) {
    let quote = notional(order.price, order.qty).unwrap();
    adapter.push_query(Ok(QueryObservation::Found(Box::new(OrderSnapshot {
        status: OrderStatus::Filled,
        filled_qty: order.qty,
        cumulative_quote: quote,
        ..snapshot(order)
    }))));
    adapter.push_fills(Ok(FillPage {
        fills: vec![FillRecord {
            fill_key: FillKey::new(
                order.key.account.clone(),
                order.key.instrument.clone(),
                &order.key.client_order_id,
                "trade",
            ),
            qty: order.qty,
            quote,
            fee: Some(grid_core::fees::ActualFee {
                asset: grid_core::fees::FeeAsset::Quote,
                amount: "0".parse().unwrap(),
                valuation: None,
                recovered: false,
            }),
            at: TimestampMillis(100000),
        }],
        next_cursor: None,
        complete: true,
    }));
}
fn accept(adapter: &MockAdapter, state: &PollingState) {
    let template = state.orders[0].key.clone();
    adapter.on_place(move |request, _| {
        let mut key = template.clone();
        key.client_order_id = request.client_order_id.clone();
        SubmitObservation::Accepted { key }
    });
}
fn places(adapter: &MockAdapter) -> usize {
    adapter
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::Place))
        .count()
}

#[test]
fn reopened_old_sell_never_reprices_and_explicit_stop_still_cancels_it() {
    run(async {
        for from_store in [false, true] {
            let dir = disk::TestDir::new("restart-manual-sell");
            let state = active(domain::buy_filled().state);
            let file = initialize(&dir, &state);
            let mut runtime = if from_store {
                PollingRuntime::from_store(file).await.unwrap()
            } else {
                drop(file);
                PollingRuntime::open(dir.path().into(), disk::identity())
                    .await
                    .unwrap()
            };
            let adapter = MockAdapter::new();
            observe(&adapter, &state, 200000, None);
            runtime
                .run_once(&adapter, || TimestampMillis(200000), &configs())
                .await
                .unwrap();
            assert!(
                !adapter
                    .calls()
                    .iter()
                    .any(|c| matches!(c, Call::Cancel | Call::Place))
            );
            assert_eq!(runtime.state().strategies["BTC-USDT"], state);
            runtime
                .request_stop("BTC-USDT", TimestampMillis(201000))
                .await
                .unwrap();
            observe(&adapter, &state, 203000, None);
            runtime
                .run_once(&adapter, || TimestampMillis(203000), &configs())
                .await
                .unwrap();
            assert_eq!(
                adapter
                    .calls()
                    .iter()
                    .filter(|c| matches!(c, Call::Cancel))
                    .count(),
                3
            );
        }
    });
}

#[test]
fn downtime_buy_fill_keeps_old_cost_and_only_replenishes_below_lowest_buy() {
    run(async {
        let dir = disk::TestDir::new("restart-downtime-buy");
        let state = active(domain::initial().state);
        let mut runtime = PollingRuntime::from_store(initialize(&dir, &state))
            .await
            .unwrap();
        let adapter = MockAdapter::new();
        accept(&adapter, &state);
        observe(
            &adapter,
            &state,
            100000,
            Some(&state.orders[0].key.client_order_id),
        );
        filled(&adapter, &state.orders[0]);
        runtime
            .run_once(&adapter, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        let after = runtime.state().strategies["BTC-USDT"].clone();
        assert_eq!(places(&adapter), 1);
        assert_eq!(after.orders.last().unwrap().side, OrderSide::Buy);
        assert!(after.orders.last().unwrap().price < state.orders[1].price);
        assert_eq!(after.cells[4].phase, GridPhase::AwaitingSell);
        assert_eq!(after.batches.len(), 1);
        assert!(budget_used(&after).unwrap() >= budget_used(&state).unwrap());
        assert_eq!(after.prices, state.prices);
        assert_eq!(after.orders[0].key, state.orders[0].key);
        assert_eq!(after.orders[0].price, state.orders[0].price);
        assert_eq!(after.orders[0].qty, state.orders[0].qty);
        assert_eq!(after.orders[1], state.orders[1]);
        drop(runtime);
        let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
            .await
            .unwrap();
        observe(&adapter, &after, 103000, None);
        runtime
            .run_once(&adapter, || TimestampMillis(103000), &configs())
            .await
            .unwrap();
        assert_eq!(places(&adapter), 1);
        assert_eq!(runtime.state().strategies["BTC-USDT"], after);
    });
}

#[test]
fn confirmed_active_old_buy_keeps_count_then_new_fill_closes_normally() {
    run(async {
        let dir = disk::TestDir::new("restart-active-buy");
        let state = active(domain::initial().state);
        let mut runtime = PollingRuntime::from_store(initialize(&dir, &state))
            .await
            .unwrap();
        let adapter = MockAdapter::new();
        accept(&adapter, &state);
        observe(&adapter, &state, 100000, None);
        runtime
            .run_once(&adapter, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(places(&adapter), 0);
        assert_eq!(runtime.state().strategies["BTC-USDT"], state);
        observe(
            &adapter,
            &state,
            103000,
            Some(&state.orders[0].key.client_order_id),
        );
        filled(&adapter, &state.orders[0]);
        runtime
            .run_once(&adapter, || TimestampMillis(103000), &configs())
            .await
            .unwrap();
        assert_eq!(places(&adapter), 2);
        let after = &runtime.state().strategies["BTC-USDT"];
        assert_eq!(after.orders[2].side, OrderSide::Sell);
        assert_eq!(after.orders[3].side, OrderSide::Buy);
    });
}

#[test]
fn old_sell_fill_does_not_complete_batch_release_budget_or_rebuy() {
    run(async {
        let dir = disk::TestDir::new("restart-downtime-sell");
        let state = active(domain::buy_filled().state);
        let sell = state
            .orders
            .iter()
            .find(|o| o.side == OrderSide::Sell)
            .unwrap();
        let mut runtime = PollingRuntime::from_store(initialize(&dir, &state))
            .await
            .unwrap();
        let adapter = MockAdapter::new();
        observe(&adapter, &state, 200000, Some(&sell.key.client_order_id));
        filled(&adapter, sell);
        runtime
            .run_once(&adapter, || TimestampMillis(200000), &configs())
            .await
            .unwrap();
        let after = runtime.state().strategies["BTC-USDT"].clone();
        assert_eq!(places(&adapter), 0);
        assert!(!after.batches[0].complete);
        assert_eq!(after.batches[0].sold_qty, sell.qty);
        assert_eq!(budget_used(&after).unwrap(), budget_used(&state).unwrap());
        assert_eq!(after.orders.len(), state.orders.len());
        assert_eq!(after.sequence, state.sequence);
        drop(runtime);
        let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
            .await
            .unwrap();
        observe(&adapter, &after, 203000, None);
        runtime
            .run_once(&adapter, || TimestampMillis(203000), &configs())
            .await
            .unwrap();
        assert_eq!(runtime.state().strategies["BTC-USDT"], after);
    });
}

#[test]
fn reopened_awaiting_sell_and_rebuy_do_not_resume_old_loops() {
    run(async {
        for rebuy in [false, true] {
            let dir = disk::TestDir::new("restart-awaiting");
            let first = domain::initial();
            let mut obs = domain::observe(&first.state);
            let buy = &first.state.orders[0];
            domain::replace_observation(
                &mut obs,
                domain::terminal(
                    buy,
                    PollingStatus::Filled,
                    &buy.qty.to_string(),
                    &notional(buy.price, buy.qty).unwrap().to_string(),
                    "BTC",
                    "0",
                ),
            );
            let mut rules = domain::rules();
            rules.min_qty = "0.2".parse().unwrap();
            let mut state =
                grid_core::polling::plan_cycle(&first.state, &domain::config(), &rules, &obs)
                    .unwrap()
                    .state;
            if rebuy {
                // Preserve an actual completed legacy batch with its original sell facts.
                state = domain::buy_filled().state;
                let sell = state
                    .orders
                    .iter()
                    .find(|o| o.side == OrderSide::Sell)
                    .unwrap();
                let mut obs = domain::observe_with_book(&state, "899", "970");
                domain::replace_observation(
                    &mut obs,
                    domain::terminal(
                        sell,
                        PollingStatus::Filled,
                        &sell.qty.to_string(),
                        &notional(sell.price, sell.qty).unwrap().to_string(),
                        "USDT",
                        "0",
                    ),
                );
                state = grid_core::polling::plan_cycle(
                    &state,
                    &domain::config(),
                    &domain::rules(),
                    &obs,
                )
                .unwrap()
                .state;
                assert_eq!(state.cells[4].phase, GridPhase::AwaitingRebuy);
                assert!(state.batches[0].complete);
            }
            state = active(state);
            let mut runtime = PollingRuntime::from_store(initialize(&dir, &state))
                .await
                .unwrap();
            let adapter = MockAdapter::new();
            accept(&adapter, &state);
            observe(&adapter, &state, 100000, None);
            runtime
                .run_once(&adapter, || TimestampMillis(100000), &configs())
                .await
                .unwrap();
            let after = &runtime.state().strategies["BTC-USDT"];
            assert_eq!(after.cells[4], state.cells[4]);
            assert_eq!(after.batches, state.batches);
            let added = usize::from(!rebuy);
            assert_eq!(places(&adapter), added);
            assert_eq!(after.orders.len(), state.orders.len() + added);
            assert_eq!(after.orders.last().unwrap().side, OrderSide::Buy);
            assert!(after.orders.last().unwrap().price < state.orders[1].price);
        }
    });
}

#[test]
fn verified_active_buy_survives_later_query_failure_without_installing_partial_facts() {
    run(async {
        for failure in ["book", "own-fills", "later-order"] {
            let dir = disk::TestDir::new("restart-activity-before-failure");
            let state = active(domain::initial().state);
            let file = initialize(&dir, &state);
            let state_path = file.layout().state_path.clone();
            let saved = std::fs::read(&state_path).unwrap();
            let mut runtime = PollingRuntime::from_store(file).await.unwrap();
            let adapter = MockAdapter::new();
            adapter.set_rules(domain::rules());
            accept(&adapter, &state);
            match failure {
                "book" => {
                    observe(&adapter, &state, 100000, None);
                    adapter.hang_next(Call::Book(state.instrument.clone()));
                }
                "own-fills" => {
                    let mut partial = snapshot(&state.orders[0]);
                    partial.status = OrderStatus::PartiallyFilled;
                    partial.filled_qty = "0.01".parse().unwrap();
                    partial.cumulative_quote = "9.4".parse().unwrap();
                    adapter.push_open(Ok(vec![partial, snapshot(&state.orders[1])]));
                    adapter.push_fills(Err(exchange_api::AdapterError::Unavailable(
                        "offline".into(),
                    )));
                }
                _ => {
                    adapter.push_open(Ok(vec![snapshot(&state.orders[0])]));
                    adapter.push_query(Err(exchange_api::AdapterError::Unavailable(
                        "offline".into(),
                    )));
                }
            }
            let result = runtime
                .run_once(&adapter, || TimestampMillis(100000), &configs())
                .await
                .unwrap();
            assert!(
                matches!(
                    result["BTC-USDT"],
                    grid_runtime::executor::PairExecution::QueryFailed(_)
                ),
                "{failure}: {result:?}"
            );
            assert_eq!(runtime.state().strategies["BTC-USDT"], state);
            assert_eq!(std::fs::read(&state_path).unwrap(), saved);
            observe(
                &adapter,
                &state,
                103000,
                Some(&state.orders[0].key.client_order_id),
            );
            filled(&adapter, &state.orders[0]);
            runtime
                .run_once(&adapter, || TimestampMillis(103000), &configs())
                .await
                .unwrap();
            let after = &runtime.state().strategies["BTC-USDT"];
            assert_eq!(places(&adapter), 2, "{failure}");
            assert_eq!(after.orders[2].side, OrderSide::Sell, "{failure}");
        }
    });
}

#[test]
fn invalid_first_active_snapshot_cannot_enable_old_buy_successor() {
    run(async {
        for invalid in ["identity", "price", "quantity"] {
            let dir = disk::TestDir::new("restart-invalid-activity");
            let state = active(domain::initial().state);
            let mut runtime = PollingRuntime::from_store(initialize(&dir, &state))
                .await
                .unwrap();
            let adapter = MockAdapter::new();
            accept(&adapter, &state);
            let mut bad = snapshot(&state.orders[0]);
            match invalid {
                "identity" => bad.key.account.account_id = "foreign".into(),
                "price" => bad.price = "999".parse().unwrap(),
                _ => bad.filled_qty = "1".parse().unwrap(),
            }
            adapter.push_open(Ok(vec![bad, snapshot(&state.orders[1])]));
            let result = runtime
                .run_once(&adapter, || TimestampMillis(100000), &configs())
                .await
                .unwrap();
            assert!(matches!(
                result["BTC-USDT"],
                grid_runtime::executor::PairExecution::QueryFailed(_)
            ));
            observe(
                &adapter,
                &state,
                103000,
                Some(&state.orders[0].key.client_order_id),
            );
            filled(&adapter, &state.orders[0]);
            runtime
                .run_once(&adapter, || TimestampMillis(103000), &configs())
                .await
                .unwrap();
            assert_eq!(places(&adapter), 1, "{invalid}");
            assert_eq!(
                runtime.state().strategies["BTC-USDT"]
                    .orders
                    .last()
                    .unwrap()
                    .side,
                OrderSide::Buy
            );
        }
    });
}

#[test]
fn first_terminal_snapshot_stays_manual_despite_later_nonterminal_snapshot() {
    run(async {
        let dir = disk::TestDir::new("restart-first-terminal");
        let state = active(domain::initial().state);
        let mut runtime = PollingRuntime::from_store(initialize(&dir, &state))
            .await
            .unwrap();
        let adapter = MockAdapter::new();
        accept(&adapter, &state);
        adapter.push_open(Ok(vec![snapshot(&state.orders[1])]));
        adapter.push_query(Ok(QueryObservation::Found(Box::new(OrderSnapshot {
            status: OrderStatus::Filled,
            filled_qty: state.orders[0].qty,
            cumulative_quote: notional(state.orders[0].price, state.orders[0].qty).unwrap(),
            ..snapshot(&state.orders[0])
        }))));
        adapter.push_fills(Err(exchange_api::AdapterError::Unavailable(
            "offline".into(),
        )));
        let result = runtime
            .run_once(&adapter, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert!(matches!(
            result["BTC-USDT"],
            grid_runtime::executor::PairExecution::QueryFailed(_)
        ));
        observe(&adapter, &state, 103000, None);
        runtime
            .run_once(&adapter, || TimestampMillis(103000), &configs())
            .await
            .unwrap();
        observe(
            &adapter,
            &state,
            106000,
            Some(&state.orders[0].key.client_order_id),
        );
        filled(&adapter, &state.orders[0]);
        runtime
            .run_once(&adapter, || TimestampMillis(106000), &configs())
            .await
            .unwrap();
        assert_eq!(places(&adapter), 1);
        assert_eq!(
            runtime.state().strategies["BTC-USDT"]
                .orders
                .last()
                .unwrap()
                .side,
            OrderSide::Buy
        );
    });
}

#[test]
fn not_found_then_valid_activity_allows_a_later_buy_fill_to_close_normally() {
    run(async {
        let dir = disk::TestDir::new("restart-not-found-active");
        let state = active(domain::initial().state);
        let mut runtime = PollingRuntime::from_store(initialize(&dir, &state))
            .await
            .unwrap();
        let adapter = MockAdapter::new();
        accept(&adapter, &state);
        observe(
            &adapter,
            &state,
            100000,
            Some(&state.orders[0].key.client_order_id),
        );
        adapter.push_query(Ok(QueryObservation::NotFound));
        runtime
            .run_once(&adapter, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(runtime.state().strategies["BTC-USDT"], state);
        observe(&adapter, &state, 103000, None);
        runtime
            .run_once(&adapter, || TimestampMillis(103000), &configs())
            .await
            .unwrap();
        observe(
            &adapter,
            &state,
            106000,
            Some(&state.orders[0].key.client_order_id),
        );
        filled(&adapter, &state.orders[0]);
        runtime
            .run_once(&adapter, || TimestampMillis(106000), &configs())
            .await
            .unwrap();
        assert_eq!(places(&adapter), 2);
        assert_eq!(
            runtime.state().strategies["BTC-USDT"].orders[2].side,
            OrderSide::Sell
        );
    });
}
