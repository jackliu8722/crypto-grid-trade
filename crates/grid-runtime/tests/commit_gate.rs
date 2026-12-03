//! Task 3 行为测试：生产提交闸门、状态恢复、快照触发与发送前检查。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{BuyPoint, EnvironmentChange, EventId, ExternalAction, InputEvent};
use grid_core::model::ids::{InstrumentId, RunId, StrategyId, TimestampMillis};
use grid_core::model::market::{BookSnapshot, InstrumentRules, MarketKind};
use grid_core::model::state::WaitReason;
use grid_runtime::{
    CommitFault, Coordinator, DispatchOutcome, PersistedBatch, PersistedEvent, RuntimeConfig,
    RuntimeError,
};
use grid_store::recover;

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("grid-rt-t3-{tag}-{pid}-{n}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn px(s: &str) -> Price {
    s.parse().unwrap()
}
fn qty(s: &str) -> BaseQty {
    s.parse().unwrap()
}
fn quote(s: &str) -> QuoteAmount {
    s.parse().unwrap()
}

fn rules() -> InstrumentRules {
    InstrumentRules {
        min_price: None,
        max_price: None,
        price_tick: px("0.01"),
        qty_step: qty("0.1"),
        min_qty: qty("0.001"),
        max_qty: qty("10000"),
        min_quote_amount: quote("1"),
        max_quote_amount: quote("1000000"),
    }
}

fn strategy() -> StrategyId {
    StrategyId::new("btc-grid")
}

fn run() -> RunId {
    RunId::new("run-1")
}

fn start_input() -> InputEvent {
    let prices: Vec<Price> = [
        "920", "930", "940", "950", "960", "970", "980", "990", "1000",
    ]
    .iter()
    .map(|p| px(p))
    .collect();
    InputEvent::Start {
        rules: rules(),
        grid_quote_amount: quote("99"),
        event_id: EventId::new("ev-start"),
        strategy: strategy(),
        run_id: run(),
        instrument: InstrumentId::new("BTC", "USDT", MarketKind::Spot),
        prices,
        initial_buy_levels: 3,
        buy_points: vec![
            BuyPoint {
                price: px("920"),
                qty: qty("0.1"),
                client_order_id: "buy-920".to_owned(),
            },
            BuyPoint {
                price: px("930"),
                qty: qty("0.1"),
                client_order_id: "buy-930".to_owned(),
            },
            BuyPoint {
                price: px("940"),
                qty: qty("0.1"),
                client_order_id: "buy-940".to_owned(),
            },
        ],
    }
}

fn book_input(id: &str, ms: u64) -> InputEvent {
    InputEvent::Environment {
        event_id: EventId::new(id),
        strategy: strategy(),
        change: EnvironmentChange::Book(BookSnapshot {
            instrument: InstrumentId::new("BTC", "USDT", MarketKind::Spot),
            best_bid: px("919"),
            best_ask: px("921"),
            received_at: TimestampMillis(ms),
        }),
    }
}

fn time_input(id: &str, ms: u64) -> InputEvent {
    InputEvent::Environment {
        event_id: EventId::new(id),
        strategy: strategy(),
        change: EnvironmentChange::Time(TimestampMillis(ms)),
    }
}

fn config(dir: &TestDir) -> RuntimeConfig {
    RuntimeConfig {
        data_dir: dir.path().to_path_buf(),
        exchange: "sim".to_owned(),
        account: "acct-1".to_owned(),
        market: "BTCUSDT".to_owned(),
        strategy_budget: quote("100000"),
        book_max_age_ms: 5_000,
        sell_reprice_wait_ms: 60_000,
        snapshot_every_commits: 1000,
        snapshot_every_ms: 60_000,
        max_queue_depth: 64,
        initial_now_ms: 1_000,
    }
}

// ---------- 配置 ----------

#[test]
fn budget_must_be_explicit_and_positive() {
    let dir = TestDir::new("budget");
    let mut cfg = config(&dir);
    cfg.strategy_budget = quote("0");
    assert!(matches!(
        Coordinator::open(cfg),
        Err(RuntimeError::Config(_))
    ));
    let mut cfg = config(&dir);
    cfg.max_queue_depth = 0;
    assert!(matches!(
        Coordinator::open(cfg),
        Err(RuntimeError::Config(_))
    ));
}

// ---------- 提交闸门 ----------

