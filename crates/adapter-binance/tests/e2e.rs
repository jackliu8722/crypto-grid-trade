//! Real SDK + a stateful local HTTP venue + the normal persisted polling loop.
//! No websocket, Coordinator, injected Fill/Filled event or separate recovery entry point.
mod support;

use adapter_binance::BinanceAdapter;
use adapter_binance::config::{BinanceConfig, Clock, Credentials, Endpoints};
use exchange_api::{ExchangeAdapter, OrderDraft, PreparedOrder, RejectReason, SubmitObservation};
use grid_core::model::ids::{AccountKey, AttemptId, InstrumentId, StrategyId, TimestampMillis};
use grid_core::model::market::MarketKind;
use grid_core::model::order::OrderSide;
use grid_core::polling::{
    GridPhase, OrderSequence, PlaceRejection, PollingCell, PollingConfig, PollingReceipt,
    PollingState, PollingStatus, budget_used,
};
use grid_runtime::executor::{ExecutionError, PairExecution, PollingRuntime, StrategyStatus};
use grid_runtime::poller::{PairPollingConfig, PollError, QueryKind};
use grid_store::state_file::{AccountIdentity, AccountState, StateFile};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use support::MockResponse;
use support::mock_http::RecordedRequest;
use support::stateful_http::{Venue, params};

fn identity() -> AccountIdentity {
    AccountIdentity {
        exchange_id: "binance".into(),
        account_id: "sim-account".into(),
    }
}
fn state(base: &str) -> PollingState {
    PollingState {
        account: AccountKey::new("binance", "sim-account", MarketKind::Spot),
        strategy_id: StrategyId::new(format!("{base}-grid")),
        instrument: InstrumentId::new(base, "USDT", MarketKind::Spot),
        config_fingerprint: "fixed-grid-v1".into(),
        prices: ["900", "910", "920", "930", "940", "950", "960"]
            .into_iter()
            .map(|s| s.parse().unwrap())
            .collect(),
        stopped: false,
        sequence: OrderSequence {
            prefix: format!("{base}-"),
            next: 1,
        },
        initialized: false,
        lowest_buy_index: None,
        cells: vec![PollingCell::default(); 6],
        orders: vec![],
        batches: vec![],
    }
}
fn config(s: &PollingState, levels: usize, budget: &str, quote: &str) -> PairPollingConfig {
    PairPollingConfig {
        instrument: s.instrument.clone(),
        config_fingerprint: s.config_fingerprint.clone(),
        strategy: PollingConfig {
            grid_quote_amount: quote.parse().unwrap(),
            sell_ratio: "0.99".parse().unwrap(),
            strategy_budget: budget.parse().unwrap(),
            initial_buy_levels: levels,
            reprice_wait_ms: 60_000,
        },
        poll_interval_ms: 3_000,
        request_timeout_ms: 2_000,
        book_max_age_ms: 5_000,
    }
}
struct Fixture {
    root: PathBuf,
    state_path: PathBuf,
    temp_path: PathBuf,
    venue: Venue,
    adapter: BinanceAdapter,
    now: Arc<AtomicU64>,
    configs: BTreeMap<String, PairPollingConfig>,
}
impl Fixture {
    async fn new(
        levels: usize,
        budget: &str,
        quote: &str,
        bases: &[&str],
    ) -> (Self, PollingRuntime) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "binance-polling-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let venue = Venue::new();
        let now = Arc::new(AtomicU64::new(100_000));
        let clock = now.clone();
        let adapter = BinanceAdapter::new(BinanceConfig {
            account: state("BTC").account,
            endpoints: Endpoints {
                rest: venue.http.base_url.clone(),
            },
            credentials: Credentials {
                api_key: "fictional-key".into(),
                api_secret: "fictional-secret".into(),
            },
            clock: Clock::new(Arc::new(move || clock.load(Ordering::SeqCst))),
        })
        .unwrap();
        let mut states = BTreeMap::new();
        let mut configs = BTreeMap::new();
        for base in bases {
            venue.symbol(&format!("{base}USDT"), base);
            let s = state(base);
            configs.insert((*base).into(), config(&s, levels, budget, quote));
            states.insert((*base).into(), s);
        }
        let file = StateFile::initialize(
            &root,
            identity(),
            &AccountState::new(identity(), states, 100_000),
        )
        .unwrap();
        let state_path = file.layout().state_path.clone();
        let temp_path = file.layout().temp_path.clone();
        let runtime = PollingRuntime::from_store(file).await.unwrap();
        (
            Self {
                root,
                state_path,
                temp_path,
                venue,
                adapter,
                now,
                configs,
            },
            runtime,
        )
    }
    async fn cycle(
        &self,
        runtime: &mut PollingRuntime,
        at: u64,
    ) -> Result<BTreeMap<String, PairExecution>, ExecutionError> {
        self.now.store(at, Ordering::SeqCst);
        let offset = self.venue.requests().len();
        let result = runtime
            .run_once(
                &self.adapter,
                || TimestampMillis(self.now.load(Ordering::SeqCst)),
                &self.configs,
            )
            .await;
        assert_query_then_submit(&self.venue.requests()[offset..]);
        result
    }
    async fn reopen(&self) -> PollingRuntime {
        PollingRuntime::open(self.root.clone(), identity())
            .await
            .unwrap()
    }
    fn disk(&self) -> AccountState<PollingState> {
        serde_json::from_slice(&std::fs::read(&self.state_path).unwrap()).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}
