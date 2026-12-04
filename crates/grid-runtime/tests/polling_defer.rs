#[path = "support/polling_disk.rs"]
mod disk;
#[path = "../../grid-core/tests/polling_support/mod.rs"]
mod domain;

use std::collections::{BTreeMap, VecDeque};
use std::future::{Future, ready};
use std::sync::{Arc, Mutex};

use exchange_api::{
    AdapterError, AdapterEventStream, AdapterFuture, BalanceSnapshot, CancelObservation,
    Capabilities, ExchangeAdapter, FillPage, OrderDraft, OrderFillQuery, OrderSnapshot,
    PreparedOrder, QueryObservation, SubmitObservation, SubscriptionRequest, ValidationResult,
};
use grid_core::fees::FeeEstimate;
use grid_core::model::ids::{AccountKey, FillKey, InstrumentId, OrderKey, TimestampMillis};
use grid_core::model::market::{BookSnapshot, InstrumentRules, MarketKind};
use grid_core::model::order::OrderSide;
use grid_core::model::state::OrderStatus;
use grid_core::polling::{
    GridPhase, PlaceRejection, PollingCell, PollingOrder, PollingReceipt, PollingState,
    PollingStatus,
};
use grid_runtime::executor::{ExecutionError, PairExecution, PollingRuntime, StrategyStatus};
use grid_runtime::poller::{PairPollingConfig, PollError, QueryKind};
use grid_store::state_file::{AccountState, StateFile};

fn run(future: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(future);
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    OpenOrders(InstrumentId),
    Query(String),
    Rules(InstrumentId),
    Book(InstrumentId),
    Place(String),
    Cancel(String),
}

type PlaceOutcome =
    Box<dyn FnOnce(&PreparedOrder) -> Result<SubmitObservation, AdapterError> + Send>;
type CancelOutcome = Box<dyn FnOnce(&OrderKey) -> Result<CancelObservation, AdapterError> + Send>;

struct ScriptState {
    calls: Vec<Event>,
    opens: VecDeque<Result<Vec<OrderSnapshot>, AdapterError>>,
    queries: VecDeque<Result<QueryObservation, AdapterError>>,
    rules: BTreeMap<InstrumentId, InstrumentRules>,
    books: BTreeMap<InstrumentId, VecDeque<Result<BookSnapshot, AdapterError>>>,
    places: VecDeque<PlaceOutcome>,
    cancels: VecDeque<CancelOutcome>,
}

struct ScriptAdapter {
    state: Arc<Mutex<ScriptState>>,
}

impl ScriptAdapter {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ScriptState {
                calls: vec![],
                opens: VecDeque::new(),
                queries: VecDeque::new(),
                rules: BTreeMap::new(),
                books: BTreeMap::new(),
                places: VecDeque::new(),
                cancels: VecDeque::new(),
            })),
        }
    }

    fn set_rules(&self, instrument: InstrumentId, rules: InstrumentRules) {
        self.state.lock().unwrap().rules.insert(instrument, rules);
    }

    fn push_book(&self, instrument: InstrumentId, result: Result<BookSnapshot, AdapterError>) {
        self.state
            .lock()
            .unwrap()
            .books
            .entry(instrument)
            .or_default()
            .push_back(result);
    }

    fn push_open(&self, result: Result<Vec<OrderSnapshot>, AdapterError>) {
        self.state.lock().unwrap().opens.push_back(result);
    }

    fn push_query(&self, result: Result<QueryObservation, AdapterError>) {
        self.state.lock().unwrap().queries.push_back(result);
    }

    fn push_place(
        &self,
        f: impl FnOnce(&PreparedOrder) -> Result<SubmitObservation, AdapterError> + Send + 'static,
    ) {
        self.state.lock().unwrap().places.push_back(Box::new(f));
    }

    fn push_cancel(
        &self,
        f: impl FnOnce(&OrderKey) -> Result<CancelObservation, AdapterError> + Send + 'static,
    ) {
        self.state.lock().unwrap().cancels.push_back(Box::new(f));
    }

    fn calls(&self) -> Vec<Event> {
        self.state.lock().unwrap().calls.clone()
    }

    fn take_calls(&self) -> Vec<Event> {
        std::mem::take(&mut self.state.lock().unwrap().calls)
    }
}

impl ExchangeAdapter for ScriptAdapter {
    fn capabilities(&self) -> Capabilities {
        Capabilities::all()
    }

