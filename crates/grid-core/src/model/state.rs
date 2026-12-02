//! 分层状态：生命周期、限制原因、订单、提交可信度、意图与结算。

use crate::model::amount::{BaseQty, Price, QuoteAmount};
use crate::model::event::{ActionKey, EventId};
use crate::model::ids::{
    AccountKey, FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, SliceId, StrategyId,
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

/// 停止/错误屏障：显式置位，普通重连、行情恢复或自动解除故障都不能清除。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyBarrier {
    /// 停止屏障：进入 Stopping 时置位，显式 Resume/新运行才解除。
    pub stop: bool,
    /// 账本/校验错误屏障：仅修复校验后由显式 Resume 解除。
    pub journal_failure: bool,
    /// 仍有未知请求或订单待核实：不能宣称停止完成。
    pub pending_verification: bool,
}

/// 主动新运行归档的旧记录：旧持币退出策略管理，未结算项如实保留。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedRun {
    pub run_id: RunId,
    /// 旧持币转入 protected.exited_managed，不作为新运行的卖单来源。
    pub exited_base_qty: BaseQty,
    /// 旧费用/结算未完成项如实标记，未卖出持仓不计为已完成收益。
    pub unsettled_fee_records: u32,
    pub unresolved_slices: u32,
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
    pub barrier: StrategyBarrier,
    /// 已结束的历史运行，供查询；不参与当前网格交易。
    pub archived_runs: Vec<ArchivedRun>,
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
    /// 本次提交的唯一客户端订单 ID；确认时用同一值安装订单记录。
    pub client_order_id: String,
    pub trust: PendingTrust,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellBuy {
    pub key: OrderKey,
    pub status: OrderStatus,
    pub planned_qty: BaseQty,
    /// 归并后的已确认累计成交 = max(逐笔累计, 状态累计)。
    pub filled_qty: BaseQty,
    /// 逐笔 FillObservation 的累计；与状态累计分开记录，避免同一笔重复计量。
    pub fill_cumulative: BaseQty,
    /// 最近一次状态观察报告的累计值。
    pub status_cumulative: Option<BaseQty>,
    /// 买入手续费扣基础币时的累计扣费；净到账 = 累计成交 − 该值（契约 H2）。
    /// 新增字段：旧状态缺字段时按 0 处理，不改既有快照格式语义。
    #[serde(default)]
    pub base_fee_qty: Option<BaseQty>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedRound {
    pub run_id: RunId,
    pub grid_id: GridId,
    pub round: CellRound,
}

/// 一个实际成交份额的完成事实；相同份额的重复通知不增加数量。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SellSlice {
    pub qty: BaseQty,
    pub fee_complete: bool,
    pub settled: bool,
}

/// 独立卖单代次的成交与结算，撤改后保留，迟到完成只影响原代次。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SellAttempt {
    pub order_key: OrderKey,
    pub planned_qty: BaseQty,
    pub filled_qty: BaseQty,
    pub slices: BTreeMap<SliceId, SellSlice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellRound {
    pub round_id: RoundId,
    /// 本轮买入的基础币总量（不变）。
    pub batch_qty: BaseQty,
    /// 仍受策略管理、尚未卖出的基础币；主动结束旧运行时按此量退出管理。
    /// 与 `residual` 不同：`residual` 是不足最小下单要求的残余记录。
    pub remaining_qty: BaseQty,
    pub sell_price: Price,
    pub sell_key: Option<OrderKey>,
    pub sell_terminal: bool,
    pub fee_complete: bool,
    pub slices_total: u32,
    pub slices_settled: u32,
    /// 键为实际发出请求的 client_order_id；汇总完成字段由此计算。
    pub sell_attempts: BTreeMap<String, SellAttempt>,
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
    /// 每格固定投入的计价币金额；补买按候选买价与数量步长重新计算基础币数量。
    pub buy_notional: Option<QuoteAmount>,
    pub cells: BTreeMap<GridId, GridCell>,
    /// 已关闭轮次的历史；关闭时从 cell.round 移出，使该格可开启新一轮。
    pub archived_rounds: Vec<ArchivedRound>,
    /// 提交代次序号：每次新提交生成唯一 client_order_id，永不复用。
    pub submit_seq: u64,
    pub client_id_namespace: String,
    /// 有效待买意图与未知在途单：键为幂等动作键，占位只计一次。
    #[serde(with = "pending_buys_serde")]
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

/// `BTreeMap<ActionKey, _>` 的结构体键不能作为 JSON map key；
/// 用键值对数组保持状态可往返，不改变 `ActionKey` 本身的序列化语义。
mod pending_buys_serde {
    use crate::model::event::ActionKey;
    use crate::model::state::PendingBuy;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S>(
        map: &BTreeMap<ActionKey, PendingBuy>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let entries: Vec<(&ActionKey, &PendingBuy)> = map.iter().collect();
        entries.serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<BTreeMap<ActionKey, PendingBuy>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let entries: Vec<(ActionKey, PendingBuy)> = Vec::deserialize(deserializer)?;
        Ok(entries.into_iter().collect())
    }
}
