#[path = "../../grid-core/tests/polling_support/mod.rs"]
mod domain;
mod support;

use exchange_api::{
    AdapterError, CancelObservation, FillPage, FillRecord, OrderSnapshot, QueryObservation,
};
use grid_core::fees::{ActualFee, FeeAsset};
use grid_core::model::ids::{FillKey, TimestampMillis};
use grid_core::model::order::OrderSide;
use grid_core::model::state::OrderStatus;
use grid_core::polling::{PollingOrder, PollingState, PollingStatus, notional};
use grid_runtime::executor::{ExecutionError, PairExecution, PollingRuntime, StrategyStatus};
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
    a.set_book(domain::book(s, "945", "970"));
    a
}
fn active(mut s: PollingState) -> PollingState {
    for order in s.orders.iter_mut().filter(|o| !o.status.is_terminal()) {
        order.status = PollingStatus::Open;
        order.request_pending = false;
    }
    s
}
fn snapshot(o: &PollingOrder, status: OrderStatus, qty: &str, quote: &str) -> OrderSnapshot {
    OrderSnapshot {
        original_qty: o.qty,
        side: o.side,
        price: o.price.get(),
        key: o.key.clone(),
        status,
        filled_qty: qty.parse().unwrap(),
        cumulative_quote: quote.parse().unwrap(),
    }
}
fn opens(a: &MockAdapter, s: &PollingState) {
    a.push_open(Ok(s
        .orders
        .iter()
        .filter(|o| !o.status.is_terminal())
        .map(|o| snapshot(o, OrderStatus::Open, "0", "0"))
        .collect()));
}
fn terminal(a: &MockAdapter, o: &PollingOrder, qty: &str, quote: &str, fee: bool) {
    a.push_query(Ok(QueryObservation::Found(Box::new(snapshot(
        o,
        OrderStatus::Canceled,
        qty,
        quote,
    )))));
    a.push_fills(Ok(FillPage {
        fills: if qty == "0" {
            vec![]
        } else {
            vec![FillRecord {
                fill_key: FillKey::new(
                    o.key.account.clone(),
                    o.key.instrument.clone(),
                    &o.key.client_order_id,
                    "stop-trade",
                ),
                qty: qty.parse().unwrap(),
                quote: quote.parse().unwrap(),
                fee: fee.then_some(ActualFee {
                    asset: FeeAsset::Quote,
                    amount: "0.01".parse().unwrap(),
                    valuation: None,
                    recovered: false,
                }),
                at: TimestampMillis(103000),
            }]
        },
        next_cursor: None,
        complete: true,
    }));
}
fn no_places(a: &MockAdapter) {
    assert!(!a.calls().iter().any(|c| matches!(c, Call::Place)));
}

#[test]
fn stop_is_durable_before_cancel_and_only_verified_terminal_facts_complete_it() {
    run(async {
        let dir = disk::TestDir::new("stop-durable");
        let s = active(domain::initial().state);
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let path = file.layout().state_path.clone();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Running)
        );
        runtime
            .request_stop("BTC-USDT", TimestampMillis(100000))
            .await
            .unwrap();
        let saved: AccountState<PollingState> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(saved.strategies["BTC-USDT"].stopped);
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );
        let a = adapter(&s);
        opens(&a, &s);
        for o in &s.orders {
            a.push_cancel(Ok(CancelObservation::Canceled {
                key: o.key.clone(),
                final_filled_qty: "0".parse().unwrap(),
            }));
        }
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );
        assert_eq!(
            a.calls()
                .iter()
                .filter(|c| matches!(c, Call::Cancel))
                .count(),
            2
        );
        a.push_open(Ok(vec![]));
        for o in &s.orders {
            terminal(&a, o, "0", "0", true);
        }
        runtime
            .run_once(&a, || TimestampMillis(103000), &configs())
            .await
            .unwrap();
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopped)
        );
        no_places(&a);
        let saved: AccountState<PollingState> =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(&saved, runtime.state());
        drop(runtime);
        let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
            .await
            .unwrap();
        let a = adapter(&s);
        a.push_open(Ok(vec![]));
        runtime
            .run_once(&a, || TimestampMillis(106000), &configs())
            .await
            .unwrap();
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopped)
        );
        no_places(&a);
    });
}