    fn instrument_rules<'a>(
        &'a self,
        instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, InstrumentRules> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(Event::Rules(instrument.clone()));
        let res = s
            .rules
            .get(instrument)
            .cloned()
            .ok_or_else(|| AdapterError::Unavailable("missing rules".into()));
        Box::pin(ready(res))
    }

    fn best_book<'a>(&'a self, instrument: &'a InstrumentId) -> AdapterFuture<'a, BookSnapshot> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(Event::Book(instrument.clone()));
        let res = s
            .books
            .get_mut(instrument)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| Err(AdapterError::Unavailable("missing book".into())));
        Box::pin(ready(res))
    }

    fn balances(&self) -> AdapterFuture<'_, Vec<BalanceSnapshot>> {
        Box::pin(ready(Err(AdapterError::Unsupported)))
    }

    fn estimate_fees<'a>(&'a self, _order: &'a OrderDraft) -> AdapterFuture<'a, FeeEstimate> {
        Box::pin(ready(Err(AdapterError::Unsupported)))
    }

    fn validate_order<'a>(&'a self, _order: &'a OrderDraft) -> AdapterFuture<'a, ValidationResult> {
        Box::pin(ready(Err(AdapterError::Unsupported)))
    }

    fn place_maker<'a>(
        &'a self,
        request: &'a PreparedOrder,
    ) -> AdapterFuture<'a, SubmitObservation> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(Event::Place(request.client_order_id.clone()));
        let f = s.places.pop_front();
        drop(s);
        let res = match f {
            Some(cb) => cb(request),
            None => Err(AdapterError::Unavailable("place queue exhausted".into())),
        };
        Box::pin(ready(res))
    }

    fn open_orders<'a>(
        &'a self,
        instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, Vec<OrderSnapshot>> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(Event::OpenOrders(instrument.clone()));
        let res = s
            .opens
            .pop_front()
            .unwrap_or_else(|| Err(AdapterError::Unavailable("open queue exhausted".into())));
        Box::pin(ready(res))
    }

    fn query_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, QueryObservation> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(Event::Query(key.client_order_id.clone()));
        let res = s
            .queries
            .pop_front()
            .unwrap_or_else(|| Err(AdapterError::Unavailable("query queue exhausted".into())));
        Box::pin(ready(res))
    }

    fn cancel_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, CancelObservation> {
        let mut s = self.state.lock().unwrap();
        s.calls.push(Event::Cancel(key.client_order_id.clone()));
        let f = s.cancels.pop_front();
        drop(s);
        let res = match f {
            Some(cb) => cb(key),
            None => Err(AdapterError::Unavailable("cancel queue exhausted".into())),
        };
        Box::pin(ready(res))
    }

    fn order_fills<'a>(&'a self, _query: &'a OrderFillQuery) -> AdapterFuture<'a, FillPage> {
        Box::pin(ready(Ok(FillPage {
            fills: vec![],
            next_cursor: None,
            complete: true,
        })))
    }

    fn subscribe(&self, _request: SubscriptionRequest) -> AdapterFuture<'_, AdapterEventStream> {
        Box::pin(ready(Err(AdapterError::Unsupported)))
    }
}

fn accept(account: AccountKey, req: &PreparedOrder, exch_id: &str) -> SubmitObservation {
    SubmitObservation::Accepted {
        key: OrderKey::new(
            account,
            req.draft.instrument.clone(),
            &req.client_order_id,
            Some(exch_id.into()),
        ),
    }
}

fn single_config(state: &PollingState) -> BTreeMap<String, PairPollingConfig> {
    BTreeMap::from([(
        "BTC-USDT".into(),
        PairPollingConfig {
            instrument: state.instrument.clone(),
            config_fingerprint: state.config_fingerprint.clone(),
            strategy: domain::config(),
            poll_interval_ms: 3_000,
            request_timeout_ms: 50,
            book_max_age_ms: 5_000,
        },
    )])
}

fn book_at(state: &PollingState, bid: &str, ask: &str, at: u64) -> BookSnapshot {
    BookSnapshot {
        instrument: state.instrument.clone(),
        best_bid: bid.parse().unwrap(),
        best_ask: ask.parse().unwrap(),
        received_at: TimestampMillis(at),
    }
}

