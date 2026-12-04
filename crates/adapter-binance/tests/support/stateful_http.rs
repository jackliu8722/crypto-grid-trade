//! A local venue owns its own order book and trade history. Tests change exchange facts,
//! never inject runtime/domain observations.
use super::mock_http::{MockExchange, MockResponse, RecordedRequest};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

type Observer = Arc<dyn Fn(&RecordedRequest) + Send + Sync>;

#[derive(Clone)]
struct Symbol {
    base: String,
    bid: Decimal,
    ask: Decimal,
    min_qty: Decimal,
    min_notional: Decimal,
}
#[derive(Clone)]
struct Order {
    symbol: String,
    client: String,
    id: u64,
    side: String,
    price: Decimal,
    qty: Decimal,
    status: String,
    trades: Vec<Value>,
}
impl Order {
    fn executed(&self) -> Decimal {
        self.trades
            .iter()
            .map(|t| decimal(t["qty"].as_str().unwrap()))
            .sum()
    }
    fn response(&self) -> Value {
        let quote: Decimal = self
            .trades
            .iter()
            .map(|t| decimal(t["quoteQty"].as_str().unwrap()))
            .sum();
        json!({"symbol":self.symbol,"orderId":self.id,"clientOrderId":self.client,
            "side":self.side,"price":self.price.to_string(),"origQty":self.qty.to_string(),
            "executedQty":self.executed().to_string(),"cummulativeQuoteQty":quote.to_string(),"status":self.status})
    }
}
struct Fault {
    method: String,
    path: String,
    symbol: String,
    response: MockResponse,
    accept: bool,
}
struct State {
    symbols: BTreeMap<String, Symbol>,
    orders: BTreeMap<String, Order>,
    hidden: BTreeSet<String>,
    next_order: u64,
    next_trade: u64,
    faults: VecDeque<Fault>,
    observer: Option<Observer>,
    cancel_fills: BTreeMap<String, (String, String, String)>,
}

pub struct Venue {
    pub http: MockExchange,
    state: Arc<Mutex<State>>,
}
impl Venue {
    pub fn new() -> Self {
        let state = Arc::new(Mutex::new(State {
            symbols: BTreeMap::new(),
            orders: BTreeMap::new(),
            hidden: BTreeSet::new(),
            next_order: 1,
            next_trade: 1,
            faults: VecDeque::new(),
            observer: None,
            cancel_fills: BTreeMap::new(),
        }));
        let shared = state.clone();
        let http = MockExchange::start_handler(move |request| {
            let (response, observer) = {
                let mut state = shared.lock().unwrap();
                let path = request.target.split('?').next().unwrap();
                let p = params(request);
                let symbol = p.get("symbol").map(String::as_str).unwrap_or("");
                let fault = state
                    .faults
                    .iter()
                    .position(|f| {
                        f.method == request.method && f.path == path && f.symbol == symbol
                    })
                    .and_then(|i| state.faults.remove(i));
                let response = match fault {
                    Some(f) => {
                        if f.accept {
                            let _ = state.respond(request);
                        }
                        f.response
                    }
                    None => state.respond(request),
                };
                (response, state.observer.clone())
            };
            if let Some(observer) = observer {
                observer(request);
            }
            response
        });
        Self { http, state }
    }
    pub fn symbol(&self, symbol: &str, base: &str) {
        self.state.lock().unwrap().symbols.insert(
            symbol.into(),
            Symbol {
                base: base.into(),
                bid: decimal("945"),
                ask: decimal("970"),
                min_qty: decimal("0.001"),
                min_notional: Decimal::ONE,
            },
        );
    }
    pub fn book(&self, symbol: &str, bid: &str, ask: &str) {
        let mut state = self.state.lock().unwrap();
        let s = state.symbols.get_mut(symbol).unwrap();
        s.bid = decimal(bid);
        s.ask = decimal(ask);
    }
    pub fn fill(&self, client: &str, qty: &str, asset: Option<&str>, fee: &str) {
        self.state.lock().unwrap().fill(client, qty, asset, fee);
    }
    pub fn fill_during_cancel(&self, client: &str, qty: &str, asset: &str, fee: &str) {
        self.state
            .lock()
            .unwrap()
            .cancel_fills
            .insert(client.into(), (qty.into(), asset.into(), fee.into()));
    }

