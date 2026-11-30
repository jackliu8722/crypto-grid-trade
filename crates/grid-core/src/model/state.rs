//! 分层状态：生命周期、限制原因、订单、提交可信度、意图与结算。

use crate::model::amount::BaseQty;
use crate::model::ids::{AccountKey, InstrumentId, RunId, StrategyId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Lifecycle {
    Starting,
    Recovering,
    Running,
    Stopping,
    Stopped,
    Error,
    Ended,
}

/// 独立限制原因集合，不用单个枚举互相覆盖。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RestrictionReason {
    OutOfRange,
    StaleBook,
    PrivateStreamUnverified,
    BuyLimitReached,
    JournalFailure,
}

pub type Restrictions = BTreeSet<RestrictionReason>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OrderStatus {
    Unconfirmed,
    Open,
    PartiallyFilled,
    Filled,
    Canceled,
    Expired,
    Rejected,
}

impl OrderStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Filled | Self::Canceled | Self::Expired | Self::Rejected
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SubmissionTrust {
    Prepared,
    SentUnknown,
    Confirmed,
    DefinitivelyRejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum WaitReason {
    Funds,
    FreshBook,
    QueryOutcome,
    CancelOutcome,
    FeeValuation,
    Rules,
    OutOfRange,
    BuyLimit,
    PrivateStreamUnverified,
    JournalFailure,
    Lifecycle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IntentStatus {
    Pending,
    Waiting(WaitReason),
    InFlight,
    Completed,
    Invalidated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SettlementStatus {
    AwaitingDetails,
    AwaitingValuation,
    Ready,
    Settled,
}

/// 保护资产、精度残余与已退出策略管理资产单独记录，不参与可售来源。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedAssets {
    pub retained_profit: BaseQty,
    pub dust: BaseQty,
    pub exited_managed: BaseQty,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyState {
    pub instrument: InstrumentId,
    pub run_id: RunId,
    pub lifecycle: Lifecycle,
    pub restrictions: Restrictions,
    pub protected: ProtectedAssets,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountState {
    pub account: AccountKey,
    pub strategies: BTreeMap<StrategyId, StrategyState>,
}
