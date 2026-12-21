//! 配置错误与协议错误分类。

use std::fmt;

use exchange_api::AdapterError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    MissingEndpoint(String),
    Invalid(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::MissingEndpoint(name) => write!(f, "missing explicit endpoint: {name}"),
            ConfigError::Invalid(detail) => write!(f, "invalid adapter configuration: {detail}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// SDK 错误归一化后的类别。不同入口据此决定「明确拒单 / 结果未知 / 可重试」。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorClass {
    NotFound,
    MakerWouldTake,
    InsufficientFunds,
    DefinitivelyRejected,
    RateLimited { retry_after_ms: u64 },
    LocalDeferred { retry_after_ms: u64 },
    Unauthorized,
    Unsupported,
    OutcomeUnknown,
    Unavailable(String),
}

impl ErrorClass {
    /// 转成标准 Adapter 错误；结果未知在交易入口另作处理（转成 `OutcomeUnknown` 观察）。
    pub fn into_adapter_error(self) -> AdapterError {
        match self {
            ErrorClass::NotFound => AdapterError::Unavailable("order not found".to_owned()),
            ErrorClass::MakerWouldTake => AdapterError::MakerWouldTake,
            ErrorClass::InsufficientFunds => AdapterError::InsufficientFunds,
            ErrorClass::DefinitivelyRejected => {
                AdapterError::InvalidOrder("order rejected by exchange".to_owned())
            }
            ErrorClass::RateLimited { retry_after_ms } => {
                AdapterError::RateLimited { retry_after_ms }
            }
            ErrorClass::LocalDeferred { retry_after_ms } => {
                AdapterError::LocalDeferred { retry_after_ms }
            }
            ErrorClass::Unauthorized => AdapterError::Unauthorized,
            ErrorClass::Unsupported => AdapterError::Unsupported,
            ErrorClass::OutcomeUnknown => AdapterError::OutcomeUnknown,
            ErrorClass::Unavailable(detail) => AdapterError::Unavailable(detail),
        }
    }
}
