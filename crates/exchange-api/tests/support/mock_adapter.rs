//! 可控模拟 Adapter：显式安排每个接口的返回值与事件，记录全部调用。

#![allow(dead_code)]

use exchange_api::*;
use grid_core::fees::FeeEstimate;
use grid_core::model::ids::{InstrumentId, OrderKey};
use grid_core::model::market::{BookSnapshot, InstrumentRules};
use std::collections::VecDeque;
use std::sync::Mutex;

/// 调用记录：请求类型、标识、价格、数量、查询对象及撤单对象。
/// 只记录测试数据；不含 URL、凭证或生产入口。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    InstrumentRules { instrument: InstrumentId },
    BestBook { instrument: InstrumentId },
    Balances,
    EstimateFees { order: OrderDraft },
    ValidateOrder { order: OrderDraft },
    PlaceMaker { request: PreparedOrder },
    OpenOrders { instrument: InstrumentId },
    QueryOrder { key: OrderKey },
    CancelOrder { key: OrderKey },
    OrderFills { query: OrderFillQuery },
    Subscribe { request: SubscriptionRequest },
}

#[derive(Default)]
struct Queues {
    rules: VecDeque<Result<InstrumentRules, AdapterError>>,
    books: VecDeque<Result<BookSnapshot, AdapterError>>,
    balances: VecDeque<Result<Vec<BalanceSnapshot>, AdapterError>>,
    fees: VecDeque<Result<FeeEstimate, AdapterError>>,
    validations: VecDeque<Result<ValidationResult, AdapterError>>,
    submits: VecDeque<Result<SubmitObservation, AdapterError>>,
    open_orders: VecDeque<Result<Vec<OrderSnapshot>, AdapterError>>,
    queries: VecDeque<Result<QueryObservation, AdapterError>>,
    cancels: VecDeque<Result<CancelObservation, AdapterError>>,
    fill_pages: VecDeque<Result<FillPage, AdapterError>>,
    streams: VecDeque<Result<Vec<AdapterEvent>, AdapterError>>,
}

#[derive(Default)]
struct MockState {
    queues: Queues,
    calls: Vec<Call>,
}

pub struct MockAdapter {
    pub capabilities: Capabilities,
    /// 仅作为模拟原生符号映射数据；标准契约不使用交易所字符串。
    pub native_symbol: String,
    state: Mutex<MockState>,
}

impl MockAdapter {
    pub fn new(capabilities: Capabilities, native_symbol: impl Into<String>) -> Self {
        Self {
            capabilities,
            native_symbol: native_symbol.into(),
            state: Mutex::new(MockState::default()),
        }
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }

    pub fn arrange_rules(&self, v: Result<InstrumentRules, AdapterError>) {
        self.state.lock().unwrap().queues.rules.push_back(v);
    }

    pub fn arrange_book(&self, v: Result<BookSnapshot, AdapterError>) {
        self.state.lock().unwrap().queues.books.push_back(v);
    }

    /// 模拟交易所原生符号映射；符号不匹配不能送入标准盘口。
    pub fn arrange_native_book(
        &self,
        native: &str,
        snapshot: BookSnapshot,
    ) -> Result<(), AdapterError> {
        if native != self.native_symbol {
            return Err(AdapterError::InvalidOrder("unmapped native symbol".into()));
        }
        self.arrange_book(Ok(snapshot));
        Ok(())
    }

    pub fn arrange_balances(&self, v: Result<Vec<BalanceSnapshot>, AdapterError>) {
        self.state.lock().unwrap().queues.balances.push_back(v);
    }

    pub fn arrange_fees(&self, v: Result<FeeEstimate, AdapterError>) {
        self.state.lock().unwrap().queues.fees.push_back(v);
    }

    pub fn arrange_validation(&self, v: Result<ValidationResult, AdapterError>) {
        self.state.lock().unwrap().queues.validations.push_back(v);
    }

    pub fn arrange_submit(&self, v: Result<SubmitObservation, AdapterError>) {
        self.state.lock().unwrap().queues.submits.push_back(v);
    }

    pub fn arrange_open_orders(&self, v: Result<Vec<OrderSnapshot>, AdapterError>) {
        self.state.lock().unwrap().queues.open_orders.push_back(v);
    }

    pub fn arrange_query(&self, v: Result<QueryObservation, AdapterError>) {
        self.state.lock().unwrap().queues.queries.push_back(v);
    }

    pub fn arrange_cancel(&self, v: Result<CancelObservation, AdapterError>) {
        self.state.lock().unwrap().queues.cancels.push_back(v);
    }

