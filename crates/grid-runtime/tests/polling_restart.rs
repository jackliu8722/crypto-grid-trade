#[path = "../../grid-core/tests/polling_support/mod.rs"]
mod domain;
mod disk {
    pub use super::support::polling_disk::*;
}
mod support;

use exchange_api::{AdapterError, QueryObservation, RejectReason, SubmitObservation};
use grid_core::model::ids::TimestampMillis;
use grid_core::polling::{PollingState, PollingStatus};
use grid_runtime::executor::{ExecutionError, PollingRuntime};
use grid_runtime::poller::PairPollingConfig;
use grid_store::state_file::{AccountState, StateFile};
use std::collections::BTreeMap;
use std::future::Future;
use support::{MockAdapter, mock_adapter::Call};

fn run(future: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(future);
}
fn account(s: PollingState) -> AccountState<PollingState> {
    AccountState::new(
        disk::identity(),
        BTreeMap::from([("BTC-USDT".into(), s)]),
        100000,
    )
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
fn adapter(s: &PollingState) -> MockAdapter {
    let a = MockAdapter::new();
    a.set_rules(domain::rules());
    a.set_book(domain::book(s, "945", "946"));
    a.push_open(Ok(vec![]));
    a
}
fn post_count(a: &MockAdapter) -> usize {
    a.calls()
        .iter()
        .filter(|c| matches!(c, Call::Place))
        .count()
}

#[test]
fn saves_all_intents_before_first_post_and_each_receipt_before_next_post() {
    run(async {
        let dir = disk::TestDir::new("execute-order");
        let s = domain::state();
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let a = adapter(&s);
        let path = file.layout().state_path.clone();
        a.on_place(move |request, index| {
            let saved: AccountState<PollingState> =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let orders = &saved.strategies["BTC-USDT"].orders;
            assert_eq!(orders.len(), 2);
            assert_eq!(orders[index].key.client_order_id, request.client_order_id);
            assert_eq!(orders[index].price, request.draft.price);
            assert_eq!(orders[index].qty, request.draft.qty);
            assert_eq!(orders[index].status, PollingStatus::Prepared);
            if index == 1 {
                assert_eq!(orders[0].status, PollingStatus::Open);
            }
            SubmitObservation::Accepted {
                key: orders[index].key.clone(),
            }
        });
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 2);
        assert!(
            runtime.state().strategies["BTC-USDT"]
                .orders
                .iter()
                .all(|o| o.status == PollingStatus::Open)
        );
        let calls = a.calls();
        let first = calls.iter().position(|c| matches!(c, Call::Place)).unwrap();
        assert!(calls[first..].iter().all(|c| matches!(c, Call::Place)));
        assert_eq!(
            calls.iter().filter(|c| matches!(c, Call::Book(_))).count(),
            1
        );
    });
}

#[test]
fn intent_save_failure_sends_no_post_or_delete_and_blocks_reuse() {
    run(async {
        let dir = disk::TestDir::new("intent-fail");
        let s = domain::state();
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let temp = file.layout().temp_path.clone();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        std::fs::create_dir(&temp).unwrap();
        let a = adapter(&s);
        assert!(matches!(
            runtime
                .run_once(&a, || TimestampMillis(100000), &configs())
                .await,
            Err(ExecutionError::Store(_))
        ));
        assert!(
            !a.calls()
                .iter()
                .any(|c| matches!(c, Call::Place | Call::Cancel))
        );
        assert!(matches!(
            runtime
                .run_once(&a, || TimestampMillis(103000), &configs())
                .await,
            Err(ExecutionError::ReopenRequired)
        ));
    });
}

#[test]
fn second_failure_keeps_first_accepted_receipt_and_unknown_intent() {
    run(async {
        let dir = disk::TestDir::new("partial-actions");
        let s = domain::state();
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let a = adapter(&s);
        a.push_submit(Ok(SubmitObservation::Accepted {
            key: domain::initial().state.orders[0].key.clone(),
        }));
        a.push_submit(Err(AdapterError::OutcomeUnknown));
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        let state = runtime.state().clone();
        assert_eq!(
            state.strategies["BTC-USDT"].orders[0].status,
            PollingStatus::Open
        );
        assert_eq!(
            state.strategies["BTC-USDT"].orders[1].status,
            PollingStatus::Unknown
        );
        drop(runtime);
        let mut runtime = PollingRuntime::open(dir.path().to_path_buf(), disk::identity())
            .await
            .unwrap();
        let a = adapter(&s);
        for _ in 0..2 {
            a.push_query(Ok(QueryObservation::NotFound));
        }
        runtime
            .run_once(&a, || TimestampMillis(103000), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 0);
        assert_eq!(runtime.state().strategies, state.strategies);
    });
}

#[test]
fn receipt_save_failure_stops_later_posts_and_restart_queries_original_ids() {
    run(async {
        let dir = disk::TestDir::new("receipt-fail");
        let s = domain::state();
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let temp = file.layout().temp_path.clone();
        let a = adapter(&s);
        a.on_place(move |request, _| {
            std::fs::create_dir(&temp).unwrap();
            let mut key = domain::initial().state.orders[0].key.clone();
            key.client_order_id = request.client_order_id.clone();
            SubmitObservation::Accepted { key }
        });
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        assert!(matches!(
            runtime
                .run_once(&a, || TimestampMillis(100000), &configs())
                .await,
            Err(ExecutionError::Store(_))
        ));
        assert_eq!(post_count(&a), 1);
        assert_eq!(
            runtime.state().strategies["BTC-USDT"].orders[0].status,
            PollingStatus::Open
        );
        drop(runtime);
        std::fs::remove_dir(dir.path().join("mock/account/state.json.tmp")).unwrap();
        let mut runtime = PollingRuntime::open(dir.path().to_path_buf(), disk::identity())
            .await
            .unwrap();
        assert!(
            runtime.state().strategies["BTC-USDT"]
                .orders
                .iter()
                .all(|o| o.status == PollingStatus::Prepared)
        );
        let a = adapter(&s);
        for _ in 0..2 {
            a.push_query(Ok(QueryObservation::NotFound));
        }
        runtime
            .run_once(&a, || TimestampMillis(103000), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 0);
    });
}