fn open_sell_reprice_state() -> (PollingState, PollingOrder) {
    let mut state = domain::state();
    state.initialized = true;
    let buy = PollingOrder {
        key: OrderKey::new(
            state.account.clone(),
            state.instrument.clone(),
            "grid-1",
            Some("1".into()),
        ),
        side: OrderSide::Buy,
        target_price: "920".parse().unwrap(),
        price: "920".parse().unwrap(),
        qty: "0.100".parse().unwrap(),
        listed_at: TimestampMillis(10_000),
        status: PollingStatus::Filled,
        request_pending: false,
        cancel_pending: false,
        final_qty: Some("0.100".parse().unwrap()),
        final_quote: Some("92".parse().unwrap()),
        fills: vec![grid_core::polling::RawFill {
            key: FillKey::new(
                state.account.clone(),
                state.instrument.clone(),
                "grid-1",
                "t1",
            ),
            qty: "0.100".parse().unwrap(),
            quote: "92".parse().unwrap(),
            fee: Some(grid_core::polling::RawFee {
                asset: "USDT".into(),
                amount: "0.092".parse().unwrap(),
            }),
        }],
        details_complete: true,
        successor_prepared: true,
        last_receipt: Some(PollingReceipt::PlaceAccepted),
    };
    let sell = PollingOrder {
        key: OrderKey::new(
            state.account.clone(),
            state.instrument.clone(),
            "grid-2",
            Some("2".into()),
        ),
        side: OrderSide::Sell,
        target_price: "930".parse().unwrap(),
        price: "945".parse().unwrap(),
        qty: "0.099".parse().unwrap(),
        listed_at: TimestampMillis(10_500),
        status: PollingStatus::Open,
        request_pending: false,
        cancel_pending: false,
        final_qty: None,
        final_quote: None,
        fills: vec![],
        details_complete: false,
        successor_prepared: false,
        last_receipt: Some(PollingReceipt::PlaceAccepted),
    };
    let batch = grid_core::polling::PollingBatch {
        buy_order_id: "grid-1".into(),
        target_price: "930".parse().unwrap(),
        gross_qty: "0.100".parse().unwrap(),
        actual_received: "0.100".parse().unwrap(),
        actual_buy_quote: "92".parse().unwrap(),
        planned_sell: "0.099".parse().unwrap(),
        sold_qty: "0".parse().unwrap(),
        retained: "0.001".parse().unwrap(),
        dust: "0".parse().unwrap(),
        sell_order_ids: vec!["grid-2".into()],
        complete: false,
    };
    state.cells[2] = PollingCell {
        phase: GridPhase::SellOpen,
        buy_order_id: Some("grid-1".into()),
        batch_index: Some(0),
        manual_cancelled: false,
    };
    state.sequence.next = 3;
    state.orders = vec![buy, sell.clone()];
    state.batches = vec![batch];
    (state, sell)
}

#[test]
fn deferred_first_and_subsequent_place_resumes_without_unknown_or_duplicates() {
    run(async {
        let dir = disk::TestDir::new("defer-place");
        let s = domain::state();
        let account_key = s.account.clone();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let state_path = file.layout().state_path.clone();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        let adapter = ScriptAdapter::new();
        adapter.set_rules(s.instrument.clone(), domain::rules());
        adapter.push_open(Ok(vec![]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 100_000)));
        // 1st attempt: g-1 deferred before send
        adapter.push_place(|_| {
            Err(AdapterError::LocalDeferred {
                retry_after_ms: 500,
            })
        });
        // 2nd attempt (t=100_500): g-1 accepted, g-2 deferred before send
        let acc1 = account_key.clone();
        adapter.push_place(move |req| Ok(accept(acc1, req, "ex-1")));
        adapter.push_place(|_| {
            Err(AdapterError::LocalDeferred {
                retry_after_ms: 500,
            })
        });
        // 3rd attempt (t=101_000): g-2 accepted
        let acc2 = account_key.clone();
        adapter.push_place(move |req| Ok(accept(acc2, req, "ex-2")));

        let r1 = rt
            .run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r1["BTC-USDT"],
            PairExecution::Deferred {
                retry_at: TimestampMillis(100_500),
                receipts: vec![],
            }
        );
        let saved: AccountState<PollingState> =
            serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
        let orders = &saved.strategies["BTC-USDT"].orders;
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].status, PollingStatus::Prepared);
        assert!(orders[0].request_pending);
        assert_eq!(orders[0].last_receipt, None);
        assert_eq!(orders[1].status, PollingStatus::Prepared);
        assert_eq!(orders[1].last_receipt, None);
        let raw_json = std::fs::read_to_string(&state_path).unwrap();
        assert!(!raw_json.contains("deferred"));
        assert!(!raw_json.contains("retry_at"));

        let c1 = adapter.take_calls();
        assert_eq!(
            c1.iter().filter(|e| matches!(e, Event::Place(_))).count(),
            1
        );

        // Before retry_at: NotDue, zero adapter calls.
        let r_early = rt
            .run_once(&adapter, || TimestampMillis(100_400), &configs)
            .await
            .unwrap();
        assert_eq!(
            r_early["BTC-USDT"],
            PairExecution::NotDue {
                next_due: TimestampMillis(100_500),
            }
        );
        assert!(adapter.take_calls().is_empty());

        // At retry_at=100_500: resumes g-1 (no re-query), g-1 accepted, g-2 deferred.
        let r2 = rt
            .run_once(&adapter, || TimestampMillis(100_500), &configs)
            .await
            .unwrap();
        assert_eq!(
            r2["BTC-USDT"],
            PairExecution::Deferred {
                retry_at: TimestampMillis(101_000),
                receipts: vec![("grid-1".into(), PollingReceipt::PlaceAccepted)],
            }
        );
        let c2 = adapter.take_calls();
        assert_eq!(
            c2,
            vec![Event::Place("grid-1".into()), Event::Place("grid-2".into())]
        );
        let st = &rt.state().strategies["BTC-USDT"];
        assert_eq!(st.orders[0].status, PollingStatus::Open);
        assert!(!st.orders[0].request_pending);
        assert_eq!(st.orders[1].status, PollingStatus::Prepared);
        assert_eq!(st.orders[1].last_receipt, None);

        // At retry_at=101_000: resumes only g-2, never duplicates g-1.
        let r3 = rt
            .run_once(&adapter, || TimestampMillis(101_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r3["BTC-USDT"],
            PairExecution::Executed {
                receipts: vec![("grid-2".into(), PollingReceipt::PlaceAccepted)],
            }
        );
        let c3 = adapter.take_calls();
        assert_eq!(c3, vec![Event::Place("grid-2".into())]);
        let st = &rt.state().strategies["BTC-USDT"];
        assert_eq!(st.orders[0].status, PollingStatus::Open);
        assert_eq!(st.orders[1].status, PollingStatus::Open);
    });
}

