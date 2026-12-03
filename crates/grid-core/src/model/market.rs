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
    /// None 表示交易所禁用对应价格边界；旧持久化规则缺字段时保持无边界。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_price: Option<Price>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_price: Option<Price>,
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

impl InstrumentRules {
    pub fn allows_price(&self, price: Price) -> bool {
        self.min_price.is_none_or(|min| price >= min)
            && self.max_price.is_none_or(|max| price <= max)
    }
}