#[test]
fn saved_before_send_restart_finds_orders_or_retains_original_prepared_without_resending() {
    run(async {
        let dir = disk::TestDir::new("saved-before-send");
        let s = domain::initial().state;
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        drop(file);
        let mut runtime = PollingRuntime::open(dir.path().to_path_buf(), disk::identity())
            .await
            .unwrap();
        let a = adapter(&s);
        for _ in &s.orders {
            a.push_query(Ok(QueryObservation::NotFound));
        }
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 0);
        assert_eq!(runtime.state().strategies["BTC-USDT"], s);
    });
}

#[test]
fn repeated_not_found_keeps_original_unknown_until_a_later_found_fact() {
    run(async {
        let dir = disk::TestDir::new("not-found-then-found");
        let mut s = domain::initial().state;
        s.stopped = true;
        s.orders[0].status = PollingStatus::Unknown;
        s.orders[0].request_pending = true;
        let unknown = s.orders[0].clone();
        let quote = grid_core::polling::notional(unknown.price, unknown.qty).unwrap();
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let a = adapter(&s);
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();

        for now in [100000, 103000] {
            a.push_open(Ok(vec![]));
            a.push_query(Ok(QueryObservation::NotFound));
            a.push_query(Ok(QueryObservation::NotFound));
            runtime
                .run_once(&a, || TimestampMillis(now), &configs())
                .await
                .unwrap();
            let retained = &runtime.state().strategies["BTC-USDT"].orders[0];
            assert_eq!(retained.key.client_order_id, unknown.key.client_order_id);
            assert_eq!(retained.status, PollingStatus::Unknown);
            assert!(retained.request_pending);
            assert_eq!(post_count(&a), 0);
        }

        a.push_open(Ok(vec![]));
        a.push_query(Ok(QueryObservation::Found(Box::new(
            exchange_api::OrderSnapshot {
                original_qty: unknown.qty,
                side: unknown.side,
                price: unknown.price.get(),
                key: {
                    let mut key = unknown.key.clone();
                    key.exchange_order_id = Some("exchange-grid-1".into());
                    key
                },
                status: grid_core::model::state::OrderStatus::Filled,
                filled_qty: unknown.qty,
                cumulative_quote: quote,
            },
        ))));
        a.push_fills(Ok(exchange_api::FillPage {
            fills: vec![exchange_api::FillRecord {
                fill_key: grid_core::model::ids::FillKey::new(
                    unknown.key.account.clone(),
                    unknown.key.instrument.clone(),
                    &unknown.key.client_order_id,
                    "trade-1",
                ),
                qty: unknown.qty,
                quote,
                fee: Some(grid_core::fees::ActualFee {
                    asset: grid_core::fees::FeeAsset::Quote,
                    amount: "0.01".parse().unwrap(),
                    valuation: None,
                    recovered: true,
                }),
                at: TimestampMillis(106000),
            }],
            next_cursor: None,
            complete: true,
        }));
        a.push_query(Ok(QueryObservation::NotFound));
        runtime
            .run_once(&a, || TimestampMillis(106000), &configs())
            .await
            .unwrap();

        let claimed = &runtime.state().strategies["BTC-USDT"].orders[0];
        assert_eq!(claimed.key.client_order_id, unknown.key.client_order_id);
        assert_eq!(claimed.status, PollingStatus::Filled);
        assert!(!claimed.request_pending);
        assert_eq!(
            claimed.key.exchange_order_id.as_deref(),
            Some("exchange-grid-1")
        );
        assert_eq!(post_count(&a), 0);
    });
}

#[test]
fn maker_rejection_not_retried_in_same_round_next_round_buy_keeps_grid_price() {
    run(async {
        let dir = disk::TestDir::new("maker-retry");
        let s = domain::state();
        let a = adapter(&s);
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        for _ in 0..2 {
            a.push_submit(Ok(SubmitObservation::DefinitivelyRejected {
                reason: RejectReason::MakerWouldTake,
            }));
        }
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 2);
        let old = runtime.state().strategies["BTC-USDT"].orders.clone();
        a.push_open(Ok(vec![]));
        a.set_book(domain::book(&s, "940", "941"));
        for _ in 0..2 {
            a.push_submit(Ok(SubmitObservation::DefinitivelyRejected {
                reason: RejectReason::MakerWouldTake,
            }));
        }
        runtime
            .run_once(&a, || TimestampMillis(103000), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 4);
        for before in &old {
            let after = runtime.state().strategies["BTC-USDT"].orders[2..]
                .iter()
                .find(|o| o.price == before.price)
                .unwrap();
            assert_ne!(before.key.client_order_id, after.key.client_order_id);
        }
    });
}

