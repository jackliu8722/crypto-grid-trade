//! 分层动作权限：按限制原因集合与生命周期判定；纯函数，不修改账户状态。

use crate::model::CoreError;
use crate::model::event::ActionKind;
use crate::model::ids::StrategyId;
use crate::model::state::{AccountState, Lifecycle, RestrictionReason, WaitReason};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Allowed,
    Waiting(WaitReason),
    Denied(WaitReason),
}

/// 每个等待/禁止都返回稳定原因；资金不足只由资金层阻塞该任务，不修改其它策略状态。
pub fn check_permission(
    state: &AccountState,
    strategy_id: &StrategyId,
    action: ActionKind,
) -> Result<Permission, CoreError> {
    let strategy = state
        .strategies
        .get(strategy_id)
        .ok_or_else(|| CoreError::StateConflict("strategy state is missing".to_owned()))?;
    let reasons = &strategy.restrictions;

    // 屏障独立于 lifecycle：普通重连、行情恢复或自动解除故障都不能绕过。
    if strategy.barrier.journal_failure {
        return Ok(match action {
            ActionKind::Query | ActionKind::Cancel => Permission::Allowed,
            _ => Permission::Denied(WaitReason::JournalFailure),
        });
    }
    if strategy.barrier.stop {
        return Ok(match action {
            ActionKind::Query | ActionKind::Cancel => Permission::Allowed,
            _ => Permission::Denied(WaitReason::Lifecycle),
        });
    }

    // 账本故障是账户级屏障，不能通过重连解除；查询与撤单按未完成事项允许。
    if reasons.contains(&RestrictionReason::JournalFailure) {
        return Ok(match action {
            ActionKind::Query | ActionKind::Cancel => Permission::Allowed,
            _ => Permission::Denied(WaitReason::JournalFailure),
        });
    }

    // 停止/已结束：禁止所有新增交易，仅保留查询与撤单。
    match strategy.lifecycle {
        Lifecycle::Running => {}
        Lifecycle::Stopping | Lifecycle::Stopped | Lifecycle::Ended => {
            return Ok(match action {
                ActionKind::Query | ActionKind::Cancel => Permission::Allowed,
                _ => Permission::Denied(WaitReason::Lifecycle),
            });
        }
        Lifecycle::Starting | Lifecycle::Recovering | Lifecycle::Error => {
            return Ok(match action {
                ActionKind::Query => Permission::Allowed,
                _ => Permission::Waiting(WaitReason::Lifecycle),
            });
        }
    }

    // 私有流未核实 / 行情过期：禁止新买、新卖及替换；查询与撤单按通道允许。
    if reasons.contains(&RestrictionReason::PrivateStreamUnverified) {
        return Ok(match action {
            ActionKind::NewBuy | ActionKind::SourceSell | ActionKind::ReplaceSell => {
                Permission::Waiting(WaitReason::PrivateStreamUnverified)
            }
            _ => Permission::Allowed,
        });
    }
    if reasons.contains(&RestrictionReason::StaleBook) {
        return Ok(match action {
            ActionKind::NewBuy | ActionKind::SourceSell | ActionKind::ReplaceSell => {
                Permission::Waiting(WaitReason::FreshBook)
            }
            _ => Permission::Allowed,
        });
    }

    // 仅禁买 / 越界：新买等待，有合法来源的闭环卖出仍允许。
    if action == ActionKind::NewBuy {
        if reasons.contains(&RestrictionReason::OutOfRange) {
            return Ok(Permission::Waiting(WaitReason::OutOfRange));
        }
        if reasons.contains(&RestrictionReason::BuyLimitReached) {
            return Ok(Permission::Waiting(WaitReason::BuyLimit));
        }
    }
    Ok(Permission::Allowed)
}