#[test]
fn deferred_cancel_resumes_without_unknown_or_pending_cancel() {
    run(async {
        let dir = disk::TestDir::new("defer-cancel");
        let (s, sell) = open_sell_reprice_state();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        // Wait: restart boundary marks legacy sell cells as manual (no auto reprice).
        // Use explicit request_stop to exercise Cancel action through ordinary run_once.
        rt.request_stop("BTC-USDT", TimestampMillis(100_000))
            .await
            .unwrap();

        let adapter = ScriptAdapter::new();
        adapter.set_rules(s.instrument.clone(), domain::rules());
        adapter.push_open(Ok(vec![OrderSnapshot {
            original_qty: sell.qty,
            side: sell.side,
            price: sell.price.get(),
            key: sell.key.clone(),
            status: OrderStatus::Open,
            filled_qty: "0".parse().unwrap(),
            cumulative_quote: "0".parse().unwrap(),
        }]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "935", "936", 100_000)));
        adapter.push_cancel(|_| {
            Err(AdapterError::LocalDeferred {
                retry_after_ms: 400,
            })
        });
        let sell_key = sell.key.clone();
        adapter.push_cancel(move |_| {
            Ok(CancelObservation::Canceled {
                key: sell_key,
                final_filled_qty: "0".parse().unwrap(),
            })
        });

        let r1 = rt
            .run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r1["BTC-USDT"],
            PairExecution::Deferred {
                retry_at: TimestampMillis(100_400),
                receipts: vec![],
            }
        );
        let local_sell = rt.state().strategies["BTC-USDT"]
            .orders
            .iter()
            .find(|o| o.key.client_order_id == "grid-2")
            .unwrap();
        assert_eq!(local_sell.status, PollingStatus::Open);
        assert!(local_sell.cancel_pending);
        assert_eq!(local_sell.last_receipt, Some(PollingReceipt::PlaceAccepted));
        assert_eq!(
            rt.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );

        let _ = adapter.take_calls();
        let r2 = rt
            .run_once(&adapter, || TimestampMillis(100_400), &configs)
            .await
            .unwrap();
        assert_eq!(
            r2["BTC-USDT"],
            PairExecution::Executed {
                receipts: vec![(
                    "grid-2".into(),
                    PollingReceipt::CancelConfirmed {
                        filled_qty: "0".parse().unwrap()
                    }
                )],
            }
        );
        assert_eq!(adapter.take_calls(), vec![Event::Cancel("grid-2".into())]);
    });
}

#[test]
fn deferred_place_with_stale_book_rejects_locally_without_sending() {
    run(async {
        let dir = disk::TestDir::new("defer-stale-book");
        let s = domain::state();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        let adapter = ScriptAdapter::new();
        adapter.set_rules(s.instrument.clone(), domain::rules());
        adapter.push_open(Ok(vec![]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 100_000)));
        // Deferred past book_max_age_ms (5000ms)
        adapter.push_place(|_| {
            Err(AdapterError::LocalDeferred {
                retry_after_ms: 6_000,
            })
        });

        let r1 = rt
            .run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert!(matches!(r1["BTC-USDT"], PairExecution::Deferred { .. }));
        let _ = adapter.take_calls();

        // At 106_000 (> 100_000 + 5_000), original book is stale -> both orders rejected as StaleBook with 0 adapter calls.
        let r2 = rt
            .run_once(&adapter, || TimestampMillis(106_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r2["BTC-USDT"],
            PairExecution::Executed {
                receipts: vec![
                    (
                        "grid-1".into(),
                        PollingReceipt::PlaceRejected {
                            reason: PlaceRejection::StaleBook
                        }
                    ),
                    (
                        "grid-2".into(),
                        PollingReceipt::PlaceRejected {
                            reason: PlaceRejection::StaleBook
                        }
                    ),
                ],
            }
        );
        assert!(adapter.take_calls().is_empty());
        for order in &rt.state().strategies["BTC-USDT"].orders {
            assert_eq!(order.status, PollingStatus::Rejected);
            assert!(!order.request_pending);
            assert!(order.details_complete);
        }
    });
}

