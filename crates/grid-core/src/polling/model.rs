use crate::model::CoreError;
use crate::model::amount::{AssetAmount, BaseQty, Price, QuoteAmount};
use crate::model::ids::{AccountKey, FillKey, InstrumentId, OrderKey, StrategyId, TimestampMillis};
use crate::model::order::OrderSide;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderSequence {
    pub prefix: String,
    pub next: u64,
}

impl OrderSequence {
    pub fn allocate(&mut self) -> Result<String, CoreError> {
        if self.prefix.is_empty()
            || !self
                .prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(CoreError::RuleViolation("invalid order prefix".into()));
        }
        let id = format!("{}{}", self.prefix, self.next);
        if id.len() > 36 {
            return Err(CoreError::RuleViolation(
                "client order ID exceeds 36 bytes".into(),
            ));
        }
        let next = self
            .next
            .checked_add(1)
            .ok_or_else(|| CoreError::StateConflict("order sequence exhausted".into()))?;
        self.next = next;
        Ok(id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PollingStatus {
    Prepared,
    Unknown,
    Open,
    PartiallyFilled,
    PendingCancel,
    Filled,
    Canceled,
    Expired,
    Rejected,
}
impl PollingStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Filled | Self::Canceled | Self::Expired | Self::Rejected
        )
    }
}

/// 原币费用，无估值、费率和成本分摊。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawFee {
    pub asset: String,
    pub amount: AssetAmount,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawFill {
    pub key: FillKey,
    pub qty: BaseQty,
    pub quote: QuoteAmount,
    pub fee: Option<RawFee>,
}

