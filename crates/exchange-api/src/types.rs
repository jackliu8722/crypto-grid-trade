//! 统一 Adapter 类型：能力、规则、观察结果与错误分型。
//!
//! 全部使用核心领域模型，不含交易所原生字段、状态码或响应结构。

use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::ids::{AttemptId, FillKey, InstrumentId, OrderKey, TimestampMillis};
use grid_core::model::order::OrderSide;
use grid_core::model::state::OrderStatus;
use grid_core::polling::RawFee;

/// 必需能力；缺能力在启动前明确拒绝对应策略，不伪造能力。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// 交易所原生 maker-only / post-only 下单能力。
    pub maker_only: bool,
    /// 客户端标识查单。
    pub client_id_query: bool,
    /// 单订单最终状态。
    pub final_order_status: bool,
    /// 成交数量、金额与手续费资产。
    pub fill_fees: bool,
    /// 带有效时间的盘口。
    pub fresh_book: bool,
    /// 可用/锁定余额。
    pub balances: bool,
}

impl Capabilities {
    pub fn all() -> Self {
        Self {
            maker_only: true,
            client_id_query: true,
            final_order_status: true,
            fill_fees: true,
            fresh_book: true,
            balances: true,
        }
    }

    pub fn without_maker() -> Self {
        Self {
            maker_only: false,
            ..Self::all()
        }
    }
}

/// 统一错误分类。字符串只保留脱敏诊断，
/// 核心不按交易所文本消息驱动交易重试。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdapterError {
    MakerWouldTake,
    InsufficientFunds,
    RateLimited {
        retry_after_ms: u64,
    },
    /// 仅发送前在本地限频准入时产生：保证未发起任何网络请求，可按原意图延后重发。
    LocalDeferred {
        retry_after_ms: u64,
    },
    InvalidOrder(String),
    Unauthorized,
    Unavailable(String),
    OutcomeUnknown,
    Unsupported,
}

/// 核心提交给 Adapter 的订单草稿；Adapter 不得暗改价格、数量或方向。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderDraft {
    pub instrument: InstrumentId,
    pub side: OrderSide,
    pub price: Price,
    pub qty: BaseQty,
}

/// 已生成本地标识、准备提交的订单；AttemptId 用于未知结果时查原请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedOrder {
    pub draft: OrderDraft,
    pub client_order_id: String,
    pub attempt_id: AttemptId,
}

/// 下单观察：已接受、明确拒绝、结果未知三态分明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitObservation {
    Accepted { key: OrderKey },
    DefinitivelyRejected { reason: RejectReason },
    OutcomeUnknown { attempt_id: AttemptId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    MakerWouldTake,
    InsufficientFunds,
    InvalidOrder,
    Unsupported,
}

/// 查单标准状态快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderSnapshot {
    pub original_qty: BaseQty,
    pub side: OrderSide,
    /// 交易所报告的订单价格；MARKET 等订单可为零，不是成交均价。
    pub price: rust_decimal::Decimal,
    pub key: OrderKey,
    pub status: OrderStatus,
    pub filled_qty: BaseQty,
    pub cumulative_quote: QuoteAmount,
}

/// Found / NotFound 是查询结果；查询异常另用 `AdapterError`，两者不混淆。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryObservation {
    Found(Box<OrderSnapshot>),
    NotFound,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CancelObservation {
    Canceled {
        key: OrderKey,
        final_filled_qty: BaseQty,
    },
    NotFound,
    OutcomeUnknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderFillQuery {
    pub key: OrderKey,
    pub cursor: Option<String>,
}

/// 单笔成交明细；费用缺失如实以 `None` 上报，不填充零值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FillRecord {
    pub fill_key: FillKey,
    pub qty: BaseQty,
    pub quote: QuoteAmount,
    pub fee: Option<RawFee>,
    pub at: TimestampMillis,
}

/// 成交分页带下一页游标与完整性；`complete=false` 时不能据「已 FILLED」完成轮次。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FillPage {
    pub fills: Vec<FillRecord>,
    pub next_cursor: Option<String>,
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BalanceSnapshot {
    pub asset: String,
    pub free: QuoteAmount,
    pub locked: QuoteAmount,
}