#[test]
fn explicit_stop_blocks_deferred_new_orders_without_sending() {
    run(async {
        let dir = disk::TestDir::new("defer-stop");
        let s = domain::state();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        let adapter = ScriptAdapter::new();
        adapter.set_rules(s.instrument.clone(), domain::rules());
        adapter.push_open(Ok(vec![]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 100_000)));
        adapter.push_place(|_| {
            Err(AdapterError::LocalDeferred {
                retry_after_ms: 500,
            })
        });

        let r1 = rt
            .run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert!(matches!(r1["BTC-USDT"], PairExecution::Deferred { .. }));
        let _ = adapter.take_calls();

        rt.request_stop("BTC-USDT", TimestampMillis(100_200))
            .await
            .unwrap();
        assert_eq!(
            rt.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );

        let r2 = rt
            .run_once(&adapter, || TimestampMillis(100_500), &configs)
            .await
            .unwrap();
        assert_eq!(
            r2["BTC-USDT"],
            PairExecution::Executed {
                receipts: vec![
                    (
                        "grid-1".into(),
                        PollingReceipt::PlaceRejected {
                            reason: PlaceRejection::InvalidOrder
                        }
                    ),
                    (
                        "grid-2".into(),
                        PollingReceipt::PlaceRejected {
                            reason: PlaceRejection::InvalidOrder
                        }
                    ),
                ],
            }
        );
        assert!(adapter.take_calls().is_empty());
        assert_eq!(
            rt.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopped)
        );
    });
}

#[test]
fn post_send_unknown_and_rate_limited_do_not_enter_deferred_queue() {
    run(async {
        let dir = disk::TestDir::new("post-send-unknown");
        let s = domain::state();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        let adapter = ScriptAdapter::new();
        adapter.set_rules(s.instrument.clone(), domain::rules());
        adapter.push_open(Ok(vec![]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 100_000)));
        // Sent to exchange and received HTTP 429 or unknown response -> never deferred!
        adapter.push_place(|_| {
            Err(AdapterError::RateLimited {
                retry_after_ms: 500,
            })
        });
        adapter.push_place(|_| Err(AdapterError::OutcomeUnknown));

        let r1 = rt
            .run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r1["BTC-USDT"],
            PairExecution::Executed {
                receipts: vec![
                    ("grid-1".into(), PollingReceipt::PlaceUnknown),
                    ("grid-2".into(), PollingReceipt::PlaceUnknown),
                ],
            }
        );
        for order in &rt.state().strategies["BTC-USDT"].orders {
            assert_eq!(order.status, PollingStatus::Unknown);
            assert!(order.request_pending);
        }
        let _ = adapter.take_calls();

        // At t=100_600 (< poll_interval 103_000): NotDue with poll interval, NOT deferred retry!
        let r_mid = rt
            .run_once(&adapter, || TimestampMillis(100_600), &configs)
            .await
            .unwrap();
        assert_eq!(
            r_mid["BTC-USDT"],
            PairExecution::NotDue {
                next_due: TimestampMillis(103_000),
            }
        );

        // Next ordinary cycle queries original IDs instead of re-sending.
        adapter.push_open(Ok(vec![]));
        adapter.push_query(Ok(QueryObservation::NotFound));
        adapter.push_query(Ok(QueryObservation::NotFound));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 103_000)));
        let r2 = rt
            .run_once(&adapter, || TimestampMillis(103_000), &configs)
            .await
            .unwrap();
        assert_eq!(r2["BTC-USDT"], PairExecution::Executed { receipts: vec![] });
        let calls = adapter.take_calls();
        assert!(calls.contains(&Event::Query("grid-1".into())));
        assert!(calls.contains(&Event::Query("grid-2".into())));
        assert!(!calls.iter().any(|e| matches!(e, Event::Place(_))));
    });
}