#[test]
fn start_commit_persists_intent_before_actions() {
    let dir = TestDir::new("commit");
    let (mut coord, report) = Coordinator::open(config(&dir)).unwrap();
    assert!(!report.had_snapshot);
    assert_eq!(report.replayed_records, 0);

    let receipt = coord.submit(start_input()).unwrap().unwrap();
    assert_eq!(receipt.seq, 1);
    assert!(!receipt.actions.is_empty());
    assert!(coord.state().strategies.contains_key(&strategy()));
    assert_eq!(coord.last_seq(), Some(1));

    // 磁盘记录先含意图与稳定客户端 ID，再含候选状态；动作尚未发送。
    let recovered = recover(coord.layout()).unwrap();
    assert_eq!(recovered.records.len(), 1);
    let batch = PersistedBatch::decode(&recovered.records[0].payload_json).unwrap();
    assert!(matches!(
        batch.events.first(),
        Some(PersistedEvent::Intent { .. })
    ));
    let has_client_id = batch.events.iter().any(|e| {
        matches!(
            e,
            PersistedEvent::PlannedAction {
                client_order_id: Some(_),
                ..
            }
        )
    });
    assert!(
        has_client_id,
        "planned actions must carry stable client order ids"
    );
    let committed = batch.events.iter().find_map(|e| match e {
        PersistedEvent::StateCommitted { state_json } => Some(state_json.clone()),
        _ => None,
    });
    assert_eq!(
        committed.unwrap(),
        serde_json::to_string(coord.state()).unwrap()
    );
}

#[test]
fn commit_failure_keeps_state_discards_candidate_and_blocks_actions() {
    let dir = TestDir::new("commit-fail");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    let before = coord.state().clone();
    coord.set_commit_fault(CommitFault::FailAppend);

    let result = coord.submit(start_input());
    assert!(matches!(result, Err(RuntimeError::CommitFailed(_))));
    assert_eq!(
        coord.state(),
        &before,
        "candidate state must not be installed"
    );
    assert!(coord.journal_barrier());
    assert_eq!(
        coord.pending_actions_len(),
        0,
        "no action may be dispatched"
    );
    assert_eq!(coord.event_queue_len(), 1, "uncommitted input stays queued");
    assert_eq!(DispatchOutcome::Idle, coord.dispatch_next());

    // 账本上没有这条未提交意图。
    let recovered = recover(coord.layout()).unwrap();
    assert!(recovered.records.is_empty());
}

#[test]
fn journal_barrier_blocks_already_queued_actions() {
    let dir = TestDir::new("barrier");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    assert!(coord.pending_actions_len() > 0);

    coord.set_commit_fault(CommitFault::FailAppend);
    let _ = coord.submit(time_input("ev-t1", 1_100));
    assert!(coord.journal_barrier());
    assert_eq!(
        coord.dispatch_next(),
        DispatchOutcome::Blocked(WaitReason::JournalFailure)
    );
}

#[test]
fn snapshot_fault_sets_barrier_and_keeps_recovery_chain() {
    let dir = TestDir::new("snap-fault");
    let mut cfg = config(&dir);
    cfg.snapshot_every_commits = 1;
    let (mut coord, _) = Coordinator::open(cfg).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    coord.set_commit_fault(CommitFault::FailSnapshot);
    assert!(matches!(
        coord.maybe_snapshot(),
        Err(RuntimeError::CommitFailed(_))
    ));
    assert!(coord.journal_barrier());
    let recovered = recover(coord.layout()).unwrap();
    assert!(recovered.snapshot.is_none());
    assert_eq!(recovered.records.len(), 1);
}

// ---------- 恢复与快照 ----------

#[test]
fn state_is_restored_from_committed_batch_after_restart() {
    let dir = TestDir::new("restart");
    let state_before;
    {
        let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        state_before = coord.state().clone();
    }
    let (coord, report) = Coordinator::open(config(&dir)).unwrap();
    assert_eq!(report.replayed_records, 1);
    assert_eq!(coord.state(), &state_before);
    assert_eq!(coord.last_seq(), Some(1));
    assert!(!coord.recovered_unresolved().is_empty());
}

