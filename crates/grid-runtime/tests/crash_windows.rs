//! Task 5 崩溃窗口与重启证据：真实临时目录文件 IO、确定性故障、守恒与去重断言。

mod support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use exchange_api::{
    AdapterEvent, AdapterEventStream, BalanceSnapshot, OrderSnapshot, QueryObservation,
    SubmitObservation,
};
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{
    ActionKey, ActionKind, BuyPoint, EnvironmentChange, EventId, InputEvent, Observation,
};
use grid_core::model::ids::{
    AccountKey, AttemptId, GridId, InstrumentId, OrderKey, RoundId, RunId, StrategyId,
    TimestampMillis,
};
use grid_core::model::market::{InstrumentRules, MarketKind};
use grid_core::model::order::StatusObservation;
use grid_core::model::state::{AccountState, OrderStatus};
use grid_runtime::{
    CommitFault, Coordinator, DispatchOutcome, RuntimeConfig, RuntimeError, TaskRunner,
    recover_known_orders,
};
use grid_store::StoreError;
use support::MockAdapter;

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("grid-rt-t5-{tag}-{pid}-{n}"));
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
fn account() -> AccountKey {
    AccountKey::new("sim", "acct-1", MarketKind::Spot)
}
fn instrument() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}
fn order_key(client: &str) -> OrderKey {
    OrderKey::new(account(), instrument(), client, None)
}
fn strategy() -> StrategyId {
    StrategyId::new("btc-grid")
}
fn action_key(action: ActionKind) -> ActionKey {
    ActionKey {
        run_id: RunId::new("run-1"),
        grid_id: GridId::new("920"),
        round_id: RoundId::new("r-0"),
        action,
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

fn start_input() -> InputEvent {
    let prices: Vec<Price> = [
        "920", "930", "940", "950", "960", "970", "980", "990", "1000",
    ]
    .iter()
    .map(|p| px(p))
    .collect();
    InputEvent::Start {
        rules: InstrumentRules {
            min_price: None,
            max_price: None,
            price_tick: px("0.01"),
            qty_step: qty("0.1"),
            min_qty: qty("0.001"),
            max_qty: qty("10000"),
            min_quote_amount: quote("1"),
            max_quote_amount: quote("1000000"),
        },
        grid_quote_amount: quote("99"),
        event_id: EventId::new("ev-start"),
        strategy: strategy(),
        run_id: RunId::new("run-1"),
        instrument: instrument(),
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

fn balances() -> Vec<BalanceSnapshot> {
    vec![BalanceSnapshot {
        asset: "USDT".to_owned(),
        free: quote("1000"),
        locked: quote("0"),
    }]
}

fn health_stream(n: usize) -> AdapterEventStream {
    AdapterEventStream::new(
        (0..n)
            .map(|_| AdapterEvent::Health { connected: true })
            .collect(),
    )
}

/// 指定订单的已核实撤销回执；恢复按请求的订单身份核对回执，键必须真实。
fn canceled_for(client: &str) -> QueryObservation {
    QueryObservation::Found(Box::new(OrderSnapshot {
        original_qty: "0.1".parse().unwrap(),
        side: grid_core::model::order::OrderSide::Buy,
        price: client.strip_prefix("buy-").unwrap().parse().unwrap(),
        key: order_key(client),
        status: OrderStatus::Canceled,
        filled_qty: qty("0"),
        cumulative_quote: quote("0"),
    }))
}

fn prime_recovery(adapter: &MockAdapter) {
    adapter.push_subscription(Ok(health_stream(2)));
    for _ in 0..8 {
        // 已知订单按客户端 ID 升序查询：回执按同一顺序带真实订单键。
        for client in ["buy-920", "buy-930", "buy-940"] {
            adapter.push_query(Ok(canceled_for(client)));
        }
    }
    for _ in 0..24 {
        adapter.push_fills(Ok(exchange_api::FillPage {
            fills: Vec::new(),
            next_cursor: None,
            complete: true,
        }));
    }
    adapter.push_balances(Ok(balances()));
}

fn book_input(id: &str, ms: u64) -> InputEvent {
    InputEvent::Environment {
        event_id: EventId::new(id),
        strategy: strategy(),
        change: EnvironmentChange::Book(grid_core::model::market::BookSnapshot {
            instrument: instrument(),
            best_bid: px("919"),
            best_ask: px("921"),
            received_at: TimestampMillis(ms),
        }),
    }
}

fn assert_conserved(state: &AccountState) {
    let s = &state.strategies[&strategy()];
    // 9 个价格点对应 9 个网格格；崩溃恢复不得复制或丢失格。
    assert_eq!(s.runtime.cells.len(), 9, "grid cell count must stay stable");
    let mut client_ids = BTreeSet::new();
    for cell in s.runtime.cells.values() {
        if let Some(buy) = &cell.buy {
            assert!(
                client_ids.insert(buy.key.client_order_id.clone()),
                "duplicate buy order identity"
            );
        }
    }
    assert!(!client_ids.is_empty());
    assert_eq!(s.protected.retained_profit, qty("0"));
    assert_eq!(s.protected.dust, qty("0"));
}

// ---------- 崩溃窗口 1：意图未持久化 ----------

#[test]
fn w1_intent_not_persisted_discards_candidate() {
    let dir = TestDir::new("w1");
    {
        let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
        coord.set_commit_fault(CommitFault::FailAppend);
        assert!(matches!(
            coord.submit(start_input()),
            Err(RuntimeError::CommitFailed(_))
        ));
        assert!(coord.state().strategies.is_empty());
    }
    let (coord, report) = Coordinator::open(config(&dir)).unwrap();
    assert_eq!(report.replayed_records, 0);
    assert!(coord.state().strategies.is_empty());
    assert!(coord.recovered_unresolved().is_empty());
}

// ---------- 崩溃窗口 2：请求已准备未发送 ----------

#[test]
fn w2_prepared_request_not_sent_is_verified_by_known_order_query() {
    let dir = TestDir::new("w2");
    let state_before;
    {
        let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        // 动作已提交排队但未发送即崩溃。
        state_before = coord.state().clone();
    }
    let (mut coord, report) = Coordinator::open(config(&dir)).unwrap();
    assert_eq!(coord.state(), &state_before);
    assert_eq!(report.replayed_records, 1);
    assert_eq!(coord.recovered_unresolved().len(), 3);
    assert_conserved(coord.state());

    let adapter = MockAdapter::new();
    prime_recovery(&adapter);
    let runner = TaskRunner::new(64).unwrap();
    let outcome = recover_known_orders(
        &runner,
        &adapter,
        &mut coord,
        &strategy(),
        &instrument(),
        1_000,
    )
    .unwrap();
    assert!(outcome.released);
    assert!(
        outcome.queried_orders > 0,
        "must query old client ids, not assume unsent"
    );
}

// ---------- 崩溃窗口 3：下单被接受、响应未落账 ----------

#[test]
fn w3_accepted_response_not_committed_keeps_old_identity_unresolved() {
    let dir = TestDir::new("w3");
    {
        let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        coord.submit(book_input("ev-book", 1_000)).unwrap();
        let item = match coord.dispatch_next() {
            DispatchOutcome::Ready(item) => *item,
            other => panic!("expected ready action, got {other:?}"),
        };
        let adapter = MockAdapter::new();
        let real = OrderKey::new(
            account(),
            instrument(),
            "buy-920",
            Some("exchange-9".to_owned()),
        );
        adapter.push_submit(Ok(SubmitObservation::Accepted { key: real }));
        let runner = TaskRunner::new(8).unwrap();
        let events = runner
            .run_strict(&adapter, &account(), &instrument(), &[item], 1_000)
            .unwrap();
        // 交易所已接受，但回执提交失败，未落账。
        coord.set_commit_fault(CommitFault::FailAppend);
        assert!(matches!(
            coord.submit(events[0].clone()),
            Err(RuntimeError::CommitFailed(_))
        ));
    }
    let (coord, report) = Coordinator::open(config(&dir)).unwrap();
    assert_eq!(
        report.replayed_records, 2,
        "only Start + verified book were committed; the accepted receipt was not"
    );
    assert_eq!(coord.recovered_unresolved().len(), 3);
    assert_conserved(coord.state());
}

// ---------- 崩溃窗口 4：成交已落账、后续提交缺失 ----------

#[test]
fn w4_fill_committed_then_later_submit_missing() {
    let dir = TestDir::new("w4");
    let state_after_fill;
    {
        let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        let filled = InputEvent::Observation {
            event_id: EventId::new("ev-fill-920"),
            strategy: strategy(),
            observation: Observation::Order(StatusObservation {
                key: order_key("buy-920"),
                status: OrderStatus::Filled,
                cumulative_qty: Some(qty("0.1")),
                action_key: action_key(ActionKind::NewBuy),
            }),
        };
        coord.submit(filled).unwrap();
        state_after_fill = coord.state().clone();

        coord.set_commit_fault(CommitFault::FailAppend);
        assert!(matches!(
            coord.submit(InputEvent::Environment {
                event_id: EventId::new("ev-later"),
                strategy: strategy(),
                change: EnvironmentChange::Time(TimestampMillis(1_200)),
            }),
            Err(RuntimeError::CommitFailed(_))
        ));
    }
    let (coord, report) = Coordinator::open(config(&dir)).unwrap();
    assert_eq!(
        report.replayed_records, 2,
        "fill batch is committed, later batch is not"
    );
    assert_eq!(
        coord.state(),
        &state_after_fill,
        "no partial state from failed commit"
    );
    assert_conserved(coord.state());
}

// ---------- 崩溃窗口 5：撤单/未知在途请求，重启后核实 ----------

#[test]
fn w5_unknown_in_flight_request_is_queried_on_restart() {
    let dir = TestDir::new("w5");
    let state_before;
    {
        let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        coord.submit(book_input("ev-book", 1_000)).unwrap();
        let item = match coord.dispatch_next() {
            DispatchOutcome::Ready(item) => *item,
            other => panic!("expected ready action, got {other:?}"),
        };
        let adapter = MockAdapter::new();
        adapter.push_submit(Ok(SubmitObservation::OutcomeUnknown {
            attempt_id: AttemptId::new("att-1"),
        }));
        let runner = TaskRunner::new(8).unwrap();
        let events = runner
            .run_strict(&adapter, &account(), &instrument(), &[item], 1_000)
            .unwrap();
        coord.submit(events[0].clone()).unwrap();
        state_before = coord.state().clone();
        // 响应未知即崩溃，不凭内存阶段猜未发送。
    }
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    assert_eq!(coord.state(), &state_before);
    assert_conserved(coord.state());
    let adapter = MockAdapter::new();
    prime_recovery(&adapter);
    let runner = TaskRunner::new(64).unwrap();
    let outcome = recover_known_orders(
        &runner,
        &adapter,
        &mut coord,
        &strategy(),
        &instrument(),
        1_000,
    )
    .unwrap();
    assert!(outcome.released);
    assert!(outcome.queried_orders > 0);
}

// ---------- 崩溃窗口 6：快照替换中崩溃 ----------

#[test]
fn w6_snapshot_replace_crash_keeps_recovery_chain() {
    let dir = TestDir::new("w6");
    let mut cfg = config(&dir);
    cfg.snapshot_every_commits = 1;
    {
        let (mut coord, _) = Coordinator::open(cfg.clone()).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        coord.set_commit_fault(CommitFault::FailSnapshot);
        assert!(matches!(
            coord.maybe_snapshot(),
            Err(RuntimeError::CommitFailed(_))
        ));
        assert!(coord.journal_barrier());
    }
    let (coord, report) = Coordinator::open(cfg).unwrap();
    assert!(!report.had_snapshot);
    assert_eq!(
        report.replayed_records, 1,
        "committed journal batch is retained"
    );
    assert_eq!(coord.state().strategies.len(), 1);
    assert_conserved(coord.state());
}

// ---------- 崩溃窗口 7：保留挂单退出后重启 ----------

#[test]
fn w7_keep_orders_exit_then_restart() {
    let dir = TestDir::new("w7");
    let state_before;
    {
        let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        state_before = coord.state().clone();
        // 保留挂单退出，不撤单。
    }
    let (mut coord, report) = Coordinator::open(config(&dir)).unwrap();
    assert_eq!(coord.state(), &state_before);
    assert_eq!(report.replayed_records, 1);
    assert_conserved(coord.state());

    let adapter = MockAdapter::new();
    prime_recovery(&adapter);
    let runner = TaskRunner::new(64).unwrap();
    let outcome = recover_known_orders(
        &runner,
        &adapter,
        &mut coord,
        &strategy(),
        &instrument(),
        1_000,
    )
    .unwrap();
    assert!(outcome.released);
}

// ---------- 守恒与去重 ----------

#[test]
fn duplicate_events_do_not_double_count_after_restart() {
    let dir = TestDir::new("dedup");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    coord.submit(start_input()).unwrap().unwrap();

    // 同一 event_id 的重复/迟到事件不重复记账。
    let event = InputEvent::Environment {
        event_id: EventId::new("ev-dup"),
        strategy: strategy(),
        change: EnvironmentChange::Time(TimestampMillis(1_200)),
    };
    coord.submit(event.clone()).unwrap();
    let once = coord.state().clone();
    coord.submit(event.clone()).unwrap();
    assert_eq!(
        coord.state(),
        &once,
        "duplicate event id must be idempotent"
    );
    coord.submit(event).unwrap();
    assert_eq!(
        coord.state(),
        &once,
        "late duplicate event must be idempotent"
    );
    assert_conserved(coord.state());
}

#[test]
fn repeated_restart_is_deterministic() {
    let dir = TestDir::new("deterministic");
    {
        let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
    }
    let first = Coordinator::open(config(&dir)).unwrap().0.state().clone();
    let second = Coordinator::open(config(&dir)).unwrap().0.state().clone();
    assert_eq!(first, second);
    assert_conserved(&first);
}

#[test]
fn second_process_cannot_open_same_account_directory() {
    let dir = TestDir::new("a20");
    let _first = Coordinator::open(config(&dir)).unwrap();
    assert!(matches!(
        Coordinator::open(config(&dir)),
        Err(RuntimeError::Store(StoreError::LockHeld(_)))
    ));
}
