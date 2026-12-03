//! 通过 SDK 的 REST 客户端发起请求，响应按本地最小模型反序列化。
//!
//! 所有请求都由 `RestApi::send_request` / `send_signed_request` 处理签名、
//! 时间戳、超时与结构化错误；本项目不自行拼 URL、签名或重试。

use std::collections::BTreeMap;

use binance_sdk::spot::rest_api::RestApi;
use http::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::error::ErrorClass;
use crate::mapping::{classify_anyhow, error_class};

/// 契约 F4：签名请求固定带 5 秒 recvWindow。
const RECV_WINDOW_MS: u64 = 5_000;

pub async fn call<T: DeserializeOwned + Send + 'static>(
    rest: &RestApi,
    path: &str,
    method: Method,
    params: BTreeMap<String, Value>,
    signed: bool,
) -> Result<T, ErrorClass> {
    let mutation = matches!(method, Method::POST | Method::DELETE);
    let mut query = params;
    if signed {
        query.insert("recvWindow".to_owned(), json!(RECV_WINDOW_MS));
    }
    let response = if signed {
        rest.send_signed_request::<T>(path, method, query, BTreeMap::new())
            .await
    } else {
        rest.send_request::<T>(path, method, query, BTreeMap::new())
            .await
    };
    let result = match response {
        // HTTP 成功但无法读取业务事实，不等于交易所明确拒绝。
        Ok(response) => response
            .data()
            .await
            .map_err(|_| ErrorClass::OutcomeUnknown),
        Err(e) => Err(e
            .downcast_ref::<binance_sdk::errors::ConnectorError>()
            .map(error_class)
            .unwrap_or_else(|| classify_anyhow(e.root_cause()))),
    };
    result.map_err(|class| match class {
        ErrorClass::MakerWouldTake
        | ErrorClass::InsufficientFunds
        | ErrorClass::DefinitivelyRejected
            if !mutation =>
        {
            ErrorClass::Unavailable("REST request rejected".to_owned())
        }
        ErrorClass::OutcomeUnknown | ErrorClass::Unavailable(_) => {
            if mutation {
                ErrorClass::OutcomeUnknown
            } else {
                ErrorClass::Unavailable("REST response unavailable".to_owned())
            }
        }
        other => other,
    })
}

pub fn params(entries: impl IntoIterator<Item = (&'static str, Value)>) -> BTreeMap<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// 十进制数值以字符串传参，避免 `f64` 与 JSON 数字精度损失。
pub fn decimal_string(value: impl std::fmt::Display) -> Value {
    json!(value.to_string())
}
