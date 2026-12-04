//! Binance 现货 Adapter：把 `exchange-api` 标准契约接到官方 `binance-sdk`。
//!
//! 本 crate 只做协议转换：标识、规则、REST、行情与私有流、错误分类。
//! 不含网格业务逻辑，不含凭证字面量，不读写本地事件账本。
//! 端点必须显式注入，SDK 默认的生产端点不会被使用。
//!
//! Task 1 骨架：只建立依赖、显式配置、凭证脱敏与能力声明；具体协议映射由后续任务填充。

pub mod config;
pub mod error;
pub mod mapping;
pub mod models;
pub mod rate_limit;
pub mod rest;
pub mod rules;
pub mod streams;
pub mod transport;

use std::sync::Arc;

use binance_sdk::config::ConfigurationRestApi;
use binance_sdk::spot::rest_api::RestApi;
use exchange_api::{
    AdapterEventStream, AdapterFuture, BalanceSnapshot, CancelObservation, Capabilities,
    ExchangeAdapter, FillPage, OrderDraft, OrderFillQuery, PreparedOrder, QueryObservation,
    SubmitObservation, SubscriptionRequest, ValidationResult,
};
use grid_core::fees::FeeEstimate;
use grid_core::model::ids::{InstrumentId, OrderKey};
use grid_core::model::market::{BookSnapshot, InstrumentRules};

use crate::config::{BinanceConfig, Clock};
use crate::error::ConfigError;
use crate::rate_limit::SharedRateLimiter;
use crate::transport::TransportCtx;

/// 阶段 3 唯一对外入口；持有 REST 客户端、注入时钟、显式端点与可选共享限频器。
pub struct BinanceAdapter {
    rest: RestApi,
    config: BinanceConfig,
    clock: Clock,
    limiter: Option<Arc<SharedRateLimiter>>,
}

impl BinanceAdapter {
    pub fn new(config: BinanceConfig) -> Result<Self, ConfigError> {
        Self::with_request_timeout(config, 5_000)
    }

    /// 使用显式毫秒超时构造 REST 客户端；SDK 自动重试保持关闭。
    pub fn with_request_timeout(
        config: BinanceConfig,
        request_timeout_ms: u64,
    ) -> Result<Self, ConfigError> {
        Self::build(config, request_timeout_ms, None)
    }

    /// 使用显式超时与进程共享内存限频器构造 REST 客户端；多账户可注入同一限频实例。
    pub fn with_rate_limiter(
        config: BinanceConfig,
        request_timeout_ms: u64,
        limiter: Arc<SharedRateLimiter>,
    ) -> Result<Self, ConfigError> {
        Self::build(config, request_timeout_ms, Some(limiter))
    }

    fn build(
        config: BinanceConfig,
        request_timeout_ms: u64,
        limiter: Option<Arc<SharedRateLimiter>>,
    ) -> Result<Self, ConfigError> {
        if request_timeout_ms == 0 {
            return Err(ConfigError::Invalid(
                "request timeout must be positive".into(),
            ));
        }
        config.validate()?;
        let clock = config.clock.clone();
        let rest_config = ConfigurationRestApi::builder()
            .api_key(config.credentials.api_key.clone())
            .api_secret(config.credentials.api_secret.clone())
            .base_path(config.endpoints.rest.clone())
            .timeout(request_timeout_ms)
            // 契约 F3：SDK 对 GET/DELETE 的自动重试也关闭，撤单不交给 SDK 重发。
            .retries(0)
            .timestamp_provider(clock.provider())
            .build()
            .map_err(|e| ConfigError::Invalid(format!("build rest configuration: {e}")))?;
        Ok(Self {
            rest: RestApi::new(rest_config),
            config,
            clock,
            limiter,
        })
    }

    pub fn config(&self) -> &BinanceConfig {
        &self.config
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn rest(&self) -> &RestApi {
        &self.rest
    }

    pub fn rate_limiter(&self) -> Option<&Arc<SharedRateLimiter>> {
        self.limiter.as_ref()
    }

    fn transport(&self) -> TransportCtx<'_> {
        TransportCtx {
            rest: &self.rest,
            account: &self.config.account,
            clock: &self.clock,
            limiter: self.limiter.as_ref(),
        }
    }
}

impl ExchangeAdapter for BinanceAdapter {
    fn capabilities(&self) -> Capabilities {
        Capabilities::all()
    }

    fn instrument_rules<'a>(
        &'a self,
        instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, InstrumentRules> {
        Box::pin(async move { rules::instrument_rules(&self.transport(), instrument).await })
    }

    fn best_book<'a>(&'a self, instrument: &'a InstrumentId) -> AdapterFuture<'a, BookSnapshot> {
        Box::pin(async move { rest::best_book(&self.transport(), instrument).await })
    }

    fn balances(&self) -> AdapterFuture<'_, Vec<BalanceSnapshot>> {
        Box::pin(async move { rest::balances(&self.transport()).await })
    }

    fn estimate_fees<'a>(&'a self, order: &'a OrderDraft) -> AdapterFuture<'a, FeeEstimate> {
        Box::pin(async move { rest::estimate_fees(&self.transport(), order).await })
    }

    fn validate_order<'a>(&'a self, draft: &'a OrderDraft) -> AdapterFuture<'a, ValidationResult> {
        Box::pin(async move { rules::validate_order(&self.transport(), draft).await })
    }

    fn place_maker<'a>(
        &'a self,
        request: &'a PreparedOrder,
    ) -> AdapterFuture<'a, SubmitObservation> {
        Box::pin(async move { rest::place_maker(&self.transport(), request).await })
    }

    fn open_orders<'a>(
        &'a self,
        instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, Vec<exchange_api::OrderSnapshot>> {
        Box::pin(async move { rest::open_orders(&self.transport(), instrument).await })
    }

    fn query_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, QueryObservation> {
        Box::pin(async move { rest::query_order(&self.transport(), key).await })
    }

    fn cancel_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, CancelObservation> {
        Box::pin(async move { rest::cancel_order(&self.transport(), key).await })
    }

    fn order_fills<'a>(&'a self, query: &'a OrderFillQuery) -> AdapterFuture<'a, FillPage> {
        Box::pin(async move { rest::order_fills(&self.transport(), query).await })
    }

    fn subscribe(&self, request: SubscriptionRequest) -> AdapterFuture<'_, AdapterEventStream> {
        Box::pin(async move { Ok(streams::subscribe(&self.config, request)) })
    }
}
