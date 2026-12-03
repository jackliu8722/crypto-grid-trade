//! 本地 WS 模拟端点：应答 SDK 的订阅请求并推送脚本化事件帧。

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::net::TcpListener as StdTcpListener;
use std::thread::JoinHandle;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

pub struct MockWs {
    pub url: String,
    _handle: JoinHandle<()>,
}

impl MockWs {
    /// `script` 是订阅成功后要推送的 JSON 文本帧（订阅包装或原始载荷）。
    pub fn start(script: Vec<String>) -> Self {
        let std_listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let addr = std_listener.local_addr().unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let handle = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = TcpListener::from_std(std_listener).unwrap();
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let Ok(socket) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let (mut sink, mut source) = socket.split();
                while let Some(Ok(message)) = source.next().await {
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let value: Value = serde_json::from_str(text.as_str()).unwrap_or(Value::Null);
                    let id = value.get("id").cloned().unwrap_or(Value::Null);
                    let method = value.get("method").and_then(Value::as_str).unwrap_or("");
                    let result = match method {
                        "userDataStream.subscribe.signature" => json!({"subscriptionId": 0}),
                        "SUBSCRIBE" => Value::Null,
                        _ => json!({}),
                    };
                    let response = json!({"id": id, "status": 200, "result": result});
                    if sink
                        .send(Message::Text(response.to_string().into()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let subscription_ready =
                        method.contains("subscribe") || method.eq_ignore_ascii_case("SUBSCRIBE");
                    if subscription_ready {
                        // SDK 的回调在独立线程注册；持续推送直到调用方收到，
                        // 避免只推一次、注册慢一拍就丢事件。
                        for _ in 0..150 {
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                            for frame in &script {
                                if sink
                                    .send(Message::Text(frame.clone().into()))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                        }
                        return;
                    }
                }
            });
        });
        Self {
            url: format!("ws://{addr}"),
            _handle: handle,
        }
    }
}