fn assert_query_then_submit(requests: &[RecordedRequest]) {
    let mut submitted = std::collections::BTreeSet::new();
    let mut books = BTreeMap::<String, usize>::new();
    for r in requests {
        let p = params(r);
        let symbol = p.get("symbol").unwrap();
        if r.method == "GET" {
            assert!(
                !submitted.contains(symbol),
                "pair query followed a submission"
            );
            if r.target.starts_with("/api/v3/ticker/bookTicker?") {
                *books.entry(symbol.clone()).or_default() += 1;
            }
        } else {
            submitted.insert(symbol.clone());
            assert_eq!(
                books.get(symbol),
                Some(&1),
                "one book must precede a pair submission"
            );
            if r.method == "POST" {
                assert_eq!(p["type"], "LIMIT_MAKER");
            }
        }
    }
    assert!(
        books.values().all(|n| *n == 1),
        "each pair reads only one book per cycle"
    );
}
fn last_sell(runtime: &PollingRuntime) -> String {
    runtime.state().strategies["BTC"]
        .orders
        .iter()
        .rev()
        .find(|o| o.side == OrderSide::Sell)
        .unwrap()
        .key
        .client_order_id
        .clone()
}
fn assert_budget(runtime: &PollingRuntime, amount: &str) {
    assert_eq!(
        budget_used(&runtime.state().strategies["BTC"]).unwrap(),
        amount.parse().unwrap()
    );
}
fn assert_executed(reports: &BTreeMap<String, PairExecution>) {
    assert!(
        reports
            .values()
            .all(|r| matches!(r, PairExecution::Executed { .. })),
        "{reports:?}"
    );
}

#[tokio::test]
async fn polling_http_buy_fee_partial_reprices_and_single_original_grid_rebuy() {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    assert_executed(&f.cycle(&mut rt, 100_000).await.unwrap());
    let buy = rt.state().strategies["BTC"].orders[0].clone();
    assert_eq!(buy.price, "940".parse().unwrap());
    assert_eq!(buy.qty, "0.100".parse().unwrap());
    f.venue
        .fill(&buy.key.client_order_id, "0.100", Some("BTC"), "0.0001");
    assert_executed(&f.cycle(&mut rt, 103_000).await.unwrap());
    let batch = &rt.state().strategies["BTC"].batches[0];
    assert_eq!(batch.actual_received, "0.0999".parse().unwrap());
    assert_eq!(batch.planned_sell, "0.098".parse().unwrap());
    assert_eq!(batch.retained, "0.000999".parse().unwrap());
    assert_eq!(batch.dust, "0.000901".parse().unwrap());
    assert_budget(&rt, "94");
    let sell1 = last_sell(&rt);
    f.venue.fill(&sell1, "0.020", Some("USDT"), "0.0194");
    f.venue.book("BTCUSDT", "945", "960");
    f.cycle(&mut rt, 160_000).await.unwrap();
    assert_eq!(
        last_sell(&rt),
        sell1,
        "full wait from listed time has not elapsed"
    );
    assert_eq!(
        rt.state().strategies["BTC"].orders.last().unwrap().status,
        PollingStatus::PartiallyFilled
    );
    let before = f.venue.posts().len();
    f.cycle(&mut rt, 163_000).await.unwrap();
    assert_eq!(
        f.venue.posts().len(),
        before,
        "cancel confirmation cannot create replacement in same cycle"
    );
    assert!(
        rt.state().strategies["BTC"]
            .orders
            .last()
            .unwrap()
            .cancel_pending
    );
    assert_budget(&rt, "94");
    // Continue this process: reopened legacy sells require manual handling.
    f.cycle(&mut rt, 166_000).await.unwrap();
    let sell2 = last_sell(&rt);
    assert_ne!(sell2, sell1);
    let order2 = rt.state().strategies["BTC"].orders.last().unwrap();
    assert_eq!(order2.qty, "0.078".parse().unwrap());
    assert_eq!(order2.price, "960".parse().unwrap());
    f.venue.fill(&sell2, "0.030", Some("BNB"), "0.00003");
    f.venue.book("BTCUSDT", "945", "955");
    f.cycle(&mut rt, 226_000).await.unwrap();
    assert_eq!(last_sell(&rt), sell2);
    assert_budget(&rt, "94");
    f.cycle(&mut rt, 229_000).await.unwrap();
    let sell3 = last_sell(&rt);
    let order3 = rt.state().strategies["BTC"].orders.last().unwrap();
    assert_ne!(sell3, sell2);
    assert_eq!(
        order3.qty,
        "0.048".parse().unwrap(),
        "remaining plan is not multiplied by ratio again"
    );
    assert_eq!(order3.price, "955".parse().unwrap());
    f.venue.fill(&sell3, "0.048", Some("USDT"), "0.04584");
    f.cycle(&mut rt, 232_000).await.unwrap();
    let s = &rt.state().strategies["BTC"];
    assert!(s.batches[0].complete);
    assert_eq!(s.batches[0].sold_qty, "0.098".parse().unwrap());
    assert_eq!(
        s.orders.iter().filter(|o| o.side == OrderSide::Buy).count(),
        2
    );
    let rebuy = s.orders.last().unwrap();
    assert_eq!(rebuy.side, OrderSide::Buy);
    assert_eq!(rebuy.price, buy.price);
    assert_eq!(rebuy.qty, buy.qty);
    assert_budget(&rt, "94"); // old entire batch released, only one new 94 reservation
    assert_eq!(f.venue.active(), vec![rebuy.key.client_order_id.clone()]);
    assert_eq!(f.disk(), *rt.state());
    f.cycle(&mut rt, 235_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 5, "three sells and exactly two buys");
    let saved = f.disk();
    let bnb = &saved.strategies["BTC"]
        .orders
        .iter()
        .find(|o| o.key.client_order_id == sell2)
        .unwrap()
        .fills[0]
        .fee;
    assert_eq!(bnb.as_ref().unwrap().asset, "BNB");
    assert_eq!(bnb.as_ref().unwrap().amount, "0.00003".parse().unwrap());
}

#[tokio::test]
async fn quote_and_bnb_buy_fees_keep_full_base_and_persist_original_asset_amount() {
    for (asset, amount) in [("BNB", "0.00002"), ("USDT", "0.094")] {
        let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
        f.cycle(&mut rt, 100_000).await.unwrap();
        f.venue.fill("BTC-1", "0.1", Some(asset), amount);
        f.cycle(&mut rt, 103_000).await.unwrap();
        let s = &f.disk().strategies["BTC"];
        assert_eq!(s.batches[0].actual_received, "0.1".parse().unwrap());
        assert_eq!(s.batches[0].planned_sell, "0.099".parse().unwrap());
        let fee = s.orders[0].fills[0].fee.as_ref().unwrap();
        assert_eq!(fee.asset, asset);
        assert_eq!(fee.amount, amount.parse().unwrap());
        assert_budget(&rt, "94");
    }
}

