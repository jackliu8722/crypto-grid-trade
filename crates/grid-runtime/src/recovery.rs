//! 已知订单恢复：进入恢复态 → 订阅并缓冲私有流 → 归并本策略事实 → 查询已知订单
//! → 撤销旧买单（停止中撤销全部活动订单）→ 成交、费用与结算事实 → 核实余额
//! → 逐项判定恢复目标 → 全部满足才放行。
//!
//! 不凭「已连接」放行：断线、未知请求、信息不完整都不放行。恢复事项始终携带
//! 所属策略身份，结果只归并回该策略；账户级恢复屏障要等全部策略完成才解除。
//! `Stopping` 只继续停止，订单全部终结且无未知请求后才进入 `Stopped`（技术设计 §8.4）。

use std::collections::{BTreeMap, BTreeSet};

use exchange_api::{AdapterEvent, ExchangeAdapter, SubscriptionRequest};
use grid_core::fees::FeeAsset;
use grid_core::model::amount::QuoteAmount;
use grid_core::model::event::{
    ActionKey, ActionKind, ActionOutcome, ControlCommand, EnvironmentChange, EventId,
    ExternalAction, InputEvent, Observation,
};
use grid_core::model::ids::{
    FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, SliceId, StrategyId,
};
use grid_core::model::order::{FillObservation, OrderSide, StatusObservation};
use grid_core::model::state::{AccountState, Lifecycle, OrderStatus, PendingTrust};
use rust_decimal::Decimal;

use crate::coordinator::{Coordinator, QueuedAction};
use crate::error::RuntimeError;
use crate::tasks::TaskRunner;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecoveryOutcome {
    pub buffered_events: usize,
    pub queried_orders: usize,
    pub observed_fills: usize,
    pub balances_verified: bool,
    pub released: bool,
    pub blocked_reason: Option<String>,
    /// 归并进核心的私有流事实数（去重后）。
    pub stream_facts: usize,
    /// 仍未核实/未知的请求数；放行前必须为 0。
    pub unresolved_requests: usize,
    /// 核实后继续保留的有效旧卖单数：不是未决事项。
    pub retained_orders: usize,
    /// 本次恢复实际发出的撤单数。
    pub cancelled_orders: usize,
    /// 核实为从未发出、恢复后按原客户端 ID 重新调度的意图数。
    pub redispatched: usize,
}

fn blocked(outcome: RecoveryOutcome, reason: impl Into<String>) -> RecoveryOutcome {
    RecoveryOutcome {
        blocked_reason: Some(reason.into()),
        ..outcome
    }
}

fn recovery_action_key() -> ActionKey {
    ActionKey {
        run_id: RunId::new("recovery"),
        grid_id: GridId::new("g-recovery"),
        round_id: RoundId::new("r-recovery"),
        action: ActionKind::Query,
    }
}

fn action_key(run: &RunId, grid: &GridId, round: &RoundId, action: ActionKind) -> ActionKey {
    ActionKey {
        run_id: run.clone(),
        grid_id: grid.clone(),
        round_id: round.clone(),
        action,
    }
}

/// 策略状态中可证明归属的已知订单：待买占位、活动买单、未闭环轮次中已登记
/// 发出身份的各代次卖单。轮次创建时预置的 `sell_key` 尚未发出（无代次记录），
/// 不是已知订单：恢复完成后由核心补齐，不查询、不重发。
#[derive(Clone, Debug, PartialEq, Eq)]
struct KnownOrder {
    key: OrderKey,
    side: OrderSide,
    grid_id: GridId,
    round_id: RoundId,
    /// 下单被接受且回执已落账（已有交易所订单 ID）。
    confirmed: bool,
    /// 结果未知的在途请求；只有待买占位会带此可信度。
    sent_unknown: bool,
}

impl KnownOrder {
    fn client_order_id(&self) -> String {
        self.key.client_order_id.clone()
    }

    /// 既未确认、也不是结果未知的在途请求：NotFound 可证明它从未发出。
    fn never_confirmed(&self) -> bool {
        !self.confirmed && !self.sent_unknown
    }
}

