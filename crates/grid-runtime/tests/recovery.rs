//! Task 4 行为测试：工作任务映射、模拟 Adapter、已知订单恢复与生命周期门控。

mod support;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use exchange_api::{
    AdapterEvent, AdapterEventStream, BalanceSnapshot, CancelObservation, Capabilities,
    ExchangeAdapter, OrderSnapshot, QueryObservation, SubmitObservation,
};
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{
    ActionKey, ActionKind, ActionOutcome, BuyPoint, ControlCommand, EnvironmentChange, EventId,
    ExternalAction, InputEvent, Observation,
};
use grid_core::model::ids::{
    AccountKey, GridId, InstrumentId, OrderKey, RoundId, RunId, StrategyId, TimestampMillis,
};
use grid_core::model::market::{InstrumentRules, MarketKind};
use grid_core::model::order::{OrderSide, StatusObservation};
use grid_core::model::state::{Lifecycle, OrderStatus};
use grid_runtime::{
    Coordinator, QueuedAction, RecoveryOutcome, RuntimeConfig, RuntimeError, TaskRunner,
    recover_known_orders,
};
use support::MockAdapter;

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("grid-rt-t4-{tag}-{pid}-{n}"));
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
        grid_id: GridId::new("g-920"),
        round_id: RoundId::new("r-0"),
        action,
    }
}

