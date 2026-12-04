//! 统一 Adapter 类型：能力、规则、观察结果、事件与错误分型。
//!
//! 全部使用核心领域模型，不含交易所原生字段、状态码或响应结构。

use grid_core::fees::ActualFee;
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::ids::{AttemptId, FillKey, InstrumentId, OrderKey, TimestampMillis};
use grid_core::model::market::BookSnapshot;
use grid_core::model::order::OrderSide;
use grid_core::model::state::OrderStatus;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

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
    /// 可检测健康的私有事件流。
    pub healthy_private_stream: bool,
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
            healthy_private_stream: true,
        }
    }

    pub fn without_maker() -> Self {
        Self {
            maker_only: false,
            ..Self::all()
        }
    }
}

/// 统一错误分类（技术设计第 7.1 节）。字符串只保留脱敏诊断，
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

/// 动态校验结果：可提交或稳定的拒绝原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationResult {
    Allowed,
    Rejected(ValidationReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationReason {
    MakerWouldTake,
    BelowMinimum,
    AboveMaximum,
    PriceStep,
    QtyStep,
    Unsupported,
    Unavailable,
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
    pub fee: Option<ActualFee>,
    pub at: TimestampMillis,
}

/// 成交分页带下一页游标与完整性；`complete=false` 时不能据「已 FILLED」结算费用。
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscriptionRequest {
    pub instruments: Vec<InstrumentId>,
    pub private_stream: bool,
}

/// 标准事件：行情、订单、成交、余额与连接健康。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdapterEvent {
    Book(BookSnapshot),
    Order(OrderSnapshot),
    Fill(FillRecord),
    Balance(BalanceSnapshot),
    Health { connected: bool },
}

/// 可控事件流：由 Adapter 显式排队，或由后台连接持续写入（`shared`）。
#[derive(Clone, Debug)]
pub struct AdapterEventStream {
    events: VecDeque<AdapterEvent>,
    shared: Option<Arc<Mutex<SharedQueue>>>,
}

#[derive(Debug)]
struct SharedQueue {
    events: VecDeque<AdapterEvent>,
    capacity: usize,
    /// 队列溢出时不静默丢弃：下一次读取先报告不健康，由恢复流程重新核实。
    unhealthy: bool,
}

/// 后台连接写入端；可由任意线程持有。
#[derive(Clone, Debug)]
pub struct AdapterEventSender {
    queue: Arc<Mutex<SharedQueue>>,
}

impl AdapterEventSender {
    /// 队列已满时返回 false，并把流标记为不健康。
    pub fn push(&self, event: AdapterEvent) -> bool {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if queue.events.len() >= queue.capacity {
            queue.unhealthy = true;
            return false;
        }
        queue.events.push_back(event);
        true
    }

    /// 主动报告连接不健康（断开、订阅失效、队列溢出）。
    pub fn mark_unhealthy(&self) {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.unhealthy = true;
    }
}

impl AdapterEventStream {
    pub fn new(events: Vec<AdapterEvent>) -> Self {
        Self {
            events: events.into(),
            shared: None,
        }
    }

    /// 增量的共享有界队列：后台线程写入，`next_event()` 非阻塞读取。
    /// 既有 `new(events)` 的语义不变。
    pub fn shared(capacity: usize) -> (Self, AdapterEventSender) {
        let queue = Arc::new(Mutex::new(SharedQueue {
            events: VecDeque::new(),
            capacity,
            unhealthy: false,
        }));
        (
            Self {
                events: VecDeque::new(),
                shared: Some(queue.clone()),
            },
            AdapterEventSender { queue },
        )
    }

    pub fn next_event(&mut self) -> Option<AdapterEvent> {
        if let Some(shared) = &self.shared {
            let mut queue = shared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(event) = queue.events.pop_front() {
                return Some(event);
            }
            if queue.unhealthy {
                queue.unhealthy = false;
                return Some(AdapterEvent::Health { connected: false });
            }
            return None;
        }
        self.events.pop_front()
    }

    pub fn remaining(&self) -> usize {
        match &self.shared {
            Some(shared) => shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .events
                .len(),
            None => self.events.len(),
        }
    }
}

impl PartialEq for AdapterEventStream {
    fn eq(&self, other: &Self) -> bool {
        // 共享流按内容比较；不比较内部队列句柄。
        self.events == other.events && self.shared.is_none() && other.shared.is_none()
    }
}

impl Eq for AdapterEventStream {}
