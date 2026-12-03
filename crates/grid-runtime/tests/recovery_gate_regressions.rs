//! 第二轮 13 项缺陷的正式回归测试（独立探针逐项确认后固化）。
//!
//! 覆盖：卖单过闸门、未卖出成本计入预算、候选预占只计一次、过期动作重新核验、
//! 缓冲成交先进入恢复态、卖出成交推进结算、有效旧卖单保留、Stopping 重建撤单、
//! 多策略恢复隔离与账户屏障、从未发出的意图核实后重新调度。
use std::collections::BTreeMap;
use std::future::ready;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use exchange_api::{
    AdapterError, AdapterEvent, AdapterEventStream, AdapterFuture, BalanceSnapshot,
    CancelObservation, Capabilities, ExchangeAdapter, FillPage, FillRecord, OrderDraft,
    OrderFillQuery, OrderSnapshot, PreparedOrder, QueryObservation, SubmitObservation,
    SubscriptionRequest, ValidationResult,
};
use grid_core::fees::{ActualFee, FeeAsset, FeeEstimate};
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::event::{
    ActionKey, ActionKind, ActionOutcome, BuyPoint, ControlCommand, EnvironmentChange, EventId,
    ExternalAction, InputEvent, Observation,
};
use grid_core::model::ids::{
    AccountKey, FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, SliceId, StrategyId,
    TimestampMillis,
};
use grid_core::model::market::{BookSnapshot, InstrumentRules, MarketKind};
use grid_core::model::order::{FillObservation, OrderSide, StatusObservation};
use grid_core::model::state::{Lifecycle, OrderStatus};
use grid_runtime::{
    Coordinator, DispatchOutcome, QueuedAction, RuntimeConfig, TaskRunner, recover_known_orders,
};
use rust_decimal::Decimal;

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("reg2-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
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
fn btc() -> InstrumentId {
    InstrumentId::new("BTC", "USDT", MarketKind::Spot)
}
fn eth() -> InstrumentId {
    InstrumentId::new("ETH", "USDT", MarketKind::Spot)
}
fn sid() -> StrategyId {
    StrategyId::new("btc-grid")
}
fn eth_sid() -> StrategyId {
    StrategyId::new("eth-grid")
}

fn cfg(dir: &TestDir, budget: &str) -> RuntimeConfig {
    RuntimeConfig {
        data_dir: dir.0.clone(),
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

const THREE: &[(&str, &str)] = &[("920", "buy-920"), ("930", "buy-930"), ("940", "buy-940")];
const HIGH_FIRST: &[(&str, &str)] = &[("940", "buy-940"), ("930", "buy-930"), ("920", "buy-920")];

fn start_on(
    s: &StrategyId,
    instr: InstrumentId,
    ev: &str,
    run: &str,
    points: &[(&str, &str)],
) -> InputEvent {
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
        event_id: EventId::new(ev),
        strategy: s.clone(),
        run_id: RunId::new(run),
        instrument: instr,
        prices: vec![px("920"), px("930"), px("940")],
        initial_buy_levels: points.len() as u32,
        buy_points: points
            .iter()
            .map(|(p, c)| BuyPoint {
                price: px(p),
                qty: qty("0.1"),
                client_order_id: c.to_string(),
            })
            .collect(),
    }
}

fn book_on(s: &StrategyId, instr: InstrumentId, id: &str, ms: u64) -> InputEvent {
    InputEvent::Environment {
        event_id: EventId::new(id),
        strategy: s.clone(),
        change: EnvironmentChange::Book(BookSnapshot {
            instrument: instr,
            best_bid: px("919"),
            best_ask: px("921"),
            received_at: TimestampMillis(ms),
        }),
    }
}

fn control(s: &StrategyId, id: &str, command: ControlCommand) -> InputEvent {
    InputEvent::Control {
        event_id: EventId::new(id),
        strategy: s.clone(),
        command,
    }
}

fn observed_key(instr: InstrumentId, cid: &str) -> OrderKey {
    OrderKey::new(account(), instr, cid, Some(format!("ex-{cid}")))
}

fn order_status(
    s: &StrategyId,
    instr: InstrumentId,
    id: &str,
    cid: &str,
    status: OrderStatus,
) -> InputEvent {
    InputEvent::Observation {
        event_id: EventId::new(id),
        strategy: s.clone(),
        observation: Observation::Order(StatusObservation {
            key: observed_key(instr, cid),
            status,
            cumulative_qty: Some(qty("0.1")),
            action_key: ActionKey {
                run_id: RunId::new("run-1"),
                grid_id: GridId::new("g-obs"),
                round_id: RoundId::new("r-0"),
                action: ActionKind::Query,
            },
        }),
    }
}

fn fill_input(
    s: &StrategyId,
    instr: InstrumentId,
    id: &str,
    cid: &str,
    notional: &str,
) -> InputEvent {
    InputEvent::Observation {
        event_id: EventId::new(id),
        strategy: s.clone(),
        observation: Observation::Fill(FillObservation {
            fill_key: FillKey::new(account(), instr, cid, format!("fx-{id}")),
            qty: qty("0.1"),
            quote: quote(notional),
            fee: Some(grid_core::fees::ActualFee {
                asset: grid_core::fees::FeeAsset::Quote,
                amount: rust_decimal::Decimal::new(1, 1),
                valuation: None,
                recovered: true,
            }),
        }),
    }
}

fn fee() -> Option<ActualFee> {
    Some(ActualFee {
        asset: FeeAsset::Quote,
        amount: Decimal::new(1, 1),
        valuation: None,
        recovered: true,
    })
}

struct KeyState {
    statuses: BTreeMap<String, OrderStatus>,
    fills: BTreeMap<String, Vec<FillRecord>>,
    stream: Option<AdapterEventStream>,
    queried: Vec<String>,
    /// 撤单后订单变为撤销；置为 false 时撤单结果未知且订单仍然活动。
    cancel_works: bool,
    /// 置位后所有查单回执都带这个客户端 ID（模拟错配回执）。
    fixed_query_key: Option<String>,
}

/// 按客户端订单 ID 决定查询结果的确定性 Adapter；记录查询与撤单调用。
struct KeyAdapter {
    state: Mutex<KeyState>,
    cancels: AtomicUsize,
}

impl KeyAdapter {
    fn new() -> Self {
        Self {
            state: Mutex::new(KeyState {
                statuses: BTreeMap::new(),
                fills: BTreeMap::new(),
                stream: None,
                queried: Vec::new(),
                cancel_works: true,
                fixed_query_key: None,
            }),
            cancels: AtomicUsize::new(0),
        }
    }
    fn status(&self, cid: &str, s: OrderStatus) -> &Self {
        self.state
            .lock()
            .unwrap()
            .statuses
            .insert(cid.to_owned(), s);
        self
    }
    fn fills(&self, cid: &str, instr: InstrumentId, notional: &str) -> &Self {
        self.state.lock().unwrap().fills.insert(
            cid.to_owned(),
            vec![FillRecord {
                fill_key: FillKey::new(account(), instr, cid, format!("fx-{cid}")),
                qty: qty("0.1"),
                quote: quote(notional),
                fee: fee(),
                at: TimestampMillis(1_000),
            }],
        );
        self
    }
    fn stream(&self, events: Vec<AdapterEvent>) -> &Self {
        self.state.lock().unwrap().stream = Some(AdapterEventStream::new(events));
        self
    }
    fn reply_with_key(&self, cid: &str) -> &Self {
        self.state.lock().unwrap().fixed_query_key = Some(cid.to_owned());
        self
    }
    fn cancel_fails(&self) -> &Self {
        self.state.lock().unwrap().cancel_works = false;
        self
    }
    fn queried(&self) -> Vec<String> {
        self.state.lock().unwrap().queried.clone()
    }
    fn cancel_calls(&self) -> usize {
        self.cancels.load(Ordering::Relaxed)
    }
}

impl ExchangeAdapter for KeyAdapter {
    fn capabilities(&self) -> Capabilities {
        Capabilities::all()
    }
    fn instrument_rules<'a>(&'a self, _i: &'a InstrumentId) -> AdapterFuture<'a, InstrumentRules> {
        Box::pin(ready(Err(AdapterError::Unavailable("n/a".to_owned()))))
    }
    fn best_book<'a>(&'a self, _i: &'a InstrumentId) -> AdapterFuture<'a, BookSnapshot> {
        Box::pin(ready(Err(AdapterError::Unavailable("n/a".to_owned()))))
    }
    fn balances(&self) -> AdapterFuture<'_, Vec<BalanceSnapshot>> {
        Box::pin(ready(Ok(vec![BalanceSnapshot {
            asset: "USDT".to_owned(),
            free: quote("1000"),
            locked: quote("0"),
        }])))
    }
    fn estimate_fees<'a>(&'a self, _o: &'a OrderDraft) -> AdapterFuture<'a, FeeEstimate> {
        Box::pin(ready(Err(AdapterError::Unavailable("n/a".to_owned()))))
    }
    fn validate_order<'a>(&'a self, _o: &'a OrderDraft) -> AdapterFuture<'a, ValidationResult> {
        Box::pin(ready(Err(AdapterError::Unavailable("n/a".to_owned()))))
    }
    fn place_maker<'a>(&'a self, r: &'a PreparedOrder) -> AdapterFuture<'a, SubmitObservation> {
        Box::pin(ready(Ok(SubmitObservation::Accepted {
            key: OrderKey::new(
                account(),
                r.draft.instrument.clone(),
                r.client_order_id.clone(),
                Some(format!("ex-{}", r.client_order_id)),
            ),
        })))
    }
    fn open_orders<'a>(
        &'a self,
        _instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, Vec<exchange_api::OrderSnapshot>> {
        Box::pin(async { Err(AdapterError::Unsupported) })
    }

    fn query_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, QueryObservation> {
        let mut st = self.state.lock().unwrap();
        st.queried.push(key.client_order_id.clone());
        let fixed = st.fixed_query_key.clone();
        let found = st
            .statuses
            .get(&key.client_order_id)
            .map(|s| OrderSnapshot {
                original_qty: "0.1".parse().unwrap(),
                side: grid_core::model::order::OrderSide::Buy,
                price: "920".parse().unwrap(),
                key: match &fixed {
                    Some(cid) => OrderKey::new(account(), key.instrument.clone(), cid, None),
                    None => key.clone(),
                },
                status: *s,
                filled_qty: if *s == OrderStatus::Filled {
                    qty("0.1")
                } else {
                    qty("0")
                },
                cumulative_quote: quote("0"),
            });
        Box::pin(ready(Ok(match found {
            Some(snap) => QueryObservation::Found(Box::new(snap)),
            None => QueryObservation::NotFound,
        })))
    }
    fn cancel_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, CancelObservation> {
        self.cancels.fetch_add(1, Ordering::Relaxed);
        let mut st = self.state.lock().unwrap();
        if st.cancel_works {
            st.statuses
                .insert(key.client_order_id.clone(), OrderStatus::Canceled);
            Box::pin(ready(Ok(CancelObservation::Canceled {
                key: key.clone(),
                final_filled_qty: qty("0"),
            })))
        } else {
            Box::pin(ready(Ok(CancelObservation::OutcomeUnknown)))
        }
    }
    fn order_fills<'a>(&'a self, q: &'a OrderFillQuery) -> AdapterFuture<'a, FillPage> {
        let fills = self
            .state
            .lock()
            .unwrap()
            .fills
            .get(&q.key.client_order_id)
            .cloned()
            .unwrap_or_default();
        Box::pin(ready(Ok(FillPage {
            fills,
            next_cursor: None,
            complete: true,
        })))
    }
    fn subscribe(&self, _r: SubscriptionRequest) -> AdapterFuture<'_, AdapterEventStream> {
        let stream = self.state.lock().unwrap().stream.take();
        Box::pin(ready(stream.ok_or_else(|| {
            AdapterError::Unavailable("no stream configured".to_owned())
        })))
    }
}