#[tokio::test]
async fn all_1005_trades_reach_disk_and_restarted_missing_fee_keeps_old_sell_manual() {
    let (f, mut rt) = Fixture::new(1, "944.7", "944.7", &["BTC"]).await;
    f.cycle(&mut rt, 100_000).await.unwrap();
    assert_eq!(
        rt.state().strategies["BTC"].orders[0].qty,
        "1.005".parse().unwrap()
    );
    for i in 0..1005 {
        f.venue.fill(
            "BTC-1",
            "0.001",
            if i == 1004 { None } else { Some("BNB") },
            "0.000001",
        );
    }
    f.cycle(&mut rt, 103_000).await.unwrap();
    let s = &rt.state().strategies["BTC"];
    assert_eq!(s.orders[0].fills.len(), 1005);
    assert!(s.orders[0].details_complete);
    assert!(!s.orders[0].facts_complete().unwrap());
    assert!(s.batches.is_empty());
    assert_eq!(f.venue.posts().len(), 1);
    assert_eq!(f.disk().strategies["BTC"].orders[0].fills.len(), 1005);
    let cursors: Vec<_> = f
        .venue
        .requests()
        .iter()
        .filter(|r| r.target.starts_with("/api/v3/myTrades?"))
        .map(|r| params(r)["fromId"].clone())
        .collect();
    assert_eq!(cursors, ["0", "1001"]);
    drop(rt);
    f.venue.complete_fee("BTC-1", 1004, "BNB", "0.000001");
    let mut rt = f.reopen().await;
    f.cycle(&mut rt, 106_000).await.unwrap();
    let s = &rt.state().strategies["BTC"];
    assert!(s.orders[0].facts_complete().unwrap());
    assert_eq!(s.orders[0].fills.len(), 1005);
    assert_eq!(s.batches[0].planned_sell, "0.994".parse().unwrap());
    assert_eq!(f.venue.posts().len(), 1);
    assert_eq!(s.cells[4].phase, GridPhase::AwaitingSell);
    assert_budget(&rt, "944.7");
    assert_eq!(f.disk(), *rt.state());
}

#[tokio::test]
async fn missing_fee_blocks_successor_then_same_process_next_cycle_creates_single_sell() {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    f.cycle(&mut rt, 100_000).await.unwrap();
    f.venue.fill("BTC-1", "0.060", Some("BTC"), "0.00006");
    f.venue.fill("BTC-1", "0.040", None, "0.00004");
    f.cycle(&mut rt, 103_000).await.unwrap();
    let s = &rt.state().strategies["BTC"];
    assert_eq!(s.orders[0].fills.len(), 2);
    assert!(s.orders[0].details_complete);
    assert!(!s.orders[0].facts_complete().unwrap());
    assert!(s.batches.is_empty());
    assert_eq!(f.venue.posts().len(), 1);
    assert_eq!(f.disk(), *rt.state());

    f.venue.complete_fee("BTC-1", 1, "BTC", "0.00004");
    f.cycle(&mut rt, 106_000).await.unwrap();
    let s = &rt.state().strategies["BTC"];
    assert!(s.orders[0].facts_complete().unwrap());
    assert_eq!(s.batches.len(), 1);
    assert_eq!(s.batches[0].actual_received, "0.0999".parse().unwrap());
    assert_eq!(s.batches[0].planned_sell, "0.098".parse().unwrap());
    assert_eq!(f.venue.posts().len(), 2);
    let sell = s.orders.last().unwrap();
    assert_eq!(sell.side, OrderSide::Sell);
    assert_eq!(sell.qty, "0.098".parse().unwrap());
    assert_eq!(f.disk(), *rt.state());

    f.cycle(&mut rt, 109_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 2);
}

#[tokio::test]
async fn venue_rejects_invalid_parameters_and_post_query_book_move_stays_maker_only() {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    for (id, price, qty, expected) in [
        (
            "manual-bad-step",
            "920",
            "0.0105",
            RejectReason::InvalidOrder,
        ),
        (
            "manual-too-small",
            "920",
            "0.001",
            RejectReason::InvalidOrder,
        ),
        ("manual-takes", "970", "0.010", RejectReason::MakerWouldTake),
    ] {
        let result = f
            .adapter
            .place_maker(&PreparedOrder {
                draft: OrderDraft {
                    instrument: state("BTC").instrument,
                    side: OrderSide::Buy,
                    price: price.parse().unwrap(),
                    qty: qty.parse().unwrap(),
                },
                client_order_id: id.into(),
                attempt_id: AttemptId::new(id),
            })
            .await
            .unwrap();
        assert_eq!(
            result,
            SubmitObservation::DefinitivelyRejected { reason: expected }
        );
    }
    assert!(f.venue.active().is_empty());
    f.venue.move_after_next_book("BTCUSDT", "930", "935");
    f.cycle(&mut rt, 100_000).await.unwrap();
    let o = &rt.state().strategies["BTC"].orders[0];
    assert_eq!(o.price, "940".parse().unwrap());
    assert_eq!(
        o.last_receipt,
        Some(PollingReceipt::PlaceRejected {
            reason: PlaceRejection::MakerWouldTake
        })
    );
    assert_eq!(
        f.venue.posts().len(),
        4,
        "maker rejection is not retried in the same cycle"
    );
    f.venue.clear_observer();
    f.venue.book("BTCUSDT", "945", "970");
    f.cycle(&mut rt, 103_000).await.unwrap();
    let orders = &rt.state().strategies["BTC"].orders;
    assert_eq!(orders.len(), 2);
    assert_eq!(orders[1].price, orders[0].price);
    assert_ne!(orders[1].key.client_order_id, orders[0].key.client_order_id);
    assert_eq!(
        f.venue.active(),
        vec![orders[1].key.client_order_id.clone()]
    );
    assert!(
        f.venue
            .posts()
            .iter()
            .all(|r| params(r)["type"] == "LIMIT_MAKER")
    );
}

