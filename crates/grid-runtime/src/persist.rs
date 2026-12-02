//! 独立持久化事件枚举与 `grid-core` 事实映射（契约 A1 / A5）。
//!
//! 磁盘记录格式是本 crate 自有的 `PersistedBatch`/`PersistedEvent`，
//! 不复用 `DomainEvent` 的 Serde 形状；`state_json` 与动作内容作为带
//! `schema_version` 的不透明负载，由运行时负责解释。

use std::collections::{BTreeMap, BTreeSet};

use grid_core::model::event::{
    ActionKey, ActionKind, ControlCommand, DomainEvent, ExternalAction, InputEvent,
};
use grid_core::model::ids::{GridId, InstrumentId, OrderKey, RoundId, RunId, StrategyId};
use grid_core::model::state::AccountState;
use grid_core::strategy::Transition;
use grid_store::Recovered;
use serde::{Deserialize, Serialize};

use crate::error::RuntimeError;
use crate::recovery::recovery_queries_from_state;

/// 一条账本记录的 `payload_json`：一个批次事件数组。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedBatch {
    pub events: Vec<PersistedEvent>,
}

/// 只含恢复必需事实的独立持久化事件枚举。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PersistedEvent {
    /// 输入意图与去重标识（不复用 `InputEvent` 的非序列化形状）。
    Intent {
        event_id: String,
        strategy: String,
        kind: String,
    },
    /// 领域事件事实：事件标识、幂等动作键与事件种类。
    DomainFact {
        event_id: String,
        action_key: String,
        kind: String,
    },
    /// 提交前持久化的计划动作（含稳定客户端订单 ID），用于崩溃后补调度。
    PlannedAction {
        action_key: String,
        action_json: String,
        client_order_id: Option<String>,
    },
    /// 动作回执已落账，用于恢复时区分未决动作。
    ActionResolved {
        action_key: String,
        outcome_json: String,
        order_key_json: String,
    },
    /// 本次提交后的完整账户状态，使恢复无需重跑 `decide` 即可确定性还原。
    StateCommitted { state_json: String },
}

fn to_json<T: Serialize>(value: &T) -> Result<String, RuntimeError> {
    serde_json::to_string(value).map_err(|e| RuntimeError::Persist(format!("serialize: {e}")))
}

fn input_kind(input: &InputEvent) -> &'static str {
    match input {
        InputEvent::Start { .. } => "Start",
        InputEvent::Observation { .. } => "Observation",
        InputEvent::Environment { .. } => "Environment",
        InputEvent::Control { .. } => "Control",
        InputEvent::ManualCancel { .. } => "ManualCancel",
        InputEvent::UnknownOrder { .. } => "UnknownOrder",
    }
}

impl PersistedBatch {
    /// 把一次 `decide` 的输入与候选转换映射为一个可持久化的批次。
    pub fn build(input: &InputEvent, transition: &Transition) -> Result<Self, RuntimeError> {
        let mut events = vec![PersistedEvent::Intent {
            event_id: input.event_id().as_str().to_owned(),
            strategy: input.strategy().as_str().to_owned(),
            kind: input_kind(input).to_owned(),
        }];

        for event in &transition.events {
            events.push(domain_fact(event)?);
        }
        for action in &transition.actions {
            events.push(planned_action(action)?);
        }
        if let InputEvent::Control {
            command:
                ControlCommand::ActionResult {
                    action_key,
                    outcome,
                    order_key,
                },
            ..
        } = input
        {
            events.push(PersistedEvent::ActionResolved {
                action_key: to_json(action_key)?,
                outcome_json: to_json(outcome)?,
                order_key_json: to_json(order_key)?,
            });
        }
        events.push(PersistedEvent::StateCommitted {
            state_json: to_json(&transition.next)?,
        });
        Ok(Self { events })
    }

    pub fn encode(&self) -> Result<String, RuntimeError> {
        to_json(self)
    }

    pub fn decode(payload_json: &str) -> Result<Self, RuntimeError> {
        serde_json::from_str(payload_json)
            .map_err(|e| RuntimeError::Persist(format!("decode batch: {e}")))
    }
}

fn domain_fact(event: &DomainEvent) -> Result<PersistedEvent, RuntimeError> {
    Ok(PersistedEvent::DomainFact {
        event_id: event.event_id.as_str().to_owned(),
        action_key: to_json(&event.action_key)?,
        kind: to_json(&event.kind)?,
    })
}