#[test]
fn post_timeout_is_persisted_unknown_and_never_clears_intent() {
    run(async {
        let dir = disk::TestDir::new("post-timeout");
        let s = domain::state();
        let a = adapter(&s);
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        a.hang_next(Call::Place);
        a.push_submit(Err(AdapterError::OutcomeUnknown));
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 2);
        assert!(
            runtime.state().strategies["BTC-USDT"]
                .orders
                .iter()
                .all(|o| o.status == PollingStatus::Unknown)
        );
    });
}

#[test]
fn budget_exhaustion_still_executes_sell_from_actual_batch_and_only_one_reserved_buy() {
    run(async {
        let dir = disk::TestDir::new("budget-sell");
        let first = domain::initial();
        let mut s = first.state;
        let o = s.orders[0].clone();
        let qty = o.qty.to_string();
        let quote = grid_core::polling::notional(o.price, o.qty)
            .unwrap()
            .to_string();
        let mut obs = domain::observe(&s);
        domain::replace_observation(
            &mut obs,
            domain::terminal(&o, PollingStatus::Filled, &qty, &quote, "BTC", "0.0001"),
        );
        // 保存已确认成交，且尚未创建后继的状态。
        s.orders[0].status = PollingStatus::Filled;
        s.orders[0].request_pending = false;
        s.orders[0].final_qty = Some(qty.parse().unwrap());
        s.orders[0].final_quote = Some(quote.parse().unwrap());
        s.orders[0].fills = obs.known_orders[0].fills.clone();
        s.orders[0].details_complete = true;
        let a = adapter(&s);
        a.push_query(Ok(QueryObservation::NotFound)); // 另一笔 Prepared 保留单次预占
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let mut cfg = configs();
        cfg.get_mut("BTC-USDT").unwrap().strategy.strategy_budget = "200".parse().unwrap();
        a.push_submit(Err(AdapterError::OutcomeUnknown));
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &cfg)
            .await
            .unwrap();
        assert_eq!(post_count(&a), 1);
        let s = &runtime.state().strategies["BTC-USDT"];
        assert_eq!(s.orders.len(), 3);
        assert_eq!(s.orders[2].side, grid_core::model::order::OrderSide::Sell);
        assert!(grid_core::polling::budget_used(s).unwrap() <= "200".parse().unwrap());
    });
}

#[test]
fn sell_rejection_waits_until_next_round_then_uses_new_book_and_same_target() {
    run(async {
        let dir = disk::TestDir::new("sell-reprice");
        let mut s = domain::buy_filled().state;
        // 此状态模拟意图落盘前：保留买入来源，移除尚未提交的候选卖单/底补单。
        let bi = s.cells[4].batch_index.unwrap();
        let buy_id = s.batches[bi].buy_order_id.clone();
        s.orders
            .retain(|o| o.key.client_order_id == buy_id || o.key.client_order_id == "grid-2");
        s.batches[bi].sell_order_ids.clear();
        s.cells[4].phase = grid_core::polling::GridPhase::AwaitingSell;
        for i in 0..3 {
            s.cells[i] = Default::default();
        }
        let a = adapter(&s);
        a.set_book(domain::book(&s, "945", "970"));
        a.push_query(Ok(QueryObservation::NotFound));
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let mut cfg = configs();
        cfg.get_mut("BTC-USDT").unwrap().strategy.strategy_budget = "200".parse().unwrap();
        a.push_submit(Ok(SubmitObservation::DefinitivelyRejected {
            reason: RejectReason::MakerWouldTake,
        }));
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &cfg)
            .await
            .unwrap();
        assert_eq!(post_count(&a), 1);
        let old = runtime.state().strategies["BTC-USDT"]
            .orders
            .last()
            .unwrap()
            .clone();
        a.push_open(Ok(vec![]));
        a.push_query(Ok(QueryObservation::NotFound));
        a.set_book(domain::book(&s, "945", "950"));
        a.push_submit(Err(AdapterError::OutcomeUnknown));
        runtime
            .run_once(&a, || TimestampMillis(103000), &cfg)
            .await
            .unwrap();
        assert_eq!(post_count(&a), 2);
        let new = runtime.state().strategies["BTC-USDT"]
            .orders
            .last()
            .unwrap();
        assert_eq!(old.price, "970".parse().unwrap());
        assert_eq!(new.price, "950".parse().unwrap());
        assert_eq!(new.target_price, old.target_price);
        assert_eq!(new.qty, old.qty);
    });
}

