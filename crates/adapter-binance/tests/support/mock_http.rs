use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

type RequestHandler = Arc<dyn Fn(&RecordedRequest) -> MockResponse + Send + Sync>;

#[derive(Clone, Debug)]
enum Fault {
    None,
    Disconnect,
    Truncate,
    Timeout,
}

#[derive(Clone, Debug)]
pub struct MockResponse {
    pub status: u16,
    pub body: String,
    pub headers: Vec<(String, String)>,
    fault: Fault,
}

impl MockResponse {
    pub fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            body: body.to_owned(),
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
            fault: Fault::None,
        }
    }

    pub fn disconnect() -> Self {
        Self {
            fault: Fault::Disconnect,
            ..Self::json(200, "")
        }
    }

    pub fn truncated() -> Self {
        Self {
            fault: Fault::Truncate,
            ..Self::json(200, "{\"symbol\":")
        }
    }

    pub fn timeout() -> Self {
        Self {
            fault: Fault::Timeout,
            ..Self::json(200, "")
        }
    }

    pub fn binance_error(status: u16, code: i64, msg: &str) -> Self {
        Self::json(status, &format!(r#"{{"code":{code},"msg":"{msg}"}}"#))
    }
}

#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub method: String,
    pub target: String,
    pub body: String,
}

struct State {
    responses: VecDeque<MockResponse>,
    requests: Vec<RecordedRequest>,
    stop: bool,
    enforce_spot_filters: bool,
    handler: Option<RequestHandler>,
}

/// 阻塞 TCP HTTP/1.1 模拟服务；独立连接允许一个交易对超时而其它交易对继续。
pub struct MockExchange {
    pub base_url: String,
    state: Arc<Mutex<State>>,
    handle: Option<JoinHandle<()>>,
    release: Arc<(Mutex<bool>, Condvar)>,
}

impl MockExchange {
    /// 独立模拟交易所规则：step=0.001、数量 0.001..1000、名义额 10..1000000。
    pub fn start_with_spot_filters(responses: Vec<MockResponse>) -> Self {
        Self::start_internal(responses, true, None)
    }

    pub fn start(responses: Vec<MockResponse>) -> Self {
        Self::start_internal(responses, false, None)
    }

    pub fn start_handler(
        handler: impl Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
    ) -> Self {
        Self::start_internal(vec![], false, Some(Arc::new(handler)))
    }

    fn start_internal(
        responses: Vec<MockResponse>,
        enforce_spot_filters: bool,
        handler: Option<RequestHandler>,
    ) -> Self {
        let concurrent = handler.is_some();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            responses: responses.into(),
            requests: Vec::new(),
            stop: false,
            enforce_spot_filters,
            handler,
        }));
        let shared = state.clone();
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let release_server = release.clone();
        let handle = std::thread::spawn(move || {
            let mut workers = vec![];
            loop {
                if shared.lock().unwrap().stop {
                    break;
                }
                let Ok((stream, _)) = listener.accept() else {
                    break;
                };
                if concurrent {
                    let state = shared.clone();
                    let release = release_server.clone();
                    workers.push(std::thread::spawn(move || {
                        handle_connection(stream, &state, &release);
                    }));
                } else {
                    // Existing FIFO fixtures retain their original processing order.
                    handle_connection(stream, &shared, &release_server);
                }
            }
            let mut failed = false;
            for worker in workers {
                failed |= worker.join().is_err();
            }
            assert!(!failed, "local HTTP request callback failed");
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
            handle: Some(handle),
            release,
        }
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().unwrap().requests.clone()
    }

    /// 在队头插入响应，供测试在拿到运行期生成的标识后补齐脚本。
    pub fn push_front_response(&self, response: MockResponse) {
        self.state.lock().unwrap().responses.push_front(response);
    }
}

impl Drop for MockExchange {
    fn drop(&mut self) {
        self.state.lock().unwrap().stop = true;
        *self.release.0.lock().unwrap() = true;
        self.release.1.notify_all();
        // 触发一次连接让 accept 退出。
        let _ = TcpStream::connect(self.base_url.trim_start_matches("http://"));
        if let Some(handle) = self.handle.take() {
            let result = handle.join();
            if !std::thread::panicking() {
                result.expect("local HTTP fixture worker failed");
            }
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    state: &Arc<Mutex<State>>,
    release: &Arc<(Mutex<bool>, Condvar)>,
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    if request_line.is_empty() {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let target = parts.next().unwrap_or("").to_owned();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = reader.read_exact(&mut body);
    }
    let request = RecordedRequest {
        method,
        target,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    let (handler, response) = {
        let mut state = state.lock().unwrap();
        let rejection = state
            .enforce_spot_filters
            .then(|| filter_rejection(&request))
            .flatten();
        state.requests.push(request.clone());
        let handler = state.handler.clone();
        let response = rejection.unwrap_or_else(|| {
            state
                .responses
                .pop_front()
                .unwrap_or_else(|| MockResponse::json(200, "{}"))
        });
        (handler, response)
    };
    let response = handler.map_or(response, |handler| handler(&request));
    match response.fault {
        Fault::Disconnect => return,
        Fault::Timeout => {
            let _guard = release
                .1
                .wait_while(release.0.lock().unwrap(), |released| !*released)
                .unwrap();
            return;
        }
        _ => {}
    }
    let content_length =
        response.body.len() + usize::from(matches!(response.fault, Fault::Truncate));
    let mut header = format!(
        "HTTP/1.1 {} Mock\r\nConnection: close\r\nContent-Length: {}\r\n",
        response.status, content_length
    );
    for (name, value) in response.headers {
        header.push_str(&format!("{name}: {value}\r\n"));
    }
    header.push_str("\r\n");
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(response.body.as_bytes());
    let _ = stream.flush();
}

fn filter_rejection(request: &RecordedRequest) -> Option<MockResponse> {
    use rust_decimal::Decimal;
    if request.method != "POST" || !request.target.starts_with("/api/v3/order?") {
        return None;
    }
    let values: std::collections::BTreeMap<_, _> = request
        .target
        .split_once('?')?
        .1
        .split('&')
        .filter_map(|v| v.split_once('='))
        .collect();
    let qty: Decimal = values.get("quantity")?.parse().ok()?;
    let price: Decimal = values.get("price")?.parse().ok()?;
    let lot_invalid = qty < Decimal::new(1, 3)
        || qty > Decimal::new(1000, 0)
        || qty % Decimal::new(1, 3) != Decimal::ZERO;
    let notional_invalid = price
        .checked_mul(qty)
        .is_none_or(|v| v < Decimal::new(10, 0) || v > Decimal::new(1000000, 0));
    if lot_invalid {
        Some(MockResponse::binance_error(
            400,
            -1013,
            "Filter failure: LOT_SIZE",
        ))
    } else if notional_invalid {
        Some(MockResponse::binance_error(
            400,
            -1013,
            "Filter failure: NOTIONAL",
        ))
    } else {
        None
    }
}