fn healthy() -> Vec<AdapterEvent> {
    vec![AdapterEvent::Health { connected: true }]
}

/// 通过发送闸门执行队首动作并把回执并入核心；返回是否 Ready。
fn run_ready(
    coord: &mut Coordinator,
    runner: &TaskRunner,
    a: &KeyAdapter,
    instr: InstrumentId,
) -> bool {
    match coord.dispatch_next() {
        DispatchOutcome::Ready(item) => {
            let out = runner
                .run(a, &account(), &instr, &[*item], "place")
                .unwrap();
            assert!(out.failed.is_empty(), "adapter failure: {:?}", out.failed);
            for e in &out.events {
                coord.submit(e.clone()).unwrap();
            }
            true
        }
        other => {
            panic!("expected Ready, got {other:?}");
        }
    }
}

/// 启动并挂出前 `n` 笔买单。
fn boot(
    dir: &TestDir,
    budget: &str,
    points: &[(&str, &str)],
    n: usize,
) -> (Coordinator, TaskRunner) {
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(dir, budget)).unwrap();
    c.submit(start_on(&sid(), btc(), "s", "run-1", points))
        .unwrap();
    c.submit(book_on(&sid(), btc(), "b", 1_000)).unwrap();
    for _ in 0..n {
        run_ready(&mut c, &runner, &KeyAdapter::new(), btc());
    }
    (c, runner)
}

