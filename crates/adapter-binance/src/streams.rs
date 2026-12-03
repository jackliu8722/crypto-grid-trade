//! 契约 G15/G16/F：行情与私有流映射、健康门控、后台连接编排。
//!
//! 映射函数接收交易所事件的 JSON 形状，不触碰网络；fixture 可直接测试。
//! SDK 负责连接、签名订阅与重连，本项目只负责把事件转成标准事实。

use std::str::FromStr;
use std::time::Duration;

use binance_sdk::config::{ConfigurationWebsocketApi, ConfigurationWebsocketStreams};
use binance_sdk::spot::websocket_api::UserDataStreamEventsResponse;
use binance_sdk::spot::{
    SpotWsApi, SpotWsStreams,
    websocket_api::{SessionLogonParams, UserDataStreamSubscribeSignatureParams},
    websocket_streams::BookTickerParams,
};
use exchange_api::{
    AdapterEvent, AdapterEventSender, AdapterEventStream, BalanceSnapshot, FillRecord,
    OrderSnapshot, SubscriptionRequest,
};
use grid_core::fees::ActualFee;
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::ids::{AccountKey, FillKey, InstrumentId, OrderKey, TimestampMillis};
use grid_core::model::market::BookSnapshot;
use grid_core::model::state::OrderStatus;
use rust_decimal::Decimal;
use serde_json::Value;

use crate::config::{BinanceConfig, Clock};
use crate::mapping::{fee_asset, instrument_from_symbol, order_status};

const STREAM_CAPACITY: usize = 1_024;

/// 契约 F：返回共享有界事件流，后台线程维持 SDK 连接。
/// 端点已由 `BinanceConfig` 显式注入，不使用 production/testnet 便捷构造。
pub fn subscribe(config: &BinanceConfig, request: SubscriptionRequest) -> AdapterEventStream {
    let (stream, sender) = AdapterEventStream::shared(STREAM_CAPACITY);
    let config = config.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let Ok(runtime) = runtime else {
            sender.mark_unhealthy();
            return;
        };
        runtime.block_on(run_streams(config, request, sender));
    });
    stream
}

async fn run_streams(
    config: BinanceConfig,
    request: SubscriptionRequest,
    sender: AdapterEventSender,
) {
    let account = config.account.clone();
    let clock = config.clock.clone();
    let instruments = request.instruments.clone();
    let mut book_streams = Vec::new();
    let mut private_stream = None;

    // 公共盘口：每个交易对一条 bookTicker 订阅。
    if !request.instruments.is_empty() {
        let cfg = match ConfigurationWebsocketStreams::builder()
            .ws_url(config.endpoints.ws_streams.clone())
            .build()
        {
            Ok(cfg) => cfg,
            Err(_) => {
                sender.mark_unhealthy();
                return;
            }
        };
        let handle = SpotWsStreams::from_config(cfg);
        let connection = match handle.connect().await {
            Ok(connection) => connection,
            Err(_) => {
                sender.mark_unhealthy();
                return;
            }
        };
        for instrument in &request.instruments {
            let params = match BookTickerParams::builder(
                crate::mapping::symbol(instrument).to_ascii_lowercase(),
            )
            .build()
            {
                Ok(params) => params,
                Err(_) => {
                    sender.mark_unhealthy();
                    return;
                }
            };
            match connection.book_ticker(params).await {
                Ok(stream) => book_streams.push(stream),
                Err(_) => {
                    sender.mark_unhealthy();
                    return;
                }
            }
        }
        // 保持连接句柄存活。
        std::mem::forget(connection);
    }

    // 私有流：先 logon，再 signature 订阅；两步都成功才算健康。
    if request.private_stream {
        let cfg = match ConfigurationWebsocketApi::builder()
            .api_key(config.credentials.api_key.clone())
            .api_secret(config.credentials.api_secret.clone())
            .ws_url(config.endpoints.ws_api.clone())
            // 断开后不自动恢复订阅，避免「重连成功」被当成恢复。
            .auto_session_relogon(false)
            .build()
        {
            Ok(cfg) => cfg,
            Err(_) => {
                sender.mark_unhealthy();
                return;
            }
        };
        let handle = SpotWsApi::from_config(cfg);
        let connection = match handle.connect().await {
            Ok(connection) => connection,
            Err(_) => {
                sender.mark_unhealthy();
                return;
            }
        };
        if connection
            .session_logon(SessionLogonParams::default())
            .await
            .is_err()
        {
            sender.mark_unhealthy();
            return;
        }
        let (_, stream) = match connection
            .user_data_stream_subscribe_signature(UserDataStreamSubscribeSignatureParams::default())
            .await
        {
            Ok(pair) => pair,
            Err(_) => {
                sender.mark_unhealthy();
                return;
            }
        };
        private_stream = Some(stream);
        std::mem::forget(connection);
    }

    // 回调各自占用一个线程（SDK 的 on_message 会阻塞到流结束）。
    for stream in book_streams {
        let sender = sender.clone();
        let instruments = instruments.clone();
        let clock = clock.clone();
        std::thread::spawn(move || {
            stream.on_message(move |data| {
                if let Ok(raw) = serde_json::to_value(&data)
                    && let Some(event) = map_book_ticker(&raw, &instruments, &clock)
                    && !sender.push(event)
                {
                    sender.mark_unhealthy();
                }
            });
        });
    }
    if let Some(stream) = private_stream {
        let sender = sender.clone();
        let instruments = instruments.clone();
        let clock = clock.clone();
        let account = account.clone();
        std::thread::spawn(move || {
            stream.on_message(move |data| {
                for raw in raw_events(&data) {
                    for event in map_user_event(&raw, &account, &instruments, &clock) {
                        if !sender.push(event) {
                            sender.mark_unhealthy();
                        }
                    }
                }
            });
        });
    }

    // 只有 logon 与订阅都成功后才报告健康；重连不会自动重报健康。
    sender.push(AdapterEvent::Health { connected: true });
    loop {
        tokio::time::sleep(Duration::from_secs(3_600)).await;
    }
}