#[test]
fn restart_immediately_after_stop_marker_continues_cancelling_original_orders() {
    run(async {
        let dir = disk::TestDir::new("stop-restart-marker");
        let s = active(domain::buy_filled().state);
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .request_stop("BTC-USDT", TimestampMillis(100000))
            .await
            .unwrap();
        drop(runtime);
        let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
            .await
            .unwrap();
        let a = adapter(&s);
        opens(&a, &s);
        for _ in s.orders.iter().filter(|o| !o.status.is_terminal()) {
            a.push_cancel(Ok(CancelObservation::OutcomeUnknown));
        }
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );
        assert_eq!(
            a.calls()
                .iter()
                .filter(|c| matches!(c, Call::Cancel))
                .count(),
            s.orders.iter().filter(|o| !o.status.is_terminal()).count()
        );
        assert_eq!(runtime.state().strategies["BTC-USDT"].sequence, s.sequence);
        no_places(&a);
    });
}

#[test]
fn buy_fill_during_stop_is_saved_without_sell_or_replenishment() {
    run(async {
        let dir = disk::TestDir::new("stop-buy-fill");
        let s = active(domain::initial().state);
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .request_stop("BTC-USDT", TimestampMillis(100000))
            .await
            .unwrap();
        let a = adapter(&s);
        a.push_open(Ok(vec![]));
        terminal(
            &a,
            &s.orders[0],
            &s.orders[0].qty.to_string(),
            &notional(s.orders[0].price, s.orders[0].qty)
                .unwrap()
                .to_string(),
            true,
        );
        terminal(&a, &s.orders[1], "0", "0", true);
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        let after = &runtime.state().strategies["BTC-USDT"];
        assert_eq!(after.orders.len(), s.orders.len());
        assert_eq!(after.batches.len(), 1);
        assert_eq!(after.batches[0].gross_qty, s.orders[0].qty);
        assert_eq!(after.sequence, s.sequence);
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopped)
        );
        no_places(&a);
    });
}

#[test]
fn sell_cancel_race_saves_final_fill_without_replacement_or_rebuy() {
    run(async {
        let dir = disk::TestDir::new("stop-sell-race");
        let s = active(domain::buy_filled().state);
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .request_stop("BTC-USDT", TimestampMillis(100000))
            .await
            .unwrap();
        let a = adapter(&s);
        opens(&a, &s);
        for o in s.orders.iter().filter(|o| !o.status.is_terminal()) {
            a.push_cancel(Ok(CancelObservation::Canceled {
                key: o.key.clone(),
                final_filled_qty: if o.side == OrderSide::Sell {
                    "0.02"
                } else {
                    "0"
                }
                .parse()
                .unwrap(),
            }));
        }
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        a.push_open(Ok(vec![]));
        for o in s.orders.iter().filter(|o| !o.status.is_terminal()) {
            if o.side == OrderSide::Sell {
                terminal(&a, o, "0.02", "19.4", true);
            } else {
                terminal(&a, o, "0", "0", true);
            }
        }
        runtime
            .run_once(&a, || TimestampMillis(103000), &configs())
            .await
            .unwrap();
        assert_eq!(
            runtime.state().strategies["BTC-USDT"].batches[0].sold_qty,
            "0.02".parse().unwrap()
        );
        assert_eq!(
            runtime.state().strategies["BTC-USDT"].orders.len(),
            s.orders.len()
        );
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopped)
        );
        no_places(&a);
    });
}

#[test]
fn unknown_submit_not_found_keeps_stop_pending_until_claimed_and_cancelled() {
    run(async {
        let dir = disk::TestDir::new("stop-unknown");
        let mut s = domain::initial().state;
        s.orders[0].status = PollingStatus::Unknown;
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .request_stop("BTC-USDT", TimestampMillis(100000))
            .await
            .unwrap();
        let a = adapter(&s);
        for now in [100000, 103000] {
            a.push_open(Ok(vec![]));
            for _ in &s.orders {
                a.push_query(Ok(QueryObservation::NotFound));
            }
            runtime
                .run_once(&a, || TimestampMillis(now), &configs())
                .await
                .unwrap();
            assert_eq!(
                runtime.strategy_status("BTC-USDT"),
                Some(StrategyStatus::Stopping)
            );
            assert_eq!(runtime.state().strategies["BTC-USDT"].orders, s.orders);
        }
        opens(&a, &s);
        for _ in &s.orders {
            a.push_cancel(Ok(CancelObservation::OutcomeUnknown));
        }
        runtime
            .run_once(&a, || TimestampMillis(106000), &configs())
            .await
            .unwrap();
        assert_eq!(
            a.calls()
                .iter()
                .filter(|c| matches!(c, Call::Cancel))
                .count(),
            2
        );
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );
        no_places(&a);
    });
}

