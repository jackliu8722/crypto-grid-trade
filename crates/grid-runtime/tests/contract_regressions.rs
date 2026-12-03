//! 14 项契约缺陷的正式回归测试（独立探针确认后逐项固化）。

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use exchange_api::{
    AdapterEvent, AdapterEventStream, BalanceSnapshot, FillPage, FillRecord, OrderSnapshot,
    QueryObservation, SubmitObservation,
};
use grid_core::fees::{ActualFee, FeeAsset};
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{
    ActionKey, ActionKind, ActionOutcome, BuyPoint, ControlCommand, EnvironmentChange, EventId,
    ExternalAction, InputEvent,
};
use grid_core::model::ids::{
    AccountKey, FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, StrategyId,
    TimestampMillis,
};
use grid_core::model::market::{BookSnapshot, InstrumentRules, MarketKind};
use grid_core::model::order::{OrderSide, StatusObservation};
use grid_core::model::state::{AccountState, Lifecycle, OrderStatus, PendingBuy, PendingTrust};
use grid_runtime::{
    Coordinator, DispatchOutcome, QueuedAction, RuntimeConfig, TaskRunner, unresolved_actions,
};
use grid_store::{JournalRecord, Recovered, encode_line};
use rust_decimal::Decimal;
use support::MockAdapter;