#[test]
fn other_strategy_continues_polling_while_one_is_deferred() {
    run(async {
        let dir = disk::TestDir::new("defer-other-strategy");
        let btc = domain::state();
        let mut eth = domain::state();
        eth.strategy_id = grid_core::model::ids::StrategyId::new("ETH-USDT");
        eth.instrument = InstrumentId::new("ETH", "USDT", MarketKind::Spot);
        eth.sequence.prefix = "e-".into();
        let acc_key = btc.account.clone();

        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([
                ("BTC-USDT".into(), btc.clone()),
                ("ETH-USDT".into(), eth.clone()),
            ]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let mut configs = single_config(&btc);
        configs.insert(
            "ETH-USDT".into(),
            PairPollingConfig {
                instrument: eth.instrument.clone(),
                config_fingerprint: eth.config_fingerprint.clone(),
                strategy: domain::config(),
                poll_interval_ms: 3_000,
                request_timeout_ms: 50,
                book_max_age_ms: 5_000,
            },
        );

        let adapter = ScriptAdapter::new();
        adapter.set_rules(btc.instrument.clone(), domain::rules());
        adapter.set_rules(eth.instrument.clone(), domain::rules());
        // BTC-USDT runs first (alphabetical), gets deferred on g-1
        adapter.push_open(Ok(vec![]));
        adapter.push_book(
            btc.instrument.clone(),
            Ok(book_at(&btc, "945", "946", 100_000)),
        );
        adapter.push_place(|_| {
            Err(AdapterError::LocalDeferred {
                retry_after_ms: 1_000,
            })
        });
        // ETH-USDT runs in the same pass and succeeds
        adapter.push_open(Ok(vec![]));
        adapter.push_book(
            eth.instrument.clone(),
            Ok(book_at(&eth, "945", "946", 100_000)),
        );
        let acc1 = acc_key.clone();
        let acc2 = acc_key.clone();
        adapter.push_place(move |req| Ok(accept(acc1, req, "eth-1")));
        adapter.push_place(move |req| Ok(accept(acc2, req, "eth-2")));

        let r1 = rt
            .run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r1["BTC-USDT"],
            PairExecution::Deferred {
                retry_at: TimestampMillis(101_000),
                receipts: vec![],
            }
        );
        assert_eq!(
            r1["ETH-USDT"],
            PairExecution::Executed {
                receipts: vec![
                    ("e-1".into(), PollingReceipt::PlaceAccepted),
                    ("e-2".into(), PollingReceipt::PlaceAccepted),
                ],
            }
        );
    });
}

#[test]
fn save_failure_blocks_deferred_queue_until_reopen() {
    run(async {
        let dir = disk::TestDir::new("defer-save-barrier");
        let s = domain::state();
        let acc_key = s.account.clone();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let tmp_path = file.layout().temp_path.clone();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        let adapter = ScriptAdapter::new();
        adapter.set_rules(s.instrument.clone(), domain::rules());
        adapter.push_open(Ok(vec![]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 100_000)));
        // First pass defers on g-1.
        adapter.push_place(|_| {
            Err(AdapterError::LocalDeferred {
                retry_after_ms: 500,
            })
        });
        // On resume, g-1 succeeds on exchange, then breaks tmp_path so saving g-1's receipt fails.
        let acc1 = acc_key.clone();
        let bad_tmp = tmp_path.clone();
        adapter.push_place(move |req| {
            std::fs::create_dir(&bad_tmp).unwrap();
            Ok(accept(acc1, req, "ex-1"))
        });

        let r1 = rt
            .run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert!(matches!(r1["BTC-USDT"], PairExecution::Deferred { .. }));
        let _ = adapter.take_calls();

        let err = rt
            .run_once(&adapter, || TimestampMillis(100_500), &configs)
            .await
            .unwrap_err();
        assert!(matches!(err, ExecutionError::Store(_)));
        // Only g-1 was attempted; g-2 was NOT sent after save failure.
        assert_eq!(adapter.take_calls(), vec![Event::Place("grid-1".into())]);

        // Even after fixing disk, runtime remains blocked until reopen; deferred queue never resumes.
        std::fs::remove_dir(&tmp_path).unwrap();
        let err2 = rt
            .run_once(&adapter, || TimestampMillis(101_000), &configs)
            .await
            .unwrap_err();
        assert_eq!(err2, ExecutionError::ReopenRequired);
        assert!(adapter.calls().is_empty());
    });
}

#[test]
fn readonly_query_local_deferred_aborts_cycle_and_retries_next_due() {
    run(async {
        let dir = disk::TestDir::new("defer-readonly");
        let s = domain::state();
        let acc_key = s.account.clone();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        let adapter = ScriptAdapter::new();
        adapter.set_rules(s.instrument.clone(), domain::rules());
        // open_orders succeeds, book returns LocalDeferred with retry_after_ms > poll_interval_ms
        adapter.push_open(Ok(vec![]));
        adapter.push_book(
            s.instrument.clone(),
            Err(AdapterError::LocalDeferred {
                retry_after_ms: 4_500,
            }),
        );

        let r1 = rt
            .run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r1["BTC-USDT"],
            PairExecution::QueryFailed(PollError::Adapter {
                kind: QueryKind::Book,
                error: AdapterError::LocalDeferred {
                    retry_after_ms: 4_500
                },
            })
        );
        assert!(rt.state().strategies["BTC-USDT"].orders.is_empty());
        let _ = adapter.take_calls();

        // Still before retry_at (104_500), even though past poll_interval_ms (103_000) -> NotDue
        let r_mid = rt
            .run_once(&adapter, || TimestampMillis(103_500), &configs)
            .await
            .unwrap();
        assert_eq!(
            r_mid["BTC-USDT"],
            PairExecution::NotDue {
                next_due: TimestampMillis(104_500),
            }
        );
        assert!(adapter.take_calls().is_empty());

        // At 104_500: retries from scratch (open_orders -> rules -> book -> place)
        adapter.push_open(Ok(vec![]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 104_500)));
        let acc1 = acc_key.clone();
        let acc2 = acc_key.clone();
        adapter.push_place(move |req| Ok(accept(acc1, req, "ex-1")));
        adapter.push_place(move |req| Ok(accept(acc2, req, "ex-2")));

        let r2 = rt
            .run_once(&adapter, || TimestampMillis(104_500), &configs)
            .await
            .unwrap();
        assert_eq!(
            r2["BTC-USDT"],
            PairExecution::Executed {
                receipts: vec![
                    ("grid-1".into(), PollingReceipt::PlaceAccepted),
                    ("grid-2".into(), PollingReceipt::PlaceAccepted),
                ],
            }
        );
        let calls = adapter.take_calls();
        assert_eq!(calls[0], Event::OpenOrders(s.instrument.clone()));
    });
}