fn placed_cid(outcome: &DispatchOutcome) -> Option<(ActionKind, OrderSide, String)> {
    match outcome {
        DispatchOutcome::Ready(item) => match &item.action {
            ExternalAction::PlaceMakerOrder {
                action_key,
                side,
                client_order_id,
                ..
            } => Some((action_key.action, *side, client_order_id.clone())),
            _ => None,
        },
        _ => None,
    }
}

fn open_round(coord: &Coordinator, s: &StrategyId, g: &str) -> Option<String> {
    coord
        .state()
        .strategies
        .get(s)?
        .runtime
        .cells
        .get(&GridId::new(g))?
        .round
        .as_ref()
        .map(|r| {
            format!(
                "terminal={} fee_complete={} closed={} slices={}/{} attempts={} key={:?}",
                r.sell_terminal,
                r.fee_complete,
                r.closed,
                r.slices_settled,
                r.slices_total,
                r.sell_attempts.len(),
                r.sell_key.as_ref().map(|k| k.client_order_id.clone())
            )
        })
}

fn sell_key(coord: &Coordinator, g: &str) -> String {
    coord.state().strategies[&sid()].runtime.cells[&GridId::new(g)]
        .round
        .as_ref()
        .unwrap()
        .sell_key
        .as_ref()
        .unwrap()
        .client_order_id
        .clone()
}

/// 买单成交后的卖单绕过闸门直接挂出并确认（用于构造已挂出卖单的持久化状态）。
fn place_sell_direct(coord: &mut Coordinator, runner: &TaskRunner, g: &str, price: &str) {
    let cid = sell_key(coord, g);
    let action = ExternalAction::PlaceMakerOrder {
        action_key: ActionKey {
            run_id: RunId::new("run-1"),
            grid_id: GridId::new(g),
            round_id: RoundId::new("r-0"),
            action: ActionKind::SourceSell,
        },
        side: OrderSide::Sell,
        price: px(price),
        qty: qty("0.1"),
        client_order_id: cid,
        maker_only: true,
    };
    let out = runner
        .run(
            &KeyAdapter::new(),
            &account(),
            &btc(),
            &[QueuedAction {
                strategy: sid(),
                action,
                prepared_at_ms: 1_000,
            }],
            "sell",
        )
        .unwrap();
    assert!(out.failed.is_empty());
    for e in &out.events {
        coord.submit(e.clone()).unwrap();
    }
}

/// 停机前：一笔买单成交、卖单已挂出并确认。
fn persisted_with_open_sell(dir: &TestDir, runner: &TaskRunner) {
    let (mut c, _) = boot(dir, "1000", &THREE[..1], 1);
    c.submit(order_status(
        &sid(),
        btc(),
        "o920",
        "buy-920",
        OrderStatus::Filled,
    ))
    .unwrap();
    c.submit(fill_input(&sid(), btc(), "f920", "buy-920", "92"))
        .unwrap();
    // 清掉闸门后的动作，直接按状态里的卖单身份挂出。
    while !matches!(c.dispatch_next(), DispatchOutcome::Idle) {}
    place_sell_direct(&mut c, runner, "920", "93");
}

// ---- #1 合法卖单被发送闸门丢弃 ----
#[test]
fn q1_source_sell_passes_the_dispatch_gate() {
    let dir = TestDir::new("q1");
    let (mut c, runner) = boot(&dir, "1000", THREE, 3);
    c.submit(order_status(
        &sid(),
        btc(),
        "o920",
        "buy-920",
        OrderStatus::Filled,
    ))
    .unwrap();
    c.submit(fill_input(&sid(), btc(), "f920", "buy-920", "92"))
        .unwrap();
    let expected = sell_key(&c, "920");
    let mut sell = None;
    for _ in 0..4 {
        if let Some((kind, side, cid)) = placed_cid(&c.dispatch_next())
            && kind == ActionKind::SourceSell
        {
            sell = Some((side, cid));
        }
    }
    let (side, cid) = sell.expect("source sell must be dispatched, not dropped");
    assert_eq!(side, OrderSide::Sell);
    assert_eq!(cid, expected);
    assert!(
        open_round(&c, &sid(), "920")
            .unwrap()
            .contains("attempts=1"),
        "sell identity stays registered"
    );
    let _ = runner;
}

