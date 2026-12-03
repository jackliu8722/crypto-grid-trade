//! 对象安全的统一 `ExchangeAdapter` 接口。
//!
//! 使用装箱、Send 的 Future 保持动态分发；输入借用覆盖 Future 生命周期。

use crate::types::*;
use grid_core::fees::FeeEstimate;
use grid_core::model::ids::{InstrumentId, OrderKey};
use grid_core::model::market::{BookSnapshot, InstrumentRules};
use std::future::Future;
use std::pin::Pin;

pub type AdapterFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, AdapterError>> + Send + 'a>>;

pub trait ExchangeAdapter: Send + Sync {
    fn capabilities(&self) -> Capabilities;

    fn instrument_rules<'a>(
        &'a self,
        instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, InstrumentRules>;

    fn best_book<'a>(&'a self, instrument: &'a InstrumentId) -> AdapterFuture<'a, BookSnapshot>;

    /// 账户多资产余额快照；一次返回基础币、计价币及手续费资产，避免单资产歧义。
    fn balances(&self) -> AdapterFuture<'_, Vec<BalanceSnapshot>>;

    fn estimate_fees<'a>(&'a self, order: &'a OrderDraft) -> AdapterFuture<'a, FeeEstimate>;

    fn validate_order<'a>(&'a self, order: &'a OrderDraft) -> AdapterFuture<'a, ValidationResult>;

    fn place_maker<'a>(
        &'a self,
        request: &'a PreparedOrder,
    ) -> AdapterFuture<'a, SubmitObservation>;

    /// 当前标的全部挂单。调用方只跟踪本地已知订单，不接管人工单。
    /// 查询失败必须返回 Err，不能伪装为空列表。
    fn open_orders<'a>(
        &'a self,
        instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, Vec<OrderSnapshot>>;

    fn query_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, QueryObservation>;

    fn cancel_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, CancelObservation>;

    fn order_fills<'a>(&'a self, query: &'a OrderFillQuery) -> AdapterFuture<'a, FillPage>;

    fn subscribe(&self, request: SubscriptionRequest) -> AdapterFuture<'_, AdapterEventStream>;
}