#[tokio::test]
async fn unknown_request_not_found_preserves_id_parameters_budget_until_later_found_while_stopping()
{
    let (mut f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    f.configs.get_mut("BTC").unwrap().request_timeout_ms = 50;
    f.venue.fault(
        "POST",
        "/api/v3/order",
        "BTCUSDT",
        MockResponse::timeout(),
        true,
    );
    f.cycle(&mut rt, 100_000).await.unwrap();
    let unknown = rt.state().strategies["BTC"].orders[0].clone();
    assert_eq!(unknown.status, PollingStatus::Unknown);
    assert!(unknown.request_pending);
    assert_budget(&rt, "94");
    f.venue.hide(&unknown.key.client_order_id, true);
    rt.request_stop("BTC", TimestampMillis(101_000))
        .await
        .unwrap();
    assert_eq!(rt.strategy_status("BTC"), Some(StrategyStatus::Stopping));
    drop(rt);
    let mut rt = f.reopen().await;
    for at in [103_000, 106_000] {
        f.cycle(&mut rt, at).await.unwrap();
        assert_eq!(rt.state().strategies["BTC"].orders[0], unknown);
        assert_budget(&rt, "94");
        assert_eq!(f.venue.posts().len(), 1);
        assert!(!f.venue.requests().iter().any(|r| r.method == "DELETE"));
        assert_eq!(rt.strategy_status("BTC"), Some(StrategyStatus::Stopping));
    }
    f.venue.hide(&unknown.key.client_order_id, false);
    f.cycle(&mut rt, 109_000).await.unwrap();
    assert_eq!(
        f.venue
            .requests()
            .iter()
            .filter(|r| r.method == "DELETE")
            .count(),
        1
    );
    assert!(rt.state().strategies["BTC"].orders[0].cancel_pending);
    f.cycle(&mut rt, 112_000).await.unwrap();
    assert_eq!(rt.strategy_status("BTC"), Some(StrategyStatus::Stopped));
    assert_budget(&rt, "0");
    assert_eq!(f.venue.posts().len(), 1);
    assert_eq!(
        rt.state().strategies["BTC"].orders[0].key.client_order_id,
        unknown.key.client_order_id
    );
    assert_eq!(f.disk(), *rt.state());
}

#[tokio::test]
async fn one_pair_timeout_rate_limit_or_insufficient_balance_does_not_block_other_symbol() {
    for mode in ["timeout", "429", "funds"] {
        let (mut f, mut rt) = Fixture::new(1, "94", "94", &["AAA", "BTC"]).await;
        let (method, path, response) = match mode {
            "timeout" => {
                f.configs.get_mut("AAA").unwrap().request_timeout_ms = 50;
                ("GET", "/api/v3/openOrders", MockResponse::timeout())
            }
            "429" => (
                "GET",
                "/api/v3/openOrders",
                MockResponse::binance_error(429, -1003, "Too many requests."),
            ),
            _ => (
                "POST",
                "/api/v3/order",
                MockResponse::binance_error(
                    400,
                    -2010,
                    "Account has insufficient balance for requested action.",
                ),
            ),
        };
        f.venue.fault(method, path, "AAAUSDT", response, false);
        let reports = f.cycle(&mut rt, 100_000).await.unwrap();
        match mode {
            "timeout" => assert!(matches!(
                reports["AAA"],
                PairExecution::QueryFailed(PollError::Timeout(QueryKind::OpenOrders))
            )),
            "429" => assert!(matches!(
                reports["AAA"],
                PairExecution::QueryFailed(PollError::Adapter {
                    kind: QueryKind::OpenOrders,
                    error: exchange_api::AdapterError::RateLimited { .. },
                })
            )),
            _ => assert_eq!(
                rt.state().strategies["AAA"].orders[0].last_receipt,
                Some(PollingReceipt::PlaceRejected {
                    reason: PlaceRejection::InsufficientFunds
                })
            ),
        }
        assert!(matches!(reports["BTC"], PairExecution::Executed { .. }));
        assert_eq!(
            rt.state().strategies["BTC"].orders[0].status,
            PollingStatus::Open
        );
        assert_eq!(f.venue.active(), vec!["BTC-1"]);
        assert_eq!(f.disk(), *rt.state());
    }
}

#[tokio::test]
async fn manual_order_is_ignored_and_never_canceled_by_strategy_stop() {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    assert!(matches!(
        f.adapter
            .place_maker(&PreparedOrder {
                draft: OrderDraft {
                    instrument: state("BTC").instrument,
                    side: OrderSide::Buy,
                    price: "920".parse().unwrap(),
                    qty: "0.010".parse().unwrap()
                },
                client_order_id: "manual-1".into(),
                attempt_id: AttemptId::new("manual-1"),
            })
            .await
            .unwrap(),
        SubmitObservation::Accepted { .. }
    ));
    f.cycle(&mut rt, 100_000).await.unwrap();
    assert_eq!(rt.state().strategies["BTC"].orders.len(), 1);
    assert_eq!(
        rt.state().strategies["BTC"].orders[0].key.client_order_id,
        "BTC-1"
    );
    rt.request_stop("BTC", TimestampMillis(101_000))
        .await
        .unwrap();
    f.cycle(&mut rt, 103_000).await.unwrap();
    f.cycle(&mut rt, 106_000).await.unwrap();
    assert_eq!(rt.strategy_status("BTC"), Some(StrategyStatus::Stopped));
    assert_eq!(f.venue.active(), vec!["manual-1"]);
    assert!(
        f.venue
            .requests()
            .iter()
            .filter(|r| r.method == "DELETE")
            .all(|r| params(r)["origClientOrderId"] == "BTC-1")
    );
}

#[tokio::test]
async fn out_of_range_bid_blocks_buys_but_continues_batch_sell_and_later_original_rebuy() {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    f.venue.book("BTCUSDT", "899", "970");
    f.cycle(&mut rt, 100_000).await.unwrap();
    assert!(f.venue.posts().is_empty());
    f.venue.book("BTCUSDT", "945", "970");
    f.cycle(&mut rt, 103_000).await.unwrap();
    f.venue.fill("BTC-1", "0.1", Some("BNB"), "0.00001");
    f.venue.book("BTCUSDT", "970", "980");
    f.cycle(&mut rt, 106_000).await.unwrap();
    let sell = last_sell(&rt);
    assert_eq!(
        rt.state().strategies["BTC"].orders.last().unwrap().price,
        "980".parse().unwrap()
    );
    f.venue.fill(&sell, "0.099", Some("USDT"), "0.09702");
    f.venue.book("BTCUSDT", "899", "955");
    f.cycle(&mut rt, 109_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 2);
    assert_eq!(
        rt.state().strategies["BTC"].cells[4].phase,
        GridPhase::AwaitingRebuy
    );
    assert_budget(&rt, "0");
    f.venue.book("BTCUSDT", "945", "955");
    f.cycle(&mut rt, 112_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 3);
    assert_eq!(
        rt.state().strategies["BTC"].orders.last().unwrap().price,
        "940".parse().unwrap()
    );
}

#[tokio::test]
async fn illegal_small_remaining_sell_is_retained_without_overselling_or_releasing_budget() {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    f.cycle(&mut rt, 100_000).await.unwrap();
    f.venue.fill("BTC-1", "0.1", Some("BNB"), "0.00001");
    f.cycle(&mut rt, 103_000).await.unwrap();
    let sell = last_sell(&rt);
    f.venue.fill(&sell, "0.098", Some("USDT"), "0.09506");
    f.venue.book("BTCUSDT", "945", "960");
    f.cycle(&mut rt, 163_000).await.unwrap();
    f.cycle(&mut rt, 166_000).await.unwrap();
    let s = &rt.state().strategies["BTC"];
    assert_eq!(s.batches[0].planned_sell, "0.099".parse().unwrap());
    assert_eq!(s.batches[0].sold_qty, "0.098".parse().unwrap());
    assert_eq!(s.cells[4].phase, GridPhase::AwaitingSell);
    assert!(!s.batches[0].complete);
    assert_eq!(
        f.venue.posts().len(),
        2,
        "0.001 at 960 is below the venue minimum notional"
    );
    assert_budget(&rt, "94");
    assert_eq!(f.disk(), *rt.state());
    drop(rt);
    let mut rt = f.reopen().await;
    f.cycle(&mut rt, 169_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 2);
    assert_budget(&rt, "94");
}

#[tokio::test]
async fn multiple_terminal_buys_fill_the_shared_deficit_once_per_cycle() {
    let (f, mut rt) = Fixture::new(3, "1000", "94", &["BTC"]).await;
    let path = f.state_path.clone();
    let index = AtomicU64::new(0);
    f.venue.observe(move |r| {
        if r.method == "POST" {
            let i = index.fetch_add(1, Ordering::SeqCst) as usize;
            let saved: AccountState<PollingState> =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let orders = &saved.strategies["BTC"].orders;
            assert_eq!(
                orders.len(),
                3,
                "all intents precede the first real SDK POST"
            );
            assert_eq!(orders[i].key.client_order_id, params(r)["newClientOrderId"]);
            for (j, order) in orders.iter().enumerate() {
                assert_eq!(
                    order.status,
                    if j < i {
                        PollingStatus::Open
                    } else {
                        PollingStatus::Prepared
                    }
                );
            }
        }
    });
    f.cycle(&mut rt, 100_000).await.unwrap();
    f.venue.clear_observer();
    let buys = rt.state().strategies["BTC"].orders.clone();
    for buy in &buys[..2] {
        f.venue.fill(
            &buy.key.client_order_id,
            &buy.qty.to_string(),
            Some("BNB"),
            "0.00001",
        );
    }
    f.cycle(&mut rt, 103_000).await.unwrap();
    let s = &rt.state().strategies["BTC"];
    assert_eq!(s.batches.len(), 2);
    let added = &s.orders[3..];
    assert_eq!(
        added.iter().filter(|o| o.side == OrderSide::Sell).count(),
        2
    );
    assert_eq!(added.iter().filter(|o| o.side == OrderSide::Buy).count(), 2);
    let prices: Vec<_> = added
        .iter()
        .filter(|o| o.side == OrderSide::Buy)
        .map(|o| o.price.to_string())
        .collect();
    assert_eq!(prices, ["910", "900"]);
    assert_eq!(f.venue.posts().len(), 7);
    f.cycle(&mut rt, 106_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 7);
}

// The server thread waits at an actual HTTP boundary. Dropping Resume always releases
// it, including assertion unwinding; no sleep or production-only injection is needed.
struct Resume(Option<std::sync::mpsc::Sender<()>>);
impl Drop for Resume {
    fn drop(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}
fn pause_next_http(
    venue: &Venue,
    method: &str,
    path: &str,
) -> (tokio::sync::oneshot::Receiver<()>, Resume) {
    let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
    let arrived_tx = std::sync::Mutex::new(Some(arrived_tx));
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let method = method.to_owned();
    let path = format!("{path}?");
    venue.observe(move |request| {
        if request.method == method
            && request.target.starts_with(&path)
            && let Some(sender) = arrived_tx.lock().unwrap().take()
        {
            let _ = sender.send(());
            release_rx.lock().unwrap().recv().unwrap();
        }
    });
    (arrived_rx, Resume(Some(release_tx)))
}

#[tokio::test]
async fn cancellation_at_query_prepared_and_accepted_http_boundaries_reopens_same_file_without_recovery_api()
 {
    for cut in [
        "before-prepare",
        "prepared-not-accepted",
        "post-accepted-before-receipt",
    ] {
        let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
        let (method, path) = if cut == "before-prepare" {
            ("GET", "/api/v3/ticker/bookTicker")
        } else {
            ("POST", "/api/v3/order")
        };
        if cut == "prepared-not-accepted" {
            // The socket reached the venue, but the venue has not accepted this request.
            f.venue.fault(
                "POST",
                "/api/v3/order",
                "BTCUSDT",
                MockResponse::disconnect(),
                false,
            );
        }
        let (arrived, resume) = pause_next_http(&f.venue, method, path);
        let mut pending =
            Box::pin(rt.run_once(&f.adapter, || TimestampMillis(100_000), &f.configs));
        tokio::select! {
            result = &mut pending => panic!("request must pause before cycle completes: {result:?}"),
            result = arrived => result.unwrap(),
        }
        let before = f.disk();
        if cut == "before-prepare" {
            assert!(before.strategies["BTC"].orders.is_empty());
        } else {
            let order = &before.strategies["BTC"].orders[0];
            assert_eq!(order.status, PollingStatus::Prepared);
            assert!(order.request_pending);
            assert_eq!(order.key.client_order_id, "BTC-1");
            assert_eq!(order.qty, "0.100".parse().unwrap());
            assert_eq!(order.price, "940".parse().unwrap());
        }
        drop(pending);
        assert!(matches!(
            rt.run_once(&f.adapter, || TimestampMillis(103_000), &f.configs)
                .await,
            Err(ExecutionError::ReopenRequired)
        ));
        drop(rt);
        f.venue.clear_observer();
        drop(resume);
        let mut rt = f.reopen().await;
        f.cycle(&mut rt, 103_000).await.unwrap();
        let order = &rt.state().strategies["BTC"].orders[0];
        assert_eq!(order.key.client_order_id, "BTC-1");
        assert_budget(&rt, "94");
        if cut == "prepared-not-accepted" {
            assert_eq!(order.status, PollingStatus::Prepared);
            assert_eq!(order, &before.strategies["BTC"].orders[0]);
            assert_eq!(
                f.venue.posts().len(),
                1,
                "NotFound is not permission to resend"
            );
            assert!(f.venue.active().is_empty());
        } else {
            assert_eq!(order.status, PollingStatus::Open);
            assert_eq!(
                f.venue.posts().len(),
                1,
                "accepted original must be claimed without another POST"
            );
            assert_eq!(f.venue.active(), vec!["BTC-1"]);
        }
        assert_eq!(f.disk(), *rt.state());
    }
}

#[tokio::test]
async fn atomic_intent_save_failure_sends_nothing_and_reopen_uses_previous_file() {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    std::fs::create_dir(&f.temp_path).unwrap();
    let before = f.disk();
    assert!(matches!(
        f.cycle(&mut rt, 100_000).await,
        Err(ExecutionError::Store(_))
    ));
    assert!(f.venue.posts().is_empty());
    assert!(!f.venue.requests().iter().any(|r| r.method == "DELETE"));
    assert_eq!(f.disk(), before);
    assert!(matches!(
        f.cycle(&mut rt, 103_000).await,
        Err(ExecutionError::ReopenRequired)
    ));
    drop(rt);
    std::fs::remove_dir(&f.temp_path).unwrap();
    let mut rt = f.reopen().await;
    f.cycle(&mut rt, 103_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 1);
    assert_eq!(
        rt.state().strategies["BTC"].orders[0].key.client_order_id,
        "BTC-1"
    );
}

#[tokio::test]
async fn receipt_save_failure_blocks_later_pair_requests_and_reopen_claims_original_sdk_order() {
    let (f, mut rt) = Fixture::new(2, "1000", "94", &["AAA", "BTC"]).await;
    let temp = f.temp_path.clone();
    let path = f.state_path.clone();
    f.venue.observe(move |r| {
        if r.method == "POST" {
            let disk: AccountState<PollingState> =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let orders = &disk.strategies["AAA"].orders;
            assert_eq!(orders.len(), 2, "all pair intents must already be durable");
            assert!(orders.iter().all(|o| o.status == PollingStatus::Prepared));
            assert!(disk.strategies["BTC"].orders.is_empty());
            std::fs::create_dir(&temp).unwrap();
        }
    });
    assert!(matches!(
        f.cycle(&mut rt, 100_000).await,
        Err(ExecutionError::Store(_))
    ));
    assert_eq!(f.venue.posts().len(), 1);
    assert_eq!(f.venue.active(), vec!["AAA-1"]);
    assert!(
        f.venue
            .requests()
            .iter()
            .all(|r| params(r)["symbol"] == "AAAUSDT"),
        "account save failure blocks later pair as well"
    );
    assert_eq!(
        f.disk().strategies["AAA"].orders[0].status,
        PollingStatus::Prepared
    );
    assert_eq!(
        rt.state().strategies["AAA"].orders[0].status,
        PollingStatus::Open
    );
    assert!(matches!(
        f.cycle(&mut rt, 103_000).await,
        Err(ExecutionError::ReopenRequired)
    ));
    drop(rt);
    f.venue.clear_observer();
    std::fs::remove_dir(&f.temp_path).unwrap();
    let mut rt = f.reopen().await;
    f.cycle(&mut rt, 103_000).await.unwrap();
    let aaa = &rt.state().strategies["AAA"];
    assert_eq!(aaa.orders.len(), 2);
    assert_eq!(aaa.orders[0].status, PollingStatus::Open);
    assert_eq!(aaa.orders[1].status, PollingStatus::Prepared);
    assert_eq!(
        f.venue
            .posts()
            .iter()
            .filter(|r| params(r)["symbol"] == "AAAUSDT")
            .count(),
        1
    );
    assert_eq!(
        f.venue
            .posts()
            .iter()
            .filter(|r| params(r)["symbol"] == "BTCUSDT")
            .count(),
        2
    );
    assert_eq!(f.disk(), *rt.state());
}

#[tokio::test]
async fn failure_before_successor_save_requeries_facts_and_leaves_old_sell_for_manual_handling() {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    f.cycle(&mut rt, 100_000).await.unwrap();
    assert_eq!(
        f.disk().strategies["BTC"].orders[0].last_receipt,
        Some(PollingReceipt::PlaceAccepted)
    );
    f.venue.fill("BTC-1", "0.1", Some("BTC"), "0.0001");
    let temp = f.temp_path.clone();
    f.venue.observe(move |r| {
        if r.target.starts_with("/api/v3/ticker/bookTicker?") {
            std::fs::create_dir(&temp).unwrap();
        }
    });
    let before = f.disk();
    assert!(matches!(
        f.cycle(&mut rt, 103_000).await,
        Err(ExecutionError::Store(_))
    ));
    assert_eq!(f.venue.posts().len(), 1, "no unsaved successor may be sent");
    assert_eq!(f.disk(), before);
    assert!(rt.state().strategies["BTC"].batches.is_empty());
    drop(rt);
    f.venue.clear_observer();
    std::fs::remove_dir(&f.temp_path).unwrap();
    let mut rt = f.reopen().await;
    f.cycle(&mut rt, 106_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 1);
    assert_eq!(rt.state().strategies["BTC"].batches.len(), 1);
    assert_eq!(
        rt.state().strategies["BTC"].batches[0].planned_sell,
        "0.098".parse().unwrap()
    );
    assert_budget(&rt, "94");
    assert_eq!(
        rt.state().strategies["BTC"].cells[4].phase,
        GridPhase::AwaitingSell
    );
    drop(rt);
    let mut rt = f.reopen().await;
    f.cycle(&mut rt, 109_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 1);
    assert_eq!(f.disk(), *rt.state());
}

#[tokio::test]
async fn sell_book_move_after_query_rejects_frozen_price_then_next_cycle_reprices_same_batch_target()
 {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    f.cycle(&mut rt, 100_000).await.unwrap();
    f.venue.fill("BTC-1", "0.1", Some("BTC"), "0.0001");
    f.venue.move_after_next_book("BTCUSDT", "975", "980");
    f.cycle(&mut rt, 103_000).await.unwrap();
    let s = &rt.state().strategies["BTC"];
    let before = s.batches[0].clone();
    let rejected = s.orders.last().unwrap().clone();
    assert_eq!(rejected.side, OrderSide::Sell);
    assert_eq!(
        rejected.price,
        "970".parse().unwrap(),
        "the cycle keeps its sole queried book"
    );
    assert_eq!(rejected.target_price, "950".parse().unwrap());
    assert_eq!(
        rejected.last_receipt,
        Some(PollingReceipt::PlaceRejected {
            reason: PlaceRejection::MakerWouldTake
        })
    );
    assert_eq!(
        f.venue.posts().len(),
        2,
        "no same-cycle recalculation or taker fallback"
    );
    assert_budget(&rt, "94");
    f.venue.clear_observer();
    f.cycle(&mut rt, 106_000).await.unwrap();
    let s = &rt.state().strategies["BTC"];
    let new = s.orders.last().unwrap();
    assert_eq!(new.price, "980".parse().unwrap());
    assert_eq!(new.target_price, rejected.target_price);
    assert_eq!(new.qty, rejected.qty);
    assert_ne!(new.key.client_order_id, rejected.key.client_order_id);
    let mut expected = before;
    expected
        .sell_order_ids
        .push(new.key.client_order_id.clone());
    assert_eq!(
        s.batches[0], expected,
        "only replacement identity changes; source/ratio/target remain fixed"
    );
    assert_eq!(f.venue.posts().len(), 3);
    assert_eq!(f.venue.active(), vec![new.key.client_order_id.clone()]);
    assert_budget(&rt, "94");
    assert_eq!(f.disk(), *rt.state());
}

#[tokio::test]
async fn saved_place_and_successor_receipts_survive_restart_without_duplicate_posts() {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    f.cycle(&mut rt, 100_000).await.unwrap();
    let saved_buy = f.disk();
    assert_eq!(
        saved_buy.strategies["BTC"].orders[0].last_receipt,
        Some(PollingReceipt::PlaceAccepted)
    );
    drop(rt);
    let mut rt = f.reopen().await;
    f.cycle(&mut rt, 103_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 1);
    f.venue.fill("BTC-1", "0.1", Some("BTC"), "0.0001");
    f.cycle(&mut rt, 106_000).await.unwrap();
    let saved_sell = f.disk();
    assert_eq!(saved_sell.strategies["BTC"].batches.len(), 1);
    assert_eq!(
        saved_sell.strategies["BTC"]
            .orders
            .last()
            .unwrap()
            .last_receipt,
        Some(PollingReceipt::PlaceAccepted)
    );
    drop(rt);
    let mut rt = f.reopen().await;
    f.cycle(&mut rt, 109_000).await.unwrap();
    assert_eq!(f.venue.posts().len(), 2);
    assert_eq!(rt.state().strategies["BTC"], saved_sell.strategies["BTC"]);
    assert_budget(&rt, "94");
}

// Only this boundary adapter pauses: every query delegates to the real SDK, and
// releasing the gate would delegate the exact prepared request unchanged.
mod before_post {
    use adapter_binance::BinanceAdapter;
    use exchange_api::*;
    use grid_core::model::ids::{InstrumentId, OrderKey};
    use grid_core::model::market::{BookSnapshot, InstrumentRules};
    use std::sync::Mutex;

    pub struct PausedSubmit<'a> {
        pub inner: &'a BinanceAdapter,
        pub entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        pub release: tokio::sync::Notify,
    }
    impl ExchangeAdapter for PausedSubmit<'_> {
        fn capabilities(&self) -> Capabilities {
            self.inner.capabilities()
        }
        fn instrument_rules<'a>(
            &'a self,
            i: &'a InstrumentId,
        ) -> AdapterFuture<'a, InstrumentRules> {
            self.inner.instrument_rules(i)
        }
        fn best_book<'a>(&'a self, i: &'a InstrumentId) -> AdapterFuture<'a, BookSnapshot> {
            self.inner.best_book(i)
        }
        fn balances(&self) -> AdapterFuture<'_, Vec<BalanceSnapshot>> {
            self.inner.balances()
        }
        fn place_maker<'a>(
            &'a self,
            request: &'a PreparedOrder,
        ) -> AdapterFuture<'a, SubmitObservation> {
            Box::pin(async move {
                if let Some(entered) = self.entered.lock().unwrap().take() {
                    let _ = entered.send(());
                }
                self.release.notified().await;
                self.inner.place_maker(request).await
            })
        }
        fn open_orders<'a>(&'a self, i: &'a InstrumentId) -> AdapterFuture<'a, Vec<OrderSnapshot>> {
            self.inner.open_orders(i)
        }
        fn query_order<'a>(&'a self, k: &'a OrderKey) -> AdapterFuture<'a, QueryObservation> {
            self.inner.query_order(k)
        }
        fn cancel_order<'a>(&'a self, k: &'a OrderKey) -> AdapterFuture<'a, CancelObservation> {
            self.inner.cancel_order(k)
        }
        fn order_fills<'a>(&'a self, q: &'a OrderFillQuery) -> AdapterFuture<'a, FillPage> {
            self.inner.order_fills(q)
        }
    }
}