// ---- #1 追价替换单同样过闸门 ----
#[test]
fn q1_replace_sell_passes_the_dispatch_gate() {
    let dir = TestDir::new("q1b");
    let runner = TaskRunner::new(16).unwrap();
    let sell = {
        let (mut c, _) = boot(&dir, "1000", &THREE[..1], 1);
        c.submit(order_status(
            &sid(),
            btc(),
            "o920",
            "buy-920",
            OrderStatus::Filled,
        ))
        .unwrap();
        while !matches!(c.dispatch_next(), DispatchOutcome::Idle) {}
        // 首次挂价高于目标卖价，后续追价才有更低的合法候选。
        place_sell_direct(&mut c, &runner, "920", "950");
        let cid = sell_key(&c, "920");
        // 旧代次已终结、费用齐全：核心处于「可重新挂出新代次」状态。
        let mut state: serde_json::Value = serde_json::to_value(c.state()).unwrap();
        let ctx = &mut state["strategies"]["btc-grid"]["runtime"]["reprice"]["920"];
        ctx["state"] = serde_json::json!("ReadyToReplace");
        ctx["listed_price"] = serde_json::json!("950.00");
        grid_store::write_snapshot(
            &c.layout().account_dir,
            &grid_store::Snapshot::new(c.last_seq().unwrap(), state.to_string()),
        )
        .unwrap();
        cid
    };
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let a = KeyAdapter::new();
    let a = a.status(&sell, OrderStatus::Canceled).stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    // 新盘口触发核心挂出新代次（ReplaceSell）。
    c.clock_mut().set(2_000);
    c.submit(book_on(&sid(), btc(), "b2", 2_000)).unwrap();
    let mut replace = None;
    for _ in 0..6 {
        let out = c.dispatch_next();
        if let Some((kind, side, cid)) = placed_cid(&out)
            && kind == ActionKind::ReplaceSell
        {
            replace = Some((side, cid));
        }
        if let DispatchOutcome::Idle = out {
            break;
        }
    }
    let (side, cid) = replace.expect("replace sell must be dispatched, not dropped");
    assert_eq!(side, OrderSide::Sell);
    assert_eq!(cid, sell_key(&c, "920"));
    assert_ne!(cid, sell, "replacement is a new generation");
}

// ---- #2 成交后未闭环成本仍占预算 / #8 候选预占只计一次 ----
#[test]
fn q2_unsold_round_cost_counts_against_budget() {
    // 预算 200：940(94)、930(93) 买入后均未卖出，合计 187 已被占用。
    let dir = TestDir::new("q2");
    let (mut c, _) = boot(&dir, "200", &HIGH_FIRST[..2], 2);
    for (g, notional) in [("940", "94"), ("930", "93")] {
        let cid = format!("buy-{g}");
        c.submit(order_status(
            &sid(),
            btc(),
            &format!("o{g}"),
            &cid,
            OrderStatus::Filled,
        ))
        .unwrap();
        c.submit(fill_input(&sid(), btc(), &format!("f{g}"), &cid, notional))
            .unwrap();
    }
    // 成交触发最低数量维护：为空闲的 920 格补买 92。
    let mut new_buy = None;
    for _ in 0..8 {
        match c.dispatch_next() {
            DispatchOutcome::Ready(item) => {
                if let ExternalAction::PlaceMakerOrder {
                    action_key,
                    side: OrderSide::Buy,
                    client_order_id,
                    ..
                } = &item.action
                    && action_key.action == ActionKind::NewBuy
                {
                    panic!("unsold 187 + 92 = 279 exceeds budget 200: {client_order_id}");
                }
            }
            DispatchOutcome::Blocked(reason) => {
                if reason == grid_core::model::state::WaitReason::Funds {
                    new_buy = Some(reason);
                }
            }
            DispatchOutcome::Idle => break,
        }
    }
    let reason = new_buy.expect("the 920 replenish must wait for funds");
    assert_eq!(reason, grid_core::model::state::WaitReason::Funds);
}

#[test]
fn q8_candidate_reservation_is_counted_once() {
    // 修复前：预算 100 单笔 92 也被拒（92 被计两次）；预算 280 三笔共 279 全部被拒。
    let (c, _) = boot(&TestDir::new("q8a"), "100", &THREE[..1], 1);
    drop(c);
    let (c, _) = boot(&TestDir::new("q8b"), "280", THREE, 3);
    drop(c);
}

// ---- #11 等待超过盘口有效期的动作被新盘口唤醒 ----
#[test]
fn q11_stale_action_is_revalidated_by_fresh_book() {
    let dir = TestDir::new("q11");
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    c.submit(start_on(&sid(), btc(), "s", "run-1", &THREE[..1]))
        .unwrap();
    assert!(matches!(
        c.dispatch_next(),
        DispatchOutcome::Blocked(grid_core::model::state::WaitReason::FreshBook)
    ));
    c.clock_mut().set(7_000);
    c.submit(book_on(&sid(), btc(), "b7", 7_000)).unwrap();
    c.retry_waiting();
    let (kind, _, cid) = placed_cid(&c.dispatch_next()).expect("must be re-armed");
    assert_eq!(kind, ActionKind::NewBuy);
    assert_eq!(cid, "buy-920");
    let _ = runner;
}

// ---- #6 缓冲成交在恢复态内归并，不产生恢复死锁 ----
#[test]
fn q6_buffered_fill_is_merged_inside_recovering() {
    let dir = TestDir::new("q6");
    {
        let (c, _) = boot(&dir, "1000", &THREE[..1], 1);
        drop(c);
    }
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let a = KeyAdapter::new();
    let a = a
        .status("buy-920", OrderStatus::Filled)
        .fills("buy-920", btc(), "92")
        .stream(vec![
            AdapterEvent::Health { connected: true },
            AdapterEvent::Order(OrderSnapshot {
                original_qty: "0.1".parse().unwrap(),
                side: grid_core::model::order::OrderSide::Buy,
                price: "920".parse().unwrap(),
                key: observed_key(btc(), "buy-920"),
                status: OrderStatus::Filled,
                filled_qty: qty("0.1"),
                cumulative_quote: quote("92"),
            }),
        ]);
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    assert!(
        !a.queried().iter().any(|q| q.starts_with("sell")),
        "never queries an unsent sell: {:?}",
        a.queried()
    );
    assert_eq!(c.state().strategies[&sid()].lifecycle, Lifecycle::Running);
    // 缺失的闭环动作在恢复完成后补齐，且能通过发送闸门。
    let mut restored = None;
    for _ in 0..4 {
        let out = c.dispatch_next();
        if let Some((kind, side, cid)) = placed_cid(&out)
            && kind == ActionKind::SourceSell
        {
            restored = Some((side, cid));
        }
        if let DispatchOutcome::Idle = out {
            break;
        }
    }
    let (side, cid) = restored.expect("restored sell must pass the gate");
    assert_eq!(side, OrderSide::Sell);
    assert_eq!(cid, sell_key(&c, "920"));
}