fn queued(action: ExternalAction) -> QueuedAction {
    QueuedAction {
        strategy: strategy(),
        action,
        prepared_at_ms: 1_000,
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

fn pending_input(id: &str, ms: u64) -> InputEvent {
    InputEvent::Environment {
        event_id: EventId::new(id),
        strategy: strategy(),
        change: EnvironmentChange::Time(TimestampMillis(ms)),
    }
}

fn balances() -> Vec<BalanceSnapshot> {
    vec![
        BalanceSnapshot {
            asset: "BTC".to_owned(),
            free: quote("1"),
            locked: quote("0"),
        },
        BalanceSnapshot {
            asset: "USDT".to_owned(),
            free: quote("1000"),
            locked: quote("0"),
        },
    ]
}

fn health_stream(n: usize) -> AdapterEventStream {
    let events = (0..n)
        .map(|_| AdapterEvent::Health { connected: true })
        .collect();
    AdapterEventStream::new(events)
}

// ---------- 工作任务映射 ----------

#[test]
fn submit_result_becomes_action_result_with_real_order_key() {
    let adapter = MockAdapter::new();
    let real = OrderKey::new(
        account(),
        instrument(),
        "buy-920",
        Some("exchange-42".to_owned()),
    );
    adapter.push_submit(Ok(SubmitObservation::Accepted { key: real.clone() }));
    let runner = TaskRunner::new(8).unwrap();
    let action = ExternalAction::PlaceMakerOrder {
        action_key: action_key(ActionKind::NewBuy),
        side: OrderSide::Buy,
        price: px("920"),
        qty: qty("0.1"),
        client_order_id: "buy-920".to_owned(),
        maker_only: true,
    };
    let events = runner
        .run_strict(
            &adapter,
            &account(),
            &instrument(),
            &[queued(action)],
            1_000,
        )
        .unwrap();
    assert_eq!(events.len(), 1);
    let InputEvent::Control {
        command: ControlCommand::ActionResult {
            outcome, order_key, ..
        },
        ..
    } = &events[0]
    else {
        panic!("expected ActionResult")
    };
    assert_eq!(*outcome, ActionOutcome::Confirmed);
    assert_eq!(order_key, &real);
}

#[test]
fn query_found_becomes_order_observation() {
    let adapter = MockAdapter::new();
    adapter.push_query(Ok(QueryObservation::Found(Box::new(OrderSnapshot {
        original_qty: "0.1".parse().unwrap(),
        side: grid_core::model::order::OrderSide::Buy,
        price: "920".parse().unwrap(),
        key: order_key("buy-920"),
        status: OrderStatus::Open,
        filled_qty: qty("0.1"),
        cumulative_quote: quote("92"),
    }))));
    let runner = TaskRunner::new(8).unwrap();
    let action = ExternalAction::QueryOrder {
        action_key: action_key(ActionKind::Query),
        key: order_key("buy-920"),
    };
    let events = runner
        .run_strict(
            &adapter,
            &account(),
            &instrument(),
            &[queued(action)],
            1_000,
        )
        .unwrap();
    let InputEvent::Observation {
        observation: Observation::Order(StatusObservation { cumulative_qty, .. }),
        ..
    } = &events[0]
    else {
        panic!("expected Order observation")
    };
    assert_eq!(*cumulative_qty, Some(qty("0.1")));
}

#[test]
fn query_not_found_stays_isolated_without_new_id() {
    let adapter = MockAdapter::new();
    adapter.push_query(Ok(QueryObservation::NotFound));
    let runner = TaskRunner::new(8).unwrap();
    let action = ExternalAction::QueryOrder {
        action_key: action_key(ActionKind::Query),
        key: order_key("buy-920"),
    };
    let events = runner
        .run_strict(
            &adapter,
            &account(),
            &instrument(),
            &[queued(action)],
            1_000,
        )
        .unwrap();
    assert!(matches!(
        &events[0],
        InputEvent::Control {
            command: ControlCommand::ActionResult {
                outcome: ActionOutcome::StillNotFound,
                ..
            },
            ..
        }
    ));
}

#[test]
fn cancel_result_marks_fees_incomplete() {
    let adapter = MockAdapter::new();
    adapter.push_cancel(Ok(CancelObservation::Canceled {
        key: order_key("buy-920"),
        final_filled_qty: qty("0"),
    }));
    let runner = TaskRunner::new(8).unwrap();
    let action = ExternalAction::CancelOrder {
        action_key: action_key(ActionKind::Cancel),
        key: order_key("buy-920"),
    };
    let events = runner
        .run_strict(
            &adapter,
            &account(),
            &instrument(),
            &[queued(action)],
            1_000,
        )
        .unwrap();
    assert!(matches!(
        &events[0],
        InputEvent::Observation {
            observation: Observation::CancelOutcome {
                terminal: true,
                fees_complete: false,
                ..
            },
            ..
        }
    ));
}

#[test]
fn adapter_error_is_surfaced_not_faked() {
    let adapter = MockAdapter::new(); // 队列为空
    let runner = TaskRunner::new(8).unwrap();
    let action = ExternalAction::QueryOrder {
        action_key: action_key(ActionKind::Query),
        key: order_key("buy-920"),
    };
    assert!(matches!(
        runner.run_strict(
            &adapter,
            &account(),
            &instrument(),
            &[queued(action)],
            1_000
        ),
        Err(RuntimeError::Adapter(_))
    ));
}

#[test]
fn exhausted_mock_queue_returns_unavailable() {
    let adapter = MockAdapter::new();
    let runner = TaskRunner::new(8).unwrap();
    let result = runner.resolve(adapter.query_order(&order_key("buy-920")));
    match result {
        Err(RuntimeError::Adapter(msg)) => assert!(msg.contains("Unavailable")),
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

#[test]
fn refresh_balance_becomes_environment_event() {
    let adapter = MockAdapter::new();
    adapter.push_balances(Ok(balances()));
    let runner = TaskRunner::new(8).unwrap();
    let action = ExternalAction::RefreshBalance {
        action_key: action_key(ActionKind::Query),
        account: account(),
    };
    let events = runner
        .run_strict(
            &adapter,
            &account(),
            &instrument(),
            &[queued(action)],
            1_000,
        )
        .unwrap();
    assert!(matches!(
        &events[0],
        InputEvent::Environment {
            change: EnvironmentChange::Balance,
            ..
        }
    ));
}

#[test]
fn task_queue_is_bounded() {
    let adapter = MockAdapter::new();
    let runner = TaskRunner::new(1).unwrap();
    let action = ExternalAction::RefreshBalance {
        action_key: action_key(ActionKind::Query),
        account: account(),
    };
    assert!(matches!(
        runner.run_strict(
            &adapter,
            &account(),
            &instrument(),
            &[queued(action.clone()), queued(action)],
            1_000
        ),
        Err(RuntimeError::QueueFull { capacity: 1 })
    ));
}

// ---------- 已知订单恢复 ----------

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

/// 三笔已知买单均已核实撤销。
fn push_canceled_queries(adapter: &MockAdapter) {
    for client in ["buy-920", "buy-930", "buy-940"] {
        adapter.push_query(Ok(canceled_for(client)));
    }
}

fn prime_recovery(adapter: &MockAdapter, query_count: usize, fill_count: usize) {
    adapter.push_subscription(Ok(health_stream(3)));
    let _ = (query_count, fill_count);
    push_canceled_queries(adapter);
    adapter.push_balances(Ok(balances()));
}

#[test]
fn recovery_queries_known_orders_and_releases_only_after_verification() {
    let dir = TestDir::new("recover-ok");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    assert_eq!(
        coord.state().strategies[&strategy()].lifecycle,
        Lifecycle::Running
    );

    let adapter = MockAdapter::new();
    prime_recovery(&adapter, 16, 16);
    let runner = TaskRunner::new(64).unwrap();
    let outcome: RecoveryOutcome = recover_known_orders(
        &runner,
        &adapter,
        &mut coord,
        &strategy(),
        &instrument(),
        1_000,
    )
    .unwrap();

    assert!(outcome.released);
    assert!(outcome.balances_verified);
    assert_eq!(outcome.buffered_events, 3);
    assert!(outcome.queried_orders > 0);
    assert_eq!(outcome.blocked_reason, None);
    assert_eq!(
        coord.state().strategies[&strategy()].lifecycle,
        Lifecycle::Running
    );
}

#[test]
fn recovery_does_not_release_when_known_order_query_fails() {
    let dir = TestDir::new("recover-query-fail");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    coord.submit(start_input()).unwrap().unwrap();

    let adapter = MockAdapter::new();
    adapter.push_subscription(Ok(health_stream(1)));
    // 查询队列为空 → 查询异常，不放行。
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
    assert!(!outcome.released);
    assert!(!outcome.balances_verified);
    assert!(outcome.blocked_reason.is_some());
    assert_eq!(
        coord.state().strategies[&strategy()].lifecycle,
        Lifecycle::Recovering,
        "no RecoverComplete may be emitted"
    );
}

#[test]
fn recovery_does_not_release_when_balance_unavailable() {
    let dir = TestDir::new("recover-balance-fail");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    let adapter = MockAdapter::new();
    adapter.push_subscription(Ok(health_stream(1)));
    push_canceled_queries(&adapter);
    // 余额队列为空。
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
    assert!(!outcome.released);
    assert!(outcome.blocked_reason.unwrap().contains("balance"));
}

#[test]
fn stopped_strategy_is_not_auto_recovered() {
    let dir = TestDir::new("recover-stopped");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    coord
        .submit(InputEvent::Control {
            event_id: EventId::new("ev-stop"),
            strategy: strategy(),
            command: ControlCommand::Stop,
        })
        .unwrap();
    coord
        .submit(InputEvent::Control {
            event_id: EventId::new("ev-stop-progress"),
            strategy: strategy(),
            command: ControlCommand::StopProgress {
                all_orders_terminal: true,
                no_unknown_requests: true,
            },
        })
        .unwrap();
    assert_eq!(
        coord.state().strategies[&strategy()].lifecycle,
        Lifecycle::Stopped
    );

    let adapter = MockAdapter::new();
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
    assert!(!outcome.released);
    assert_eq!(
        outcome.buffered_events, 0,
        "no adapter calls for stopped strategy"
    );
    assert_eq!(
        coord.state().strategies[&strategy()].lifecycle,
        Lifecycle::Stopped
    );
}

#[test]
fn incomplete_fill_page_blocks_release() {
    let dir = TestDir::new("recover-incomplete-fills");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    let adapter = MockAdapter::new();
    adapter.push_subscription(Ok(health_stream(1)));
    // 首笔买单已全部成交：必须查询成交明细与费用。
    adapter.push_query(Ok(QueryObservation::Found(Box::new(OrderSnapshot {
        original_qty: "0.1".parse().unwrap(),
        side: grid_core::model::order::OrderSide::Buy,
        price: "920".parse().unwrap(),
        key: order_key("buy-920"),
        status: OrderStatus::Filled,
        filled_qty: qty("0.1"),
        cumulative_quote: quote("92"),
    }))));
    for client in ["buy-930", "buy-940"] {
        adapter.push_query(Ok(canceled_for(client)));
    }
    adapter.push_fills(Ok(exchange_api::FillPage {
        fills: Vec::new(),
        next_cursor: Some("next".to_owned()),
        complete: false,
    }));
    adapter.push_balances(Ok(balances()));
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
    assert!(!outcome.released);
    assert!(outcome.blocked_reason.unwrap().contains("fill"));
}

#[test]
fn restart_queries_unresolved_planned_actions_by_original_client_id() {
    // 崩溃前已提交计划下单动作但未发送；恢复必须按稳定客户端 ID 查询原请求，
    // 而不是把 PlaceMakerOrder 直接重发。查询队列为空时恢复必须不放行。
    let dir = TestDir::new("unresolved-query");
    {
        let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
        coord.submit(start_input()).unwrap().unwrap();
    }
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    assert_eq!(coord.recovered_unresolved().len(), 3);

    let adapter = MockAdapter::new();
    adapter.push_subscription(Ok(health_stream(0)));
    adapter.push_balances(Ok(balances()));
    // 故意不提供 query_order 响应：若实现重发下单或跳过查询，会误判恢复完成。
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
    assert!(!outcome.released);
    assert!(outcome.blocked_reason.unwrap().contains("query"));
}

#[test]
fn recovery_refuses_to_release_with_pending_queued_inputs() {
    let dir = TestDir::new("recover-pending");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    coord.submit(start_input()).unwrap().unwrap();
    // 恢复前仍有未处理输入：submit 会处理队首，导致 ManualRecover/RecoverComplete
    // 错位，恢复可能虚假声称已放行但生命周期仍停在 Recovering。
    coord.enqueue(pending_input("ev-pending", 1_100)).unwrap();
    assert_eq!(coord.event_queue_len(), 1);

    let adapter = MockAdapter::new();
    prime_recovery(&adapter, 16, 16);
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
    assert!(
        !outcome.released,
        "must not claim release with pending inputs"
    );
    assert!(outcome.blocked_reason.unwrap().contains("queue"));
    assert_eq!(
        coord.state().strategies[&strategy()].lifecycle,
        Lifecycle::Running,
        "no partial Recovering transition"
    );
}

#[test]
fn time_is_injected_never_wall_clock() {
    let dir = TestDir::new("clock");
    let (mut coord, _) = Coordinator::open(config(&dir)).unwrap();
    assert_eq!(coord.clock().now(), TimestampMillis(1_000));
    coord.clock_mut().advance(2_500);
    assert_eq!(coord.clock().now(), TimestampMillis(3_500));
    coord.clock_mut().set(9_000);
    assert_eq!(coord.clock().now(), TimestampMillis(9_000));
}

#[test]
fn config_has_no_production_endpoint_field() {
    // 阶段 2 运行参数不含任何网络端点/凭证字段；模拟 Adapter 纯内存、默认不连生产。
    let dir = TestDir::new("cfg-shape");
    let cfg = config(&dir);
    let rendered = format!("{cfg:?}");
    assert!(!rendered.contains("http"));
    assert!(!rendered.contains("api_key"));
    assert!(!rendered.contains("secret"));
    assert!(!rendered.contains("endpoint"));
    assert_eq!(MockAdapter::new().capabilities(), Capabilities::all());
}