#[test]
fn cancel_ack_does_not_replace_until_later_terminal_query_with_complete_fills() {
    run(async {
        let dir = disk::TestDir::new("cancel-replace");
        let mut s = domain::buy_filled().state;
        for o in &mut s.orders {
            if !o.status.is_terminal() {
                o.status = PollingStatus::Open;
                o.request_pending = false;
            }
        }
        let sell = s
            .orders
            .iter()
            .find(|o| o.side == grid_core::model::order::OrderSide::Sell)
            .unwrap()
            .clone();
        let a = MockAdapter::new();
        a.set_rules(domain::rules());
        a.set_book(domain::book(&s, "945", "950"));
        let opens: Vec<_> = s
            .orders
            .iter()
            .filter(|o| !o.status.is_terminal())
            .map(|o| exchange_api::OrderSnapshot {
                original_qty: o.qty,
                side: o.side,
                price: o.price.get(),
                key: o.key.clone(),
                status: grid_core::model::state::OrderStatus::Open,
                filled_qty: "0".parse().unwrap(),
                cumulative_quote: "0".parse().unwrap(),
            })
            .collect();
        a.push_open(Ok(opens.clone()));
        a.push_cancel(Ok(exchange_api::CancelObservation::Canceled {
            key: sell.key.clone(),
            final_filled_qty: "0.02".parse().unwrap(),
        }));
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .run_once(&a, || TimestampMillis(160001), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 0);
        let saved = runtime.state().strategies["BTC-USDT"]
            .orders
            .iter()
            .find(|o| o.key == sell.key)
            .unwrap();
        assert_eq!(saved.status, PollingStatus::PendingCancel);
        assert!(saved.cancel_pending);
        assert!(matches!(
            saved.last_receipt,
            Some(grid_core::polling::PollingReceipt::CancelConfirmed { .. })
        ));
        a.push_open(Ok(opens
            .into_iter()
            .filter(|o| o.key != sell.key)
            .collect()));
        a.push_query(Ok(QueryObservation::Found(Box::new(
            exchange_api::OrderSnapshot {
                original_qty: sell.qty,
                side: sell.side,
                price: sell.price.get(),
                key: sell.key.clone(),
                status: grid_core::model::state::OrderStatus::Canceled,
                filled_qty: "0.02".parse().unwrap(),
                cumulative_quote: "19.4".parse().unwrap(),
            },
        ))));
        a.push_fills(Ok(exchange_api::FillPage {
            fills: vec![exchange_api::FillRecord {
                fill_key: grid_core::model::ids::FillKey::new(
                    sell.key.account.clone(),
                    sell.key.instrument.clone(),
                    &sell.key.client_order_id,
                    "sell-trade",
                ),
                qty: "0.02".parse().unwrap(),
                quote: "19.4".parse().unwrap(),
                fee: Some(grid_core::fees::ActualFee {
                    asset: grid_core::fees::FeeAsset::Quote,
                    amount: "0.01".parse().unwrap(),
                    valuation: None,
                    recovered: false,
                }),
                at: TimestampMillis(160001),
            }],
            next_cursor: None,
            complete: true,
        }));
        let mut b = domain::book(&s, "945", "950");
        b.received_at = TimestampMillis(163001);
        a.set_book(b);
        a.push_submit(Err(AdapterError::OutcomeUnknown));
        runtime
            .run_once(&a, || TimestampMillis(163001), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 1);
        let new = runtime.state().strategies["BTC-USDT"]
            .orders
            .last()
            .unwrap();
        assert_eq!(
            new.qty,
            sell.qty.checked_sub("0.02".parse().unwrap()).unwrap()
        );
    });
}

#[test]
fn stale_book_or_missing_native_maker_sends_no_place_but_retains_retryable_cell() {
    run(async {
        for maker in [false, true] {
            let dir = disk::TestDir::new("place-guards");
            let s = domain::state();
            let a = adapter(&s);
            if !maker {
                a.set_capabilities(exchange_api::Capabilities::without_maker());
            }
            let file = StateFile::initialize(dir.path(), disk::identity(), &account(s)).unwrap();
            let mut runtime = PollingRuntime::from_store(file).await.unwrap();
            runtime
                .run_once(&a, || TimestampMillis(106000), &configs())
                .await
                .unwrap();
            assert_eq!(post_count(&a), 0);
            assert!(
                runtime.state().strategies["BTC-USDT"]
                    .orders
                    .iter()
                    .all(|o| o.status == PollingStatus::Rejected)
            );
        }
    });
}

#[test]
fn corrupted_batch_source_is_not_allowed_to_fund_a_sell() {
    run(async {
        for case in 0..2 {
            let dir = disk::TestDir::new("source-guard");
            let mut s = domain::buy_filled().state;
            let sell_id = s.batches[0].sell_order_ids[0].clone();
            s.orders.retain(|o| o.key.client_order_id != sell_id);
            s.batches[0].sell_order_ids.clear();
            s.cells[4].phase = grid_core::polling::GridPhase::AwaitingSell;
            // 账面批次增加来源，真实买单成交与费用保持不变。
            if case == 0 {
                s.batches[0].actual_received = "1".parse().unwrap();
                s.batches[0].planned_sell = "0.5".parse().unwrap();
            } else {
                // 总量仍等于真实到账，但把囤币/尾差挪进卖量。
                s.batches[0].planned_sell = "0.105".parse().unwrap();
                s.batches[0].retained = "0.0009".parse().unwrap();
                s.batches[0].dust = "0".parse().unwrap();
            }
            let file =
                StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
            match PollingRuntime::from_store(file).await {
                Err(ExecutionError::InvalidState(_)) => {}
                Ok(mut runtime) => {
                    // Ratio allocation needs the actual config, so it is checked at account preflight.
                    let a = adapter(&s);
                    let result = runtime
                        .run_once(&a, || TimestampMillis(100000), &configs())
                        .await;
                    assert!(matches!(result, Err(ExecutionError::InvalidState(_))));
                    assert!(a.calls().is_empty(), "case {case}");
                }
                Err(other) => panic!("unexpected error: {other:?}"),
            }
        }
    });
}