// ---- #7 完整卖出成交与费用推进结算，闭环后才报告完成 ----
#[test]
fn q7_sell_fill_with_fee_settles_the_round() {
    let dir = TestDir::new("q7");
    let runner = TaskRunner::new(16).unwrap();
    persisted_with_open_sell(&dir, &runner);
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let sell = sell_key(&c, "920");
    let a = KeyAdapter::new();
    let a = a.status("buy-920", OrderStatus::Filled);
    a.status(&sell, OrderStatus::Filled);
    a.fills("buy-920", btc(), "92").fills(&sell, btc(), "93");
    a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    assert_eq!(out.unresolved_requests, 0);
    let rt = &c.state().strategies[&sid()].runtime;
    let cell = &rt.cells[&GridId::new("920")];
    assert!(
        cell.round.as_ref().is_none_or(|r| r.closed),
        "fully sold + fee-complete round must close: {:?}",
        cell.round
    );
    assert_eq!(rt.archived_rounds.len(), 1);
    let slice = SliceId::new(format!("fx-{sell}"));
    let archived = &rt.archived_rounds[0].round;
    assert!(archived.sell_attempts[&sell].slices[&slice].fee_complete);
    assert!(archived.sell_attempts[&sell].slices[&slice].settled);
}

#[test]
fn q7_sell_fill_without_recovered_fee_blocks_release() {
    let dir = TestDir::new("q7b");
    let runner = TaskRunner::new(16).unwrap();
    persisted_with_open_sell(&dir, &runner);
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let sell = sell_key(&c, "920");
    let a = KeyAdapter::new();
    let a = a.status("buy-920", OrderStatus::Filled);
    a.status(&sell, OrderStatus::Filled);
    a.fills("buy-920", btc(), "92");
    a.state.lock().unwrap().fills.insert(
        sell.clone(),
        vec![FillRecord {
            fill_key: FillKey::new(account(), btc(), sell.clone(), "fx-raw"),
            qty: qty("0.1"),
            quote: quote("93"),
            fee: None,
            at: TimestampMillis(1_000),
        }],
    );
    a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(!out.released, "{out:?}");
    // 费用缺失改为「份额待结算」而非 Adapter 报错，仍必须阻止放行。
    assert!(out.unresolved_requests >= 1);
    assert_eq!(
        c.state().strategies[&sid()].lifecycle,
        Lifecycle::Recovering
    );
}

// ---- #9 有效旧卖单保留，不阻塞恢复 ----
#[test]
fn q9_open_sell_is_retained_and_recovery_completes() {
    let dir = TestDir::new("q9");
    let runner = TaskRunner::new(16).unwrap();
    persisted_with_open_sell(&dir, &runner);
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let sell = sell_key(&c, "920");
    let a = KeyAdapter::new();
    let a = a.status("buy-920", OrderStatus::Filled);
    a.status(&sell, OrderStatus::Open);
    a.fills("buy-920", btc(), "92");
    a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    assert_eq!(out.retained_orders, 1);
    assert_eq!(a.cancel_calls(), 0, "valid old sell is not cancelled");
    assert_eq!(c.state().strategies[&sid()].lifecycle, Lifecycle::Running);
    assert!(
        open_round(&c, &sid(), "920")
            .unwrap()
            .contains("terminal=false")
    );
}

// ---- 普通恢复撤销旧买单并确认竞态成交 ----
#[test]
fn q9b_normal_recovery_cancels_old_buys() {
    let dir = TestDir::new("q9b");
    {
        let (c, _) = boot(&dir, "1000", THREE, 3);
        drop(c);
    }
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let a = KeyAdapter::new();
    let a = &a;
    for cid in ["buy-920", "buy-930", "buy-940"] {
        a.status(cid, OrderStatus::Open);
    }
    a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    assert_eq!(out.cancelled_orders, 3);
    assert_eq!(a.cancel_calls(), 3);
    let rt = &c.state().strategies[&sid()].runtime;
    assert!(rt.cells.values().all(|cell| cell.buy.is_none()));
    assert_eq!(c.state().strategies[&sid()].lifecycle, Lifecycle::Running);
}

// ---- #10 Stopping 重启后继续撤单，确认终态后才停止完成 ----
#[test]
fn q10_stopping_restart_cancels_and_completes() {
    let dir = TestDir::new("q10");
    {
        let (mut c, _) = boot(&dir, "1000", THREE, 3);
        c.submit(control(&sid(), "stop", ControlCommand::Stop))
            .unwrap();
    }
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let a = KeyAdapter::new();
    let a = &a;
    for cid in ["buy-920", "buy-930", "buy-940"] {
        a.status(cid, OrderStatus::Open);
    }
    a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert_eq!(
        a.cancel_calls(),
        3,
        "persisted stop intent must rebuild cancels"
    );
    assert!(out.released, "{out:?}");
    assert_eq!(c.state().strategies[&sid()].lifecycle, Lifecycle::Stopped);
}

#[test]
fn q10_stopping_stays_stopping_while_orders_remain_open() {
    let dir = TestDir::new("q10b");
    {
        let (mut c, _) = boot(&dir, "1000", THREE, 3);
        c.submit(control(&sid(), "stop", ControlCommand::Stop))
            .unwrap();
    }
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let a = KeyAdapter::new();
    let a = &a;
    for cid in ["buy-920", "buy-930", "buy-940"] {
        a.status(cid, OrderStatus::Open);
    }
    a.cancel_fails();
    a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert_eq!(a.cancel_calls(), 3);
    assert!(!out.released);
    assert_eq!(out.unresolved_requests, 3);
    assert_eq!(c.state().strategies[&sid()].lifecycle, Lifecycle::Stopping);
}