#[tokio::test]
async fn cancellation_after_intent_save_before_sdk_post_preserves_original_prepared_request() {
    let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
    let (entered, arrived) = tokio::sync::oneshot::channel();
    let gated = before_post::PausedSubmit {
        inner: &f.adapter,
        entered: std::sync::Mutex::new(Some(entered)),
        release: tokio::sync::Notify::new(),
    };
    let mut pending = Box::pin(rt.run_once(&gated, || TimestampMillis(100_000), &f.configs));
    tokio::select! {
        result = &mut pending => panic!("SDK POST gate must pause this cycle: {result:?}"),
        result = arrived => result.unwrap(),
    }
    let before = f.disk();
    let order = &before.strategies["BTC"].orders[0];
    assert_eq!(order.status, PollingStatus::Prepared);
    assert!(order.request_pending);
    assert_eq!(order.key.client_order_id, "BTC-1");
    assert_eq!(order.price, "940".parse().unwrap());
    assert_eq!(order.qty, "0.100".parse().unwrap());
    assert!(
        f.venue.posts().is_empty(),
        "the SDK has not received this prepared order"
    );
    drop(pending);
    drop(rt);
    let mut rt = f.reopen().await;
    f.cycle(&mut rt, 103_000).await.unwrap();
    assert_eq!(rt.state().strategies["BTC"].orders[0], *order);
    assert_budget(&rt, "94");
    assert!(
        f.venue.posts().is_empty(),
        "NotFound does not enable automatic same-ID retry"
    );
    assert_eq!(f.disk(), *rt.state());
}