    pub fn complete_fee(&self, client: &str, index: usize, asset: &str, amount: &str) {
        let mut state = self.state.lock().unwrap();
        let t = &mut state.orders.get_mut(client).unwrap().trades[index];
        t["commissionAsset"] = json!(asset);
        t["commission"] = json!(amount);
    }
    pub fn hide(&self, client: &str, hidden: bool) {
        let mut state = self.state.lock().unwrap();
        if hidden {
            state.hidden.insert(client.into());
        } else {
            state.hidden.remove(client);
        }
    }
    pub fn fault(
        &self,
        method: &str,
        path: &str,
        symbol: &str,
        response: MockResponse,
        accept: bool,
    ) {
        self.state.lock().unwrap().faults.push_back(Fault {
            method: method.into(),
            path: path.into(),
            symbol: symbol.into(),
            response,
            accept,
        });
    }
    pub fn observe(&self, observer: impl Fn(&RecordedRequest) + Send + Sync + 'static) {
        self.state.lock().unwrap().observer = Some(Arc::new(observer));
    }
    pub fn clear_observer(&self) {
        self.state.lock().unwrap().observer = None;
    }
    pub fn move_after_next_book(&self, symbol: &str, bid: &str, ask: &str) {
        let state = self.state.clone();
        let symbol = symbol.to_owned();
        let bid = decimal(bid);
        let ask = decimal(ask);
        let once = std::sync::atomic::AtomicBool::new(false);
        self.observe(move |r| {
            if r.target.starts_with("/api/v3/ticker/bookTicker?")
                && params(r)["symbol"] == symbol
                && !once.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let mut state = state.lock().unwrap();
                let s = state.symbols.get_mut(&symbol).unwrap();
                s.bid = bid;
                s.ask = ask;
            }
        });
    }
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.http.requests()
    }
    pub fn posts(&self) -> Vec<RecordedRequest> {
        self.requests()
            .into_iter()
            .filter(|r| r.method == "POST")
            .collect()
    }
    pub fn active(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .orders
            .values()
            .filter(|o| matches!(o.status.as_str(), "NEW" | "PARTIALLY_FILLED"))
            .map(|o| o.client.clone())
            .collect()
    }
}
impl State {
    fn fill(&mut self, client: &str, qty: &str, asset: Option<&str>, fee: &str) {
        let trade_id = self.next_trade;
        self.next_trade += 1;
        let o = self.orders.get_mut(client).unwrap();
        assert!(o.status == "NEW" || o.status == "PARTIALLY_FILLED");
        let qty = decimal(qty);
        assert!(qty > Decimal::ZERO && o.executed() + qty <= o.qty);
        let mut trade = json!({"id":trade_id,"orderId":o.id,"symbol":o.symbol,
            "price":o.price.to_string(),"qty":qty.to_string(),"quoteQty":(qty*o.price).to_string(),
            "commission":fee,"time":100000,"isBuyer":o.side=="BUY","isMaker":true});
        if let Some(asset) = asset {
            trade["commissionAsset"] = json!(asset);
        }
        o.trades.push(trade);
        o.status = if o.executed() == o.qty {
            "FILLED"
        } else {
            "PARTIALLY_FILLED"
        }
        .into();
    }
    fn respond(&mut self, r: &RecordedRequest) -> MockResponse {
        let path = r.target.split('?').next().unwrap();
        let p = params(r);
        let sym = p.get("symbol").map(String::as_str).unwrap_or("");
        let Some(s) = self.symbols.get(sym).cloned() else {
            return MockResponse::binance_error(400, -1121, "Invalid symbol.");
        };
        let response = match (r.method.as_str(), path) {
            ("GET", "/api/v3/openOrders") => json!(
                self.orders
                    .values()
                    .filter(|o| o.symbol == sym
                        && !self.hidden.contains(&o.client)
                        && matches!(o.status.as_str(), "NEW" | "PARTIALLY_FILLED"))
                    .map(Order::response)
                    .collect::<Vec<_>>()
            ),
            ("GET", "/api/v3/exchangeInfo") => json!({
                "rateLimits": [
                    {"rateLimitType":"REQUEST_WEIGHT","interval":"MINUTE","intervalNum":1,"limit":6000},
                    {"rateLimitType":"ORDERS","interval":"SECOND","intervalNum":10,"limit":100},
                    {"rateLimitType":"RAW_REQUESTS","interval":"MINUTE","intervalNum":5,"limit":61000}
                ],
                "symbols":[{
                "symbol":sym,"baseAsset":s.base,"quoteAsset":"USDT","status":"TRADING",
                "isSpotTradingAllowed":true,"permissions":["SPOT"],"orderTypes":["LIMIT_MAKER"],
                "filters":[{"filterType":"PRICE_FILTER","minPrice":"0","maxPrice":"0","tickSize":"0.01"},
                    {"filterType":"LOT_SIZE","minQty":s.min_qty.to_string(),"maxQty":"1000","stepSize":"0.001"},
                    {"filterType":"NOTIONAL","minNotional":s.min_notional.to_string(),"maxNotional":"1000000"}]}]}),
            ("GET", "/api/v3/ticker/bookTicker") => {
                json!({"symbol":sym,"bidPrice":s.bid.to_string(),"askPrice":s.ask.to_string()})
            }
            ("GET", "/api/v3/myTrades") => {
                let id: u64 = p["orderId"].parse().unwrap();
                let from: u64 = p["fromId"].parse().unwrap();
                let limit: usize = p["limit"].parse().unwrap();
                json!(
                    self.orders
                        .values()
                        .filter(|o| o.symbol == sym && o.id == id)
                        .flat_map(|o| &o.trades)
                        .filter(|t| t["id"].as_u64().unwrap() >= from)
                        .take(limit)
                        .cloned()
                        .collect::<Vec<_>>()
                )
            }
            ("GET" | "DELETE", "/api/v3/order") => {
                let client = p.get("origClientOrderId").unwrap();
                if r.method == "DELETE"
                    && let Some((qty, asset, fee)) = self.cancel_fills.remove(client)
                {
                    self.fill(client, &qty, Some(&asset), &fee);
                }
                if self.hidden.contains(client) {
                    return not_found();
                }
                let Some(order) = self.orders.get_mut(client).filter(|o| o.symbol == sym) else {
                    return not_found();
                };
                if r.method == "DELETE" {
                    if !matches!(order.status.as_str(), "NEW" | "PARTIALLY_FILLED") {
                        return not_found();
                    }
                    order.status = "CANCELED".into();
                }
                order.response()
            }
            ("POST", "/api/v3/order") => {
                let qty = decimal(&p["quantity"]);
                let price = decimal(&p["price"]);
                let client = &p["newClientOrderId"];
                let side = &p["side"];
                if p["type"] != "LIMIT_MAKER"
                    || client.len() > 36
                    || self.orders.contains_key(client)
                    || price <= Decimal::ZERO
                    || price % decimal("0.01") != Decimal::ZERO
                    || qty < s.min_qty
                    || qty > decimal("1000")
                    || qty % decimal("0.001") != Decimal::ZERO
                    || price * qty < s.min_notional
                    || price * qty > decimal("1000000")
                {
                    return MockResponse::binance_error(
                        400,
                        -1013,
                        "Filter failure: order parameters",
                    );
                }
                if (side == "BUY" && price >= s.ask) || (side == "SELL" && price <= s.bid) {
                    return MockResponse::binance_error(
                        400,
                        -2010,
                        "Order would immediately match and take.",
                    );
                }
                let o = Order {
                    symbol: sym.into(),
                    client: client.clone(),
                    id: self.next_order,
                    side: side.clone(),
                    price,
                    qty,
                    status: "NEW".into(),
                    trades: vec![],
                };
                self.next_order += 1;
                let response = o.response();
                self.orders.insert(client.clone(), o);
                response
            }
            _ => panic!("unexpected local venue route: {} {path}", r.method),
        };
        MockResponse::json(200, &response.to_string())
    }
}
fn not_found() -> MockResponse {
    MockResponse::binance_error(400, -2013, "Order does not exist.")
}
fn decimal(s: &str) -> Decimal {
    s.parse().unwrap()
}
pub fn params(r: &RecordedRequest) -> BTreeMap<String, String> {
    r.target
        .split_once('?')
        .map(|(_, q)| q)
        .unwrap_or("")
        .split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.into(), v.into()))
        .collect()
}