// ---- #3 多策略恢复归属与账户屏障 ----
#[test]
fn q3_recovery_keeps_strategy_ownership_and_account_barrier() {
    let dir = TestDir::new("q3");
    let runner = TaskRunner::new(16).unwrap();
    {
        let (mut c, _) = boot(&dir, "1000", &THREE[..1], 1);
        c.submit(start_on(
            &eth_sid(),
            eth(),
            "se",
            "run-eth",
            &[("920", "eth-buy-1")],
        ))
        .unwrap();
        c.submit(book_on(&eth_sid(), eth(), "be", 1_000)).unwrap();
        run_ready(&mut c, &runner, &KeyAdapter::new(), eth());
    }
    let (mut c, report) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    assert!(c.recovery_barrier());
    assert_eq!(report.pending_recovery.len(), 2);

    let a = KeyAdapter::new();
    let a = a.status("buy-920", OrderStatus::Canceled);
    a.fills("eth-buy-1", eth(), "92");
    a.status("eth-buy-1", OrderStatus::Filled);
    a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(!out.released, "account barrier waits for every strategy");
    assert!(c.recovery_barrier());
    assert!(!a.queried().contains(&"eth-buy-1".to_owned()));
    let eth_rt = &c.state().strategies[&eth_sid()].runtime;
    assert!(
        eth_rt.cells.values().all(|cell| cell.round.is_none()),
        "ETH fill must not be merged into the BTC strategy"
    );

    a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &eth_sid(), &eth(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    assert!(!c.recovery_barrier());
    let eth_rt = &c.state().strategies[&eth_sid()].runtime;
    assert!(
        eth_rt
            .cells
            .get(&GridId::new("920"))
            .is_some_and(|cell| cell.round.is_some()),
        "ETH fill is merged when the ETH strategy is recovered"
    );
    assert_eq!(
        c.state().strategies[&eth_sid()].lifecycle,
        Lifecycle::Running
    );
}

// ---- 从未发出的意图：连续 NotFound 后按原 ID 重新调度；结果未知的保持隔离 ----
#[test]
fn q6b_never_sent_intents_are_redispatched_with_original_ids() {
    let dir = TestDir::new("q6b");
    {
        let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
        c.submit(start_on(&sid(), btc(), "s", "run-1", THREE))
            .unwrap();
        c.submit(book_on(&sid(), btc(), "b", 1_000)).unwrap();
    }
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let a = KeyAdapter::new();
    let a = a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    assert_eq!(out.redispatched, 3);
    // 每个从未确认的请求都核实了两次。
    assert_eq!(a.queried().len(), 6);
    let mut cids = Vec::new();
    for _ in 0..6 {
        let out = c.dispatch_next();
        if let Some((kind, _, cid)) = placed_cid(&out) {
            assert_eq!(kind, ActionKind::NewBuy);
            cids.push(cid);
        }
        if let DispatchOutcome::Idle = out {
            break;
        }
    }
    cids.sort();
    assert_eq!(cids, vec!["buy-920", "buy-930", "buy-940"]);
}

#[test]
fn q6c_sent_unknown_request_not_found_stays_isolated() {
    let dir = TestDir::new("q6c");
    {
        let (mut c, _) = boot(&dir, "200", &HIGH_FIRST[..2], 2);
        for (g, notional) in [("940", "94"), ("930", "93")] {
            let cid = format!("buy-{g}");
            c.submit(order_status(
                &sid(),
                btc(),
                &format!("o{g}"),
                &cid,
                OrderStatus::Filled,
            ))
            .unwrap();
            c.submit(fill_input(&sid(), btc(), &format!("f{g}"), &cid, notional))
                .unwrap();
        }
        // 成交触发的 920 补买已提交；请求已发出但结果未知。
        let (pending_key, pending_cid) = {
            let (key, pending) = c.state().strategies[&sid()]
                .runtime
                .pending_buys
                .iter()
                .next()
                .expect("replenish creates a pending buy");
            (key.clone(), pending.client_order_id.clone())
        };
        c.submit(InputEvent::Control {
            event_id: EventId::new("unknown"),
            strategy: sid(),
            command: ControlCommand::ActionResult {
                action_key: pending_key,
                outcome: ActionOutcome::SentUnknown,
                order_key: OrderKey::new(account(), btc(), pending_cid, None),
            },
        })
        .unwrap();
        let trust = c.state().strategies[&sid()]
            .runtime
            .pending_buys
            .values()
            .next()
            .map(|p| p.trust);
        assert_eq!(
            trust,
            Some(grid_core::model::state::PendingTrust::SentUnknown)
        );
    }
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(&dir, "200")).unwrap();
    let a = KeyAdapter::new();
    let a = a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(!out.released, "{out:?}");
    assert!(out.unresolved_requests >= 1);
    assert_eq!(
        c.state().strategies[&sid()].lifecycle,
        Lifecycle::Recovering
    );
    assert!(c.recovery_barrier());
    assert_eq!(out.redispatched, 0, "unknown requests are never resent");
}

// ---- 卖单意图已提交、发送前崩溃：核实从未发出后按原身份重新调度 ----
#[test]
fn q6d_emitted_but_unsent_sell_is_redispatched() {
    let dir = TestDir::new("q6d");
    {
        let (mut c, _) = boot(&dir, "1000", &THREE[..1], 1);
        c.submit(order_status(
            &sid(),
            btc(),
            "o920",
            "buy-920",
            OrderStatus::Filled,
        ))
        .unwrap();
        // 卖单动作已持久化并进入队列，但发送前停机。
        assert_eq!(
            sell_key(&c, "920"),
            "sell-5-run-1-920-1",
            "sell identity is committed before sending"
        );
    }
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let a = KeyAdapter::new();
    let a = a.stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    assert_eq!(out.redispatched, 1);
    let mut resent = None;
    for _ in 0..4 {
        let out = c.dispatch_next();
        if let Some((kind, side, cid)) = placed_cid(&out)
            && kind == ActionKind::SourceSell
        {
            resent = Some((side, cid));
        }
        if let DispatchOutcome::Idle = out {
            break;
        }
    }
    let (side, cid) = resent.expect("committed sell must be re-dispatched");
    assert_eq!(side, OrderSide::Sell);
    assert_eq!(cid, "sell-5-run-1-920-1", "original client id is reused");
}