#[test]
fn missing_fee_prevents_stop_completion_until_recovered_after_restart() {
    run(async {
        let dir = disk::TestDir::new("stop-fee");
        let s = active(domain::initial().state);
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .request_stop("BTC-USDT", TimestampMillis(100000))
            .await
            .unwrap();
        let a = adapter(&s);
        a.push_open(Ok(vec![]));
        terminal(&a, &s.orders[0], "0.02", "18.8", false);
        terminal(&a, &s.orders[1], "0", "0", true);
        runtime
            .run_once(&a, || TimestampMillis(100000), &configs())
            .await
            .unwrap();
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );
        drop(runtime);
        let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
            .await
            .unwrap();
        a.push_open(Ok(vec![]));
        terminal(&a, &s.orders[0], "0.02", "18.8", true);
        runtime
            .run_once(&a, || TimestampMillis(103000), &configs())
            .await
            .unwrap();
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopped)
        );
        assert_eq!(
            runtime.state().strategies["BTC-USDT"].orders[0].fills.len(),
            1
        );
        no_places(&a);
    });
}

#[test]
fn query_error_keeps_stopping_and_other_pair_still_places_orders() {
    run(async {
        let dir = disk::TestDir::new("stop-isolation");
        let s = active(domain::initial().state);
        let mut other = domain::state();
        other.instrument.base_asset = "ETH".into();
        other.sequence.prefix = "eth-".into();
        let mut state = account(s.clone());
        state.strategies.insert("ETH-USDT".into(), other.clone());
        let file = StateFile::initialize(dir.path(), disk::identity(), &state).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .request_stop("BTC-USDT", TimestampMillis(100000))
            .await
            .unwrap();
        let a = adapter(&other);
        a.push_open(Err(AdapterError::Unavailable("offline".into())));
        a.push_open(Ok(vec![]));
        let mut cfg = configs();
        let mut eth = cfg["BTC-USDT"].clone();
        eth.instrument = other.instrument.clone();
        cfg.insert("ETH-USDT".into(), eth);
        let reports = runtime
            .run_once(&a, || TimestampMillis(100000), &cfg)
            .await
            .unwrap();
        assert!(matches!(reports["BTC-USDT"], PairExecution::QueryFailed(_)));
        assert!(matches!(
            reports["ETH-USDT"],
            PairExecution::Executed { .. }
        ));
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );
        assert_eq!(
            a.calls()
                .iter()
                .filter(|c| matches!(c, Call::Place))
                .count(),
            2
        );
        assert_eq!(runtime.state().strategies["BTC-USDT"].orders, s.orders);
    });
}

#[test]
fn stop_marker_save_failure_sends_nothing_and_requires_reopen() {
    run(async {
        let dir = disk::TestDir::new("stop-save-fail");
        let s = active(domain::initial().state);
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let temp = file.layout().temp_path.clone();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        std::fs::create_dir(temp).unwrap();
        assert!(matches!(
            runtime
                .request_stop("BTC-USDT", TimestampMillis(100000))
                .await,
            Err(ExecutionError::Store(_))
        ));
        let a = adapter(&s);
        assert!(matches!(
            runtime
                .run_once(&a, || TimestampMillis(100000), &configs())
                .await,
            Err(ExecutionError::ReopenRequired)
        ));
        assert!(a.calls().is_empty());
        assert_ne!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopped)
        );
    });
}

#[test]
fn terminal_save_failure_cannot_report_stopped_or_continue_requests() {
    run(async {
        let dir = disk::TestDir::new("stop-final-save-fail");
        let s = active(domain::initial().state);
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let temp = file.layout().temp_path.clone();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .request_stop("BTC-USDT", TimestampMillis(100000))
            .await
            .unwrap();
        std::fs::create_dir(&temp).unwrap();
        let a = adapter(&s);
        a.push_open(Ok(vec![]));
        for o in &s.orders {
            terminal(&a, o, "0", "0", true);
        }
        assert!(matches!(
            runtime
                .run_once(&a, || TimestampMillis(100000), &configs())
                .await,
            Err(ExecutionError::Store(_))
        ));
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );
        no_places(&a);
        drop(runtime);
        std::fs::remove_dir(temp).unwrap();
        let runtime = PollingRuntime::open(dir.path().into(), disk::identity())
            .await
            .unwrap();
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );
    });
}