fn collect_known(
    state: &AccountState,
    strategy: &StrategyId,
) -> Result<Vec<KnownOrder>, RuntimeError> {
    let account = state.account.clone();
    let Some(s) = state.strategies.get(strategy) else {
        return Err(RuntimeError::Recovery(format!(
            "strategy state is missing for {strategy}"
        )));
    };
    let instrument = s.instrument.clone();
    let r0 = RoundId::new("r-0");
    let mut by_client: BTreeMap<String, KnownOrder> = BTreeMap::new();
    // 同一客户端 ID 保留信息更完整的一条（已确认优先）。
    let mut insert = |order: KnownOrder| {
        let cid = order.client_order_id();
        if by_client
            .get(&cid)
            .is_none_or(|existing| !existing.confirmed)
        {
            by_client.insert(cid, order);
        }
    };
    for pending in s.runtime.pending_buys.values() {
        insert(KnownOrder {
            key: OrderKey::new(
                account.clone(),
                instrument.clone(),
                pending.client_order_id.clone(),
                None,
            ),
            side: OrderSide::Buy,
            grid_id: pending.grid_id.clone(),
            round_id: r0.clone(),
            confirmed: false,
            sent_unknown: pending.trust == PendingTrust::SentUnknown,
        });
    }
    for cell in s.runtime.cells.values() {
        if let Some(buy) = &cell.buy {
            insert(KnownOrder {
                key: buy.key.clone(),
                side: OrderSide::Buy,
                grid_id: cell.grid_id.clone(),
                round_id: r0.clone(),
                confirmed: buy.key.exchange_order_id.is_some(),
                sent_unknown: false,
            });
        }
        if let Some(round) = &cell.round
            && !round.closed
        {
            for attempt in round.sell_attempts.values() {
                insert(KnownOrder {
                    key: attempt.order_key.clone(),
                    side: OrderSide::Sell,
                    grid_id: cell.grid_id.clone(),
                    round_id: round.round_id.clone(),
                    confirmed: attempt.order_key.exchange_order_id.is_some(),
                    sent_unknown: false,
                });
            }
        }
    }
    Ok(by_client.into_values().collect())
}

/// 订单是否属于本策略的已知订单：账户、交易对、客户端 ID 全部一致，
/// 双方都带交易所订单 ID 时还必须相同。
fn owned_by(known: &[KnownOrder], key: &OrderKey) -> bool {
    known
        .iter()
        .any(|order| order.key.matches(key) && key.matches(&order.key))
}

/// 一笔成交进入核心：成交事实本身；若属于本策略的卖单代次，同一份额紧接着
/// 记费用完成、再记结算完成，都带真实订单身份，不依赖后续查单。
fn fill_with_settlement(
    strategy: &StrategyId,
    run_id: &RunId,
    owners: &BTreeMap<String, (GridId, RoundId, OrderKey)>,
    fill: &FillObservation,
    event_id: &str,
) -> Vec<InputEvent> {
    let mut inputs = vec![InputEvent::Observation {
        event_id: EventId::new(event_id),
        strategy: strategy.clone(),
        observation: Observation::Fill(fill.clone()),
    }];
    let fill_key = OrderKey::new(
        fill.fill_key.account.clone(),
        fill.fill_key.instrument.clone(),
        fill.fill_key.client_order_id.clone(),
        None,
    );
    if let Some((grid_id, round_id, order_key)) = owners.get(&fill.fill_key.client_order_id)
        && order_key.matches(&fill_key)
    {
        let slice = SliceId::new(fill.fill_key.exchange_fill_id.clone());
        for (suffix, observation) in [
            (
                "fee",
                Observation::FeeCompleted {
                    run_id: run_id.clone(),
                    grid_id: grid_id.clone(),
                    round_id: round_id.clone(),
                    order_key: order_key.clone(),
                    slice_id: slice.clone(),
                    qty: fill.qty,
                },
            ),
            (
                "settle",
                Observation::SettlementCompleted {
                    run_id: run_id.clone(),
                    grid_id: grid_id.clone(),
                    round_id: round_id.clone(),
                    order_key: order_key.clone(),
                    slice_id: slice,
                    qty: fill.qty,
                },
            ),
        ] {
            inputs.push(InputEvent::Observation {
                event_id: EventId::new(format!("{event_id}-{suffix}")),
                strategy: strategy.clone(),
                observation,
            });
        }
    }
    inputs
}

