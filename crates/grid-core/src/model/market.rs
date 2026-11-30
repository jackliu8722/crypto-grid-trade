//! 市场类型、交易规则与带接收时间的盘口快照。

use crate::model::amount::{BaseQty, Price, QuoteAmount};
use crate::model::ids::{InstrumentId, TimestampMillis};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MarketKind {
    Spot,
    Perpetual,
}

/// 静态交易规则；动态限制由 Adapter 的 validate_order 返回。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstrumentRules {
    pub price_tick: Price,
    pub qty_step: BaseQty,
    pub min_qty: BaseQty,
    pub max_qty: BaseQty,
    pub min_quote_amount: QuoteAmount,
    pub max_quote_amount: QuoteAmount,
}

/// 盘口快照，带本地接收时间；新鲜度由运行时判断。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookSnapshot {
    pub instrument: InstrumentId,
    pub best_bid: Price,
    pub best_ask: Price,
    pub received_at: TimestampMillis,
}