#[test]
fn cancelled_stop_cycle_has_durable_marker_and_cancel_intents_before_first_delete() {
    run(async {
        let dir = disk::TestDir::new("stop-cancelled-cycle");
        let s = active(domain::initial().state);
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
        let path = file.layout().state_path.clone();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        runtime
            .request_stop("BTC-USDT", TimestampMillis(100000))
            .await
            .unwrap();
        let a = adapter(&s);
        opens(&a, &s);
        a.hang_next(Call::Cancel);
        let cfg = configs();
        let mut future = Box::pin(runtime.run_once(&a, || TimestampMillis(100000), &cfg));
        std::future::poll_fn(|cx| {
            assert!(future.as_mut().poll(cx).is_pending());
            if a.calls().iter().any(|c| matches!(c, Call::Cancel)) {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
        let saved: AccountState<PollingState> =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(saved.strategies["BTC-USDT"].stopped);
        assert!(
            saved.strategies["BTC-USDT"]
                .orders
                .iter()
                .all(|o| o.cancel_pending)
        );
        drop(future);
        assert!(matches!(
            runtime.run_once(&a, || TimestampMillis(103000), &cfg).await,
            Err(ExecutionError::ReopenRequired)
        ));
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );
        assert_eq!(
            a.calls()
                .iter()
                .filter(|c| matches!(c, Call::Cancel))
                .count(),
            1
        );
        no_places(&a);
        drop(runtime);
        let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
            .await
            .unwrap();
        let a = adapter(&s);
        opens(&a, &s);
        for _ in &s.orders {
            a.push_cancel(Ok(CancelObservation::OutcomeUnknown));
        }
        runtime
            .run_once(&a, || TimestampMillis(103000), &cfg)
            .await
            .unwrap();
        assert_eq!(
            a.calls()
                .iter()
                .filter(|c| matches!(c, Call::Cancel))
                .count(),
            2
        );
        no_places(&a);
    });
}

#[test]
fn stop_request_is_idempotent_and_unknown_strategy_does_not_block_valid_stop() {
    run(async {
        let dir = disk::TestDir::new("stop-idempotent");
        let file =
            StateFile::initialize(dir.path(), disk::identity(), &account(domain::state())).unwrap();
        let mut runtime = PollingRuntime::from_store(file).await.unwrap();
        assert_eq!(runtime.strategy_status("missing"), None);
        assert!(matches!(
            runtime
                .request_stop("missing", TimestampMillis(100000))
                .await,
            Err(ExecutionError::Core(_))
        ));
        runtime
            .request_stop("BTC-USDT", TimestampMillis(100000))
            .await
            .unwrap();
        let saved = runtime.state().clone();
        runtime
            .request_stop("BTC-USDT", TimestampMillis(103000))
            .await
            .unwrap();
        assert_eq!(runtime.state(), &saved);
        assert_eq!(
            runtime.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopped)
        );
    });
}

#[test]
fn changed_exchange_rules_do_not_block_stop_cancels_or_terminal_fact_saves() {
    run(async {
        for case in 0..3 {
            let dir = disk::TestDir::new("stop-changed-rules");
            let s = active(domain::initial().state);
            let file =
                StateFile::initialize(dir.path(), disk::identity(), &account(s.clone())).unwrap();
            let mut runtime = PollingRuntime::from_store(file).await.unwrap();
            runtime
                .request_stop("BTC-USDT", TimestampMillis(100000))
                .await
                .unwrap();
            let a = adapter(&s);
            let mut rules = domain::rules();
            match case {
                0 => rules.min_qty = "0.2".parse().unwrap(),
                1 => rules.min_quote_amount = "101".parse().unwrap(),
                _ => rules.price_tick = "0.03".parse().unwrap(),
            }
            a.set_rules(rules);
            opens(&a, &s);
            for o in &s.orders {
                a.push_cancel(Ok(CancelObservation::Canceled {
                    key: o.key.clone(),
                    final_filled_qty: "0.02".parse().unwrap(),
                }));
            }
            let report = runtime
                .run_once(&a, || TimestampMillis(100000), &configs())
                .await
                .unwrap();
            assert!(
                matches!(report["BTC-USDT"], PairExecution::Executed { .. }),
                "{report:?}"
            );
            assert_eq!(
                a.calls()
                    .iter()
                    .filter(|c| matches!(c, Call::Cancel))
                    .count(),
                2
            );
            a.push_open(Ok(vec![]));
            for o in &s.orders {
                terminal(&a, o, "0.02", "18.8", true);
            }
            runtime
                .run_once(&a, || TimestampMillis(103000), &configs())
                .await
                .unwrap();
            assert_eq!(
                runtime.strategy_status("BTC-USDT"),
                Some(StrategyStatus::Stopped)
            );
            assert_eq!(runtime.state().strategies["BTC-USDT"].batches.len(), 2);
            no_places(&a);
            drop(runtime);
            let restored = PollingRuntime::open(dir.path().into(), disk::identity())
                .await
                .unwrap();
            assert_eq!(
                restored.strategy_status("BTC-USDT"),
                Some(StrategyStatus::Stopped)
            );
        }
    });
}
