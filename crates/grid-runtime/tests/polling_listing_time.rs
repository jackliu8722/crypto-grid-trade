#[path = "../../grid-core/tests/polling_support/mod.rs"]
mod domain;
mod support;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use exchange_api::{FillPage, FillRecord, OrderSnapshot, QueryObservation, SubmitObservation};
use grid_core::model::ids::TimestampMillis;
use grid_core::model::order::OrderSide;
use grid_core::model::state::OrderStatus;
use grid_core::polling::{PollingState, PollingStatus};
use grid_runtime::executor::PollingRuntime;
use grid_runtime::poller::PairPollingConfig;
use grid_store::state_file::{AccountState, StateFile};
use support::{MockAdapter, mock_adapter::Call, polling_disk as disk};

fn run(future: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(future);
}
fn state() -> PollingState {
    let mut state = domain::buy_filled().state;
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
fn initialize(dir: &disk::TestDir, state: PollingState) -> StateFile {
    let account = AccountState::new(
        disk::identity(),
        BTreeMap::from([("BTC-USDT".into(), state)]),
        100000,
    );
    StateFile::initialize(dir.path(), disk::identity(), &account).unwrap()
}
fn opens(adapter: &MockAdapter, state: &PollingState, now: u64, ask: &str) {
    let mut book = domain::book(state, "945", ask);
    book.received_at = TimestampMillis(now);
    adapter.set_book(book);
    adapter.push_open(Ok(state
        .orders
        .iter()
        .filter(|o| !o.status.is_terminal())
        .map(|o| OrderSnapshot {
            original_qty: o.qty,
            side: o.side,
            price: o.price.get(),
            key: o.key.clone(),
            status: OrderStatus::Open,
            filled_qty: "0".parse().unwrap(),
            cumulative_quote: "0".parse().unwrap(),
        })
        .collect()));
}
fn cancels(adapter: &MockAdapter) -> usize {
    adapter
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::Cancel))
        .count()
}

#[test]
fn accepted_sell_waits_full_interval_from_actual_confirmation_in_current_process() {
    run(async {
        let dir = disk::TestDir::new("listing-accepted");
        let mut state = domain::initial().state;
        for order in &mut state.orders {
            order.status = PollingStatus::Open;
            order.request_pending = false;
        }
        let mut cfg = configs();
        cfg.get_mut("BTC-USDT").unwrap().strategy.strategy_budget = "200".parse().unwrap();
        let mut runtime = PollingRuntime::from_store(initialize(&dir, state.clone()))
            .await
            .unwrap();
        let adapter = MockAdapter::new();
        adapter.set_rules(domain::rules());
        opens(&adapter, &state, 100000, "970");
        runtime
            .run_once(&adapter, || TimestampMillis(100000), &cfg)
            .await
            .unwrap();
        let buy = &state.orders[0];
        let mut other = state.clone();
        other.orders.remove(0);
        opens(&adapter, &other, 103000, "970");
        let quote = grid_core::polling::notional(buy.price, buy.qty).unwrap();
        adapter.push_query(Ok(QueryObservation::Found(Box::new(OrderSnapshot {
            original_qty: buy.qty,
            side: buy.side,
            price: buy.price.get(),
            key: buy.key.clone(),
            status: OrderStatus::Filled,
            filled_qty: buy.qty,
            cumulative_quote: quote,
        }))));
        adapter.push_fills(Ok(FillPage {
            fills: vec![FillRecord {
                fill_key: grid_core::model::ids::FillKey::new(
                    buy.key.account.clone(),
                    buy.key.instrument.clone(),
                    &buy.key.client_order_id,
                    "trade",
                ),
                qty: buy.qty,
                quote,
                fee: Some(grid_core::fees::ActualFee {
                    asset: grid_core::fees::FeeAsset::Quote,
                    amount: "0".parse().unwrap(),
                    valuation: None,
                    recovered: false,
                }),
                at: TimestampMillis(103000),
            }],
            next_cursor: None,
            complete: true,
        }));
        let now = Arc::new(AtomicU64::new(103000));
        let accepted_at = now.clone();
        let template = buy.key.clone();
        adapter.on_place(move |request, _| {
            accepted_at.store(107000, Ordering::SeqCst);
            let mut key = template.clone();
            key.client_order_id = request.client_order_id.clone();
            SubmitObservation::Accepted { key }
        });
        runtime
            .run_once(
                &adapter,
                || TimestampMillis(now.load(Ordering::SeqCst)),
                &cfg,
            )
            .await
            .unwrap();
        let accepted = runtime.state().strategies["BTC-USDT"].clone();
        let sell = accepted
            .orders
            .iter()
            .find(|o| o.side == OrderSide::Sell)
            .unwrap();
        assert_eq!(sell.listed_at, TimestampMillis(107000));
        opens(&adapter, &accepted, 163000, "960");
        runtime
            .run_once(&adapter, || TimestampMillis(163000), &cfg)
            .await
            .unwrap();
        assert_eq!(
            cancels(&adapter),
            0,
            "only 56 seconds elapsed since confirmation"
        );
        opens(&adapter, &accepted, 167000, "960");
        runtime
            .run_once(&adapter, || TimestampMillis(167000), &cfg)
            .await
            .unwrap();
        assert_eq!(cancels(&adapter), 1);
        assert_eq!(
            runtime.state().strategies["BTC-USDT"]
                .orders
                .last()
                .unwrap()
                .listed_at,
            TimestampMillis(107000)
        );
    });
}

