//! 买入批次、卖出分配、结算份额与网格轮次；来源必须关联归属。

use crate::model::amount::{BaseQty, QuoteAmount, QuotePnl, RetentionRatio};
use crate::model::ids::{BatchId, GridId, IntentId, OrderKey, ReservationId, RoundId, SliceId};
use crate::model::order::Ownership;
use crate::model::state::SettlementStatus;
use serde::{Deserialize, Serialize};

/// 来源引用：账户、标的、运行及批次，不来自账户总余额。
pub type SourceRef = Ownership;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuyBatch {
    pub id: BatchId,
    pub source: SourceRef,
    pub gross_qty: BaseQty,
    pub net_qty: BaseQty,
    pub cost: QuoteAmount,
    pub fee: QuoteAmount,
    pub allocated_qty: BaseQty,
    pub allocated_cost: QuoteAmount,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SellAllocation {
    pub reservation_id: ReservationId,
    pub source: SourceRef,
    pub source_qty: BaseQty,
    pub cost_share: QuoteAmount,
    pub planned_sell_qty: BaseQty,
    pub planned_retained_qty: BaseQty,
    pub fee_reserve: QuoteAmount,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettlementSlice {
    pub id: SliceId,
    pub source: SourceRef,
    pub status: SettlementStatus,
    pub actual_sell_qty: BaseQty,
    pub actual_retained_qty: BaseQty,
    pub net_surplus: QuotePnl,
    pub target_retention_ratio: RetentionRatio,
    /// 目标留币量（clamp 与量化前），用于记录比例偏差。
    pub target_retained_qty: BaseQty,
    /// 本份额已消耗成本。
    pub used_cost: QuoteAmount,
    /// 仍受管理的待售数量（不含已结算留币）。
    pub remaining_qty: BaseQty,
    /// 仍受管理的待售成本。
    pub remaining_cost: QuoteAmount,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridRound {
    pub grid_id: GridId,
    pub round_id: RoundId,
    pub buy_order: Option<OrderKey>,
    pub batch_id: Option<BatchId>,
    pub sell_intent: Option<IntentId>,
    pub rebuy_requested: bool,
}