/// 最近一次交易请求回执；不把撤单确认当作成交明细完整的证明。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PollingReceipt {
    PlaceAccepted,
    PlaceRejected { reason: PlaceRejection },
    PlaceUnknown,
    CancelConfirmed { filled_qty: BaseQty },
    CancelUnknown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaceRejection {
    MakerWouldTake,
    InsufficientFunds,
    InvalidOrder,
    Unsupported,
    StaleBook,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollingOrder {
    pub key: OrderKey,
    pub side: OrderSide,
    pub target_price: Price,
    pub price: Price,
    pub qty: BaseQty,
    pub listed_at: TimestampMillis,
    pub status: PollingStatus,
    pub request_pending: bool,
    pub cancel_pending: bool,
    #[serde(default)]
    pub last_receipt: Option<PollingReceipt>,
    pub final_qty: Option<BaseQty>,
    pub final_quote: Option<QuoteAmount>,
    pub details_complete: bool,
    pub successor_prepared: bool,
    /// 已终结订单也保留原始成交，以 order + trade ID 去重。
    pub fills: Vec<RawFill>,
}
impl PollingOrder {
    pub fn prepared(
        key: OrderKey,
        side: OrderSide,
        target_price: Price,
        price: Price,
        qty: BaseQty,
        at: TimestampMillis,
    ) -> Self {
        Self {
            key,
            side,
            target_price,
            price,
            qty,
            listed_at: at,
            status: PollingStatus::Prepared,
            request_pending: true,
            cancel_pending: false,
            last_receipt: None,
            final_qty: None,
            final_quote: None,
            details_complete: false,
            successor_prepared: false,
            fills: vec![],
        }
    }
    pub fn gross_qty(&self) -> Result<BaseQty, CoreError> {
        self.fills
            .iter()
            .try_fold(BaseQty::new(Decimal::ZERO)?, |v, f| {
                Ok(v.checked_add(f.qty)?)
            })
    }
    pub fn actual_quote(&self) -> Result<QuoteAmount, CoreError> {
        self.fills
            .iter()
            .try_fold(QuoteAmount::new(Decimal::ZERO)?, |v, f| {
                Ok(v.checked_add(f.quote)?)
            })
    }
    pub fn actual_received(&self) -> Result<Option<BaseQty>, CoreError> {
        let mut base_fee = BaseQty::new(Decimal::ZERO)?;
        for fill in &self.fills {
            let Some(fee) = &fill.fee else {
                return Ok(None);
            };
            if fee.asset == self.key.instrument.base_asset {
                base_fee = base_fee.checked_add(BaseQty::new(fee.amount.get())?)?;
            }
        }
        Ok(Some(self.gross_qty()?.checked_sub(base_fee)?))
    }
    pub fn facts_complete(&self) -> Result<bool, CoreError> {
        Ok(self.status.is_terminal()
            && self.details_complete
            && self.final_qty == Some(self.gross_qty()?)
            && self.final_quote == Some(self.actual_quote()?)
            && self.actual_received()?.is_some())
    }
    /// 反序列化不经过 merge_fill，恢复时必须重新验证原始事实而不是只比较汇总。
    pub(super) fn validate_persisted_facts(&self) -> Result<(), CoreError> {
        if self.qty.get() <= Decimal::ZERO
            || self.final_qty.is_some_and(|q| q > self.qty)
            || (self.status == PollingStatus::Filled && self.final_qty != Some(self.qty))
        {
            return Err(CoreError::AssetAnomaly(
                "invalid persisted order quantity".into(),
            ));
        }
        let mut checked = self.clone();
        checked.fills.clear();
        for fill in &self.fills {
            let count = checked.fills.len();
            checked.merge_fill(fill)?;
            if checked.fills.len() == count {
                return Err(CoreError::AssetAnomaly(
                    "duplicate persisted fill identity".into(),
                ));
            }
        }
        let quote = self.actual_quote()?;
        if self.final_quote.is_some_and(|q| quote > q) {
            return Err(CoreError::AssetAnomaly(
                "persisted fills exceed final quote".into(),
            ));
        }
        Ok(())
    }
    /// 失败时不安装任何局部事实。允许 None → Some，禁止冲突事实覆盖。
    pub fn merge_fill(&mut self, fill: &RawFill) -> Result<(), CoreError> {
        if fill.key.account != self.key.account
            || fill.key.instrument != self.key.instrument
            || fill.key.client_order_id != self.key.client_order_id
            || fill.key.exchange_fill_id.is_empty()
            || fill.qty.get() <= Decimal::ZERO
            || fill.quote.get() <= Decimal::ZERO
        {
            return Err(CoreError::AssetAnomaly("invalid or foreign fill".into()));
        }
        if let Some(fee) = &fill.fee
            && (fee.asset.is_empty()
                || (self.side == OrderSide::Buy
                    && fee.asset == self.key.instrument.base_asset
                    && fee.amount.get() > fill.qty.get()))
        {
            return Err(CoreError::AssetAnomaly("invalid fill fee".into()));
        }
        let mut candidate = self.clone();
        if let Some(old) = candidate.fills.iter_mut().find(|f| f.key == fill.key) {
            if old.qty != fill.qty
                || old.quote != fill.quote
                || (old.fee.is_some() && fill.fee.is_some() && old.fee != fill.fee)
            {
                return Err(CoreError::AssetAnomaly("conflicting fill fact".into()));
            }
            if old.fee.is_none() {
                old.fee = fill.fee.clone();
            }
        } else {
            candidate.fills.push(fill.clone());
        }
        if candidate.gross_qty()? > candidate.qty
            || candidate
                .final_qty
                .is_some_and(|q| candidate.gross_qty().is_ok_and(|g| g > q))
        {
            return Err(CoreError::AssetAnomaly(
                "fills exceed order quantity".into(),
            ));
        }
        *self = candidate;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GridPhase {
    Idle,
    BuyOpen,
    AwaitingSell,
    SellOpen,
    AwaitingRebuy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollingBatch {
    pub buy_order_id: String,
    pub gross_qty: BaseQty,
    pub actual_received: BaseQty,
    pub actual_buy_quote: QuoteAmount,
    /// 买入事实完整后只计算一次，替换单不再乘比例。
    pub planned_sell: BaseQty,
    pub sold_qty: BaseQty,
    pub retained: BaseQty,
    pub dust: BaseQty,
    pub target_price: Price,
    pub sell_order_ids: Vec<String>,
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollingCell {
    pub phase: GridPhase,
    pub buy_order_id: Option<String>,
    pub batch_index: Option<usize>,
    pub manual_cancelled: bool,
}
impl Default for PollingCell {
    fn default() -> Self {
        Self {
            phase: GridPhase::Idle,
            buy_order_id: None,
            batch_index: None,
            manual_cancelled: false,
        }
    }
}

/// 可序列化的单策略事实；账户 JSON 封装和原子写入由阶段 2 实现。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollingState {
    pub account: AccountKey,
    pub strategy_id: StrategyId,
    pub instrument: InstrumentId,
    pub config_fingerprint: String,
    pub prices: Vec<Price>,
    pub stopped: bool,
    pub sequence: OrderSequence,
    pub initialized: bool,
    /// 已准备过买单的最低格索引；无活动买单时从其下方继续补，原格返买不抬高它。
    pub lowest_buy_index: Option<usize>,
    pub cells: Vec<PollingCell>,
    pub orders: Vec<PollingOrder>,
    pub batches: Vec<PollingBatch>,
}