#[test]
fn explicit_stop_bypasses_long_place_retry_wait_and_proceeds_to_cancel_open_orders() {
    run(async {
        let dir = disk::TestDir::new("defer-stop-bypass-24h");
        let s = domain::state();
        let acc_key = s.account.clone();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        let adapter = ScriptAdapter::new();
        adapter.set_rules(s.instrument.clone(), domain::rules());
        adapter.push_open(Ok(vec![]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 100_000)));
        // grid-1 被接受挂出，grid-2 因 ORDERS DAY 窗口延后 24 小时
        let acc1 = acc_key.clone();
        adapter.push_place(move |req| Ok(accept(acc1, req, "ex-1")));
        adapter.push_place(|_| {
            Err(AdapterError::LocalDeferred {
                retry_after_ms: 86_400_000,
            })
        });

        let r1 = rt
            .run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r1["BTC-USDT"],
            PairExecution::Deferred {
                retry_at: TimestampMillis(86_500_000),
                receipts: vec![("grid-1".into(), PollingReceipt::PlaceAccepted)],
            }
        );
        let _ = adapter.take_calls();

        // 1 秒后显式停止；远早于 24 小时 retry_at，立即清理队列中的新单（0 HTTP）
        rt.request_stop("BTC-USDT", TimestampMillis(101_000))
            .await
            .unwrap();
        let r2 = rt
            .run_once(&adapter, || TimestampMillis(101_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r2["BTC-USDT"],
            PairExecution::Executed {
                receipts: vec![(
                    "grid-2".into(),
                    PollingReceipt::PlaceRejected {
                        reason: PlaceRejection::InvalidOrder,
                    }
                )],
            }
        );
        assert!(adapter.take_calls().is_empty());
        assert_eq!(
            rt.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopping)
        );

        // 下一个普通轮询周期（103_000，仅 3 秒后而非 24 小时后）即可撤掉已挂出的 grid-1！
        let open_g1 = rt.state().strategies["BTC-USDT"].orders[0].clone();
        adapter.push_open(Ok(vec![OrderSnapshot {
            original_qty: open_g1.qty,
            side: open_g1.side,
            price: open_g1.price.get(),
            key: open_g1.key.clone(),
            status: OrderStatus::Open,
            filled_qty: "0".parse().unwrap(),
            cumulative_quote: "0".parse().unwrap(),
        }]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 103_000)));
        let g1_key = open_g1.key.clone();
        adapter.push_cancel(move |_| {
            Ok(CancelObservation::Canceled {
                key: g1_key,
                final_filled_qty: "0".parse().unwrap(),
            })
        });
        let r3 = rt
            .run_once(&adapter, || TimestampMillis(103_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r3["BTC-USDT"],
            PairExecution::Executed {
                receipts: vec![(
                    "grid-1".into(),
                    PollingReceipt::CancelConfirmed {
                        filled_qty: "0".parse().unwrap(),
                    }
                )],
            }
        );
        assert!(
            adapter
                .take_calls()
                .contains(&Event::Cancel("grid-1".into()))
        );
    });
}

