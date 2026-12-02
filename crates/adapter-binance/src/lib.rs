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
pub mod rules;
pub mod transport;

use binance_sdk::config::ConfigurationRestApi;
use binance_sdk::spot::rest_api::RestApi;
use exchange_api::{
    AdapterError, AdapterEventStream, AdapterFuture, BalanceSnapshot, CancelObservation,
    Capabilities, ExchangeAdapter, FillPage, OrderDraft, OrderFillQuery, PreparedOrder,
    QueryObservation, SubmitObservation, SubscriptionRequest, ValidationResult,
};
use grid_core::fees::FeeEstimate;
use grid_core::model::ids::{InstrumentId, OrderKey};
use grid_core::model::market::{BookSnapshot, InstrumentRules};

use crate::config::{BinanceConfig, Clock};
use crate::error::ConfigError;

/// 阶段 3 唯一对外入口；持有 REST 客户端、注入时钟与显式端点。
pub struct BinanceAdapter {
    rest: RestApi,
    config: BinanceConfig,
    clock: Clock,
}

impl BinanceAdapter {
    pub fn new(config: BinanceConfig) -> Result<Self, ConfigError> {
        config.validate()?;
        let clock = config.clock.clone();
        let rest_config = ConfigurationRestApi::builder()
            .api_key(config.credentials.api_key.clone())
            .api_secret(config.credentials.api_secret.clone())
            .base_path(config.endpoints.rest.clone())
            // 契约 F3：SDK 对 GET/DELETE 的自动重试也关闭，撤单不交给 SDK 重发。
            .retries(0)
            .timestamp_provider(clock.provider())
            .build()
            .map_err(|e| ConfigError::Invalid(format!("build rest configuration: {e}")))?;
        Ok(Self {
            rest: RestApi::new(rest_config),
            config,
            clock,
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

    fn unsupported<T>(&self) -> AdapterFuture<'_, T> {
        Box::pin(async { Err(AdapterError::Unsupported) })
    }
}

impl ExchangeAdapter for BinanceAdapter {
    fn capabilities(&self) -> Capabilities {
        Capabilities::all()
    }

    fn instrument_rules<'a>(
        &'a self,
        _instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, InstrumentRules> {
        self.unsupported()
    }

    fn best_book<'a>(&'a self, _instrument: &'a InstrumentId) -> AdapterFuture<'a, BookSnapshot> {
        self.unsupported()
    }

    fn balances(&self) -> AdapterFuture<'_, Vec<BalanceSnapshot>> {
        self.unsupported()
    }

    fn estimate_fees<'a>(&'a self, _order: &'a OrderDraft) -> AdapterFuture<'a, FeeEstimate> {
        self.unsupported()
    }

    fn validate_order<'a>(&'a self, draft: &'a OrderDraft) -> AdapterFuture<'a, ValidationResult> {
        Box::pin(async move { rules::validate_order(&self.rest, draft, self.clock()).await })
    }

    fn place_maker<'a>(
        &'a self,
        _request: &'a PreparedOrder,
    ) -> AdapterFuture<'a, SubmitObservation> {
        self.unsupported()
    }

    fn query_order<'a>(&'a self, _key: &'a OrderKey) -> AdapterFuture<'a, QueryObservation> {
        self.unsupported()
    }

    fn cancel_order<'a>(&'a self, _key: &'a OrderKey) -> AdapterFuture<'a, CancelObservation> {
        self.unsupported()
    }

    fn order_fills<'a>(&'a self, _query: &'a OrderFillQuery) -> AdapterFuture<'a, FillPage> {
        self.unsupported()
    }

    fn subscribe(&self, _request: SubscriptionRequest) -> AdapterFuture<'_, AdapterEventStream> {
        self.unsupported()
    }
}
