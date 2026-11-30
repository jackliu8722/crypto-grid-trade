//! 身份与显式时间；标识由调用方注入，核心不读取时间或生成随机数。

use crate::model::market::MarketKind;
use serde::{Deserialize, Serialize};
use std::fmt;

/// 显式注入的毫秒时间戳；核心不读取墙上时钟。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TimestampMillis(pub u64);

macro_rules! string_id {
    ($(#[$attr:meta])* $name:ident) => {
        $(#[$attr])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

string_id!(
    /// 配置中的稳定策略标识。
    StrategyId
);
string_id!(
    /// 一次策略运行记录。
    RunId
);
string_id!(
    /// 固定价格表中的网格区间编号。
    GridId
);
string_id!(
    /// 网格区间的买卖轮次。
    RoundId
);
string_id!(
    /// 本地业务动作身份。
    IntentId
);
string_id!(
    /// 意图的一次实际外部提交。
    AttemptId
);
string_id!(
    /// 买入批次。
    BatchId
);
string_id!(
    /// 独立结算份额。
    SliceId
);
string_id!(
    /// 一次资金或来源预占。
    ReservationId
);

/// 账户身份：交易所 + 账户 + 市场，不含凭证。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AccountKey {
    pub exchange_id: String,
    pub account_id: String,
    pub market: MarketKind,
}

impl AccountKey {
    pub fn new(
        exchange_id: impl Into<String>,
        account_id: impl Into<String>,
        market: MarketKind,
    ) -> Self {
        Self {
            exchange_id: exchange_id.into(),
            account_id: account_id.into(),
            market,
        }
    }
}

/// 标准交易标的；原生交易对格式留在 Adapter。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct InstrumentId {
    pub base_asset: String,
    pub quote_asset: String,
    pub market: MarketKind,
}

impl InstrumentId {
    pub fn new(
        base_asset: impl Into<String>,
        quote_asset: impl Into<String>,
        market: MarketKind,
    ) -> Self {
        Self {
            base_asset: base_asset.into(),
            quote_asset: quote_asset.into(),
            market,
        }
    }
}

/// 订单身份：账户、标的、客户端订单 ID 与可空的交易所订单 ID。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OrderKey {
    pub account: AccountKey,
    pub instrument: InstrumentId,
    pub client_order_id: String,
    pub exchange_order_id: Option<String>,
}

impl OrderKey {
    pub fn new(
        account: AccountKey,
        instrument: InstrumentId,
        client_order_id: impl Into<String>,
        exchange_order_id: Option<String>,
    ) -> Self {
        Self {
            account,
            instrument,
            client_order_id: client_order_id.into(),
            exchange_order_id,
        }
    }

    /// 精确归属匹配：不接受相似前缀，也不接受仅有相似客户端 ID 的陌生订单。
    pub fn matches(&self, other: &OrderKey) -> bool {
        self.account == other.account
            && self.instrument == other.instrument
            && self.client_order_id == other.client_order_id
            && (self.exchange_order_id.is_none()
                || other.exchange_order_id.is_none()
                || self.exchange_order_id == other.exchange_order_id)
    }
}

/// 成交身份：交易所成交 ID 不假设跨标的全局唯一。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FillKey {
    pub account: AccountKey,
    pub instrument: InstrumentId,
    pub client_order_id: String,
    pub exchange_fill_id: String,
}

impl FillKey {
    pub fn new(
        account: AccountKey,
        instrument: InstrumentId,
        client_order_id: impl Into<String>,
        exchange_fill_id: impl Into<String>,
    ) -> Self {
        Self {
            account,
            instrument,
            client_order_id: client_order_id.into(),
            exchange_fill_id: exchange_fill_id.into(),
        }
    }
}