#[test]
fn stale_book_bypasses_long_place_retry_wait_without_blocking_until_retry_at() {
    run(async {
        let dir = disk::TestDir::new("defer-stale-bypass");
        let s = domain::state();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        let adapter = ScriptAdapter::new();
        adapter.set_rules(s.instrument.clone(), domain::rules());
        adapter.push_open(Ok(vec![]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 100_000)));
        // 被延后 60 秒（远大于 book_max_age_ms = 5_000）
        adapter.push_place(|_| {
            Err(AdapterError::LocalDeferred {
                retry_after_ms: 60_000,
            })
        });

        let r1 = rt
            .run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert!(matches!(r1["BTC-USDT"], PairExecution::Deferred { .. }));
        let _ = adapter.take_calls();

        // 在 104_000（未过期）时，NotDue 提示的唤醒时间应是 stale_at (105_001) 而非 160_000
        let r_mid = rt
            .run_once(&adapter, || TimestampMillis(104_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            r_mid["BTC-USDT"],
            PairExecution::NotDue {
                next_due: TimestampMillis(105_001),
            }
        );
        assert!(adapter.take_calls().is_empty());

        // 在 105_001 盘口刚过期（远早于 160_000）：立即绕过 retry_at 记 StaleBook（0 HTTP）并清空队列
        let r2 = rt
            .run_once(&adapter, || TimestampMillis(105_001), &configs)
            .await
            .unwrap();
        assert_eq!(
            r2["BTC-USDT"],
            PairExecution::Executed {
                receipts: vec![
                    (
                        "grid-1".into(),
                        PollingReceipt::PlaceRejected {
                            reason: PlaceRejection::StaleBook,
                        }
                    ),
                    (
                        "grid-2".into(),
                        PollingReceipt::PlaceRejected {
                            reason: PlaceRejection::StaleBook,
                        }
                    ),
                ],
            }
        );
        assert!(adapter.take_calls().is_empty());
    });
}

#[test]
fn stopped_strategy_skips_polling_queries_and_disk_writes() {
    run(async {
        let dir = disk::TestDir::new("stopped-skip-io");
        let s = domain::state();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let state_path = file.layout().state_path.clone();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        rt.request_stop("BTC-USDT", TimestampMillis(100_500))
            .await
            .unwrap();
        assert_eq!(
            rt.strategy_status("BTC-USDT"),
            Some(StrategyStatus::Stopped)
        );
        let bytes_before = std::fs::read(&state_path).unwrap();

        // Adapter 队列全空；如果仍发请求或写盘会立刻失败或改变文件字节
        let adapter = ScriptAdapter::new();
        for t in [100_500, 105_000, 200_000] {
            let r = rt
                .run_once(&adapter, || TimestampMillis(t), &configs)
                .await
                .unwrap();
            assert_eq!(r["BTC-USDT"], PairExecution::Executed { receipts: vec![] });
        }
        assert!(adapter.calls().is_empty());
        assert_eq!(std::fs::read(&state_path).unwrap(), bytes_before);
        assert_eq!(rt.state().last_saved_at, 100_500);
    });
}

#[test]
fn poller_caches_instrument_rules_within_ttl_and_refreshes_after_ttl() {
    run(async {
        let dir = disk::TestDir::new("rules-cache-ttl");
        let s = domain::state();
        let acc_key = s.account.clone();
        let account = AccountState::new(
            disk::identity(),
            BTreeMap::from([("BTC-USDT".into(), s.clone())]),
            100_000,
        );
        let file = StateFile::initialize(dir.path(), disk::identity(), &account).unwrap();
        let mut rt = PollingRuntime::from_store(file).await.unwrap();
        let configs = single_config(&s);

        let adapter = ScriptAdapter::new();
        adapter.set_rules(s.instrument.clone(), domain::rules());
        // 第 1 轮（t=100_000）：首次必查 Rules
        adapter.push_open(Ok(vec![]));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 100_000)));
        let a1 = acc_key.clone();
        let a2 = acc_key.clone();
        adapter.push_place(move |req| Ok(accept(a1, req, "ex-1")));
        adapter.push_place(move |req| Ok(accept(a2, req, "ex-2")));
        rt.run_once(&adapter, || TimestampMillis(100_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            adapter
                .take_calls()
                .iter()
                .filter(|e| matches!(e, Event::Rules(_)))
                .count(),
            1
        );

        let open_snapshots = |rt: &PollingRuntime| {
            rt.state().strategies["BTC-USDT"]
                .orders
                .iter()
                .map(|o| OrderSnapshot {
                    original_qty: o.qty,
                    side: o.side,
                    price: o.price.get(),
                    key: o.key.clone(),
                    status: OrderStatus::Open,
                    filled_qty: "0".parse().unwrap(),
                    cumulative_quote: "0".parse().unwrap(),
                })
                .collect::<Vec<_>>()
        };

        // 第 2 轮（t=103_000，在 60s TTL 内）：命中规则缓存，不查 Rules！
        adapter.push_open(Ok(open_snapshots(&rt)));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 103_000)));
        rt.run_once(&adapter, || TimestampMillis(103_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            adapter
                .take_calls()
                .iter()
                .filter(|e| matches!(e, Event::Rules(_)))
                .count(),
            0
        );

        // 第 3 轮（t=160_000，已满 60s TTL）：自动刷新 Rules！
        adapter.push_open(Ok(open_snapshots(&rt)));
        adapter.push_book(s.instrument.clone(), Ok(book_at(&s, "945", "946", 160_000)));
        rt.run_once(&adapter, || TimestampMillis(160_000), &configs)
            .await
            .unwrap();
        assert_eq!(
            adapter
                .take_calls()
                .iter()
                .filter(|e| matches!(e, Event::Rules(_)))
                .count(),
            1
        );
    });
}