/// 私有流事件映射为核心输入；只接收本策略可证明归属（完整订单身份）的订单与成交，
/// 其它策略或其它交易对的订单不归并到当前策略。卖单成交按归属生成费用与结算事实。
fn map_stream_events(
    strategy: &StrategyId,
    instrument: &InstrumentId,
    events: Vec<AdapterEvent>,
    tag: &str,
    known: &[KnownOrder],
    run_id: &RunId,
    owners: &BTreeMap<String, (GridId, RoundId, OrderKey)>,
) -> (Vec<InputEvent>, bool, Vec<String>) {
    let mut inputs = Vec::new();
    let mut healthy = true;
    let mut errors = Vec::new();
    let mut seen_fills: BTreeSet<String> = BTreeSet::new();
    let mut counter = 0u64;
    let mut next_id = || {
        let id = format!("{tag}-stream-{counter}");
        counter += 1;
        EventId::new(id)
    };

    for event in events {
        match event {
            AdapterEvent::Health { connected } => {
                if !connected {
                    healthy = false;
                }
            }
            AdapterEvent::Book(book) => {
                if book.instrument == *instrument {
                    inputs.push(InputEvent::Environment {
                        event_id: next_id(),
                        strategy: strategy.clone(),
                        change: EnvironmentChange::Book(book),
                    });
                }
            }
            AdapterEvent::Order(snapshot) => {
                if !owned_by(known, &snapshot.key) {
                    continue;
                }
                inputs.push(InputEvent::Observation {
                    event_id: next_id(),
                    strategy: strategy.clone(),
                    observation: Observation::Order(StatusObservation {
                        key: snapshot.key,
                        status: snapshot.status,
                        cumulative_qty: Some(snapshot.filled_qty),
                        action_key: recovery_action_key(),
                    }),
                });
            }
            AdapterEvent::Fill(record) => {
                let fill_key = OrderKey::new(
                    record.fill_key.account.clone(),
                    record.fill_key.instrument.clone(),
                    record.fill_key.client_order_id.clone(),
                    None,
                );
                if !owned_by(known, &fill_key) {
                    continue;
                }
                // 与查询结果按成交身份去重；费用未恢复如实记为未完成，不填零值。
                let identity = format!(
                    "{}-{}-{}",
                    record.fill_key.client_order_id,
                    record.fill_key.exchange_fill_id,
                    record.fill_key.instrument.base_asset
                );
                if !seen_fills.insert(identity) {
                    continue;
                }
                match record.fee {
                    Some(actual) if actual.recovered && actual.asset == FeeAsset::Quote => {
                        match QuoteAmount::new(actual.amount) {
                            Ok(fee) => {
                                let fill = FillObservation {
                                    fill_key: record.fill_key.clone(),
                                    qty: record.qty,
                                    quote: record.quote,
                                    fee,
                                };
                                inputs.extend(fill_with_settlement(
                                    strategy,
                                    run_id,
                                    owners,
                                    &fill,
                                    next_id().as_str(),
                                ));
                            }
                            Err(e) => errors.push(format!("invalid quote fee: {e:?}")),
                        }
                    }
                    _ => errors.push("stream fill fee not recovered in quote asset".to_owned()),
                }
            }
            AdapterEvent::Balance(_) => inputs.push(InputEvent::Environment {
                event_id: next_id(),
                strategy: strategy.clone(),
                change: EnvironmentChange::Balance,
            }),
        }
    }
    (inputs, healthy, errors)
}

/// 从完整账户状态重建全部已知订单的查询动作，覆盖 `pending_buys`、活动买单、
/// 未闭环轮次与撤改保留的旧卖单代次。
pub fn recovery_queries_from_state(
    state: &AccountState,
    strategy: &StrategyId,
    _instrument: &InstrumentId,
) -> Vec<ExternalAction> {
    collect_known(state, strategy)
        .unwrap_or_default()
        .into_iter()
        .map(|order| ExternalAction::QueryOrder {
            action_key: recovery_action_key(),
            key: order.key,
        })
        .collect()
}

