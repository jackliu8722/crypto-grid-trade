use std::collections::VecDeque;
use std::future::{pending, ready};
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    OpenOrders(InstrumentId),
    Query(OrderKey),
    Fills(OrderFillQuery),
    Book(InstrumentId),
    Rules(InstrumentId),
    Place,
    Cancel,
}

type PlaceHook = Box<dyn Fn(&PreparedOrder, usize) -> SubmitObservation + Send>;

struct State {
    place_hook: Option<PlaceHook>,
    place_count: usize,
    calls: Vec<Call>,
    hangs: VecDeque<Call>,
    book_delay_ms: u64,
    // None 表示永不返回；用 Tokio 虚拟时间检验超时，不使用 sleep。
    opens: VecDeque<Option<Result<Vec<exchange_api::OrderSnapshot>, AdapterError>>>,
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
                place_hook: None,
                place_count: 0,
                calls: vec![],
                hangs: VecDeque::new(),
                book_delay_ms: 0,
                opens: VecDeque::new(),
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

    pub fn on_place(
        &self,
        hook: impl Fn(&PreparedOrder, usize) -> SubmitObservation + Send + 'static,
    ) {
        self.state.lock().unwrap().place_hook = Some(Box::new(hook));
    }
    pub fn hang_next(&self, call: Call) {
        self.state.lock().unwrap().hangs.push_back(call);
    }
    pub fn set_book_delay(&self, ms: u64) {
        self.state.lock().unwrap().book_delay_ms = ms;
    }
    fn hangs(&self, call: Call) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.hangs.front() == Some(&call) {
            state.hangs.pop_front();
            true
        } else {
            false
        }
    }
    pub fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }

    pub fn push_open(&self, value: Result<Vec<exchange_api::OrderSnapshot>, AdapterError>) {
        self.state.lock().unwrap().opens.push_back(Some(value));
    }

    pub fn push_open_timeout(&self) {
        self.state.lock().unwrap().opens.push_back(None);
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
        instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, InstrumentRules> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(Call::Rules(instrument.clone()));
        if self.hangs(Call::Rules(instrument.clone())) {
            return Box::pin(pending());
        }
        let result = self
            .state
            .lock()
            .unwrap()
            .rules
            .clone()
            .ok_or_else(|| AdapterError::Unavailable("rules not configured".to_owned()));
        Box::pin(ready(result))
    }

    fn best_book<'a>(&'a self, instrument: &'a InstrumentId) -> AdapterFuture<'a, BookSnapshot> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(Call::Book(instrument.clone()));
        if self.hangs(Call::Book(instrument.clone())) {
            return Box::pin(pending());
        }
        let delay = self.state.lock().unwrap().book_delay_ms;
        let result = self
            .state
            .lock()
            .unwrap()
            .book
            .clone()
            .ok_or_else(|| AdapterError::Unavailable("book not configured".to_owned()));
        if delay == 0 {
            Box::pin(ready(result))
        } else {
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                result
            })
        }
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
        request: &'a PreparedOrder,
    ) -> AdapterFuture<'a, SubmitObservation> {
        self.state.lock().unwrap().calls.push(Call::Place);
        if self.hangs(Call::Place) {
            return Box::pin(pending());
        }
        let mut state = self.state.lock().unwrap();
        let index = state.place_count;
        state.place_count += 1;
        let result = if let Some(hook) = &state.place_hook {
            Ok(hook(request, index))
        } else {
            take(&mut state.submits, "place_maker")
        };
        Box::pin(ready(result))
    }

    fn open_orders<'a>(
        &'a self,
        instrument: &'a InstrumentId,
    ) -> AdapterFuture<'a, Vec<exchange_api::OrderSnapshot>> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(Call::OpenOrders(instrument.clone()));
        match state.opens.pop_front() {
            Some(Some(result)) => Box::pin(ready(result)),
            Some(None) => Box::pin(pending()),
            None => Box::pin(ready(Err(AdapterError::Unsupported))),
        }
    }

    fn query_order<'a>(&'a self, key: &'a OrderKey) -> AdapterFuture<'a, QueryObservation> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(Call::Query(key.clone()));
        if self.hangs(Call::Query(key.clone())) {
            return Box::pin(pending());
        }
        let result = take(&mut self.state.lock().unwrap().queries, "query_order");
        Box::pin(ready(result))
    }

    fn cancel_order<'a>(&'a self, _key: &'a OrderKey) -> AdapterFuture<'a, CancelObservation> {
        self.state.lock().unwrap().calls.push(Call::Cancel);
        if self.hangs(Call::Cancel) {
            return Box::pin(pending());
        }
        let result = take(&mut self.state.lock().unwrap().cancels, "cancel_order");
        Box::pin(ready(result))
    }

    fn order_fills<'a>(&'a self, query: &'a OrderFillQuery) -> AdapterFuture<'a, FillPage> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(Call::Fills(query.clone()));
        if self.hangs(Call::Fills(query.clone())) {
            return Box::pin(pending());
        }
        let result = take(&mut self.state.lock().unwrap().fills, "order_fills");
        Box::pin(ready(result))
    }

    fn subscribe(&self, _request: SubscriptionRequest) -> AdapterFuture<'_, AdapterEventStream> {
        let result = take(&mut self.state.lock().unwrap().subscriptions, "subscribe");
        Box::pin(ready(result))
    }
}