#[tokio::test]
async fn stopping_cancel_fill_race_waits_for_next_http_trade_query_and_never_places_successor() {
    for qty in ["0.04", "0.1"] {
        let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
        f.cycle(&mut rt, 100_000).await.unwrap();
        rt.request_stop("BTC", TimestampMillis(101_000))
            .await
            .unwrap();
        f.venue.fill_during_cancel("BTC-1", qty, "BTC", "0.00004");
        f.cycle(&mut rt, 103_000).await.unwrap();
        let order = &rt.state().strategies["BTC"].orders[0];
        assert!(order.cancel_pending);
        assert!(
            order.fills.is_empty(),
            "DELETE final quantity is not complete trade evidence"
        );
        if qty == "0.04" {
            assert_eq!(
                order.last_receipt,
                Some(PollingReceipt::CancelConfirmed {
                    filled_qty: qty.parse().unwrap()
                })
            );
        } else {
            assert_eq!(
                order.last_receipt,
                Some(PollingReceipt::CancelUnknown),
                "fully filled order can no longer be canceled"
            );
        }
        assert_eq!(rt.strategy_status("BTC"), Some(StrategyStatus::Stopping));
        assert_budget(&rt, "94");
        assert_eq!(f.venue.posts().len(), 1);
        drop(rt);
        let mut rt = f.reopen().await;
        f.cycle(&mut rt, 106_000).await.unwrap();
        let s = &rt.state().strategies["BTC"];
        assert_eq!(s.orders[0].gross_qty().unwrap(), qty.parse().unwrap());
        assert!(s.orders[0].facts_complete().unwrap());
        assert_eq!(s.orders[0].fills.len(), 1);
        assert_eq!(
            s.batches.len(),
            1,
            "stop preserves owned filled base without placing a sell"
        );
        assert_eq!(s.orders.len(), 1);
        assert_eq!(rt.strategy_status("BTC"), Some(StrategyStatus::Stopped));
        assert_eq!(f.venue.posts().len(), 1);
        assert!(f.venue.active().is_empty());
        assert_eq!(f.disk(), *rt.state());
    }
}

