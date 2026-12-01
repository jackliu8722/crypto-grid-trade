use std::collections::VecDeque;
use std::future::ready;
use std::sync::Mutex;

use exchange_api::{
    AdapterError, AdapterEventStream, AdapterFuture, BalanceSnapshot, CancelObservation,
    Capabilities, ExchangeAdapter, FillPage, OrderDraft, OrderFillQuery, PreparedOrder,
    QueryObservation, SubmitObservation, SubscriptionRequest, ValidationResult,
};
use grid_core::fees::FeeEstimate;
use grid_core::model::ids::{InstrumentId, OrderKey};
use grid_core::model::market::{BookSnapshot, InstrumentRules};

type Queue<T> = VecDeque<Result<T, AdapterError>>;

fn take<T>(queue: &mut Queue<T>, what: &str) -> Result<T, AdapterError> {
    queue
        .pop_front()
        .unwrap_or_else(|| Err(AdapterError::Unavailable(format!("{what} queue exhausted"))))
}

struct State {
    submits: Queue<SubmitObservation>,
    queries: Queue<QueryObservation>,
    cancels: Queue<CancelObservation>,
    fills: Queue<FillPage>,
    balances: Queue<Vec<BalanceSnapshot>>,
    subscriptions: Queue<AdapterEventStream>,
    rules: Option<InstrumentRules>,
    book: Option<BookSnapshot>,
    estimates: Queue<FeeEstimate>,
    validations: Queue<ValidationResult>,
    capabilities: Capabilities,
}

pub struct MockAdapter {
    state: Mutex<State>,
}

impl Default for MockAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl MockAdapter {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                submits: VecDeque::new(),
                queries: VecDeque::new(),
                cancels: VecDeque::new(),
                fills: VecDeque::new(),
                balances: VecDeque::new(),
                subscriptions: VecDeque::new(),
                rules: None,
                book: None,
                estimates: VecDeque::new(),
                validations: VecDeque::new(),
                capabilities: Capabilities::all(),
            }),
        }
    }

    pub fn push_submit(&self, value: Result<SubmitObservation, AdapterError>) {
        self.state.lock().unwrap().submits.push_back(value);
    }

    pub fn push_query(&self, value: Result<QueryObservation, AdapterError>) {
        self.state.lock().unwrap().queries.push_back(value);
    }

    pub fn push_cancel(&self, value: Result<CancelObservation, AdapterError>) {
        self.state.lock().unwrap().cancels.push_back(value);
    }

    pub fn push_fills(&self, value: Result<FillPage, AdapterError>) {
        self.state.lock().unwrap().fills.push_back(value);
    }

    pub fn push_balances(&self, value: Result<Vec<BalanceSnapshot>, AdapterError>) {
        self.state.lock().unwrap().balances.push_back(value);
    }

    pub fn push_subscription(&self, value: Result<AdapterEventStream, AdapterError>) {
        self.state.lock().unwrap().subscriptions.push_back(value);
    }

    pub fn set_rules(&self, value: InstrumentRules) {
        self.state.lock().unwrap().rules = Some(value);
    }

    pub fn set_book(&self, value: BookSnapshot) {
        self.state.lock().unwrap().book = Some(value);
    }

    pub fn set_capabilities(&self, value: Capabilities) {
        self.state.lock().unwrap().capabilities = value;
    }

    pub fn push_estimate(&self, value: FeeEstimate) {
        self.state.lock().unwrap().estimates.push_back(Ok(value));
    }

    pub fn push_validation(&self, value: ValidationResult) {
        self.state.lock().unwrap().validations.push_back(Ok(value));
    }
}

impl ExchangeAdapter for MockAdapter {
    fn capabilities(&self) -> Capabilities {
        self.state.lock().unwrap().capabilities.clone()
    }

    fn instrument_rules<'a>(
        &'a self,
        _instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, InstrumentRules> {
        let result = self
            .state
            .lock()
            .unwrap()
            .rules
            .clone()
            .ok_or_else(|| AdapterError::Unavailable("rules not configured".to_owned()));
        Box::pin(ready(result))
    }

    fn best_book<'a>(&'a self, _instrument: &'a InstrumentId) -> AdapterFuture<'a, BookSnapshot> {
        let result = self
            .state
            .lock()
            .unwrap()
            .book
            .clone()
            .ok_or_else(|| AdapterError::Unavailable("book not configured".to_owned()));
        Box::pin(ready(result))
    }

    fn balances(&self) -> AdapterFuture<'_, Vec<BalanceSnapshot>> {
        let result = take(&mut self.state.lock().unwrap().balances, "balances");
        Box::pin(ready(result))
    }

    fn estimate_fees<'a>(&'a self, _order: &'a OrderDraft) -> AdapterFuture<'a, FeeEstimate> {
        let result = take(&mut self.state.lock().unwrap().estimates, "estimate_fees");
        Box::pin(ready(result))
    }

    fn validate_order<'a>(&'a self, _order: &'a OrderDraft) -> AdapterFuture<'a, ValidationResult> {
        let result = take(
            &mut self.state.lock().unwrap().validations,
            "validate_order",
        );
        Box::pin(ready(result))
    }

    fn place_maker<'a>(
        &'a self,
        _request: &'a PreparedOrder,
    ) -> AdapterFuture<'a, SubmitObservation> {
        let result = take(&mut self.state.lock().unwrap().submits, "place_maker");
        Box::pin(ready(result))
    }

    fn query_order<'a>(&'a self, _key: &'a OrderKey) -> AdapterFuture<'a, QueryObservation> {
        let result = take(&mut self.state.lock().unwrap().queries, "query_order");
        Box::pin(ready(result))
    }

    fn cancel_order<'a>(&'a self, _key: &'a OrderKey) -> AdapterFuture<'a, CancelObservation> {
        let result = take(&mut self.state.lock().unwrap().cancels, "cancel_order");
        Box::pin(ready(result))
    }

    fn order_fills<'a>(&'a self, _query: &'a OrderFillQuery) -> AdapterFuture<'a, FillPage> {
        let result = take(&mut self.state.lock().unwrap().fills, "order_fills");
        Box::pin(ready(result))
    }

    fn subscribe(&self, _request: SubscriptionRequest) -> AdapterFuture<'_, AdapterEventStream> {
        let result = take(&mut self.state.lock().unwrap().subscriptions, "subscribe");
        Box::pin(ready(result))
    }
}