fn submit_all(coord: &mut Coordinator, events: &[InputEvent]) -> Result<(), RuntimeError> {
    for event in events {
        coord.submit(event.clone())?;
    }
    Ok(())
}

fn queued(strategy: &StrategyId, action: ExternalAction, prepared_at_ms: u64) -> QueuedAction {
    QueuedAction {
        strategy: strategy.clone(),
        action,
        prepared_at_ms,
    }
}

/// 在当前线程上执行一批动作并返回全部已发生的外部事实与失败数；
/// 由调用方决定哪些事实进入核心、是否放行。
fn execute(
    runner: &TaskRunner,
    adapter: &dyn ExchangeAdapter,
    coord: &mut Coordinator,
    instrument: &InstrumentId,
    actions: &[QueuedAction],
) -> Result<(Vec<InputEvent>, usize), RuntimeError> {
    if actions.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let account = coord.state().account.clone();
    let tag = coord.allocate_event_tag();
    let outcome = runner.run(adapter, &account, instrument, actions, &tag)?;
    Ok((outcome.events, outcome.failed.len()))
}

/// 一次查单的结果；NotFound 单独区分，不伪造成任何状态。
#[derive(Clone, Debug, PartialEq, Eq)]
enum QuerySeen {
    Found {
        status: OrderStatus,
        filled_qty: Decimal,
    },
    NotFound,
}

impl QuerySeen {
    fn is_live(&self) -> bool {
        matches!(self, QuerySeen::Found { status, .. } if !status.is_terminal())
    }
}

type QueryResults = BTreeMap<String, QuerySeen>;

/// 查询一批已知订单并把 Found 结果归并进核心；NotFound 只记录，不伪造观察。
/// 以请求身份建立结果槽位：回执必须与请求的账户、交易对、客户端 ID（及已知的
/// 交易所订单 ID）一致；回执错配或缺少回执的请求都按失败计，阻止放行。
fn query_round(
    runner: &TaskRunner,
    adapter: &dyn ExchangeAdapter,
    coord: &mut Coordinator,
    strategy: &StrategyId,
    instrument: &InstrumentId,
    known: &[KnownOrder],
    now_ms: u64,
) -> Result<(QueryResults, usize), RuntimeError> {
    let actions: Vec<QueuedAction> = known
        .iter()
        .map(|order| {
            queued(
                strategy,
                ExternalAction::QueryOrder {
                    action_key: recovery_action_key(),
                    key: order.key.clone(),
                },
                now_ms,
            )
        })
        .collect();
    let (events, mut failures) = execute(runner, adapter, coord, instrument, &actions)?;
    let mut slots: BTreeMap<String, Option<QuerySeen>> = known
        .iter()
        .map(|order| (order.client_order_id(), None))
        .collect();
    let mut found_events = Vec::new();
    for event in events {
        let (key, seen) = match &event {
            InputEvent::Observation {
                observation: Observation::Order(status),
                ..
            } => (
                &status.key,
                QuerySeen::Found {
                    status: status.status,
                    filled_qty: status.cumulative_qty.map(|q| q.get()).unwrap_or_default(),
                },
            ),
            InputEvent::Control {
                command:
                    ControlCommand::ActionResult {
                        outcome: ActionOutcome::StillNotFound,
                        order_key,
                        ..
                    },
                ..
            } => (order_key, QuerySeen::NotFound),
            _ => continue,
        };
        match slots.get_mut(&key.client_order_id) {
            Some(slot)
                if known.iter().any(|order| {
                    order.client_order_id() == key.client_order_id
                        && order.key.matches(key)
                        && key.matches(&order.key)
                }) && slot.is_none() =>
            {
                let found = matches!(seen, QuerySeen::Found { .. });
                *slot = Some(seen);
                if found {
                    found_events.push(event);
                }
            }
            // 回执不属于任何请求（身份不符或重复）：按失败计，不归并。
            _ => failures += 1,
        }
    }
    submit_all(coord, &found_events)?;
    // 没有匹配回执的请求同样按失败计。
    failures += slots.values().filter(|slot| slot.is_none()).count();
    let seen = slots
        .into_iter()
        .filter_map(|(cid, slot)| slot.map(|seen| (cid, seen)))
        .collect();
    Ok((seen, failures))
}

