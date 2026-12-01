//! 已知订单恢复：订阅缓冲 → 查询已知订单与成交 → 核实余额 → 才放行。
//!
//! 不凭「已重连」放行；订阅到的事件只缓冲，不假设连续覆盖，始终以
//! 已知订单查询补齐。`Stopping`/`Stopped`/`Ended` 不自动恢复（技术设计 §8.4）。

use std::collections::BTreeSet;

use exchange_api::{ExchangeAdapter, SubscriptionRequest};
use grid_core::model::event::{
    ActionKey, ActionKind, ControlCommand, EventId, ExternalAction, InputEvent,
};
use grid_core::model::ids::{FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, StrategyId};
use grid_core::model::state::Lifecycle;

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

/// 对单个策略执行已知订单恢复；任何查询异常或信息不完整都不放行。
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
    if !matches!(lifecycle, Lifecycle::Running | Lifecycle::Recovering) {
        return Ok(blocked(format!(
            "lifecycle {lifecycle:?} is not auto-recoverable"
        )));
    }
    // 恢复控制事件经 submit 处理队首输入；若仍有未处理输入，
    // ManualRecover/RecoverComplete 会错位，导致虚假放行。先要求队列排空。
    if coord.event_queue_len() != 0 {
        return Ok(blocked(
            "event queue is not drained before recovery".to_owned(),
        ));
    }

    // 1) 订阅私有流并缓冲事件；不假设事件连续覆盖。
    let request = SubscriptionRequest {
        instruments: vec![instrument.clone()],
        private_stream: true,
    };
    let mut stream = match runner.resolve(adapter.subscribe(request)) {
        Ok(stream) => stream,
        Err(e) => return Ok(blocked(format!("private stream subscribe failed: {e}"))),
    };
    let mut buffered_events = 0usize;
    while stream.next_event().is_some() {
        buffered_events += 1;
    }

    // 2) 进入 Recovering，核心产出已知订单查询动作（有效卖单保留）。
    let account = coord.state().account.clone();
    let receipt = coord.submit(InputEvent::Control {
        event_id: EventId::new(format!("recover-manual-{now_ms}")),
        strategy: strategy.clone(),
        command: ControlCommand::ManualRecover,
    })?;
    let mut query_actions = receipt.map(|r| r.actions).unwrap_or_default();

    // 重启时账本中仍未收到回执的计划动作：只按稳定客户端 ID 查询原请求，
    // 不直接重复下单（A14）；撤单/查单动作按其原身份重查。
    for action in coord.recovered_unresolved() {
        let query = match action {
            ExternalAction::PlaceMakerOrder {
                action_key,
                client_order_id,
                ..
            } => ExternalAction::QueryOrder {
                action_key: action_key.clone(),
                key: OrderKey::new(
                    account.clone(),
                    instrument.clone(),
                    client_order_id.clone(),
                    None,
                ),
            },
            ExternalAction::QueryOrder { .. } | ExternalAction::CancelOrder { .. } => {
                action.clone()
            }
            _ => continue,
        };
        query_actions.push(QueuedAction {
            strategy: strategy.clone(),
            action: query,
            prepared_at_ms: now_ms,
        });
    }
    let mut queried_orders = query_actions
        .iter()
        .filter(|q| matches!(q.action, ExternalAction::QueryOrder { .. }))
        .count();

    // 3) 查询已知订单，结果重新进入协调器；查询异常不放行。
    let observed = match runner.run(adapter, &account, instrument, &query_actions, now_ms) {
        Ok(events) => events,
        Err(e) => return Ok(blocked(format!("known-order query failed: {e}"))),
    };
    for event in observed {
        let _ = coord.submit(event)?;
    }

    // 4) 收集全部已知订单身份（含撤改保留的旧卖单代次），查询成交明细与费用。
    let mut keys: BTreeSet<OrderKey> = BTreeSet::new();
    for q in &query_actions {
        if let ExternalAction::QueryOrder { key, .. } = &q.action {
            keys.insert(key.clone());
        }
    }
    if let Some(s) = coord.state().strategies.get(strategy) {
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
    let fill_actions: Vec<QueuedAction> = keys
        .iter()
        .map(|key| QueuedAction {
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
        })
        .collect();
    let fill_events = match runner.run(adapter, &account, instrument, &fill_actions, now_ms) {
        Ok(events) => events,
        Err(e) => return Ok(blocked(format!("fill/fee query failed: {e}"))),
    };
    queried_orders += fill_actions.len();
    let observed_fills = fill_events.len();
    for event in fill_events {
        let _ = coord.submit(event)?;
    }

    // 5) 核实余额与未决事项；空快照或异常都不放行。
    let balances = match runner.resolve(adapter.balances()) {
        Ok(b) => b,
        Err(e) => return Ok(blocked(format!("balance verification failed: {e}"))),
    };
    if balances.is_empty() {
        return Ok(blocked("empty balance snapshot".to_owned()));
    }

    // 6) 全部核实后才放行；恢复完成由核心转回 Running。
    let _ = coord.submit(InputEvent::Control {
        event_id: EventId::new(format!("recover-complete-{now_ms}")),
        strategy: strategy.clone(),
        command: ControlCommand::RecoverComplete,
    })?;

    Ok(RecoveryOutcome {
        buffered_events,
        queried_orders,
        observed_fills,
        balances_verified: true,
        released: true,
        blocked_reason: None,
    })
}