#[test]
fn first_active_old_sell_claim_records_time_without_automatic_repricing() {
    run(async {
        for status in [PollingStatus::Prepared, PollingStatus::Unknown] {
            let dir = disk::TestDir::new("listing-claimed");
            let mut state = state();
            let sell = state
                .orders
                .iter_mut()
                .find(|o| o.side == OrderSide::Sell)
                .unwrap();
            sell.status = status;
            sell.request_pending = true;
            let original = sell.clone();
            drop(initialize(&dir, state.clone()));
            let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
                .await
                .unwrap();
            let adapter = MockAdapter::new();
            adapter.set_rules(domain::rules());
            let mut buys = state.clone();
            buys.orders.retain(|o| o.side == OrderSide::Buy);
            opens(&adapter, &buys, 200000, "960");
            adapter.push_query(Ok(QueryObservation::Found(Box::new(OrderSnapshot {
                original_qty: original.qty,
                side: original.side,
                price: original.price.get(),
                key: original.key.clone(),
                status: OrderStatus::Open,
                filled_qty: "0".parse().unwrap(),
                cumulative_quote: "0".parse().unwrap(),
            }))));
            runtime
                .run_once(&adapter, || TimestampMillis(200000), &configs())
                .await
                .unwrap();
            assert_eq!(
                cancels(&adapter),
                0,
                "first claim must not immediately reprice"
            );
            drop(runtime);
            let mut runtime = PollingRuntime::open(dir.path().into(), disk::identity())
                .await
                .unwrap();
            for now in [230000, 260000] {
                let before = runtime.state().strategies["BTC-USDT"].clone();
                opens(&adapter, &before, now, "960");
                runtime
                    .run_once(&adapter, || TimestampMillis(now), &configs())
                    .await
                    .unwrap();
                let sell = runtime.state().strategies["BTC-USDT"]
                    .orders
                    .iter()
                    .find(|o| o.key == original.key)
                    .unwrap();
                assert_eq!(sell.listed_at, TimestampMillis(200000));
                assert_eq!((sell.price, sell.qty), (original.price, original.qty));
                assert_eq!(cancels(&adapter), 0);
            }
            assert!(!adapter.calls().iter().any(|c| matches!(c, Call::Place)));
            assert_eq!(
                runtime.state().strategies["BTC-USDT"].sequence,
                state.sequence
            );
        }
    });
}