/// 撤单：旧买单在普通恢复中撤销、有效旧卖单保留；停止中撤销全部活动订单。
/// 撤单结果全部进入核心；订单是否终结以随后的重新查询为准。返回失败的调用数。
fn cancel_orders(
    runner: &TaskRunner,
    adapter: &dyn ExchangeAdapter,
    coord: &mut Coordinator,
    strategy: &StrategyId,
    instrument: &InstrumentId,
    orders: &[KnownOrder],
    now_ms: u64,
) -> Result<usize, RuntimeError> {
    let run = coord
        .state()
        .strategies
        .get(strategy)
        .map(|s| s.run_id.clone())
        .ok_or_else(|| {
            RuntimeError::Recovery(format!("strategy state is missing for {strategy}"))
        })?;
    let actions: Vec<QueuedAction> = orders
        .iter()
        .map(|order| {
            queued(
                strategy,
                ExternalAction::CancelOrder {
                    action_key: action_key(
                        &run,
                        &order.grid_id,
                        &order.round_id,
                        ActionKind::Cancel,
                    ),
                    key: order.key.clone(),
                },
                now_ms,
            )
        })
        .collect();
    let (events, failures) = execute(runner, adapter, coord, instrument, &actions)?;
    submit_all(coord, &events)?;
    Ok(failures)
}

/// 未闭环轮次中仍缺少费用或结算覆盖的卖单代次数：
/// 费用待结算即使订单已终结也仍是未完成的恢复事项。
fn unsettled_attempts(state: &AccountState, strategy: &StrategyId) -> usize {
    state
        .strategies
        .get(strategy)
        .map(|s| {
            s.runtime
                .cells
                .values()
                .filter_map(|cell| cell.round.as_ref())
                .filter(|round| !round.closed)
                .flat_map(|round| round.sell_attempts.values())
                .filter(|attempt| {
                    let complete = attempt
                        .slices
                        .values()
                        .filter(|slice| slice.fee_complete && slice.settled)
                        .try_fold(Decimal::ZERO, |sum, slice| sum.checked_add(slice.qty.get()));
                    complete != Some(attempt.filled_qty.get())
                })
                .count()
        })
        .unwrap_or(0)
}

/// 卖单归属：客户端 ID →（格、轮次、提交前已知的订单键）。
fn sell_owners(
    state: &AccountState,
    strategy: &StrategyId,
) -> BTreeMap<String, (GridId, RoundId, OrderKey)> {
    let mut owners = BTreeMap::new();
    if let Some(s) = state.strategies.get(strategy) {
        for cell in s.runtime.cells.values() {
            let Some(round) = &cell.round else {
                continue;
            };
            for attempt in round.sell_attempts.values() {
                owners.insert(
                    attempt.order_key.client_order_id.clone(),
                    (
                        cell.grid_id.clone(),
                        round.round_id.clone(),
                        attempt.order_key.clone(),
                    ),
                );
            }
        }
    }
    owners
}

/// 核实为从未发出的意图，按原客户端 ID 重建下单动作（不换新 ID）。
fn is_live(order: &KnownOrder, seen: &QueryResults) -> bool {
    seen.get(&order.client_order_id())
        .is_some_and(QuerySeen::is_live)
}

/// 已准备但未确认的请求连续 NotFound：核实为从未发出。
fn is_not_sent(order: &KnownOrder, seen: &QueryResults) -> bool {
    order.never_confirmed()
        && matches!(
            seen.get(&order.client_order_id()),
            Some(QuerySeen::NotFound)
        )
}

