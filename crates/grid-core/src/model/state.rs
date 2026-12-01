//! 分层状态：生命周期、限制原因、订单、提交可信度、意图与结算。

use crate::model::amount::{BaseQty, Price};
use crate::model::event::{ActionKey, EventId};
use crate::model::ids::{
    AccountKey, FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, StrategyId,
};
use crate::model::market::InstrumentRules;
use crate::model::order::{RejectedIntent, RepriceContext};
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
    /// 网格运行事实：候选状态随 Transition 一起安装。
    pub runtime: StrategyRuntime,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountState {
    pub account: AccountKey,
    pub strategies: BTreeMap<StrategyId, StrategyState>,
}

/// 待提交意图与结果未知在途单各自的占位可信度。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PendingTrust {
    Prepared,
    SentUnknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingBuy {
    pub grid_id: GridId,
    pub price: Price,
    pub qty: BaseQty,
    pub trust: PendingTrust,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellBuy {
    pub key: OrderKey,
    pub status: OrderStatus,
    pub planned_qty: BaseQty,
    pub filled_qty: BaseQty,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellRound {
    pub round_id: RoundId,
    pub batch_qty: BaseQty,
    pub sell_price: Price,
    pub sell_key: Option<OrderKey>,
    pub sell_terminal: bool,
    pub fee_complete: bool,
    pub slices_total: u32,
    pub slices_settled: u32,
    pub residual: BaseQty,
    pub closed: bool,
    pub rebuy_emitted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridCell {
    pub index: usize,
    pub grid_id: GridId,
    pub price: Price,
    pub buy: Option<CellBuy>,
    pub round: Option<CellRound>,
}

/// 每策略的网格运行事实，全部由显式输入驱动，无 IO、时钟或随机数。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyRuntime {
    /// 严格递增的规范化价格表（升序），索引即格序号。
    pub prices: Vec<Price>,
    pub initial_buy_levels: u32,
    pub buy_qty: Option<BaseQty>,
    pub cells: BTreeMap<GridId, GridCell>,
    /// 有效待买意图与未知在途单：键为幂等动作键，占位只计一次。
    pub pending_buys: BTreeMap<ActionKey, PendingBuy>,
    /// 事件处理前保存的最低活动/占位买点索引；全部撤单后仍沿用。
    pub bottom_index: Option<usize>,
    pub processed_events: BTreeSet<EventId>,
    pub emitted_actions: BTreeSet<ActionKey>,
    pub manual_invalidated: BTreeSet<ActionKey>,
    pub seen_fills: BTreeSet<FillKey>,
    /// 无更低空闲格时保留的缺口，不向上回绕。
    pub pending_gap: u32,
    pub last_observed_ms: u64,
    /// Task 7：最近一次有效卖一、规则与挂单确认时间，全部由输入显式注入。
    pub best_ask: Option<Price>,
    pub book_at_ms: Option<u64>,
    pub rules: Option<InstrumentRules>,
    /// 每格一轮的卖单追价状态机。
    pub reprice: BTreeMap<GridId, RepriceContext>,
    /// 明确 maker 拒单后等待新鲜盘口重试的原意图。
    pub rejected_intents: BTreeMap<GridId, RejectedIntent>,
}
