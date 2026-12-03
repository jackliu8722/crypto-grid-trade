#[path = "../../grid-core/tests/polling_support/mod.rs"]
mod domain;
mod support;

use exchange_api::{AdapterError, FillPage, FillRecord, OrderSnapshot, QueryObservation};
use grid_core::fees::{ActualFee, FeeAsset};
use grid_core::model::ids::*;
use grid_core::model::market::MarketKind;
use grid_core::model::order::OrderSide;
use grid_core::model::state::OrderStatus;
use grid_core::polling::*;
use grid_runtime::poller::{PairCycle, PairPollingConfig, PollError, Poller, QueryKind};
use grid_store::state_file::{AccountIdentity, AccountState};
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
        AccountIdentity {
            exchange_id: "mock".into(),
            account_id: "account".into(),
        },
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
    a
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
fn fill(o: &PollingOrder, id: &str, qty: &str, quote: &str, fee: bool) -> FillRecord {
    FillRecord {
        fill_key: FillKey::new(
            o.key.account.clone(),
            o.key.instrument.clone(),
            &o.key.client_order_id,
            id,
        ),
        qty: qty.parse().unwrap(),
        quote: quote.parse().unwrap(),
        fee: fee.then_some(ActualFee {
            asset: FeeAsset::Base,
            amount: "0.0001".parse().unwrap(),
            valuation: None,
            recovered: false,
        }),
        at: TimestampMillis(100000),
    }
}
fn page(fills: Vec<FillRecord>, next: Option<&str>) -> FillPage {
    FillPage {
        fills,
        next_cursor: next.map(str::to_string),
        complete: next.is_none(),
    }
}
fn planned(result: &BTreeMap<String, PairCycle>) -> &grid_runtime::poller::ReadOnlyCycle {
    match &result["BTC-USDT"] {
        PairCycle::Planned(c) => c,
        other => panic!("{other:?}"),
    }
}

#[test]
fn collects_before_planning_uses_one_book_and_never_submits_or_installs_intents() {
    run(async {
        let s = domain::state();
        let a = adapter(&s);
        a.push_open(Ok(vec![]));
        let state = account(s);
        let before = state.clone();
        let result = Poller::default()
            .poll_account(&state, &a, || TimestampMillis(100000), &configs())
            .await;
        let c = planned(&result);
        assert_eq!(c.plan.actions.len(), 2);
        assert_eq!(state, before);
        assert_eq!(
            c.observation.book,
            domain::book(&state.strategies["BTC-USDT"], "945", "946")
        );
        assert_eq!(
            a.calls(),
            vec![
                Call::OpenOrders(domain::state().instrument.clone()),
                Call::Rules(domain::state().instrument.clone()),
                Call::Book(domain::state().instrument)
            ]
        );
    });
}

#[test]
fn manual_orders_ignored_but_same_prefix_orphan_blocks_pair() {
    run(async {
        for orphan in [false, true] {
            let s = domain::state();
            let a = adapter(&s);
            let mut manual = domain::initial().state.orders[0].clone();
            manual.key.client_order_id = if orphan { "grid-orphan" } else { "manual" }.into();
            a.push_open(Ok(vec![snapshot(&manual, OrderStatus::Open, "0", "0")]));
            let result = Poller::default()
                .poll_account(&account(s), &a, || TimestampMillis(100000), &configs())
                .await;
            if orphan {
                assert!(matches!(
                    result["BTC-USDT"],
                    PairCycle::Failed(PollError::Ownership)
                ));
            } else {
                assert_eq!(planned(&result).plan.actions.len(), 2);
            }
        }
    });
}