/// 按原客户端 ID 重建下单动作（不换新 ID）。
fn rebuild_not_sent(
    state: &AccountState,
    strategy: &StrategyId,
    not_sent: &[KnownOrder],
) -> Vec<ExternalAction> {
    let Some(s) = state.strategies.get(strategy) else {
        return Vec::new();
    };
    let run = &s.run_id;
    let mut actions = Vec::new();
    for order in not_sent {
        match order.side {
            OrderSide::Buy => {
                // 待买占位（补买/返买）或启动选格直接写入格内的买单，按原价格与数量重建。
                if let Some(pending) = s
                    .runtime
                    .pending_buys
                    .iter()
                    .find(|(_, p)| p.client_order_id == order.key.client_order_id)
                {
                    actions.push(ExternalAction::PlaceMakerOrder {
                        action_key: pending.0.clone(),
                        side: OrderSide::Buy,
                        price: pending.1.price,
                        qty: pending.1.qty,
                        client_order_id: order.key.client_order_id.clone(),
                        maker_only: true,
                    });
                } else if let Some(cell) = s.runtime.cells.get(&order.grid_id)
                    && let Some(buy) = &cell.buy
                    && buy.key.client_order_id == order.key.client_order_id
                {
                    actions.push(ExternalAction::PlaceMakerOrder {
                        action_key: action_key(
                            run,
                            &order.grid_id,
                            &order.round_id,
                            ActionKind::NewBuy,
                        ),
                        side: OrderSide::Buy,
                        price: cell.price,
                        qty: buy.planned_qty,
                        client_order_id: order.key.client_order_id.clone(),
                        maker_only: true,
                    });
                }
            }
            OrderSide::Sell => {
                if let Some(round) = s
                    .runtime
                    .cells
                    .get(&order.grid_id)
                    .and_then(|cell| cell.round.as_ref())
                    .filter(|round| round.round_id == order.round_id && !round.closed)
                    && let Some(attempt) = round.sell_attempts.get(&order.key.client_order_id)
                {
                    actions.push(ExternalAction::PlaceMakerOrder {
                        action_key: action_key(
                            run,
                            &order.grid_id,
                            &order.round_id,
                            ActionKind::SourceSell,
                        ),
                        side: OrderSide::Sell,
                        price: round.sell_price,
                        qty: attempt.planned_qty,
                        client_order_id: order.key.client_order_id.clone(),
                        maker_only: true,
                    });
                }
            }
        }
    }
    actions
}