/// SDK 的枚举是外部标签；取出内部事件的原始 JSON 字段，并补回事件类型 `e`。
/// SDK 模型不含 `e` 字段（由订阅时的标签决定），映射层需要它来分派。
fn raw_events(event: &UserDataStreamEventsResponse) -> Vec<Value> {
    let (tag, body) = match event {
        UserDataStreamEventsResponse::ExecutionReport(report) => {
            ("executionReport", serde_json::to_value(report.as_ref()))
        }
        UserDataStreamEventsResponse::OutboundAccountPosition(report) => (
            "outboundAccountPosition",
            serde_json::to_value(report.as_ref()),
        ),
        UserDataStreamEventsResponse::EventStreamTerminated(report) => (
            "eventStreamTerminated",
            serde_json::to_value(report.as_ref()),
        ),
        UserDataStreamEventsResponse::BalanceUpdate(report) => {
            ("balanceUpdate", serde_json::to_value(report.as_ref()))
        }
        UserDataStreamEventsResponse::ExternalLockUpdate(report) => {
            ("externalLockUpdate", serde_json::to_value(report.as_ref()))
        }
        UserDataStreamEventsResponse::ListStatus(report) => {
            ("listStatus", serde_json::to_value(report.as_ref()))
        }
        UserDataStreamEventsResponse::Other(raw) => return vec![raw.clone()],
    };
    let Ok(Value::Object(mut fields)) = body else {
        return Vec::new();
    };
    fields.insert("e".to_owned(), Value::String(tag.to_owned()));
    vec![Value::Object(fields)]
}

fn decimal(raw: Option<&Value>) -> Option<Decimal> {
    raw.and_then(Value::as_str)
        .and_then(|s| Decimal::from_str(s).ok())
}

fn base(raw: Option<&Value>) -> Option<BaseQty> {
    BaseQty::from_str(raw.and_then(Value::as_str)?).ok()
}

fn quote(raw: Option<&Value>) -> Option<QuoteAmount> {
    QuoteAmount::from_str(raw.and_then(Value::as_str)?).ok()
}

fn price(raw: Option<&Value>) -> Option<Price> {
    Price::from_str(raw.and_then(Value::as_str)?).ok()
}

/// 契约 G15：bookTicker 没有事件时间，`received_at` 取本地接收时间。
pub fn map_book_ticker(
    raw: &Value,
    instruments: &[InstrumentId],
    clock: &Clock,
) -> Option<AdapterEvent> {
    // SDK 可能下发原始载荷或订阅包装；统一取出 data/event。
    let payload = raw.get("data").or_else(|| raw.get("event")).unwrap_or(raw);
    let symbol = payload.get("s").and_then(Value::as_str)?;
    let instrument = instrument_from_symbol(symbol, instruments)?;
    let best_bid = price(payload.get("b"))?;
    let best_ask = price(payload.get("a"))?;
    Some(AdapterEvent::Book(BookSnapshot {
        instrument,
        best_bid,
        best_ask,
        received_at: TimestampMillis(clock.now_ms()),
    }))
}