#[test]
fn unknown_cancel_then_fresh_active_order_can_cancel_again_without_replacement() {
    run(async {
        let dir = disk::TestDir::new("cancel-unknown");
        let mut s = domain::initial().state;
        s.stopped = true;
        for o in &mut s.orders {
            o.request_pending = false;
            o.status = PollingStatus::Open;
        }
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let a = MockAdapter::new();
        a.set_rules(domain::rules());
        a.set_book(domain::book(&s, "945", "946"));
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        for now in [100000, 103000] {
            let opens = s
                .orders
                .iter()
                .map(|o| exchange_api::OrderSnapshot {
                    original_qty: o.qty,
                    side: o.side,
                    price: o.price.get(),
                    key: o.key.clone(),
                    status: grid_core::model::state::OrderStatus::Open,
                    filled_qty: "0".parse().unwrap(),
                    cumulative_quote: "0".parse().unwrap(),
                })
                .collect();
            a.push_open(Ok(opens));
            for _ in &s.orders {
                a.push_cancel(Ok(exchange_api::CancelObservation::OutcomeUnknown));
            }
            runtime
                .run_once(&a, || TimestampMillis(now), &configs())
                .await
                .unwrap();
        }
        assert_eq!(
            a.calls()
                .iter()
                .filter(|c| matches!(c, Call::Cancel))
                .count(),
            4
        );
        assert_eq!(post_count(&a), 0);
        assert!(
            runtime.state().strategies["BTC-USDT"]
                .orders
                .iter()
                .all(|o| o.cancel_pending)
        );
    });
}

#[test]
fn restart_claims_accepted_orders_by_saved_id_without_second_post() {
    run(async {
        let dir = disk::TestDir::new("claim-accepted");
        let s = domain::initial().state;
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        drop(file);
        let a = adapter(&s);
        for o in &s.orders {
            let mut key = o.key.clone();
            key.exchange_order_id = Some(format!("exchange-{}", o.key.client_order_id));
            a.push_query(Ok(QueryObservation::Found(Box::new(
                exchange_api::OrderSnapshot {
                    original_qty: o.qty,
                    side: o.side,
                    price: o.price.get(),
                    key,
                    status: grid_core::model::state::OrderStatus::Open,
                    filled_qty: "0".parse().unwrap(),
                    cumulative_quote: "0".parse().unwrap(),
                },
            ))));
        }
        let mut runtime = PollingRuntime::open(dir.path().to_path_buf(), disk::identity())
            .await
            .unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 0);
        assert!(
            runtime.state().strategies["BTC-USDT"]
                .orders
                .iter()
                .all(|o| o.status == PollingStatus::Open
                    && o.key.exchange_order_id.is_some()
                    && !o.request_pending)
        );
    });
}

#[test]
fn invalid_accepted_identity_is_saved_unknown_with_original_id() {
    run(async {
        let dir = disk::TestDir::new("wrong-receipt");
        let s = domain::state();
        let a = adapter(&s);
        let mut foreign = domain::initial().state.orders[0].key.clone();
        foreign.account.account_id = "foreign".into();
        for _ in 0..2 {
            a.push_submit(Ok(SubmitObservation::Accepted {
                key: foreign.clone(),
            }));
        }
        let file = StateFile::initialize(dir.path(), disk::identity(), &account(s)).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(runtime.state().strategies["BTC-USDT"].orders.len(), 2);
        assert!(
            runtime.state().strategies["BTC-USDT"]
                .orders
                .iter()
                .all(
                    |o| o.status == PollingStatus::Unknown && o.key.account.account_id == "account"
                )
        );
    });
}