/// 对单个策略执行已知订单恢复；任何异常、断线或未决请求都不放行。
pub fn recover_known_orders(
    runner: &TaskRunner,
    adapter: &dyn ExchangeAdapter,
    coord: &mut Coordinator,
    strategy: &StrategyId,
    instrument: &InstrumentId,
    now_ms: u64,
) -> Result<RecoveryOutcome, RuntimeError> {
    let (lifecycle, run_id, state_instrument) = match coord.state().strategies.get(strategy) {
        Some(s) => (s.lifecycle, s.run_id.clone(), s.instrument.clone()),
        None => {
            return Ok(blocked(
                RecoveryOutcome::default(),
                "strategy state is missing",
            ));
        }
    };
    // Stopping 只继续停止、Stopped 不自动启动、Ended 只保留历史。
    if !matches!(
        lifecycle,
        Lifecycle::Running | Lifecycle::Recovering | Lifecycle::Stopping
    ) {
        return Ok(blocked(
            RecoveryOutcome::default(),
            format!("lifecycle {lifecycle:?} is not auto-recoverable"),
        ));
    }
    if coord.event_queue_len() != 0 {
        return Ok(blocked(
            RecoveryOutcome::default(),
            "event queue is not drained before recovery",
        ));
    }
    if state_instrument != *instrument {
        return Ok(blocked(
            RecoveryOutcome::default(),
            format!(
                "recovery instrument {} does not match strategy instrument {}",
                instrument.base_asset, state_instrument.base_asset
            ),
        ));
    }
    let stopping = lifecycle == Lifecycle::Stopping;
    let mut outcome = RecoveryOutcome::default();

    // 1) 先建立核心恢复态，再归并流事实：缓冲的买单成交只记录批次，不在恢复中
    //    生成尚未发出的卖单，避免恢复去查询一笔从未发出的订单。
    if !stopping {
        let tag = coord.allocate_event_tag();
        coord.submit(InputEvent::Control {
            event_id: EventId::new(format!("{tag}-manual")),
            strategy: strategy.clone(),
            command: ControlCommand::ManualRecover,
        })?;
    }

    // 2) 订阅私有流：实际缓冲、按策略归属映射并与查询结果去重；断线不放行。
    let request = SubscriptionRequest {
        instruments: vec![instrument.clone()],
        private_stream: true,
    };
    let mut stream = match runner.resolve(adapter.subscribe(request)) {
        Ok(stream) => stream,
        Err(e) => {
            return Ok(blocked(
                outcome,
                format!("private stream subscribe failed: {e}"),
            ));
        }
    };
    let mut raw_events = Vec::new();
    while let Some(event) = stream.next_event() {
        raw_events.push(event);
    }
    outcome.buffered_events = raw_events.len();
    let known = collect_known(coord.state(), strategy)?;
    let owners = sell_owners(coord.state(), strategy);
    let stream_tag = coord.allocate_event_tag();
    let (stream_inputs, healthy, stream_errors) = map_stream_events(
        strategy,
        instrument,
        raw_events,
        &stream_tag,
        &known,
        &run_id,
        &owners,
    );
    outcome.stream_facts = stream_inputs.len();
    submit_all(coord, &stream_inputs)?;
    if !healthy {
        return Ok(blocked(
            outcome,
            "private stream reported disconnected; recovery blocked",
        ));
    }
    if !stream_errors.is_empty() {
        return Ok(blocked(
            outcome,
            format!(
                "private stream facts incomplete: {}",
                stream_errors.join("; ")
            ),
        ));
    }

    // 3) 已知订单（归并流事实后从完整状态重建，含流中出现的占位买单）并逐个查询。
    let known = collect_known(coord.state(), strategy)?;
    let (mut seen, failures) =
        query_round(runner, adapter, coord, strategy, instrument, &known, now_ms)?;
    outcome.queried_orders = known.len();
    if failures > 0 {
        return Ok(blocked(
            outcome,
            format!("{failures} known-order query calls failed"),
        ));
    }

    // 4) 已准备但未确认的请求一律按可能已发出核实；只有连续两次 NotFound
    //    才认定从未发出。已确认或结果未知的请求 NotFound 时保持隔离。
    let recheck: Vec<KnownOrder> = known
        .iter()
        .filter(|order| {
            order.never_confirmed()
                && matches!(
                    seen.get(&order.client_order_id()),
                    Some(QuerySeen::NotFound)
                )
        })
        .cloned()
        .collect();
    if !recheck.is_empty() {
        let (again, failures) = query_round(
            runner, adapter, coord, strategy, instrument, &recheck, now_ms,
        )?;
        if failures > 0 {
            return Ok(blocked(
                outcome,
                format!("{failures} known-order query calls failed"),
            ));
        }
        seen.extend(again);
    }
    let isolated = known
        .iter()
        .filter(|order| {
            matches!(
                seen.get(&order.client_order_id()),
                Some(QuerySeen::NotFound)
            ) && !is_not_sent(order, &seen)
        })
        .count();
    let not_sent: Vec<KnownOrder> = known
        .iter()
        .filter(|order| is_not_sent(order, &seen))
        .cloned()
        .collect();

    // 5) 撤单：普通恢复撤销旧买单、保留有效旧卖单；停止中撤销全部活动订单。
    let to_cancel: Vec<KnownOrder> = known
        .iter()
        .filter(|order| is_live(order, &seen) && (stopping || order.side == OrderSide::Buy))
        .cloned()
        .collect();
    if !to_cancel.is_empty() {
        let failures = cancel_orders(
            runner, adapter, coord, strategy, instrument, &to_cancel, now_ms,
        )?;
        outcome.cancelled_orders = to_cancel.len();
        // 撤单后重新查询：归并终态与竞态成交，订单是否终结以查询为准。
        let (after, requery_failures) = query_round(
            runner, adapter, coord, strategy, instrument, &to_cancel, now_ms,
        )?;
        if failures > 0 || requery_failures > 0 {
            return Ok(blocked(
                outcome,
                format!(
                    "{} cancel or re-query calls failed",
                    failures + requery_failures
                ),
            ));
        }
        seen.extend(after);
    }

    // 6) 成交明细、费用与结算事实：买单成交只归并数量；卖单成交按订单归属
    //    生成逐笔份额的费用完成与结算完成事实。费用未恢复或不完整时不放行。
    let with_fills: Vec<KnownOrder> = known
        .iter()
        .filter(|order| {
            matches!(
                seen.get(&order.client_order_id()),
                Some(QuerySeen::Found { filled_qty, .. }) if *filled_qty > Decimal::ZERO
            )
        })
        .cloned()
        .collect();
    if !with_fills.is_empty() {
        let fill_actions: Vec<QueuedAction> = with_fills
            .iter()
            .map(|order| {
                queued(
                    strategy,
                    ExternalAction::QueryFillDetails {
                        action_key: recovery_action_key(),
                        fill: FillKey::new(
                            order.key.account.clone(),
                            order.key.instrument.clone(),
                            order.key.client_order_id.clone(),
                            "recovery",
                        ),
                    },
                    now_ms,
                )
            })
            .collect();
        let (events, failures) = execute(runner, adapter, coord, instrument, &fill_actions)?;
        outcome.observed_fills = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    InputEvent::Observation {
                        observation: Observation::Fill(_),
                        ..
                    }
                )
            })
            .count();
        if failures > 0 {
            return Ok(blocked(
                outcome,
                format!("{failures} fill/fee queries failed"),
            ));
        }
        let tag = coord.allocate_event_tag();
        let owners = sell_owners(coord.state(), strategy);
        let mut facts = Vec::new();
        for (index, event) in events.into_iter().enumerate() {
            match &event {
                InputEvent::Observation {
                    observation: Observation::Fill(fill),
                    ..
                } => facts.extend(fill_with_settlement(
                    strategy,
                    &run_id,
                    &owners,
                    fill,
                    &format!("{tag}-{index}"),
                )),
                _ => facts.push(event),
            }
        }
        submit_all(coord, &facts)?;
    }

    // 7) 核实余额；空快照或异常都不放行。
    let balances = match runner.resolve(adapter.balances()) {
        Ok(b) => b,
        Err(e) => {
            return Ok(blocked(
                outcome,
                format!("balance verification failed: {e}"),
            ));
        }
    };
    if balances.is_empty() {
        return Ok(blocked(outcome, "empty balance snapshot"));
    }
    outcome.balances_verified = true;

    // 8) 逐项判定恢复目标，全部满足才放行。
    let live = known
        .iter()
        .filter(|order| is_live(order, &seen))
        .collect::<Vec<_>>();
    outcome.retained_orders = if stopping {
        0
    } else {
        live.iter().filter(|o| o.side == OrderSide::Sell).count()
    };
    let unresolved = isolated
        + if stopping {
            live.len()
        } else {
            unsettled_attempts(coord.state(), strategy)
        };
    outcome.unresolved_requests = unresolved;
    if unresolved > 0 {
        let reason = if stopping {
            format!("{unresolved} orders or unknown requests still prevent StopProgress")
        } else {
            format!("{unresolved} known requests are still unresolved; RecoverComplete forbidden")
        };
        return Ok(blocked(outcome, reason));
    }

    // 9) 完成：普通恢复回到 Running 并补调度从未发出的意图；停止进入 Stopped。
    let tag = coord.allocate_event_tag();
    let command = if stopping {
        ControlCommand::StopProgress {
            all_orders_terminal: true,
            no_unknown_requests: true,
        }
    } else {
        ControlCommand::RecoverComplete
    };
    coord.submit(InputEvent::Control {
        event_id: EventId::new(format!("{tag}-complete")),
        strategy: strategy.clone(),
        command,
    })?;
    if !stopping && !not_sent.is_empty() {
        let actions = rebuild_not_sent(coord.state(), strategy, &not_sent);
        coord.redispatch(strategy, actions, now_ms)?;
        outcome.redispatched = not_sent.len();
    }
    outcome.released = coord.mark_strategy_recovered(strategy);
    Ok(outcome)
}
