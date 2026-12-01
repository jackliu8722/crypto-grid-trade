//! 已知订单恢复：订阅缓冲 → 归并流事件 → 查询已知订单与成交 → 逐项核实 → 才放行。
//!
//! 不凭「已重连」放行；订阅事件实际映射进核心并与查询结果按成交身份去重，
//! 断线或未知请求、信息不完整都不放行。`Stopping` 走仅查询/撤单/记账的分支，
//! 核实完成后才进入 `Stopped`（技术设计 §8.4）。

use std::collections::BTreeSet;

use exchange_api::{AdapterEvent, ExchangeAdapter, SubscriptionRequest};
use grid_core::fees::FeeAsset;
use grid_core::model::amount::QuoteAmount;
use grid_core::model::event::{
    ActionKey, ActionKind, ActionOutcome, ControlCommand, EnvironmentChange, EventId,
    ExternalAction, InputEvent, Observation,
};
use grid_core::model::ids::{FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, StrategyId};
use grid_core::model::order::{FillObservation, StatusObservation};
use grid_core::model::state::{AccountState, Lifecycle};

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
}

fn blocked(reason: String) -> RecoveryOutcome {
    RecoveryOutcome {
        blocked_reason: Some(reason),
        ..RecoveryOutcome::default()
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

/// 私有流事件映射为核心输入；返回（事件、健康是否可信、脱敏错误）。
fn map_stream_events(
    strategy: &StrategyId,
    instrument: &InstrumentId,
    events: Vec<AdapterEvent>,
    tag: &str,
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
                            Ok(fee) => inputs.push(InputEvent::Observation {
                                event_id: next_id(),
                                strategy: strategy.clone(),
                                observation: Observation::Fill(FillObservation {
                                    fill_key: record.fill_key,
                                    qty: record.qty,
                                    quote: record.quote,
                                    fee,
                                }),
                            }),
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

/// 从完整账户状态重建全部恢复事项，覆盖 `pending_buys`、活动买单、
/// 未闭环轮次与撤改保留的旧卖单代次（#2）。
pub fn recovery_queries_from_state(
    state: &AccountState,
    strategy: &StrategyId,
    instrument: &InstrumentId,
) -> Vec<ExternalAction> {
    let account = state.account.clone();
    let mut keys: BTreeSet<OrderKey> = BTreeSet::new();
    if let Some(s) = state.strategies.get(strategy) {
        for pending in s.runtime.pending_buys.values() {
            keys.insert(OrderKey::new(
                account.clone(),
                instrument.clone(),
                pending.client_order_id.clone(),
                None,
            ));
        }
        for cell in s.runtime.cells.values() {
            if let Some(buy) = &cell.buy {
                keys.insert(buy.key.clone());
            }
            if let Some(round) = &cell.round {
                if let Some(key) = &round.sell_key {
                    keys.insert(key.clone());
                }
                for attempt in round.sell_attempts.values() {
                    keys.insert(attempt.order_key.clone());
                }
            }
        }
    }
    keys.into_iter()
        .map(|key| ExternalAction::QueryOrder {
            action_key: recovery_action_key(),
            key,
        })
        .collect()
}

/// 逐项记录恢复结论：NotFound、非终态订单观察、未知撤单结果都保持隔离。
fn count_unresolved(events: &[InputEvent]) -> usize {
    events
        .iter()
        .filter(|event| match event {
            InputEvent::Control {
                command:
                    ControlCommand::ActionResult {
                        outcome: ActionOutcome::StillNotFound,
                        ..
                    },
                ..
            } => true,
            InputEvent::Observation {
                observation: Observation::Order(status),
                ..
            } => !status.status.is_terminal(),
            InputEvent::Observation {
                observation:
                    Observation::CancelOutcome {
                        terminal: false, ..
                    },
                ..
            } => true,
            _ => false,
        })
        .count()
}

/// 状态中仍未知/未确认的补买占位（跨快照保留）。
fn pending_unknown(state: &AccountState, strategy: &StrategyId) -> usize {
    state
        .strategies
        .get(strategy)
        .map(|s| s.runtime.pending_buys.len())
        .unwrap_or(0)
}

fn submit_all(coord: &mut Coordinator, events: &[InputEvent]) -> Result<(), RuntimeError> {
    for event in events {
        let _ = coord.submit(event.clone())?;
    }
    Ok(())
}

/// 执行一批动作并逐动作交付结果；后续失败不丢弃前序成功回执（#12）。
fn run_actions(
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
    let events = outcome.events.clone();
    // 已发生的外部事实先进入核心，再按失败与否决定是否放行（#12）。
    submit_all(coord, &outcome.events)?;
    Ok((events, outcome.failed.len()))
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
    let lifecycle = match coord.state().strategies.get(strategy) {
        Some(s) => s.lifecycle,
        None => return Ok(blocked("strategy state is missing".to_owned())),
    };
    // Stopping 只继续停止、Stopped 不自动启动、Ended 只保留历史。
    if !matches!(
        lifecycle,
        Lifecycle::Running | Lifecycle::Recovering | Lifecycle::Stopping
    ) {
        return Ok(blocked(format!(
            "lifecycle {lifecycle:?} is not auto-recoverable"
        )));
    }
    if coord.event_queue_len() != 0 {
        return Ok(blocked(
            "event queue is not drained before recovery".to_owned(),
        ));
    }
    let stopping = lifecycle == Lifecycle::Stopping;

    // 1) 订阅私有流：实际缓冲、映射并与查询结果去重；断线不放行（#4）。
    let request = SubscriptionRequest {
        instruments: vec![instrument.clone()],
        private_stream: true,
    };
    let mut stream = match runner.resolve(adapter.subscribe(request)) {
        Ok(stream) => stream,
        Err(e) => return Ok(blocked(format!("private stream subscribe failed: {e}"))),
    };
    let mut raw_events = Vec::new();
    while let Some(event) = stream.next_event() {
        raw_events.push(event);
    }
    let buffered_events = raw_events.len();
    let stream_tag = coord.allocate_event_tag();
    let (stream_inputs, healthy, stream_errors) =
        map_stream_events(strategy, instrument, raw_events, &stream_tag);
    let stream_facts = stream_inputs.len();
    submit_all(coord, &stream_inputs)?;
    if !healthy {
        return Ok(blocked(
            "private stream reported disconnected; recovery blocked".to_owned(),
        ));
    }
    if !stream_errors.is_empty() {
        return Ok(blocked(format!(
            "private stream facts incomplete: {}",
            stream_errors.join("; ")
        )));
    }

    // 2) 查询动作集合：ManualRecover（仅运行态）+ 账本未决动作 + 完整状态重建（#2）。
    let mut query_actions: Vec<QueuedAction> = Vec::new();
    if !stopping {
        let tag = coord.allocate_event_tag();
        let receipt = coord.submit(InputEvent::Control {
            event_id: EventId::new(format!("{tag}-manual")),
            strategy: strategy.clone(),
            command: ControlCommand::ManualRecover,
        })?;
        if let Some(r) = receipt {
            query_actions.extend(r.actions);
        }
    }
    for action in coord.recovered_unresolved() {
        query_actions.push(QueuedAction {
            strategy: strategy.clone(),
            action: action.clone(),
            prepared_at_ms: now_ms,
        });
    }
    let mut known: BTreeSet<OrderKey> = BTreeSet::new();
    for q in &query_actions {
        if let ExternalAction::QueryOrder { key, .. } = &q.action {
            known.insert(key.clone());
        }
    }
    for action in recovery_queries_from_state(coord.state(), strategy, instrument) {
        if let ExternalAction::QueryOrder { ref key, .. } = action
            && known.insert(key.clone())
        {
            query_actions.push(QueuedAction {
                strategy: strategy.clone(),
                action,
                prepared_at_ms: now_ms,
            });
        }
    }
    let queried_orders = query_actions
        .iter()
        .filter(|q| matches!(q.action, ExternalAction::QueryOrder { .. }))
        .count();

    // 3) 查询已知订单；逐动作交付，部分失败仍保留已发生事实（#12）。
    let (query_events, query_failures) =
        run_actions(runner, adapter, coord, instrument, &query_actions)?;
    if query_failures > 0 {
        return Ok(blocked(format!(
            "{query_failures} known-order query calls failed"
        )));
    }

    // 4) 成交明细与费用：按实际订单身份查询，不扩展为全账户扫描。
    let mut fill_actions: Vec<QueuedAction> = Vec::new();
    for key in &known {
        fill_actions.push(QueuedAction {
            strategy: strategy.clone(),
            action: ExternalAction::QueryFillDetails {
                action_key: recovery_action_key(),
                fill: FillKey::new(
                    key.account.clone(),
                    key.instrument.clone(),
                    key.client_order_id.clone(),
                    "recovery",
                ),
            },
            prepared_at_ms: now_ms,
        });
    }
    let (fill_events, fill_failures) =
        run_actions(runner, adapter, coord, instrument, &fill_actions)?;
    let observed_fills = fill_events.len();
    if fill_failures > 0 {
        return Ok(blocked(format!("{fill_failures} fill/fee queries failed")));
    }

    // 5) 核实余额与未决事项；空快照、异常或未决请求都不放行（#5）。
    let balances = match runner.resolve(adapter.balances()) {
        Ok(b) => b,
        Err(e) => return Ok(blocked(format!("balance verification failed: {e}"))),
    };
    if balances.is_empty() {
        return Ok(blocked("empty balance snapshot".to_owned()));
    }
    let unresolved = count_unresolved(&query_events)
        + count_unresolved(&fill_events)
        + pending_unknown(coord.state(), strategy);
    if unresolved > 0 {
        return Ok(RecoveryOutcome {
            unresolved_requests: unresolved,
            ..blocked(format!(
                "{unresolved} known requests are still unresolved; RecoverComplete forbidden"
            ))
        });
    }

    // 6) 全部核实后才放行（#6/#13）。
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
    coord.clear_recovery_barrier();

    Ok(RecoveryOutcome {
        buffered_events,
        queried_orders,
        observed_fills,
        balances_verified: true,
        released: true,
        blocked_reason: None,
        stream_facts,
        unresolved_requests: 0,
    })
}
