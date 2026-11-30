//! 领域模型导出。

pub mod amount;
pub mod batch;
pub mod event;
pub mod ids;
pub mod market;
pub mod order;
pub mod state;

pub use amount::AmountError;

use std::fmt;

/// 领域层统一错误：汇总数值、规则、状态及资产异常。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoreError {
    /// 精确金额构造或运算失败。
    Amount(AmountError),
    /// 规则或配置校验失败。
    RuleViolation(String),
    /// 状态转换冲突。
    StateConflict(String),
    /// 资产归属、守恒或上限被破坏。
    AssetAnomaly(String),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Amount(e) => write!(f, "amount error: {e}"),
            Self::RuleViolation(s) => write!(f, "rule violation: {s}"),
            Self::StateConflict(s) => write!(f, "state conflict: {s}"),
            Self::AssetAnomaly(s) => write!(f, "asset anomaly: {s}"),
        }
    }
}

impl std::error::Error for CoreError {}

impl From<AmountError> for CoreError {
    fn from(value: AmountError) -> Self {
        Self::Amount(value)
    }
}