// ---- 卖单确认挂出后启动追价计时 ----
fn book_at(
    s: &StrategyId,
    instr: InstrumentId,
    id: &str,
    ms: u64,
    bid: &str,
    ask: &str,
) -> InputEvent {
    InputEvent::Environment {
        event_id: EventId::new(id),
        strategy: s.clone(),
        change: EnvironmentChange::Book(BookSnapshot {
            instrument: instr,
            best_bid: px(bid),
            best_ask: px(ask),
            received_at: TimestampMillis(ms),
        }),
    }
}

fn reprice_ctx(c: &Coordinator) -> grid_core::model::order::RepriceContext {
    c.state().strategies[&sid()]
        .runtime
        .reprice
        .get(&GridId::new("920"))
        .cloned()
        .expect("sell context exists")
}

/// 买单在卖一 950 时成交，卖单挂出价高于目标卖价 930，后续才有更低的合法追价候选。
fn listed_sell(dir: &TestDir) -> (Coordinator, TaskRunner, String) {
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(dir, "1000")).unwrap();
    c.submit(start_on(&sid(), btc(), "s", "run-1", &THREE[..1]))
        .unwrap();
    c.submit(book_at(&sid(), btc(), "b", 1_000, "949", "950"))
        .unwrap();
    run_ready(&mut c, &runner, &KeyAdapter::new(), btc());
    c.submit(order_status(
        &sid(),
        btc(),
        "o920",
        "buy-920",
        OrderStatus::Filled,
    ))
    .unwrap();
    let cid = sell_key(&c, "920");
    let mut sent = false;
    for _ in 0..4 {
        let out = c.dispatch_next();
        if let DispatchOutcome::Ready(item) = &out
            && matches!(item.action, ExternalAction::PlaceMakerOrder { .. })
        {
            let a = KeyAdapter::new();
            let out = runner
                .run(&a, &account(), &btc(), &[item.as_ref().clone()], "sell")
                .unwrap();
            assert!(out.failed.is_empty());
            for e in &out.events {
                c.submit(e.clone()).unwrap();
            }
            sent = true;
        }
        if let DispatchOutcome::Idle = out {
            break;
        }
    }
    assert!(sent, "source sell is sent");
    (c, runner, cid)
}

#[test]
fn s1_confirmed_sell_is_reported_listed_and_starts_reprice_timer() {
    let (c, _, _) = listed_sell(&TestDir::new("s1"));
    let ctx = reprice_ctx(&c);
    assert_eq!(ctx.state, grid_core::model::order::RepriceState::Idle);
    assert_eq!(ctx.listed_price, px("950"));
    assert_eq!(ctx.wait_ms, 60_000);
    assert_eq!(ctx.listed_at_ms, 1_000);
}

#[test]
fn s2_reprice_timer_cancels_stale_sell_after_wait_period() {
    let (mut c, _, old) = listed_sell(&TestDir::new("s2"));
    // 等待周期内不追价。
    c.clock_mut().set(30_000);
    c.submit(book_at(&sid(), btc(), "b2", 30_000, "920", "921"))
        .unwrap();
    c.submit(InputEvent::Environment {
        event_id: EventId::new("t1"),
        strategy: sid(),
        change: EnvironmentChange::Time(TimestampMillis(30_000)),
    })
    .unwrap();
    assert_eq!(
        reprice_ctx(&c).state,
        grid_core::model::order::RepriceState::Idle
    );

    // 超过等待周期且出现更低的合法候选：撤销旧卖单。
    c.clock_mut().set(61_001);
    c.submit(book_at(&sid(), btc(), "b3", 61_001, "920", "921"))
        .unwrap();
    let receipt = c
        .submit(InputEvent::Environment {
            event_id: EventId::new("t2"),
            strategy: sid(),
            change: EnvironmentChange::Time(TimestampMillis(61_001)),
        })
        .unwrap()
        .expect("timer tick commits");
    assert_eq!(
        reprice_ctx(&c).state,
        grid_core::model::order::RepriceState::CancelPrepared
    );
    let mut cancel = None;
    for _ in 0..4 {
        let out = c.dispatch_next();
        if let DispatchOutcome::Ready(item) = &out
            && let ExternalAction::CancelOrder { key, .. } = &item.action
        {
            cancel = Some(key.client_order_id.clone());
        }
        if let DispatchOutcome::Idle = out {
            break;
        }
    }
    let _ = &receipt;
    assert_eq!(cancel, Some(old), "stale sell is cancelled for repricing");
}

// ===== 第三轮回归 =====

// ---- #1 查询回执必须对应请求的订单身份 ----
#[test]
fn p1_mismatched_query_receipt_blocks_release() {
    let dir = TestDir::new("p1");
    {
        let (c, _) = boot(&dir, "1000", THREE, 3);
        drop(c);
    }
    let runner = TaskRunner::new(16).unwrap();
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let a = KeyAdapter::new();
    for cid in ["buy-920", "buy-930", "buy-940"] {
        a.status(cid, OrderStatus::Canceled);
    }
    let a = a.reply_with_key("buy-920").stream(healthy());
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(!out.released, "{out:?}");
    assert!(
        out.blocked_reason
            .as_deref()
            .is_some_and(|r| r.contains("query calls failed")),
        "mismatched or missing receipts count as failed verification"
    );
    assert_eq!(
        c.state().strategies[&sid()].lifecycle,
        Lifecycle::Recovering
    );
    assert!(c.recovery_barrier());
    let open = c.state().strategies[&sid()]
        .runtime
        .cells
        .values()
        .filter(|cell| cell.buy.is_some())
        .count();
    assert!(
        open >= 2,
        "orders without a matching receipt stay untouched: {open}"
    );
}

