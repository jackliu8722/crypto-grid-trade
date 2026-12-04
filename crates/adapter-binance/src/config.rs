//! 显式配置：端点、凭证、注入时钟。
//!
//! 契约 F1：REST 端点必须显式提供，不能使用 SDK 的默认生产端点。
//! 契约 F2：凭证只在 Adapter 实例内，`Debug` 输出脱敏。

use std::fmt;
use std::sync::Arc;

use crate::error::ConfigError;
use grid_core::model::ids::AccountKey;

/// 注入的毫秒时钟：生产用系统时钟，测试用固定值。
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> u64 + Send + Sync>);

impl Clock {
    pub fn new(source: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        Self(source)
    }

    /// 默认系统时钟（仅生产配置使用；测试不得依赖墙上时钟）。
    pub fn system() -> Self {
        Self(Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
                .unwrap_or(0)
        }))
    }

    pub fn fixed(value: u64) -> Self {
        Self(Arc::new(move || value))
    }

    pub fn now_ms(&self) -> u64 {
        (self.0)()
    }

    /// SDK 签名时间戳也取自同一个注入时钟（契约 F4）。
    pub fn provider(&self) -> Arc<dyn Fn() -> u64 + Send + Sync> {
        self.0.clone()
    }
}

impl fmt::Debug for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Clock(<injected>)")
    }
}

/// REST 端点必须注入；WS 字段仅为旧流接口保留，不参与 REST 构造校验。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    pub rest: String,
    pub ws_streams: String,
    pub ws_api: String,
}

/// 凭证；`Debug` 只报告存在性，不输出值。
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub api_key: String,
    pub api_secret: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("api_key", &"<redacted>")
            .field("api_secret", &"<redacted>")
            .finish()
    }
}

/// Adapter 构造所需的全部外部输入。
#[derive(Clone, Debug)]
pub struct BinanceConfig {
    /// 本地账户标签；用于构造 `OrderKey`，不发送到交易所。
    pub account: AccountKey,
    pub endpoints: Endpoints,
    pub credentials: Credentials,
    pub clock: Clock,
}

impl BinanceConfig {
    /// 端点必须非空且带合法 scheme + host；凭证必须存在。
    pub fn validate(&self) -> Result<(), ConfigError> {
        let name = "rest";
        let url = &self.endpoints.rest;
        if url.is_empty() {
            return Err(ConfigError::MissingEndpoint(name.to_owned()));
        }
        if url.chars().any(|ch| ch.is_whitespace() || ch.is_control())
            || url.contains('?')
            || url.contains('#')
        {
            return Err(ConfigError::Invalid("rest is not a valid HTTP URL".into()));
        }
        let (scheme, rest) = url
            .split_once("://")
            .ok_or_else(|| ConfigError::Invalid("rest is not a valid URL".into()))?;
        let authority = rest.split('/').next().unwrap_or("");
        if !matches!(scheme, "http" | "https")
            || authority.is_empty()
            || authority.contains('@')
            || !valid_host_port(authority)
        {
            return Err(ConfigError::Invalid("rest is not a valid HTTP URL".into()));
        }
        if self.account.exchange_id.is_empty() || self.account.account_id.is_empty() {
            return Err(ConfigError::Invalid("account must be present".into()));
        }
        if self.credentials.api_key.is_empty() || self.credentials.api_secret.is_empty() {
            return Err(ConfigError::Invalid(
                "credentials must be present".to_owned(),
            ));
        }
        Ok(())
    }
}

fn valid_host_port(authority: &str) -> bool {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return false;
        };
        if host.is_empty() {
            return false;
        }
        if after.is_empty() {
            return true;
        }
        return after
            .strip_prefix(':')
            .is_some_and(|port| !port.is_empty() && port.parse::<u16>().is_ok());
    }
    match authority.split_once(':') {
        Some((host, port)) => !host.is_empty() && !port.is_empty() && port.parse::<u16>().is_ok(),
        None => !authority.is_empty(),
    }
}