    pub fn arrange_fills(&self, v: Result<FillPage, AdapterError>) {
        self.state.lock().unwrap().queues.fill_pages.push_back(v);
    }

    pub fn arrange_stream(&self, v: Result<Vec<AdapterEvent>, AdapterError>) {
        self.state.lock().unwrap().queues.streams.push_back(v);
    }

    fn record(&self, call: Call) {
        self.state.lock().unwrap().calls.push(call);
    }

    fn pop<T>(
        &self,
        method: &'static str,
        get: impl FnOnce(&mut Queues) -> &mut VecDeque<Result<T, AdapterError>>,
    ) -> Result<T, AdapterError> {
        let mut state = self.state.lock().unwrap();
        match get(&mut state.queues).pop_front() {
            Some(value) => value,
            None => Err(AdapterError::Unavailable(format!(
                "mock queue exhausted: {method}"
            ))),
        }
    }
}

impl ExchangeAdapter for MockAdapter {
    fn capabilities(&self) -> Capabilities {
        self.capabilities.clone()
    }

    fn instrument_rules<'a>(
        &'a self,
        instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, InstrumentRules> {
        self.record(Call::InstrumentRules {
            instrument: instrument.clone(),
        });
        let result = self.pop("instrument_rules", |q| &mut q.rules);
        Box::pin(async move { result })
    }

    fn best_book<'a>(&'a self, instrument: &'a InstrumentId) -> AdapterFuture<'a, BookSnapshot> {
        self.record(Call::BestBook {
            instrument: instrument.clone(),
        });
        let result = self.pop("best_book", |q| &mut q.books);
        Box::pin(async move { result })
    }

    fn balances(&self) -> AdapterFuture<'_, Vec<BalanceSnapshot>> {
        self.record(Call::Balances);
        let result = self.pop("balances", |q| &mut q.balances);
        Box::pin(async move { result })
    }

    fn estimate_fees<'a>(&'a self, order: &'a OrderDraft) -> AdapterFuture<'a, FeeEstimate> {
        self.record(Call::EstimateFees {
            order: order.clone(),
        });
        let result = self.pop("estimate_fees", |q| &mut q.fees);
        Box::pin(async move { result })
    }

    fn validate_order<'a>(&'a self, order: &'a OrderDraft) -> AdapterFuture<'a, ValidationResult> {
        self.record(Call::ValidateOrder {
            order: order.clone(),
        });
        if !self.capabilities.maker_only {
            return Box::pin(async move {
                Ok(ValidationResult::Rejected(ValidationReason::Unsupported))
            });
        }
        let result = self.pop("validate_order", |q| &mut q.validations);
        Box::pin(async move { result })
    }

    fn place_maker<'a>(
        &'a self,
        request: &'a PreparedOrder,
    ) -> AdapterFuture<'a, SubmitObservation> {
        self.record(Call::PlaceMaker {
            request: request.clone(),
        });
        if !self.capabilities.maker_only {
            return Box::pin(async move { Err(AdapterError::Unsupported) });
        }
        let result = self.pop("place_maker", |q| &mut q.submits);
        Box::pin(async move { result })
    }

    fn open_orders<'a>(
        &'a self,
        instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, Vec<OrderSnapshot>> {
        self.record(Call::OpenOrders {
            instrument: instrument.clone(),
        });
        let result = self.pop("open_orders", |q| &mut q.open_orders);
        Box::pin(async move { result })
    }

    fn query_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, QueryObservation> {
        self.record(Call::QueryOrder { key: key.clone() });
        let result = self.pop("query_order", |q| &mut q.queries);
        Box::pin(async move { result })
    }

    fn cancel_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, CancelObservation> {
        self.record(Call::CancelOrder { key: key.clone() });
        let result = self.pop("cancel_order", |q| &mut q.cancels);
        Box::pin(async move { result })
    }

    fn order_fills<'a>(&'a self, query: &'a OrderFillQuery) -> AdapterFuture<'a, FillPage> {
        self.record(Call::OrderFills {
            query: query.clone(),
        });
        let result = self.pop("order_fills", |q| &mut q.fill_pages);
        Box::pin(async move { result })
    }

    fn subscribe(&self, request: SubscriptionRequest) -> AdapterFuture<'_, AdapterEventStream> {
        self.record(Call::Subscribe {
            request: request.clone(),
        });
        let result = self
            .pop("subscribe", |q| &mut q.streams)
            .map(AdapterEventStream::new);
        Box::pin(async move { result })
    }
}
