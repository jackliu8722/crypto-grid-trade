//! 独立持久化事件枚举与 `grid-core` 事实映射（契约 A1 / A5）。
//!
//! 磁盘记录格式是本 crate 自有的 `PersistedBatch`/`PersistedEvent`，
//! 不复用 `DomainEvent` 的 Serde 形状；`state_json` 与动作内容作为带
//! `schema_version` 的不透明负载，由运行时负责解释。

use std::collections::BTreeSet;

use grid_core::model::event::{ControlCommand, DomainEvent, ExternalAction, InputEvent};
use grid_core::model::state::AccountState;
use grid_core::strategy::Transition;
use grid_store::Recovered;
use serde::{Deserialize, Serialize};

use crate::error::RuntimeError;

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

/// 快照之后仍未收到回执的计划动作，供恢复时补查询/补调度（契约 A5 / §8.3）。
pub fn unresolved_actions(recovered: &Recovered) -> Result<Vec<ExternalAction>, RuntimeError> {
    let mut planned: Vec<(String, ExternalAction)> = Vec::new();
    let mut resolved: BTreeSet<String> = BTreeSet::new();
    for record in &recovered.records {
        let batch = PersistedBatch::decode(&record.payload_json)?;
        for event in &batch.events {
            match event {
                PersistedEvent::PlannedAction {
                    action_key,
                    action_json,
                    ..
                } => {
                    let action: ExternalAction =
                        serde_json::from_str(action_json).map_err(|e| {
                            RuntimeError::Recovery(format!("decode planned action: {e}"))
                        })?;
                    planned.push((action_key.clone(), action));
                }
                PersistedEvent::ActionResolved { action_key, .. } => {
                    resolved.insert(action_key.clone());
                }
                _ => {}
            }
        }
    }
    Ok(planned
        .into_iter()
        .filter(|(key, _)| !resolved.contains(key))
        .map(|(_, action)| action)
        .collect())
}
