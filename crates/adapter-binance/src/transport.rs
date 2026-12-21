//! 通过 SDK 的 REST 客户端发起请求，响应按本地最小模型反序列化。
//!
//! 所有请求都经本模块集中准入（若配置了共享限频器）后，再由 `RestApi::send_request` /
//! `send_signed_request` 处理签名、时间戳、超时与结构化错误；本项目不自行拼 URL、签名或重试。

use std::collections::BTreeMap;
use std::sync::Arc;

use binance_sdk::models::RestApiRateLimit;
use binance_sdk::spot::rest_api::RestApi;
use grid_core::model::ids::AccountKey;
use http::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::config::Clock;
use crate::error::ErrorClass;
use crate::mapping::{classify_anyhow, error_class};
use crate::rate_limit::{AcquirePermit, RouteCost, SharedRateLimiter, route_cost};

/// 契约 F4：签名请求固定带 5 秒 recvWindow。
const RECV_WINDOW_MS: u64 = 5_000;

#[derive(Clone)]
pub struct TransportCtx<'a> {
    pub rest: &'a RestApi,
    pub account: &'a AccountKey,
    pub clock: &'a Clock,
    pub limiter: Option<&'a Arc<SharedRateLimiter>>,
}

/// 携带本次请求准入凭证与响应限频头，供 `exchangeInfo` 在释放串行引导锁前完成动态限额安装。
pub struct CallMeta {
    pub reported_limits: Vec<RestApiRateLimit>,
    pub permit: Option<AcquirePermit>,
    pub cost: Option<RouteCost>,
}

pub async fn call<T: DeserializeOwned + Send + 'static>(
    ctx: &TransportCtx<'_>,
    path: &str,
    method: Method,
    params: BTreeMap<String, Value>,
    signed: bool,
) -> Result<T, ErrorClass> {
    let (data, _meta) = call_with_meta(ctx, path, method, params, signed).await?;
    Ok(data)
}

pub async fn call_with_meta<T: DeserializeOwned + Send + 'static>(
    ctx: &TransportCtx<'_>,
    path: &str,
    method: Method,
    params: BTreeMap<String, Value>,
    signed: bool,
) -> Result<(T, CallMeta), ErrorClass> {
    let mutation = matches!(method, Method::POST | Method::DELETE);
    let mut permit = None;
    let mut cost = None;
    if let Some(limiter) = ctx.limiter {
        let route = route_cost(&method, path, &params).ok_or(ErrorClass::Unsupported)?;
        let acquired = limiter.try_acquire(ctx.account, route, ctx.clock.now_ms())?;
        permit = Some(acquired);
        cost = Some(route);
    }

    let mut query = params;
    if signed {
        query.insert("recvWindow".to_owned(), json!(RECV_WINDOW_MS));
    }
    let response = if signed {
        ctx.rest
            .send_signed_request::<T>(path, method, query, BTreeMap::new())
            .await
    } else {
        ctx.rest
            .send_request::<T>(path, method, query, BTreeMap::new())
            .await
    };
    let mut reported_limits = Vec::new();
    let result = match response {
        Ok(response) => {
            if let Some(limits) = response.rate_limits.clone() {
                if let Some(limiter) = ctx.limiter {
                    limiter.record_headers(ctx.account, &limits, ctx.clock.now_ms());
                }
                reported_limits = limits;
            }
            // HTTP 成功但无法读取业务事实，不等于交易所明确拒绝。
            response
                .data()
                .await
                .map_err(|_| ErrorClass::OutcomeUnknown)
        }
        Err(e) => {
            let class = e
                .downcast_ref::<binance_sdk::errors::ConnectorError>()
                .map(error_class)
                .unwrap_or_else(|| classify_anyhow(e.root_cause()));
            if let ErrorClass::RateLimited { retry_after_ms } = class
                && let Some(limiter) = ctx.limiter
            {
                limiter.record_rate_limited(retry_after_ms, ctx.clock.now_ms());
            }
            Err(class)
        }
    };
    let data = result.map_err(|class| match class {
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
    })?;
    Ok((
        data,
        CallMeta {
            reported_limits,
            permit,
            cost,
        },
    ))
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