#[test]
fn missing_orders_and_all_fill_pages_resolve_before_one_total_deficit() {
    run(async {
        let s = domain::initial().state;
        let a = adapter(&s);
        a.push_open(Ok(vec![]));
        for o in &s.orders {
            let qty = o.qty.to_string();
            let quote = notional(o.price, o.qty).unwrap().to_string();
            a.push_query(Ok(QueryObservation::Found(Box::new(snapshot(
                o,
                OrderStatus::Filled,
                &qty,
                &quote,
            )))));
            a.push_fills(Ok(page(vec![], Some("next"))));
            a.push_fills(Ok(page(vec![fill(o, "trade", &qty, &quote, true)], None)));
        }
        let result = Poller::default()
            .poll_account(
                &account(s.clone()),
                &a,
                || TimestampMillis(100000),
                &configs(),
            )
            .await;
        let c = planned(&result);
        assert_eq!(c.plan.actions.iter().filter(|a| matches!(a, PollingAction::Place { order, .. } if order.side == OrderSide::Buy)).count(), 2);
        assert_eq!(c.plan.actions.iter().filter(|a| matches!(a, PollingAction::Place { order, .. } if order.side == OrderSide::Sell)).count(), 2);
        assert_eq!(c.plan.state.batches.len(), 2);
        let calls = a.calls();
        assert!(matches!(calls.last(), Some(Call::Book(_))));
        let cursors: Vec<_> = calls
            .iter()
            .filter_map(|c| match c {
                Call::Fills(q) => Some(q.cursor.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            cursors,
            vec![None, Some("next".into()), None, Some("next".into())]
        );
    });
}

#[test]
fn missing_fee_keeps_original_order_and_no_sell_then_next_cycle_completes() {
    run(async {
        let mut s = domain::initial().state;
        s.stopped = true;
        let a = adapter(&s);
        a.push_open(Ok(vec![snapshot(
            &s.orders[1],
            OrderStatus::Open,
            "0",
            "0",
        )]));
        let o = s.orders[0].clone();
        let q = o.qty.to_string();
        let v = notional(o.price, o.qty).unwrap().to_string();
        a.push_query(Ok(QueryObservation::Found(Box::new(snapshot(
            &o,
            OrderStatus::Filled,
            &q,
            &v,
        )))));
        a.push_fills(Ok(page(vec![fill(&o, "t", &q, &v, false)], None)));
        let result = Poller::default()
            .poll_account(&account(s), &a, || TimestampMillis(100000), &configs())
            .await;
        let mut s = planned(&result).plan.state.clone();
        assert!(s.batches.is_empty());
        assert!(s.orders[0].fills[0].fee.is_none());
        s.stopped = false;
        let a = adapter(&s);
        a.push_open(Ok(vec![snapshot(
            &s.orders[1],
            OrderStatus::Open,
            "0",
            "0",
        )]));
        a.push_query(Ok(QueryObservation::Found(Box::new(snapshot(
            &o,
            OrderStatus::Filled,
            &q,
            &v,
        )))));
        a.push_fills(Ok(page(vec![fill(&o, "t", &q, &v, true)], None)));
        let result = Poller::default()
            .poll_account(&account(s), &a, || TimestampMillis(100001), &configs())
            .await;
        assert_eq!(planned(&result).plan.state.batches.len(), 1);
    });
}

#[test]
fn timeout_isolated_and_not_due_pair_does_not_sleep_before_other_pair() {
    run(async {
        let s = domain::state();
        let a = adapter(&s);
        let mut state = account(s.clone());
        let mut b = s.clone();
        b.instrument = InstrumentId::new("ETH", "USDT", MarketKind::Spot);
        state.strategies.insert("ETH-USDT".into(), b.clone());
        let mut cfg = configs();
        let mut bc = cfg["BTC-USDT"].clone();
        bc.instrument = b.instrument.clone();
        cfg.insert("ETH-USDT".into(), bc);
        cfg.get_mut("ETH-USDT").unwrap().poll_interval_ms = 1;
        a.set_book(domain::book(&b, "945", "946"));
        a.push_open_timeout();
        a.push_open(Ok(vec![]));
        let mut poller = Poller::default();
        let result = poller
            .poll_account(&state, &a, || TimestampMillis(100000), &cfg)
            .await;
        assert!(matches!(
            result["BTC-USDT"],
            PairCycle::Failed(PollError::Timeout(QueryKind::OpenOrders))
        ));
        assert!(matches!(result["ETH-USDT"], PairCycle::Planned(_)));
        a.push_open(Ok(vec![]));
        let result = poller
            .poll_account(&state, &a, || TimestampMillis(100001), &cfg)
            .await;
        assert!(matches!(result["BTC-USDT"], PairCycle::NotDue { .. }));
        assert!(matches!(result["ETH-USDT"], PairCycle::Planned(_)));
        assert!(
            !a.calls()
                .iter()
                .any(|c| matches!(c, Call::Place | Call::Cancel))
        );
    });
}

#[test]
fn not_found_retains_prepared_identity_and_reservation_without_replacement() {
    run(async {
        let s = domain::initial().state;
        let a = adapter(&s);
        a.push_open(Ok(vec![]));
        for _ in &s.orders {
            a.push_query(Ok(QueryObservation::NotFound));
        }
        let result = Poller::default()
            .poll_account(
                &account(s.clone()),
                &a,
                || TimestampMillis(100000),
                &configs(),
            )
            .await;
        let c = planned(&result);
        assert!(c.plan.actions.is_empty());
        assert_eq!(c.plan.state, s);
    });
}

#[test]
fn out_of_range_book_pauses_buys() {
    run(async {
        let s = domain::state();
        let a = adapter(&s);
        a.set_book(domain::book(&s, "970", "971"));
        a.push_open(Ok(vec![]));
        let result = Poller::default()
            .poll_account(&account(s), &a, || TimestampMillis(100000), &configs())
            .await;
        assert!(planned(&result).plan.actions.is_empty());
    });
}

#[test]
fn query_failure_produces_no_partial_plan() {
    run(async {
        let s = domain::initial().state;
        let a = adapter(&s);
        a.push_open(Ok(vec![]));
        a.push_query(Err(AdapterError::OutcomeUnknown));
        let state = account(s);
        let before = state.clone();
        let result = Poller::default()
            .poll_account(&state, &a, || TimestampMillis(100000), &configs())
            .await;
        assert!(matches!(
            result["BTC-USDT"],
            PairCycle::Failed(PollError::Adapter {
                kind: QueryKind::Order,
                ..
            })
        ));
        assert_eq!(state, before);
        assert_eq!(a.calls().len(), 2);
    });
}

#[test]
fn bad_pagination_identity_or_coverage_blocks_planning() {
    run(async {
        for case in 0..6 {
            let s = domain::initial().state;
            let a = adapter(&s);
            a.push_open(Ok(vec![snapshot(
                &s.orders[1],
                OrderStatus::Open,
                "0",
                "0",
            )]));
            let o = &s.orders[0];
            let q = o.qty.to_string();
            let v = notional(o.price, o.qty).unwrap().to_string();
            a.push_query(Ok(QueryObservation::Found(Box::new(snapshot(
                o,
                OrderStatus::Filled,
                &q,
                &v,
            )))));
            let mut f = fill(o, "t", &q, &v, true);
            match case {
                0 => {
                    a.push_fills(Ok(page(vec![], Some("a"))));
                    a.push_fills(Ok(page(vec![], Some("b"))));
                    a.push_fills(Ok(page(vec![], Some("a"))));
                }
                1 => a.push_fills(Ok(FillPage {
                    fills: vec![],
                    next_cursor: None,
                    complete: false,
                })),
                2 => {
                    f.fill_key.client_order_id = "foreign".into();
                    a.push_fills(Ok(page(vec![f], None)));
                }
                3 => a.push_fills(Ok(page(vec![], None))),
                4 => {
                    f.quote = "0.01".parse().unwrap();
                    a.push_fills(Ok(page(vec![f], None)));
                }
                _ => {
                    a.push_fills(Err(AdapterError::Unavailable("page failed".into())));
                }
            }
            let result = Poller::default()
                .poll_account(&account(s), &a, || TimestampMillis(100000), &configs())
                .await;
            assert!(
                matches!(result["BTC-USDT"], PairCycle::Failed(_)),
                "case {case}: {result:?}"
            );
            assert!(
                !a.calls()
                    .iter()
                    .any(|c| matches!(c, Call::Book(_) | Call::Place | Call::Cancel))
            );
        }
    });
}

#[test]
fn partial_active_order_queries_fills_and_deduplicates_overlapping_pages() {
    run(async {
        let s = domain::initial().state;
        let a = adapter(&s);
        let o = &s.orders[0];
        a.push_open(Ok(vec![
            snapshot(o, OrderStatus::PartiallyFilled, "0.05", "47"),
            snapshot(&s.orders[1], OrderStatus::Open, "0", "0"),
        ]));
        let f = fill(o, "trade", "0.05", "47", true);
        a.push_fills(Ok(page(vec![f.clone()], Some("2"))));
        a.push_fills(Ok(page(vec![f], None)));
        let result = Poller::default()
            .poll_account(&account(s), &a, || TimestampMillis(100000), &configs())
            .await;
        assert_eq!(
            planned(&result).plan.state.orders[0]
                .gross_qty()
                .unwrap()
                .to_string(),
            "0.05"
        );
        assert!(planned(&result).plan.state.batches.is_empty());
    });
}

#[test]
fn rejects_wrong_local_account_fingerprint_and_unlinked_order_before_rest() {
    run(async {
        for case in 0..4 {
            let mut s = domain::initial().state;
            match case {
                0 => s.account.account_id = "foreign".into(),
                1 => s.config_fingerprint = "changed".into(),
                2 => {
                    s.cells[4].buy_order_id = None;
                }
                _ => s.sequence.prefix.clear(),
            }
            let a = adapter(&s);
            let result = Poller::default()
                .poll_account(&account(s), &a, || TimestampMillis(100000), &configs())
                .await;
            assert!(
                matches!(result["BTC-USDT"], PairCycle::Failed(_)),
                "case {case}"
            );
            assert!(a.calls().is_empty());
        }
    });
}

#[test]
fn persisted_zero_fill_rejection_history_does_not_block_later_cycles() {
    run(async {
        let mut s = domain::initial().state;
        let mut obs = domain::observe(&s);
        let rejected = &s.orders[0];
        domain::replace_observation(
            &mut obs,
            domain::terminal(rejected, PollingStatus::Rejected, "0", "0", "BTC", "0"),
        );
        s = plan_cycle(&s, &domain::config(), &domain::rules(), &obs)
            .unwrap()
            .state;
        let a = adapter(&s);
        let active: Vec<_> = s
            .orders
            .iter()
            .filter(|o| !o.status.is_terminal())
            .map(|o| snapshot(o, OrderStatus::Open, "0", "0"))
            .collect();
        a.push_open(Ok(active));
        let result = Poller::default()
            .poll_account(&account(s), &a, || TimestampMillis(100000), &configs())
            .await;
        assert!(
            matches!(result["BTC-USDT"], PairCycle::Planned(_)),
            "{result:?}"
        );
    });
}

#[test]
fn later_book_received_during_rest_uses_completion_time() {
    run(async {
        let s = domain::state();
        let a = adapter(&s);
        let mut book = domain::book(&s, "945", "946");
        book.received_at = TimestampMillis(100010);
        a.set_book(book);
        a.set_book_delay(10);
        a.push_open(Ok(vec![]));
        let start = tokio::time::Instant::now();
        let result = Poller::default()
            .poll_account(
                &account(s),
                &a,
                || TimestampMillis(100000 + start.elapsed().as_millis() as u64),
                &configs(),
            )
            .await;
        assert!(
            matches!(result["BTC-USDT"], PairCycle::Planned(_)),
            "{result:?}"
        );
    });
}

#[test]
fn every_rest_future_has_a_timeout() {
    run(async {
        for kind in [
            QueryKind::Order,
            QueryKind::Fills,
            QueryKind::Rules,
            QueryKind::Book,
        ] {
            let s = domain::initial().state;
            let a = adapter(&s);
            let o = &s.orders[0];
            let opens = if matches!(kind, QueryKind::Order | QueryKind::Fills) {
                vec![snapshot(&s.orders[1], OrderStatus::Open, "0", "0")]
            } else {
                s.orders
                    .iter()
                    .map(|o| snapshot(o, OrderStatus::Open, "0", "0"))
                    .collect()
            };
            a.push_open(Ok(opens));
            let hang = match kind {
                QueryKind::Order => Call::Query(o.key.clone()),
                QueryKind::Fills => {
                    a.push_query(Ok(QueryObservation::Found(Box::new(snapshot(
                        o,
                        OrderStatus::Canceled,
                        "0",
                        "0",
                    )))));
                    Call::Fills(exchange_api::OrderFillQuery {
                        key: o.key.clone(),
                        cursor: None,
                    })
                }
                QueryKind::Rules => Call::Rules(s.instrument.clone()),
                _ => Call::Book(s.instrument.clone()),
            };
            a.hang_next(hang);
            let result = Poller::default()
                .poll_account(&account(s), &a, || TimestampMillis(100000), &configs())
                .await;
            assert!(
                matches!(&result["BTC-USDT"], PairCycle::Failed(PollError::Timeout(k)) if *k == kind),
                "{kind:?}: {result:?}"
            );
        }
    });
}

#[test]
fn same_pair_in_different_accounts_has_independent_due_time() {
    run(async {
        let mut poller = Poller::default();
        for name in ["account", "second"] {
            let mut s = domain::state();
            s.account.account_id = name.into();
            let a = adapter(&s);
            a.push_open(Ok(vec![]));
            let mut state = account(s);
            state.identity.account_id = name.into();
            let result = poller
                .poll_account(&state, &a, || TimestampMillis(100000), &configs())
                .await;
            assert!(
                matches!(result["BTC-USDT"], PairCycle::Planned(_)),
                "{result:?}"
            );
        }
    });
}

#[test]
fn known_order_snapshot_must_match_original_quantity_side_and_actual_price() {
    run(async {
        for source in ["list", "query"] {
            for field in ["qty", "side", "price"] {
                let s = domain::initial().state;
                let a = adapter(&s);
                let mut orders: Vec<_> = s
                    .orders
                    .iter()
                    .map(|o| snapshot(o, OrderStatus::Open, "0", "0"))
                    .collect();
                match field {
                    "qty" => orders[0].original_qty = "1".parse().unwrap(),
                    "side" => orders[0].side = OrderSide::Sell,
                    "price" => orders[0].price = "0".parse().unwrap(),
                    _ => unreachable!(),
                }
                if source == "list" {
                    a.push_open(Ok(orders));
                } else {
                    a.push_open(Ok(vec![]));
                    a.push_query(Ok(QueryObservation::Found(Box::new(orders.remove(0)))));
                }
                let result = Poller::default()
                    .poll_account(&account(s), &a, || TimestampMillis(100000), &configs())
                    .await;
                assert!(
                    matches!(
                        result["BTC-USDT"],
                        PairCycle::Failed(PollError::InvalidObservation(_))
                    ),
                    "conflicting {source} {field}: {result:?}"
                );
            }
        }
    });
}