/// 契约 G16：账户事件 → 标准事件。
/// `balanceUpdate` 只有增量、没有可用/锁定余额，不伪造余额快照；余额核实走 REST。
pub fn map_user_event(
    raw: &Value,
    account: &AccountKey,
    instruments: &[InstrumentId],
    clock: &Clock,
) -> Vec<AdapterEvent> {
    // SDK 可能直接给内部事件，也可能带订阅包装。
    let event = raw.get("event").unwrap_or(raw);
    let Some(kind) = event.get("e").and_then(Value::as_str) else {
        return Vec::new();
    };
    match kind {
        "executionReport" => map_execution_report(event, account, instruments),
        "outboundAccountPosition" => map_account_position(event),
        "eventStreamTerminated" => vec![AdapterEvent::Health { connected: false }],
        // 断开/重连由 SDK 管理；这里不把连接事件当交易事实。
        _ => {
            let _ = clock;
            Vec::new()
        }
    }
}

fn map_execution_report(
    raw: &Value,
    account: &AccountKey,
    instruments: &[InstrumentId],
) -> Vec<AdapterEvent> {
    let Some(symbol) = raw.get("s").and_then(Value::as_str) else {
        return Vec::new();
    };
    let Some(instrument) = instrument_from_symbol(symbol, instruments) else {
        return Vec::new();
    };
    let Some(client) = raw.get("c").and_then(Value::as_str) else {
        return Vec::new();
    };
    let exchange_id = raw
        .get("i")
        .and_then(Value::as_i64)
        .map(|id| id.to_string());
    let key = OrderKey::new(
        account.clone(),
        instrument.clone(),
        client,
        exchange_id.clone(),
    );
    let status = raw
        .get("X")
        .and_then(Value::as_str)
        .and_then(order_status)
        .unwrap_or(OrderStatus::Unconfirmed);
    let filled_qty = base(raw.get("z")).unwrap_or_else(|| "0".parse().unwrap());
    let cumulative_quote = quote(raw.get("Z")).unwrap_or_else(|| "0".parse().unwrap());
    let Some(original_qty) = base(raw.get("q")) else {
        return vec![AdapterEvent::Health { connected: false }];
    };
    let Some(order_price) = quote(raw.get("p")).map(|p| p.get()) else {
        return vec![AdapterEvent::Health { connected: false }];
    };
    let side = match raw.get("S").and_then(Value::as_str) {
        Some("BUY") => grid_core::model::order::OrderSide::Buy,
        Some("SELL") => grid_core::model::order::OrderSide::Sell,
        _ => return vec![AdapterEvent::Health { connected: false }],
    };
    let mut events = vec![AdapterEvent::Order(OrderSnapshot {
        original_qty,
        side,
        price: order_price,
        key: key.clone(),
        status,
        filled_qty,
        cumulative_quote,
    })];
    let execution_type = raw.get("x").and_then(Value::as_str).unwrap_or("");
    let last_qty = base(raw.get("l"));
    if execution_type == "TRADE" {
        let Some(trade_id) = raw.get("t").and_then(Value::as_i64) else {
            return events;
        };
        let Some(qty) = last_qty else {
            return events;
        };
        let quote_amount = quote(raw.get("Y")).or_else(|| {
            price(raw.get("L")).and_then(|p| {
                p.get()
                    .checked_mul(qty.get())
                    .and_then(|v| QuoteAmount::new(v).ok())
            })
        });
        let Some(quote_amount) = quote_amount else {
            return events;
        };
        let fee = match (
            decimal(raw.get("n")),
            fee_asset(raw.get("N").and_then(Value::as_str), &instrument),
        ) {
            (Some(amount), Some(asset)) => Some(ActualFee {
                asset,
                amount,
                valuation: None,
                recovered: true,
            }),
            _ => None,
        };
        events.push(AdapterEvent::Fill(FillRecord {
            fill_key: FillKey::new(
                account.clone(),
                instrument.clone(),
                client,
                trade_id.to_string(),
            ),
            qty,
            quote: quote_amount,
            fee,
            at: TimestampMillis(raw.get("T").and_then(Value::as_u64).unwrap_or(0)),
        }));
    }
    events
}

fn map_account_position(raw: &Value) -> Vec<AdapterEvent> {
    let Some(entries) = raw.get("B").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut events = Vec::new();
    for entry in entries {
        let Some(asset) = entry.get("a").and_then(Value::as_str) else {
            continue;
        };
        let (Some(free), Some(locked)) = (quote(entry.get("f")), quote(entry.get("l"))) else {
            continue;
        };
        events.push(AdapterEvent::Balance(BalanceSnapshot {
            asset: asset.to_owned(),
            free,
            locked,
        }));
    }
    events
}