#[test]
fn cancelled_run_cannot_be_reused_or_send_more_after_drop() {
    run(async {
        let dir = disk::TestDir::new("cancelled-run");
        let s = domain::state();
        let a = adapter(&s);
        a.hang_next(Call::Place);
        let file = StateFile::initialize(dir.path(), disk::identity(), &account(s)).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        let cfg = configs();
        let mut future = Box::pin(runtime.run_once(&a, || TimestampMillis(100000), &cfg));
        std::future::poll_fn(|cx| {
            assert!(future.as_mut().poll(cx).is_pending());
            if post_count(&a) == 1 {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
        drop(future);
        assert!(matches!(
            runtime.run_once(&a, || TimestampMillis(103000), &cfg).await,
            Err(ExecutionError::ReopenRequired)
        ));
        assert_eq!(post_count(&a), 1);
        drop(runtime);
        let mut runtime = PollingRuntime::open(dir.path().to_path_buf(), disk::identity())
            .await
            .unwrap();
        let a = adapter(&domain::state());
        for _ in 0..2 {
            a.push_query(Ok(QueryObservation::NotFound));
        }
        runtime
            .run_once(&a, || TimestampMillis(103000), &cfg)
            .await
            .unwrap();
        assert_eq!(post_count(&a), 0);
    });
}

#[test]
fn confirmed_cancel_quantity_cannot_be_overwritten_by_smaller_terminal_fact() {
    run(async {
        let dir = disk::TestDir::new("cancel-conflict");
        let mut s = domain::buy_filled().state;
        let sell = s
            .orders
            .iter_mut()
            .find(|o| o.side == grid_core::model::order::OrderSide::Sell)
            .unwrap();
        sell.status = PollingStatus::PendingCancel;
        sell.request_pending = false;
        sell.cancel_pending = true;
        sell.last_receipt = Some(grid_core::polling::PollingReceipt::CancelConfirmed {
            filled_qty: "0.02".parse().unwrap(),
        });
        let key = sell.key.clone();
        let a = adapter(&s);
        for o in s.orders.iter().filter(|o| !o.status.is_terminal()) {
            a.push_query(Ok(if o.key == key {
                QueryObservation::Found(Box::new(exchange_api::OrderSnapshot {
                    original_qty: o.qty,
                    side: o.side,
                    price: o.price.get(),
                    key: key.clone(),
                    status: grid_core::model::state::OrderStatus::Canceled,
                    filled_qty: "0".parse().unwrap(),
                    cumulative_quote: "0".parse().unwrap(),
                }))
            } else {
                QueryObservation::NotFound
            }));
        }
        a.push_fills(Ok(exchange_api::FillPage {
            fills: vec![],
            next_cursor: None,
            complete: true,
        }));
        a.push_submit(Err(AdapterError::OutcomeUnknown));
        let file = StateFile::initialize(dir.path(), disk::identity(), &account(s)).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 0);
    });
}

#[test]
fn finer_exchange_step_preserves_existing_batch_sell_plan() {
    run(async {
        let dir = disk::TestDir::new("finer-step");
        let s = domain::buy_filled().state;
        let old = s.batches[0].clone();
        let a = adapter(&s);
        let mut rules = domain::rules();
        rules.qty_step = "0.0001".parse().unwrap();
        a.set_rules(rules);
        for _ in s.orders.iter().filter(|o| !o.status.is_terminal()) {
            a.push_query(Ok(QueryObservation::NotFound));
        }
        let file = StateFile::initialize(dir.path(), disk::identity(), &account(s)).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        let result = runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert!(
            matches!(
                result["BTC-USDT"],
                grid_runtime::executor::PairExecution::Executed { .. }
            ),
            "{result:?}"
        );
        assert_eq!(runtime.state().strategies["BTC-USDT"].batches[0], old);
        assert_eq!(post_count(&a), 0);
    });
}

#[test]
fn multiple_terminal_buys_submit_only_one_total_deficit_after_all_queries() {
    run(async {
        let dir = disk::TestDir::new("total-deficit-execute");
        let s = domain::initial().state;
        let a = adapter(&s);
        for o in &s.orders {
            let quote = grid_core::polling::notional(o.price, o.qty).unwrap();
            a.push_query(Ok(QueryObservation::Found(Box::new(
                exchange_api::OrderSnapshot {
                    original_qty: o.qty,
                    side: o.side,
                    price: o.price.get(),
                    key: o.key.clone(),
                    status: grid_core::model::state::OrderStatus::Filled,
                    filled_qty: o.qty,
                    cumulative_quote: quote,
                },
            ))));
            a.push_fills(Ok(exchange_api::FillPage {
                fills: vec![exchange_api::FillRecord {
                    fill_key: grid_core::model::ids::FillKey::new(
                        o.key.account.clone(),
                        o.key.instrument.clone(),
                        &o.key.client_order_id,
                        "trade",
                    ),
                    qty: o.qty,
                    quote,
                    fee: Some(grid_core::fees::ActualFee {
                        asset: grid_core::fees::FeeAsset::Base,
                        amount: "0.0001".parse().unwrap(),
                        valuation: None,
                        recovered: false,
                    }),
                    at: TimestampMillis(100000),
                }],
                next_cursor: None,
                complete: true,
            }));
        }
        let file = StateFile::initialize(dir.path(), disk::identity(), &account(s)).unwrap();
        let path = file.layout().state_path.clone();
        a.on_place(move |_, index| {
            let saved: AccountState<PollingState> =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let orders = &saved.strategies["BTC-USDT"].orders;
            assert_eq!(orders.len(), 6);
            assert_eq!(
                orders[2 + index].side,
                if index < 2 {
                    grid_core::model::order::OrderSide::Sell
                } else {
                    grid_core::model::order::OrderSide::Buy
                }
            );
            SubmitObservation::Accepted {
                key: orders[2 + index].key.clone(),
            }
        });
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(post_count(&a), 4);
        let calls = a.calls();
        let first = calls.iter().position(|c| matches!(c, Call::Place)).unwrap();
        assert!(calls[first..].iter().all(|c| matches!(c, Call::Place)));
        assert_eq!(
            calls[..first]
                .iter()
                .filter(|c| matches!(c, Call::Query(_)))
                .count(),
            2
        );
        assert_eq!(
            calls[..first]
                .iter()
                .filter(|c| matches!(c, Call::Book(_)))
                .count(),
            1
        );
    });
}

#[test]
fn cancellation_intent_save_failure_sends_no_delete() {
    run(async {
        let dir = disk::TestDir::new("cancel-intent-failure");
        let mut s = domain::initial().state;
        s.stopped = true;
        let a = MockAdapter::new();
        a.set_rules(domain::rules());
        a.set_book(domain::book(&s, "945", "946"));
        a.push_open(Ok(s
            .orders
            .iter()
            .map(|o| exchange_api::OrderSnapshot {
                original_qty: o.qty,
                side: o.side,
                price: o.price.get(),
                key: o.key.clone(),
                status: grid_core::model::state::OrderStatus::Open,
                filled_qty: "0".parse().unwrap(),
                cumulative_quote: "0".parse().unwrap(),
            })
            .collect()));
        let file = StateFile::initialize(dir.path(), disk::identity(), &account(s)).unwrap();
        let temp = file.layout().temp_path.clone();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        std::fs::create_dir(temp).unwrap();
        assert!(matches!(
            runtime
                .run_once(&a, || TimestampMillis(100000), &configs())
                .await,
            Err(ExecutionError::Store(_))
        ));
        assert!(
            !a.calls()
                .iter()
                .any(|c| matches!(c, Call::Cancel | Call::Place))
        );
    });
}

#[test]
fn ordinary_restart_retains_valid_old_buys_sells_batches_and_fixed_grid() {
    run(async {
        let dir = disk::TestDir::new("restart-retain-orders");
        let mut s = domain::buy_filled().state;
        for o in s.orders.iter_mut().filter(|o| !o.status.is_terminal()) {
            o.status = PollingStatus::Open;
            o.request_pending = false;
        }
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        drop(file);
        let a = MockAdapter::new();
        a.set_rules(domain::rules());
        a.set_book(domain::book(&s, "945", "970"));
        a.push_open(Ok(s
            .orders
            .iter()
            .filter(|o| !o.status.is_terminal())
            .map(|o| exchange_api::OrderSnapshot {
                original_qty: o.qty,
                side: o.side,
                price: o.price.get(),
                key: o.key.clone(),
                status: grid_core::model::state::OrderStatus::Open,
                filled_qty: "0".parse().unwrap(),
                cumulative_quote: "0".parse().unwrap(),
            })
            .collect()));
        let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
            .await
            .unwrap();
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(runtime.state().strategies["BTC-USDT"], s);
        assert!(
            !a.calls()
                .iter()
                .any(|c| matches!(c, Call::Place | Call::Cancel))
        );
    });
}

#[test]
fn downtime_terminal_orders_prepare_only_missing_successors_once_across_restarts() {
    run(async {
        for sell_filled in [false, true] {
            let dir = disk::TestDir::new("restart-missing-successors");
            let mut s = if sell_filled {
                domain::buy_filled().state
            } else {
                domain::initial().state
            };
            for o in s.orders.iter_mut().filter(|o| !o.status.is_terminal()) {
                o.status = PollingStatus::Open;
                o.request_pending = false;
            }
            let done = s
                .orders
                .iter()
                .find(|o| {
                    !o.status.is_terminal()
                        && (o.side == grid_core::model::order::OrderSide::Sell) == sell_filled
                })
                .unwrap()
                .clone();
            let file =
                StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
            drop(file);
            let a = MockAdapter::new();
            a.set_rules(domain::rules());
            a.set_book(domain::book(&s, "945", "970"));
            a.push_open(Ok(s
                .orders
                .iter()
                .filter(|o| !o.status.is_terminal() && o.key != done.key)
                .map(|o| exchange_api::OrderSnapshot {
                    original_qty: o.qty,
                    side: o.side,
                    price: o.price.get(),
                    key: o.key.clone(),
                    status: grid_core::model::state::OrderStatus::Open,
                    filled_qty: "0".parse().unwrap(),
                    cumulative_quote: "0".parse().unwrap(),
                })
                .collect()));
            let quote = grid_core::polling::notional(done.price, done.qty).unwrap();
            a.push_query(Ok(QueryObservation::Found(Box::new(
                exchange_api::OrderSnapshot {
                    original_qty: done.qty,
                    side: done.side,
                    price: done.price.get(),
                    key: done.key.clone(),
                    status: grid_core::model::state::OrderStatus::Filled,
                    filled_qty: done.qty,
                    cumulative_quote: quote,
                },
            ))));
            a.push_fills(Ok(exchange_api::FillPage {
                fills: vec![exchange_api::FillRecord {
                    fill_key: grid_core::model::ids::FillKey::new(
                        done.key.account.clone(),
                        done.key.instrument.clone(),
                        &done.key.client_order_id,
                        "downtime-trade",
                    ),
                    qty: done.qty,
                    quote,
                    fee: Some(grid_core::fees::ActualFee {
                        asset: grid_core::fees::FeeAsset::Quote,
                        amount: "0.01".parse().unwrap(),
                        valuation: None,
                        recovered: false,
                    }),
                    at: TimestampMillis(99000),
                }],
                next_cursor: None,
                complete: true,
            }));
            let template = done.key.clone();
            a.on_place(move |request, _| {
                let mut key = template.clone();
                key.client_order_id = request.client_order_id.clone();
                SubmitObservation::Accepted { key }
            });
            let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
                .await
                .unwrap();
            runtime
                .run_once(&a, || TimestampMillis(100000), &configs())
                .await
                .unwrap();
            assert_eq!(post_count(&a), if sell_filled { 1 } else { 2 });
            assert!(!a.calls().iter().any(|c| matches!(c, Call::Cancel)));
            let after = runtime.state().strategies["BTC-USDT"].clone();
            assert_eq!(after.prices, s.prices);
            let successors = &after.orders[s.orders.len()..];
            if sell_filled {
                assert_eq!(successors[0].side, grid_core::model::order::OrderSide::Buy);
                let bi = s
                    .batches
                    .iter()
                    .position(|b| b.sell_order_ids.contains(&done.key.client_order_id))
                    .unwrap();
                let buy = s
                    .orders
                    .iter()
                    .find(|o| o.key.client_order_id == s.batches[bi].buy_order_id)
                    .unwrap();
                assert_eq!(successors[0].price, buy.price);
                assert!(after.batches[bi].complete);
            } else {
                assert_eq!(successors[0].side, grid_core::model::order::OrderSide::Sell);
                assert_eq!(successors[1].side, grid_core::model::order::OrderSide::Buy);
                assert!(successors[1].price < s.orders.iter().map(|o| o.price).min().unwrap());
                assert_eq!(after.batches[0].buy_order_id, done.key.client_order_id);
            }
            drop(runtime);
            let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
                .await
                .unwrap();
            let a = MockAdapter::new();
            a.set_rules(domain::rules());
            a.set_book(domain::book(&after, "945", "970"));
            a.push_open(Ok(after
                .orders
                .iter()
                .filter(|o| !o.status.is_terminal())
                .map(|o| exchange_api::OrderSnapshot {
                    original_qty: o.qty,
                    side: o.side,
                    price: o.price.get(),
                    key: o.key.clone(),
                    status: grid_core::model::state::OrderStatus::Open,
                    filled_qty: "0".parse().unwrap(),
                    cumulative_quote: "0".parse().unwrap(),
                })
                .collect()));
            runtime
                .run_once(&a, || TimestampMillis(103000), &configs())
                .await
                .unwrap();
            assert_eq!(post_count(&a), 0);
            assert_eq!(runtime.state().strategies["BTC-USDT"], after);
        }
    });
}

#[test]
fn restart_rejects_semantically_corrupt_state_and_releases_its_locks() {
    run(async {
        for case in 0..2 {
            let dir = disk::TestDir::new("restart-semantic-corrupt");
            let mut s = domain::initial().state;
            if case == 0 {
                s.cells[3].phase = grid_core::polling::GridPhase::Idle;
            } else {
                s.account.account_id = "foreign-account".into();
            }
            let file = StateFile::initialize(dir.path(), disk::identity(), &account(s)).unwrap();
            assert!(
                PollingRuntime::from_store(file).await.is_err(),
                "case {case}"
            );
            assert!(
                PollingRuntime::open(dir.path().into(), disk::identity())
                    .await
                    .is_err()
            );
            // A failed runtime open must not leave a hidden lock holder.
            assert!(StateFile::open::<PollingState>(dir.path(), disk::identity()).is_ok());
        }
    });
}

#[test]
fn account_preflight_checks_later_strategy_before_any_earlier_pair_request() {
    run(async {
        let dir = disk::TestDir::new("account-preflight");
        let s = domain::state();
        let mut other = s.clone();
        other.instrument.base_asset = "ETH".into();
        other.sequence.prefix = "eth-".into();
        let mut state = account(s.clone());
        state.strategies.insert("ZZ-ETH".into(), other.clone());
        let file = StateFile::initialize(dir.path(), disk::identity(), &state).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        let mut cfg = configs();
        let mut eth = cfg["BTC-USDT"].clone();
        eth.instrument = other.instrument;
        eth.config_fingerprint = "wrong-fingerprint".into();
        cfg.insert("ZZ-ETH".into(), eth);
        let a = adapter(&s);
        let result = runtime.run_once(&a, || TimestampMillis(100000), &cfg).await;
        assert!(result.is_err(), "{result:?}");
        assert!(a.calls().is_empty());
        assert!(matches!(
            runtime.run_once(&a, || TimestampMillis(103000), &cfg).await,
            Err(ExecutionError::ReopenRequired)
        ));
    });
}

#[test]
fn account_preflight_rejects_each_invalid_static_config_before_any_request() {
    run(async {
        for case in 0..3 {
            let dir = disk::TestDir::new("account-static-config");
            let s = domain::state();
            let mut other = s.clone();
            other.instrument.base_asset = "ETH".into();
            other.sequence.prefix = "eth-".into();
            let mut state = account(s.clone());
            state.strategies.insert("ZZ-ETH".into(), other.clone());
            let file = StateFile::initialize(dir.path(), disk::identity(), &state).unwrap();
            let mut runtime = PollingRuntime::from_store(file).await.unwrap();
            let mut cfg = configs();
            let mut eth = cfg["BTC-USDT"].clone();
            eth.instrument = other.instrument;
            match case {
                0 => eth.strategy.initial_buy_levels = 0,
                1 => eth.strategy.grid_quote_amount = "0".parse().unwrap(),
                _ => eth.strategy.strategy_budget = "0".parse().unwrap(),
            }
            cfg.insert("ZZ-ETH".into(), eth);
            let a = adapter(&s);
            let result = runtime.run_once(&a, || TimestampMillis(100000), &cfg).await;
            assert!(
                matches!(result, Err(ExecutionError::InvalidState(_))),
                "case {case}: {result:?}"
            );
            assert!(a.calls().is_empty(), "case {case}");
            assert!(matches!(
                runtime.run_once(&a, || TimestampMillis(103000), &cfg).await,
                Err(ExecutionError::ReopenRequired)
            ));
        }
    });
}

#[test]
fn restart_rejects_buy_fills_exceeding_original_order_before_trading() {
    run(async {
        let first = domain::initial();
        let buy = &first.state.orders[0];
        let mut obs = domain::observe(&first.state);
        domain::replace_observation(
            &mut obs,
            domain::terminal(
                buy,
                PollingStatus::Filled,
                &buy.qty.to_string(),
                &grid_core::polling::notional(buy.price, buy.qty)
                    .unwrap()
                    .to_string(),
                "BTC",
                "0",
            ),
        );
        let mut constrained = domain::rules();
        constrained.min_qty = "0.2".parse().unwrap();
        let mut waiting =
            grid_core::polling::plan_cycle(&first.state, &domain::config(), &constrained, &obs)
                .unwrap()
                .state;
        waiting.orders[0].qty = "0.001".parse().unwrap();
        let dir = disk::TestDir::new("restart-invalid-source");
        let file = StateFile::initialize(dir.path(), disk::identity(), &account(waiting)).unwrap();
        assert!(matches!(
            PollingRuntime::from_store(file).await,
            Err(ExecutionError::InvalidState(_))
        ));
        assert!(matches!(
            PollingRuntime::open(dir.path().into(), disk::identity()).await,
            Err(ExecutionError::InvalidState(_))
        ));
        assert!(StateFile::open::<PollingState>(dir.path(), disk::identity()).is_ok());
    });
}