#[tokio::test]
async fn truncated_or_malformed_success_response_stays_unknown_then_stop_queries_original_before_cancel()
 {
    for response in [
        MockResponse::truncated(),
        MockResponse::json(200, "{"),
        MockResponse::json(503, "{}"),
    ] {
        let (f, mut rt) = Fixture::new(1, "94", "94", &["BTC"]).await;
        f.venue
            .fault("POST", "/api/v3/order", "BTCUSDT", response, true);
        f.cycle(&mut rt, 100_000).await.unwrap();
        let order = &rt.state().strategies["BTC"].orders[0];
        assert_eq!(order.status, PollingStatus::Unknown);
        assert_eq!(order.last_receipt, Some(PollingReceipt::PlaceUnknown));
        assert!(order.request_pending);
        assert_budget(&rt, "94");
        rt.request_stop("BTC", TimestampMillis(101_000))
            .await
            .unwrap();
        drop(rt);
        let mut rt = f.reopen().await;
        let before = f.venue.requests().len();
        f.cycle(&mut rt, 103_000).await.unwrap();
        let requests = &f.venue.requests()[before..];
        assert_eq!(requests[0].method, "GET");
        assert!(requests[0].target.starts_with("/api/v3/openOrders?"));
        let cancel = requests.iter().find(|r| r.method == "DELETE").unwrap();
        assert_eq!(params(cancel)["origClientOrderId"], "BTC-1");
        assert_eq!(rt.strategy_status("BTC"), Some(StrategyStatus::Stopping));
        f.cycle(&mut rt, 106_000).await.unwrap();
        assert_eq!(rt.strategy_status("BTC"), Some(StrategyStatus::Stopped));
        assert_budget(&rt, "0");
        assert_eq!(f.venue.posts().len(), 1);
        assert_eq!(rt.state().strategies["BTC"].orders.len(), 1);
        assert_eq!(f.disk(), *rt.state());
    }
}