struct TestDir(PathBuf);
impl TestDir {
    fn new(tag: &str) -> Self {
        static C: AtomicU64 = AtomicU64::new(0);
        let n = C.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("reg-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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
fn strategy() -> StrategyId {
    StrategyId::new("btc-grid")
}
fn order_key(c: &str) -> OrderKey {
    OrderKey::new(account(), instrument(), c, None)
}
fn action_key(kind: ActionKind) -> ActionKey {
    ActionKey {
        run_id: RunId::new("run-1"),
        grid_id: GridId::new("920"),
        round_id: RoundId::new("r-0"),
        action: kind,
    }
}

fn cfg(dir: &TestDir, budget: &str) -> RuntimeConfig {
    RuntimeConfig {
        data_dir: dir.path().to_path_buf(),
        exchange: "sim".to_owned(),
        account: "acct-1".to_owned(),
        market: "BTCUSDT".to_owned(),
        strategy_budget: quote(budget),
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

fn book_input(id: &str, ms: u64) -> InputEvent {
    InputEvent::Environment {
        event_id: EventId::new(id),
        strategy: strategy(),
        change: EnvironmentChange::Book(BookSnapshot {
            instrument: instrument(),
            best_bid: px("919"),
            best_ask: px("921"),
            received_at: TimestampMillis(ms),
        }),
    }
}

fn queued(action: ExternalAction) -> QueuedAction {
    QueuedAction {
        strategy: strategy(),
        action,
        prepared_at_ms: 1_000,
    }
}

fn place(client: &str, price: &str) -> ExternalAction {
    ExternalAction::PlaceMakerOrder {
        action_key: action_key(ActionKind::NewBuy),
        side: OrderSide::Buy,
        price: px(price),
        qty: qty("0.1"),
        client_order_id: client.to_owned(),
        maker_only: true,
    }
}

fn balances() -> Vec<BalanceSnapshot> {
    vec![BalanceSnapshot {
        asset: "USDT".to_owned(),
        free: quote("1000"),
        locked: quote("0"),
    }]
}

fn empty_fills() -> FillPage {
    FillPage {
        fills: vec![],
        next_cursor: None,
        complete: true,
    }
}

fn recovered_fill() -> FillRecord {
    FillRecord {
        fill_key: FillKey::new(account(), instrument(), "buy-920", "fill-1"),
        qty: qty("0.1"),
        quote: quote("92"),
        fee: Some(ActualFee {
            asset: FeeAsset::Quote,
            amount: Decimal::new(1, 1),
            valuation: None,
            recovered: true,
        }),
        at: TimestampMillis(1_000),
    }
}

/// 指定订单的已核实撤销回执；恢复按客户端 ID 归并结果，回执必须带真实订单键。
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

fn push_canceled_queries(adapter: &MockAdapter) {
    for client in ["buy-920", "buy-930", "buy-940"] {
        adapter.push_query(Ok(canceled_for(client)));
    }
}

fn stream(n: usize) -> AdapterEventStream {
    AdapterEventStream::new(
        (0..n)
            .map(|_| AdapterEvent::Health { connected: true })
            .collect(),
    )
}

// ---- #1 跨批次唯一执行身份，成交回执不被去重丢弃 ----
#[test]
fn r1_execution_ids_are_unique_across_batches() {
    let runner = TaskRunner::new(8).unwrap();
    let a1 = MockAdapter::new();
    a1.push_query(Ok(QueryObservation::NotFound));
    let q1 = queued(ExternalAction::QueryOrder {
        action_key: action_key(ActionKind::Query),
        key: order_key("buy-920"),
    });
    let o1 = runner
        .run(&a1, &account(), &instrument(), &[q1], "same-namespace")
        .unwrap();

    let a2 = MockAdapter::new();
    a2.push_fills(Ok(FillPage {
        fills: vec![recovered_fill()],
        next_cursor: None,
        complete: true,
    }));
    let q2 = queued(ExternalAction::QueryFillDetails {
        action_key: action_key(ActionKind::Query),
        fill: FillKey::new(account(), instrument(), "buy-920", "fill-1"),
    });
    let o2 = runner
        .run(&a2, &account(), &instrument(), &[q2], "same-namespace")
        .unwrap();

    let id1 = o1.events[0].event_id().clone();
    let id2 = o2.events[0].event_id().clone();
    assert_ne!(
        id1, id2,
        "same namespace must still yield unique ids across run() calls"
    );

    let dir = TestDir::new("r1");
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    coord.submit(o1.events[0].clone()).unwrap();
    coord.submit(o2.events[0].clone()).unwrap();
    assert!(
        coord.state().strategies[&strategy()]
            .runtime
            .processed_events
            .contains(&id2),
        "second receipt must not be dropped as a duplicate"
    );
}

// ---- #12 后续请求失败保留前序成功回执 ----
#[test]
fn r12_partial_batch_keeps_earlier_successes() {
    let runner = TaskRunner::new(8).unwrap();
    let adapter = MockAdapter::new();
    adapter.push_submit(Ok(SubmitObservation::Accepted {
        key: OrderKey::new(account(), instrument(), "buy-920", Some("ex-1".to_owned())),
    }));
    // 第二笔无响应 -> Unavailable
    let outcome = runner
        .run(
            &adapter,
            &account(),
            &instrument(),
            &[
                queued(place("buy-920", "920")),
                queued(place("buy-930", "930")),
            ],
            "ns-12",
        )
        .unwrap();
    assert_eq!(
        outcome.events.len(),
        1,
        "first Accepted receipt must be retained"
    );
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].action_index, 1);
}

// ---- #2 快照后从完整状态重建未决恢复事项 ----
#[test]
fn r2_snapshot_rebuilds_pending_buys_as_recovery_queries() {
    let dir = TestDir::new("r2");
    {
        let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        let mut state: AccountState =
            serde_json::from_str(&serde_json::to_string(coord.state()).unwrap()).unwrap();
        let rt = &mut state.strategies.get_mut(&strategy()).unwrap().runtime;
        for (g, cid) in [("920", "pending-a"), ("930", "pending-b")] {
            let mut ak = action_key(ActionKind::NewBuy);
            ak.grid_id = GridId::new(g);
            rt.pending_buys.insert(
                ak,
                PendingBuy {
                    grid_id: GridId::new(g),
                    price: px(g),
                    qty: qty("0.1"),
                    client_order_id: cid.to_owned(),
                    trust: PendingTrust::Prepared,
                },
            );
        }
        grid_store::write_snapshot(
            &coord.layout().account_dir,
            &grid_store::Snapshot::new(
                coord.last_seq().unwrap(),
                serde_json::to_string(&state).unwrap(),
            ),
        )
        .unwrap();
    }
    let (coord, report) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    assert!(
        coord.state().strategies[&strategy()]
            .runtime
            .pending_buys
            .len()
            >= 2
    );
    let ids: Vec<String> = report
        .unresolved_actions
        .iter()
        .filter_map(|a| match a {
            ExternalAction::QueryOrder { key, .. } => Some(key.client_order_id.clone()),
            _ => None,
        })
        .collect();
    assert!(
        ids.contains(&"pending-a".to_owned()),
        "pending-buys must be rebuilt: {ids:?}"
    );
    assert!(
        ids.contains(&"pending-b".to_owned()),
        "pending-buys must be rebuilt: {ids:?}"
    );
}

// ---- #3 旧回执不消解同业务键的新客户端 ID 重试 ----
#[test]
fn r3_old_receipt_does_not_suppress_new_client_id_retry() {
    use grid_runtime::{PersistedBatch, PersistedEvent};
    let akey = serde_json::to_string(&action_key(ActionKind::NewBuy)).unwrap();
    let old = place("buy-920", "920");
    let retry = place("buy-920-retry", "920");
    let b1 = PersistedBatch {
        events: vec![
            PersistedEvent::PlannedAction {
                action_key: akey.clone(),
                action_json: serde_json::to_string(&old).unwrap(),
                client_order_id: Some("buy-920".to_owned()),
            },
            PersistedEvent::ActionResolved {
                action_key: akey.clone(),
                outcome_json: serde_json::to_string(&ActionOutcome::Confirmed).unwrap(),
                order_key_json: serde_json::to_string(&order_key("buy-920")).unwrap(),
            },
        ],
    };
    let b2 = PersistedBatch {
        events: vec![PersistedEvent::PlannedAction {
            action_key: akey,
            action_json: serde_json::to_string(&retry).unwrap(),
            client_order_id: Some("buy-920-retry".to_owned()),
        }],
    };
    let rec = Recovered {
        snapshot: None,
        records: vec![
            JournalRecord::new(1, "b-1", 10, b1.encode().unwrap()),
            JournalRecord::new(2, "b-2", 20, b2.encode().unwrap()),
        ],
        quarantined: vec![],
        last_seq: Some(2),
    };
    let dir = TestDir::new("r3");
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    // 需要已启动策略以提供 instrument；状态中的活动买单同样属于恢复事项。
    coord.submit(start_input()).unwrap().unwrap();
    let pending = unresolved_actions(&rec, coord.state()).unwrap();
    let ids: Vec<String> = pending
        .iter()
        .filter_map(|a| match a {
            ExternalAction::QueryOrder { key, .. } => Some(key.client_order_id.clone()),
            _ => None,
        })
        .collect();
    assert!(
        ids.contains(&"buy-920-retry".to_owned()),
        "new client id retry must survive: {ids:?}"
    );
    // 状态中的活动买单（buy-920 等）仍属于恢复事项；关键是旧回执没有
    // 因复用 ActionKey 把新客户端 ID 的重试误消解。
    assert!(
        ids.len() >= 2,
        "recovery set must include both activity and retry: {ids:?}"
    );
}

// ---- #4 私有流成交归并、断线阻止放行 ----
#[test]
fn r4_stream_facts_are_merged_and_disconnect_blocks_release() {
    let dir = TestDir::new("r4a");
    {
        let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
    }
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    let adapter = MockAdapter::new();
    adapter.push_subscription(Ok(AdapterEventStream::new(vec![
        AdapterEvent::Fill(recovered_fill()),
        AdapterEvent::Health { connected: false },
    ])));
    push_canceled_queries(&adapter);
    adapter.push_balances(Ok(balances()));
    let runner = TaskRunner::new(64).unwrap();
    let outcome = grid_runtime::recover_known_orders(
        &runner,
        &adapter,
        &mut coord,
        &strategy(),
        &instrument(),
        1_000,
    )
    .unwrap();
    assert!(!outcome.released, "disconnect must block release");
    assert!(outcome.blocked_reason.unwrap().contains("disconnected"));

    // 健康时流成交必须真正进入状态
    let dir = TestDir::new("r4b");
    {
        let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
    }
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    let adapter = MockAdapter::new();
    adapter.push_subscription(Ok(AdapterEventStream::new(vec![
        AdapterEvent::Fill(recovered_fill()),
        AdapterEvent::Health { connected: true },
    ])));
    push_canceled_queries(&adapter);
    adapter.push_balances(Ok(balances()));
    let runner = TaskRunner::new(64).unwrap();
    let outcome = grid_runtime::recover_known_orders(
        &runner,
        &adapter,
        &mut coord,
        &strategy(),
        &instrument(),
        1_000,
    )
    .unwrap();
    assert_eq!(
        outcome.stream_facts, 1,
        "stream fill must be mapped into an input event"
    );
    assert!(
        !coord.state().strategies[&strategy()]
            .runtime
            .processed_events
            .is_empty()
    );
}

// ---- #5 NotFound 未解决禁止 RecoverComplete ----
/// 挂出并确认首笔买单，使状态中存在带交易所订单 ID 的已确认订单。
fn confirm_first_buy(coord: &mut Coordinator) {
    let runner = TaskRunner::new(8).unwrap();
    let adapter = MockAdapter::new();
    adapter.push_submit(Ok(SubmitObservation::Accepted {
        key: OrderKey::new(
            account(),
            instrument(),
            "buy-920",
            Some("ex-920".to_owned()),
        ),
    }));
    let DispatchOutcome::Ready(item) = coord.dispatch_next() else {
        panic!("first buy must be ready");
    };
    let out = runner
        .run(&adapter, &account(), &instrument(), &[*item], "place")
        .unwrap();
    assert!(out.failed.is_empty());
    for event in &out.events {
        coord.submit(event.clone()).unwrap();
    }
}

#[test]
fn r5_not_found_requests_block_recovery_completion() {
    // 已确认挂出的订单查不到 = 结果未知，必须保持隔离；只有从未确认的请求
    // 连续 NotFound 才可认定为从未发出（技术设计 §8.3）。
    let dir = TestDir::new("r5");
    {
        let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        coord.submit(book_input("ev-book", 1_000)).unwrap();
        confirm_first_buy(&mut coord);
    }
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    let adapter = MockAdapter::new();
    adapter.push_subscription(Ok(stream(0)));
    for _ in 0..24 {
        adapter.push_query(Ok(QueryObservation::NotFound));
        adapter.push_fills(Ok(empty_fills()));
    }
    adapter.push_balances(Ok(balances()));
    let runner = TaskRunner::new(64).unwrap();
    let outcome = grid_runtime::recover_known_orders(
        &runner,
        &adapter,
        &mut coord,
        &strategy(),
        &instrument(),
        1_000,
    )
    .unwrap();
    assert!(!outcome.released);
    assert!(outcome.unresolved_requests > 0);
    assert_eq!(
        coord.state().strategies[&strategy()].lifecycle,
        Lifecycle::Recovering
    );
}

// ---- #6 已有运行记录建立恢复屏障，核实后解除 ----
#[test]
fn r6_restart_sets_recovery_barrier_until_verified() {
    let dir = TestDir::new("r6");
    {
        let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        coord.submit(book_input("ev-book", 1_000)).unwrap();
    }
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    assert!(coord.recovery_barrier());
    // 重启后内存动作队列为空；Stop 会产出撤单动作，用于检查屏障是否生效。
    coord
        .submit(InputEvent::Control {
            event_id: EventId::new("ev-stop"),
            strategy: strategy(),
            command: ControlCommand::Stop,
        })
        .unwrap();
    assert!(
        coord.pending_actions_len() > 0,
        "CheckMinimum must produce a queued action to check the barrier"
    );
    assert_eq!(
        coord.dispatch_next(),
        DispatchOutcome::Blocked(grid_core::model::state::WaitReason::PrivateStreamUnverified)
    );

    let adapter = MockAdapter::new();
    adapter.push_subscription(Ok(stream(0)));
    push_canceled_queries(&adapter);
    adapter.push_balances(Ok(balances()));
    let runner = TaskRunner::new(64).unwrap();
    let outcome = grid_runtime::recover_known_orders(
        &runner,
        &adapter,
        &mut coord,
        &strategy(),
        &instrument(),
        1_000,
    )
    .unwrap();
    assert!(outcome.released);
    assert!(!coord.recovery_barrier());
}

// ---- #7 累计资金占用替代单笔比较 ----
#[test]
fn r7_cumulative_notional_is_bounded_by_strategy_budget() {
    let dir = TestDir::new("r7");
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100")).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    coord.submit(book_input("ev-book", 1_000)).unwrap();
    let mut ready = 0;
    for _ in 0..3 {
        if matches!(coord.dispatch_next(), DispatchOutcome::Ready(_)) {
            ready += 1;
        }
    }
    assert!(
        ready < 3,
        "budget=100 must not cumulatively release 92+93+94=279, ready={ready}"
    );
}

// ---- #9 失效动作清除，撤单仍可调度 ----
#[test]
fn r9_invalid_actions_do_not_block_cancel_forever() {
    let dir = TestDir::new("r9");
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    coord.submit(book_input("ev-book", 1_000)).unwrap();
    coord
        .submit(InputEvent::Control {
            event_id: EventId::new("ev-stop"),
            strategy: strategy(),
            command: ControlCommand::Stop,
        })
        .unwrap();
    let mut saw_cancel = false;
    for _ in 0..12 {
        if let DispatchOutcome::Ready(item) = coord.dispatch_next()
            && matches!(item.action, ExternalAction::CancelOrder { .. })
        {
            saw_cancel = true;
            break;
        }
    }
    assert!(
        saw_cancel,
        "cancel must be reachable after invalid buys are dropped"
    );
}

// ---- #10 人工取消后原买单不再 Ready ----
#[test]
fn r10_manually_invalidated_intent_is_not_resent() {
    let dir = TestDir::new("r10");
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    coord.submit(book_input("ev-book", 1_000)).unwrap();
    coord
        .submit(InputEvent::ManualCancel {
            event_id: EventId::new("ev-manual"),
            strategy: strategy(),
            grid_id: GridId::new("920"),
            has_asset: false,
            all_buys_canceled: false,
        })
        .unwrap();
    assert!(
        !coord.state().strategies[&strategy()]
            .runtime
            .manual_invalidated
            .is_empty()
    );
    assert!(!matches!(coord.dispatch_next(), DispatchOutcome::Ready(_)));
}

// ---- #11 无已验证盘口不得放行新买单 ----
#[test]
fn r11_missing_verified_book_blocks_new_buy() {
    let dir = TestDir::new("r11");
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    assert!(
        coord.state().strategies[&strategy()]
            .runtime
            .book_at_ms
            .is_none()
    );
    assert_eq!(
        coord.dispatch_next(),
        DispatchOutcome::Blocked(grid_core::model::state::WaitReason::FreshBook)
    );
}

// ---- #13 Stopping 重启有继续停止核实的路径 ----
#[test]
fn r13_stopping_restart_completes_stop_verification() {
    let dir = TestDir::new("r13");
    {
        let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
        coord
            .submit(InputEvent::Control {
                event_id: EventId::new("ev-stop"),
                strategy: strategy(),
                command: ControlCommand::Stop,
            })
            .unwrap();
        assert_eq!(
            coord.state().strategies[&strategy()].lifecycle,
            Lifecycle::Stopping
        );
    }
    let (mut coord, _) = Coordinator::open(cfg(&dir, "100000")).unwrap();
    let adapter = MockAdapter::new();
    adapter.push_subscription(Ok(stream(0)));
    push_canceled_queries(&adapter);
    adapter.push_balances(Ok(balances()));
    let runner = TaskRunner::new(64).unwrap();
    let outcome = grid_runtime::recover_known_orders(
        &runner,
        &adapter,
        &mut coord,
        &strategy(),
        &instrument(),
        1_000,
    )
    .unwrap();
    assert!(
        outcome.released,
        "Stopping must have a verification path: {:?}",
        outcome.blocked_reason
    );
    assert_eq!(
        coord.state().strategies[&strategy()].lifecycle,
        Lifecycle::Stopped
    );
}

// ---- #1/#12 之外的工具：保留 encode_line 引用以覆盖记录校验 ----
#[test]
fn r0_journal_record_encoding_is_stable() {
    let record = JournalRecord::new(1, "b-1", 10, r#"{"events":[]}"#);
    let line = encode_line(&record).unwrap();
    assert!(line.contains("checksum_sha256"));
    let decoded = grid_store::decode_line(&line).unwrap();
    assert_eq!(decoded, record);
    let _ = StatusObservation {
        key: order_key("x"),
        status: OrderStatus::Open,
        cumulative_qty: None,
        action_key: action_key(ActionKind::Query),
    };
    let _ = order_key("y");
}