// ---- #2 未完成费用与结算的卖出份额不释放预算 ----
#[test]
fn p2_unsettled_sell_slice_keeps_its_cost_occupied() {
    let dir = TestDir::new("p2");
    let (mut c, _) = boot(&dir, "200", &HIGH_FIRST[..2], 2);
    for (g, notional) in [("940", "94"), ("930", "93")] {
        let cid = format!("buy-{g}");
        c.submit(order_status(
            &sid(),
            btc(),
            &format!("o{g}"),
            &cid,
            OrderStatus::Filled,
        ))
        .unwrap();
        c.submit(fill_input(&sid(), btc(), &format!("f{g}"), &cid, notional))
            .unwrap();
    }
    // 940 的卖单已全部成交，但费用与结算事实尚未到达。
    c.submit(InputEvent::Observation {
        event_id: EventId::new("st940"),
        strategy: sid(),
        observation: Observation::SellTerminal {
            run_id: RunId::new("run-1"),
            grid_id: GridId::new("940"),
            round_id: RoundId::new("r-0"),
            order_key: OrderKey::new(account(), btc(), sell_key(&c, "940"), None),
            final_filled_qty: qty("0.1"),
            residual: qty("0"),
        },
    })
    .unwrap();
    let round = open_round(&c, &sid(), "940").unwrap();
    assert!(round.contains("fee_complete=false"), "{round}");
    // 真实占用 92 + 93 + 92 = 277 > 200：补买必须等待资金。
    for _ in 0..10 {
        let out = c.dispatch_next();
        if let Some((ActionKind::NewBuy, _, cid)) = placed_cid(&out) {
            panic!("unsettled sell must keep its cost occupied: {cid}");
        }
        if let DispatchOutcome::Idle = out {
            break;
        }
    }
}

// ---- #3 私有流卖单成交按归属生成费用与结算事实 ----
#[test]
fn p3_stream_sell_fill_is_settled_by_ownership() {
    let dir = TestDir::new("p3");
    let runner = TaskRunner::new(16).unwrap();
    persisted_with_open_sell(&dir, &runner);
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let sell = sell_key(&c, "920");
    let a = KeyAdapter::new();
    let a = a
        .status("buy-920", OrderStatus::Filled)
        .status(&sell, OrderStatus::Filled)
        .fills("buy-920", btc(), "92");
    // 卖单成交只来自私有流，成交明细查询返回空页。
    a.stream(vec![
        AdapterEvent::Health { connected: true },
        AdapterEvent::Fill(FillRecord {
            fill_key: FillKey::new(account(), btc(), sell.clone(), "fx-stream"),
            qty: qty("0.1"),
            quote: quote("93"),
            fee: fee(),
            at: TimestampMillis(1_000),
        }),
    ]);
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert!(out.released, "{out:?}");
    let rt = &c.state().strategies[&sid()].runtime;
    let archived = &rt.archived_rounds[0].round;
    let slice = &archived.sell_attempts[&sell].slices[&SliceId::new("fx-stream")];
    assert!(
        slice.fee_complete && slice.settled,
        "stream sell fill is settled"
    );
}

// ---- #4 私有流归属按完整订单身份匹配 ----
#[test]
fn p4_stream_events_with_foreign_identity_are_not_merged() {
    let dir = TestDir::new("p4");
    let runner = TaskRunner::new(16).unwrap();
    persisted_with_open_sell(&dir, &runner);
    let (mut c, _) = Coordinator::open(cfg(&dir, "1000")).unwrap();
    let sell = sell_key(&c, "920");
    let a = KeyAdapter::new();
    let a = a
        .status("buy-920", OrderStatus::Filled)
        .status(&sell, OrderStatus::Canceled)
        .fills("buy-920", btc(), "92");
    // 另一个交易对复用同一客户端 ID 的订单与成交。
    let foreign = OrderKey::new(account(), eth(), sell.clone(), Some("eth-ex".to_owned()));
    a.stream(vec![
        AdapterEvent::Health { connected: true },
        AdapterEvent::Order(OrderSnapshot {
            original_qty: "0.1".parse().unwrap(),
            side: grid_core::model::order::OrderSide::Sell,
            price: "920".parse().unwrap(),
            key: foreign.clone(),
            status: OrderStatus::PartiallyFilled,
            filled_qty: qty("0.1"),
            cumulative_quote: quote("0"),
        }),
        AdapterEvent::Fill(FillRecord {
            fill_key: FillKey::new(account(), eth(), sell.clone(), "fx-eth"),
            qty: qty("0.1"),
            quote: quote("93"),
            fee: fee(),
            at: TimestampMillis(1_000),
        }),
    ]);
    let out = recover_known_orders(&runner, a, &mut c, &sid(), &btc(), 1_000).unwrap();
    assert_eq!(out.stream_facts, 0, "foreign events are not merged");
    assert!(out.released, "{out:?}");
    let rt = &c.state().strategies[&sid()].runtime;
    let slices = rt
        .archived_rounds
        .iter()
        .map(|a| &a.round)
        .chain(rt.cells.values().filter_map(|c| c.round.as_ref()))
        .flat_map(|r| r.sell_attempts.values())
        .flat_map(|attempt| attempt.slices.keys())
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        !slices.contains(&SliceId::new("fx-eth")),
        "foreign fill never becomes a settlement slice: {slices:?}"
    );
}

// ---- #5 预算按策略独立维护（方案 A） ----
#[test]
fn p5_budget_is_enforced_per_strategy() {
    let dir = TestDir::new("p5");
    let (mut c, _) = boot(&dir, "100", &THREE[..1], 1);
    c.submit(start_on(
        &eth_sid(),
        eth(),
        "se",
        "run-eth",
        &[("920", "eth-buy-1")],
    ))
    .unwrap();
    c.submit(book_on(&eth_sid(), eth(), "be", 1_000)).unwrap();
    // BTC 已占用 92，不影响 ETH 使用自己的 100 上限。
    let DispatchOutcome::Ready(item) = c.dispatch_next() else {
        panic!("ETH first buy must be ready under its own budget");
    };
    assert!(matches!(
        &item.action,
        ExternalAction::PlaceMakerOrder {
            side: OrderSide::Buy,
            client_order_id,
            ..
        } if client_order_id == "eth-buy-1"
    ));
    // 同一策略内的累计上限由 q2/q8/r7 覆盖；这里只验证策略之间互不占用。
}