#[test]
fn snapshot_replays_only_records_after_last_seq() {
    let dir = TestDir::new("snapshot-replay");
    let mut cfg = config(&dir);
    cfg.snapshot_every_commits = 2;
    let state_after_third;
    {
        let (mut coord, _) = Coordinator::open(cfg.clone()).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        assert!(!coord.maybe_snapshot().unwrap());
        coord.submit(time_input("ev-t1", 1_100)).unwrap().unwrap();
        assert!(
            coord.maybe_snapshot().unwrap(),
            "two commits triggers snapshot"
        );
        coord.submit(time_input("ev-t2", 1_200)).unwrap().unwrap();
        state_after_third = coord.state().clone();
    }
    let (coord, report) = Coordinator::open(cfg).unwrap();
    assert!(report.had_snapshot);
    assert_eq!(
        report.replayed_records, 1,
        "only seq 3 after snapshot at seq 2"
    );
    assert_eq!(coord.state(), &state_after_third);
}

#[test]
fn persisted_events_roundtrip_and_unresolved_actions() {
    let dir = TestDir::new("roundtrip");
    {
        let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
        let receipt = coord.submit(start_input()).unwrap().unwrap();
        let recovered = recover(coord.layout()).unwrap();
        let batch = PersistedBatch::decode(&recovered.records[0].payload_json).unwrap();
        assert_eq!(batch.encode().unwrap(), recovered.records[0].payload_json);
        assert_eq!(
            grid_runtime::unresolved_actions(&recovered, coord.state())
                .unwrap()
                .len(),
            receipt.actions.len()
        );
    }
    let (_coord, report) = Coordinator::open(config(&dir)).unwrap();
    assert_eq!(report.unresolved_actions.len(), 3);
}

// ---------- 队列与发送前检查 ----------

#[test]
fn event_queue_is_bounded() {
    let dir = TestDir::new("queue");
    let mut cfg = config(&dir);
    cfg.max_queue_depth = 1;
    let (mut coord, _) = Coordinator::open(cfg).unwrap();
    coord.enqueue(start_input()).unwrap();
    assert!(matches!(
        coord.enqueue(time_input("ev-t1", 1_100)),
        Err(RuntimeError::QueueFull { capacity: 1 })
    ));
}

#[test]
fn rejected_core_input_does_not_permanently_block_the_event_queue() {
    let dir = TestDir::new("queue-reject");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    // 核心明确拒绝的重复 Start（"strategy already started"）。
    assert!(matches!(
        coord.submit(start_input()),
        Err(RuntimeError::Core(_))
    ));
    // 之后合法输入仍可处理，队列不被永久阻塞。
    let receipt = coord.submit(time_input("ev-after-reject", 1_100)).unwrap();
    assert!(
        receipt.is_some(),
        "queue must not be blocked by a rejected input"
    );
    assert_eq!(coord.event_queue_len(), 0);
}

#[test]
fn pre_send_check_allows_valid_new_buy_within_budget() {
    let dir = TestDir::new("ready");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    coord.submit(book_input("ev-book", 1_000)).unwrap();
    let dispatched = coord.dispatch_next();
    assert!(matches!(dispatched, DispatchOutcome::Ready(_)));
    let DispatchOutcome::Ready(item) = dispatched else {
        unreachable!()
    };
    assert!(matches!(
        item.action,
        ExternalAction::PlaceMakerOrder {
            side: grid_core::model::order::OrderSide::Buy,
            maker_only: true,
            ..
        }
    ));
}

#[test]
fn pre_send_check_blocks_new_buy_over_strategy_budget() {
    let dir = TestDir::new("over-budget");
    let mut cfg = config(&dir);
    cfg.strategy_budget = quote("1");
    let (mut coord, _) = Coordinator::open(cfg).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    coord.submit(book_input("ev-book", 1_000)).unwrap();
    assert_eq!(
        coord.dispatch_next(),
        DispatchOutcome::Blocked(WaitReason::Funds)
    );
}

#[test]
fn pre_send_check_blocks_stale_book_after_time_advance() {
    let dir = TestDir::new("stale");
    let mut cfg = config(&dir);
    cfg.book_max_age_ms = 100;
    let (mut coord, _) = Coordinator::open(cfg).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    coord.submit(book_input("ev-book", 1_000)).unwrap();
    coord.clock_mut().advance(500);
    assert_eq!(
        coord.dispatch_next(),
        DispatchOutcome::Blocked(WaitReason::FreshBook)
    );
}

#[test]
fn empty_strategies_state_is_serializable() {
    let dir = TestDir::new("empty");
    let (coord, _) = Coordinator::open(config(&dir)).unwrap();
    assert!(coord.state().strategies.is_empty());
    let json = serde_json::to_string(coord.state()).unwrap();
    let back: grid_core::model::state::AccountState = serde_json::from_str(&json).unwrap();
    assert_eq!(&back, coord.state());
}
