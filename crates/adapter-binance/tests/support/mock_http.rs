use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

#[derive(Clone, Debug)]
pub struct MockResponse {
    pub status: u16,
    pub body: String,
    pub headers: Vec<(String, String)>,
}

impl MockResponse {
    pub fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            body: body.to_owned(),
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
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
}

/// 阻塞 TCP 的单线程 HTTP/1.1 模拟服务；每个连接只处理一个请求后关闭。
pub struct MockExchange {
    pub base_url: String,
    state: Arc<Mutex<State>>,
    handle: Option<JoinHandle<()>>,
}

impl MockExchange {
    pub fn start(responses: Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            responses: responses.into(),
            requests: Vec::new(),
            stop: false,
        }));
        let shared = state.clone();
        let handle = std::thread::spawn(move || {
            loop {
                if shared.lock().unwrap().stop {
                    break;
                }
                let Ok((stream, _)) = listener.accept() else {
                    break;
                };
                handle_connection(stream, &shared);
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
            handle: Some(handle),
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
        // 触发一次连接让 accept 退出。
        let _ = TcpStream::connect(self.base_url.trim_start_matches("http://"));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(mut stream: TcpStream, state: &Arc<Mutex<State>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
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
    let response = {
        let mut state = state.lock().unwrap();
        state.requests.push(request);
        state
            .responses
            .pop_front()
            .unwrap_or_else(|| MockResponse::json(200, "{}"))
    };
    let mut header = format!(
        "HTTP/1.1 {} Mock\r\nConnection: close\r\nContent-Length: {}\r\n",
        response.status,
        response.body.len()
    );
    for (name, value) in response.headers {
        header.push_str(&format!("{name}: {value}\r\n"));
    }
    header.push_str("\r\n");
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(response.body.as_bytes());
    let _ = stream.flush();
}
