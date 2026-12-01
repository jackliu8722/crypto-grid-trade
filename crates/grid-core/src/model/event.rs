//! 动作类型、幂等动作键、输入事件、领域事件与待执行动作。
//!
//! 输入事件携带显式注入的标识与时间；核心不读取时钟、不生成随机数。

use crate::model::amount::{BaseQty, Price, QuoteAmount};
use crate::model::ids::{
    AccountKey, AttemptId, FillKey, GridId, InstrumentId, OrderKey, RoundId, RunId, SliceId,
    StrategyId, TimestampMillis,
};
use crate::model::market::{BookSnapshot, InstrumentRules};
use crate::model::order::{FillObservation, OrderSide, StatusObservation};
use crate::model::state::{Lifecycle, WaitReason};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ActionKind {
    NewBuy,
    SourceSell,
    ReplaceSell,
    Query,
    Cancel,
}

/// 幂等键：RunId + GridId + RoundId + ActionKind（技术设计第 4.3 节）。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ActionKey {
    pub run_id: RunId,
    pub grid_id: GridId,
    pub round_id: RoundId,
    pub action: ActionKind,
}

/// 显式注入的输入事件标识，用于幂等去重；新标识由测试驱动器提供。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EventId(pub String);

impl EventId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EventId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// 一次外部动作的结果（由调用方显式注入）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionOutcome {
    Confirmed,
    DefinitivelyRejected,
    SentUnknown,
    /// 查询旧请求仍 NotFound：保持隔离，不创建新 ID 重发。
    StillNotFound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DomainEventKind {
    Started,
    BuyIntentCreated,
    BottomBuyCreated,
    RebuyCreated,
    GapRecorded,
    BuyFilled,
    BuyPartiallyFilled,
    BuyCanceled,
    FillObserved,
    SellIntentCreated,
    SellTerminal,
    SettlementCompleted,
    FeeCompleted,
    RoundClosed,
    IntentInvalidated,
    StaleObservation,
    UnknownOrderIgnored,
    EnvironmentObserved,
    RepriceRequested,
    CancelPrepared,
    ReplacementPlaced,
    MakerRejected,
    LifecycleChanged(Lifecycle),
    Waiting(WaitReason),
}

/// 领域事件：始终带运行、格、轮与动作键。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainEvent {
    pub event_id: EventId,
    pub run_id: RunId,
    pub grid_id: GridId,
    pub round_id: RoundId,
    pub action_key: ActionKey,
    pub kind: DomainEventKind,
}

/// 待执行动作：maker 下单、查单、撤单、成交明细查询、余额刷新。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExternalAction {
    PlaceMakerOrder {
        action_key: ActionKey,
        side: OrderSide,
        price: Price,
        qty: BaseQty,
        client_order_id: String,
        /// 恒为 true：所有下单动作都使用交易所原生 maker-only / post-only 能力。
        maker_only: bool,
    },
    QueryOrder {
        action_key: ActionKey,
        key: OrderKey,
    },
    CancelOrder {
        action_key: ActionKey,
        key: OrderKey,
    },
    QueryFillDetails {
        action_key: ActionKey,
        fill: FillKey,
    },
    RefreshBalance {
        action_key: ActionKey,
        account: AccountKey,
    },
}

impl ExternalAction {
    pub fn action_key(&self) -> &ActionKey {
        match self {
            Self::PlaceMakerOrder { action_key, .. }
            | Self::QueryOrder { action_key, .. }
            | Self::CancelOrder { action_key, .. }
            | Self::QueryFillDetails { action_key, .. }
            | Self::RefreshBalance { action_key, .. } => action_key,
        }
    }
}