fn planned_action(action: &ExternalAction) -> Result<PersistedEvent, RuntimeError> {
    let client_order_id = match action {
        ExternalAction::PlaceMakerOrder {
            client_order_id, ..
        } => Some(client_order_id.clone()),
        _ => None,
    };
    Ok(PersistedEvent::PlannedAction {
        action_key: to_json(action.action_key())?,
        action_json: to_json(action)?,
        client_order_id,
    })
}

/// 从恢复结果还原账户状态：优先取快照之后最后一条 `StateCommitted`，
/// 无后续记录时用快照负载；两者皆无表示全新账户。
pub fn recover_state(recovered: &Recovered) -> Result<Option<AccountState>, RuntimeError> {
    let mut state_json = recovered.snapshot.as_ref().map(|s| s.state_json.clone());
    for record in &recovered.records {
        let batch = PersistedBatch::decode(&record.payload_json)?;
        for event in &batch.events {
            if let PersistedEvent::StateCommitted { state_json: s } = event {
                state_json = Some(s.clone());
            }
        }
    }
    match state_json {
        Some(json) => serde_json::from_str(&json)
            .map(Some)
            .map_err(|e| RuntimeError::Recovery(format!("decode committed state: {e}"))),
        None => Ok(None),
    }
}

fn recovery_query_key() -> ActionKey {
    ActionKey {
        run_id: RunId::new("recovery"),
        grid_id: GridId::new("g-recovery"),
        round_id: RoundId::new("r-recovery"),
        action: ActionKind::Query,
    }
}

/// 恢复查询集合：合并日志中未回执的计划动作与**完整账户状态**重建的未决请求，
/// 全部按实际提交身份（`client_order_id`）去重（契约 A5 / §8.3）。
///
/// - #3：回执按 `OrderKey.client_order_id` 消解，不按可复用的 `ActionKey`；
///   同业务键的新客户端 ID 重试不会被旧回执误消解。
/// - #2：快照只保存 `AccountState`，快照之后的日志可能为空；因此
///   `pending_buys`、活动买单、未闭环轮次与撤改旧代次都从状态重建。
pub fn unresolved_actions(
    recovered: &Recovered,
    state: &AccountState,
) -> Result<Vec<ExternalAction>, RuntimeError> {
    let mut resolved: BTreeSet<String> = BTreeSet::new();
    let mut pending: BTreeMap<String, InstrumentId> = BTreeMap::new();

    for record in &recovered.records {
        let batch = PersistedBatch::decode(&record.payload_json)?;
        let mut batch_strategy: Option<StrategyId> = None;
        for event in &batch.events {
            if let PersistedEvent::Intent { strategy, .. } = event {
                batch_strategy = Some(StrategyId::new(strategy.clone()));
            }
        }
        let default_instrument = batch_strategy
            .as_ref()
            .and_then(|sid| state.strategies.get(sid))
            .map(|s| s.instrument.clone())
            .or_else(|| {
                state
                    .strategies
                    .values()
                    .next()
                    .map(|s| s.instrument.clone())
            });
        for event in &batch.events {
            match event {
                PersistedEvent::PlannedAction {
                    client_order_id: Some(cid),
                    ..
                } => {
                    if let Some(instrument) = default_instrument.clone() {
                        pending.insert(cid.clone(), instrument);
                    }
                }
                PersistedEvent::ActionResolved { order_key_json, .. } => {
                    let key: OrderKey = serde_json::from_str(order_key_json).map_err(|e| {
                        RuntimeError::Recovery(format!("decode resolved order key: {e}"))
                    })?;
                    resolved.insert(key.client_order_id);
                }
                _ => {}
            }
        }
    }

    // 从完整状态重建，覆盖快照之后的空白日志（#2）。
    for (sid, strategy_state) in &state.strategies {
        for action in recovery_queries_from_state(state, sid, &strategy_state.instrument) {
            if let ExternalAction::QueryOrder { key, .. } = &action {
                pending
                    .entry(key.client_order_id.clone())
                    .or_insert_with(|| key.instrument.clone());
            }
        }
    }

    Ok(pending
        .into_iter()
        .filter(|(cid, _)| !resolved.contains(cid))
        .map(|(cid, instrument)| ExternalAction::QueryOrder {
            action_key: recovery_query_key(),
            key: OrderKey::new(state.account.clone(), instrument, cid, None),
        })
        .collect())
}