/// 启动选格结果：价格点与单格数量由调用方显式注入。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuyPoint {
    pub price: Price,
    pub qty: BaseQty,
    pub client_order_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observation {
    Order(StatusObservation),
    Fill(FillObservation),
    BuyPartiallyFilled {
        grid_id: GridId,
        filled_qty: BaseQty,
    },
    SellTerminal {
        run_id: RunId,
        grid_id: GridId,
        round_id: RoundId,
        order_key: OrderKey,
        final_filled_qty: BaseQty,
        residual: BaseQty,
    },
    SettlementCompleted {
        run_id: RunId,
        grid_id: GridId,
        round_id: RoundId,
        order_key: OrderKey,
        slice_id: SliceId,
        qty: BaseQty,
    },
    FeeCompleted {
        run_id: RunId,
        grid_id: GridId,
        round_id: RoundId,
        order_key: OrderKey,
        slice_id: SliceId,
        qty: BaseQty,
    },
    /// 卖单确认挂出（maker-only）：携带目标价、实际挂价、确认时间与新代次标识。
    SellListed {
        grid_id: GridId,
        round_id: RoundId,
        target_price: Price,
        listed_price: Price,
        qty: BaseQty,
        listed_at_ms: u64,
        wait_ms: u64,
        generation: u32,
        client_order_id: String,
        attempt_id: AttemptId,
        order_key: OrderKey,
    },
    /// 撤单/终结观察：terminal=false 表示响应丢失、状态未知，禁止替换。
    CancelOutcome {
        /// 本次撤单的确切代次，不能把旧回执套到替换单。
        order_key: OrderKey,
        grid_id: GridId,
        round_id: RoundId,
        terminal: bool,
        final_filled_qty: BaseQty,
        fees_complete: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvironmentChange {
    Book(BookSnapshot),
    Health {
        healthy: bool,
    },
    Balance,
    Time(TimestampMillis),
    /// 静态/动态交易规则，由调用方显式注入，核心不写死交易所精度。
    Rules(InstrumentRules),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlCommand {
    Stop,
    /// 停止进度确认：本策略订单全部终结、无未知请求时才允许进入 Stopped。
    StopProgress {
        all_orders_terminal: bool,
        no_unknown_requests: bool,
    },
    Resume,
    ManualRecover,
    /// 异常停机恢复完成：核实已知订单与费用后转 Running，并按当前盘口合并候选。
    RecoverComplete,
    /// 账本/校验错误屏障：repaired=false 置位，true 表示校验已修复（仍需显式 Resume）。
    JournalFault {
        repaired: bool,
    },
    EndAndRebuild {
        grid_quote_amount: QuoteAmount,
        run_id: RunId,
        prices: Vec<Price>,
        initial_buy_levels: u32,
    },
    ActionResult {
        action_key: ActionKey,
        outcome: ActionOutcome,
        /// 每次回执必须绑定实际提交身份；尚未知交易所 ID 时只保留客户端 ID。
        order_key: OrderKey,
    },
    CheckMinimum,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    Start {
        rules: InstrumentRules,
        grid_quote_amount: QuoteAmount,
        event_id: EventId,
        strategy: StrategyId,
        run_id: RunId,
        instrument: InstrumentId,
        prices: Vec<Price>,
        initial_buy_levels: u32,
        buy_points: Vec<BuyPoint>,
    },
    Observation {
        event_id: EventId,
        strategy: StrategyId,
        observation: Observation,
    },
    Environment {
        event_id: EventId,
        strategy: StrategyId,
        change: EnvironmentChange,
    },
    Control {
        event_id: EventId,
        strategy: StrategyId,
        command: ControlCommand,
    },
    ManualCancel {
        event_id: EventId,
        strategy: StrategyId,
        grid_id: GridId,
        has_asset: bool,
        all_buys_canceled: bool,
    },
    UnknownOrder {
        event_id: EventId,
        strategy: StrategyId,
        key: OrderKey,
    },
}

impl InputEvent {
    pub fn event_id(&self) -> &EventId {
        match self {
            Self::Start { event_id, .. }
            | Self::Observation { event_id, .. }
            | Self::Environment { event_id, .. }
            | Self::Control { event_id, .. }
            | Self::ManualCancel { event_id, .. }
            | Self::UnknownOrder { event_id, .. } => event_id,
        }
    }

    pub fn strategy(&self) -> &StrategyId {
        match self {
            Self::Start { strategy, .. }
            | Self::Observation { strategy, .. }
            | Self::Environment { strategy, .. }
            | Self::Control { strategy, .. }
            | Self::ManualCancel { strategy, .. }
            | Self::UnknownOrder { strategy, .. } => strategy,
        }
    }
}
