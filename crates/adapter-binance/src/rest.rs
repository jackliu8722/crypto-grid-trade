//! 契约 G3–G10、G13、G14、H1：REST 映射与成交/费用事实。

use std::str::FromStr;

use binance_sdk::spot::rest_api::RestApi;
use exchange_api::{
    AdapterError, BalanceSnapshot, CancelObservation, FillPage, FillRecord, OrderFillQuery,
    OrderSnapshot, PreparedOrder, QueryObservation, RejectReason, SubmitObservation,
};
use grid_core::fees::{ActualFee, FeeAsset, FeeEstimate};
use grid_core::model::amount::{BaseQty, QuoteAmount};
use grid_core::model::ids::{AccountKey, FillKey, InstrumentId, OrderKey, TimestampMillis};
use grid_core::model::market::BookSnapshot;
use grid_core::model::order::OrderSide;
use http::Method;
use rust_decimal::Decimal;
use serde_json::json;

use crate::config::Clock;
use crate::error::ErrorClass;
use crate::mapping::{client_order_id_valid, fee_asset, order_status, symbol};
use crate::models::{AccountResponse, CommissionResponse, OrderResponse, TradeResponse};
use crate::rules::fetch_book;
use crate::transport::{call, decimal_string, params};

const NEW_ORDER_LIMIT_MAKER: &str = "LIMIT_MAKER";
const MY_TRADES_LIMIT: usize = 1_000;

/// 契约 G15：REST 重新确认盘口，`received_at` 为本地接收时间。
pub async fn best_book(
    rest: &RestApi,
    instrument: &InstrumentId,
    clock: &Clock,
) -> Result<BookSnapshot, AdapterError> {
    fetch_book(rest, instrument, clock).await
}

/// 契约 G13：账户余额。
pub async fn balances(
    rest: &RestApi,
    account: &AccountKey,
) -> Result<Vec<BalanceSnapshot>, AdapterError> {
    let response: AccountResponse = call(rest, "/api/v3/account", Method::GET, params([]), true)
        .await
        .map_err(|e| e.into_adapter_error())?;
    let _ = account;
    let mut balances = Vec::with_capacity(response.balances.len());
    for raw in response.balances {
        let free = QuoteAmount::from_str(&raw.free).map_err(|_| AdapterError::Unsupported)?;
        let locked = QuoteAmount::from_str(&raw.locked).map_err(|_| AdapterError::Unsupported)?;
        balances.push(BalanceSnapshot {
            asset: raw.asset,
            free,
            locked,
        });
    }
    Ok(balances)
}

/// 契约 G14：账户费率 → 保守 maker 费率（standard + tax）。
/// 扣费资产按账户折扣与方向推断；仅用于估算，实际费用以成交明细为准。
pub async fn estimate_fees(
    rest: &RestApi,
    draft: &exchange_api::OrderDraft,
    clock: &Clock,
) -> Result<FeeEstimate, AdapterError> {
    let response: CommissionResponse = call(
        rest,
        "/api/v3/account/commission",
        Method::GET,
        params([("symbol", json!(symbol(&draft.instrument)))]),
        true,
    )
    .await
    .map_err(|e| e.into_adapter_error())?;
    let standard =
        Decimal::from_str(&response.standard.maker).map_err(|_| AdapterError::Unsupported)?;
    let tax = response
        .tax
        .as_ref()
        .map(|t| Decimal::from_str(&t.maker))
        .transpose()
        .map_err(|_| AdapterError::Unsupported)?
        .unwrap_or(Decimal::ZERO);
    let asset = if response
        .discount
        .as_ref()
        .is_some_and(|d| d.enabled_for_account)
    {
        FeeAsset::Third("BNB".to_owned())
    } else {
        match draft.side {
            OrderSide::Buy => FeeAsset::Base,
            OrderSide::Sell => FeeAsset::Quote,
        }
    };
    Ok(FeeEstimate {
        side: draft.side,
        asset,
        conservative_rate: standard.saturating_add(tax),
        valid_until: TimestampMillis(clock.now_ms().saturating_add(60_000)),
    })
}

/// 契约 G2、G3、G4–G6：原生 maker-only 下单。
pub async fn place_maker(
    rest: &RestApi,
    account: &AccountKey,
    request: &PreparedOrder,
) -> Result<SubmitObservation, AdapterError> {
    if !client_order_id_valid(&request.client_order_id) {
        // 客户端 ID 不合法时不发送，明确拒绝。
        return Ok(SubmitObservation::DefinitivelyRejected {
            reason: RejectReason::InvalidOrder,
        });
    }
    let draft = &request.draft;
    let side = match draft.side {
        OrderSide::Buy => "BUY",
        OrderSide::Sell => "SELL",
    };
    let query = params([
        ("symbol", json!(symbol(&draft.instrument))),
        ("side", json!(side)),
        ("type", json!(NEW_ORDER_LIMIT_MAKER)),
        ("quantity", decimal_string(draft.qty.get())),
        ("price", decimal_string(draft.price.get())),
        ("newClientOrderId", json!(request.client_order_id.clone())),
        ("newOrderRespType", json!("RESULT")),
    ]);
    let response: OrderResponse = match call(rest, "/api/v3/order", Method::POST, query, true).await
    {
        Ok(response) => response,
        Err(class) => return submit_from_error(class, request),
    };
    let key = order_key(
        account,
        &draft.instrument,
        &request.client_order_id,
        Some(response.order_id),
    );
    Ok(SubmitObservation::Accepted { key })
}

fn submit_from_error(
    class: ErrorClass,
    request: &PreparedOrder,
) -> Result<SubmitObservation, AdapterError> {
    match class {
        ErrorClass::MakerWouldTake => Ok(SubmitObservation::DefinitivelyRejected {
            reason: RejectReason::MakerWouldTake,
        }),
        ErrorClass::InsufficientFunds => Ok(SubmitObservation::DefinitivelyRejected {
            reason: RejectReason::InsufficientFunds,
        }),
        ErrorClass::DefinitivelyRejected => Ok(SubmitObservation::DefinitivelyRejected {
            reason: RejectReason::InvalidOrder,
        }),
        ErrorClass::Unsupported => Ok(SubmitObservation::DefinitivelyRejected {
            reason: RejectReason::Unsupported,
        }),
        ErrorClass::OutcomeUnknown => Ok(SubmitObservation::OutcomeUnknown {
            attempt_id: request.attempt_id.clone(),
        }),
        other => Err(other.into_adapter_error()),
    }
}

/// 官方 REST `GET /api/v3/openOrders`，显式限定标的，不扫描全账户。
pub async fn open_orders(
    rest: &RestApi,
    account: &AccountKey,
    instrument: &InstrumentId,
) -> Result<Vec<OrderSnapshot>, AdapterError> {
    let response: Vec<OrderResponse> = call(
        rest,
        "/api/v3/openOrders",
        Method::GET,
        params([("symbol", json!(symbol(instrument)))]),
        true,
    )
    .await
    .map_err(|e| e.into_adapter_error())?;
    response
        .into_iter()
        .map(|raw| {
            let snapshot = snapshot_from_response(raw, account, instrument)?;
            if snapshot.status.is_terminal() {
                return Err(AdapterError::Unsupported);
            }
            Ok(snapshot)
        })
        .collect()
}

/// 契约 G7、G8：按客户端 ID 查单。
pub async fn query_order(rest: &RestApi, key: &OrderKey) -> Result<QueryObservation, AdapterError> {
    let query = params([
        ("symbol", json!(symbol(&key.instrument))),
        ("origClientOrderId", json!(key.client_order_id.clone())),
    ]);
    let response: OrderResponse = match call(rest, "/api/v3/order", Method::GET, query, true).await
    {
        Ok(response) => response,
        Err(ErrorClass::NotFound) => return Ok(QueryObservation::NotFound),
        Err(class) => return Err(class.into_adapter_error()),
    };
    Ok(QueryObservation::Found(Box::new(snapshot_from_response(
        response,
        &key.account,
        &key.instrument,
    )?)))
}

/// 契约 G9：撤单，确认终结后才报 `Canceled`。
pub async fn cancel_order(
    rest: &RestApi,
    key: &OrderKey,
) -> Result<CancelObservation, AdapterError> {
    let query = params([
        ("symbol", json!(symbol(&key.instrument))),
        ("origClientOrderId", json!(key.client_order_id.clone())),
    ]);
    let response: OrderResponse =
        match call(rest, "/api/v3/order", Method::DELETE, query, true).await {
            Ok(response) => response,
            Err(ErrorClass::NotFound) => return Ok(CancelObservation::NotFound),
            Err(ErrorClass::OutcomeUnknown) => return Ok(CancelObservation::OutcomeUnknown),
            Err(class) => return Err(class.into_adapter_error()),
        };
    let final_filled_qty = parse_base(
        response
            .executed_qty
            .as_deref()
            .ok_or(AdapterError::OutcomeUnknown)?,
    )?;
    let observed = OrderKey::new(
        key.account.clone(),
        key.instrument.clone(),
        response
            .client_order_id
            .unwrap_or_else(|| key.client_order_id.clone()),
        Some(response.order_id.to_string()),
    );
    match response.status.as_deref() {
        Some("CANCELED" | "EXPIRED") => Ok(CancelObservation::Canceled {
            key: observed,
            final_filled_qty,
        }),
        // 已成交或未知状态不宣称撤单成功，交运行时重新查单定终态。
        _ => Ok(CancelObservation::NotFound),
    }
}

/// 契约 G10、H1：已知订单成交明细与实际费用。
pub async fn order_fills(rest: &RestApi, query: &OrderFillQuery) -> Result<FillPage, AdapterError> {
    let order_id = match query
        .key
        .exchange_order_id
        .as_deref()
        .and_then(|raw| raw.parse::<i64>().ok())
    {
        Some(id) => id,
        // 标准 QueryFillDetails 只带客户端 ID；myTrades 需要交易所订单 ID。
        // 先按客户端 ID 查单换取订单 ID，不猜测、不换 ID 重发。
        None => {
            let resolved: OrderResponse = call(
                rest,
                "/api/v3/order",
                Method::GET,
                params([
                    ("symbol", json!(symbol(&query.key.instrument))),
                    (
                        "origClientOrderId",
                        json!(query.key.client_order_id.clone()),
                    ),
                ]),
                true,
            )
            .await
            .map_err(|e| e.into_adapter_error())?;
            resolved.order_id
        }
    };
    let mut query_params = params([
        ("symbol", json!(symbol(&query.key.instrument))),
        ("orderId", json!(order_id)),
        ("limit", json!(MY_TRADES_LIMIT)),
    ]);
    if let Some(cursor) = &query.cursor {
        query_params.insert("fromId".to_owned(), json!(cursor.clone()));
    }
    let trades: Vec<TradeResponse> =
        match call(rest, "/api/v3/myTrades", Method::GET, query_params, true).await {
            Ok(trades) => trades,
            Err(class) => return Err(class.into_adapter_error()),
        };
    let page_len = trades.len();
    let mut fills = Vec::with_capacity(trades.len());
    let mut last_id = None;
    for trade in trades {
        last_id = Some(trade.id);
        if trade.order_id != order_id {
            continue;
        }
        let qty = parse_base(&trade.qty)?;
        let quote = parse_quote(&trade.quote_qty)?;
        let fee = match fee_asset(trade.commission_asset.as_deref(), &query.key.instrument) {
            Some(asset) => Some(ActualFee {
                asset,
                amount: Decimal::from_str(&trade.commission)
                    .map_err(|_| AdapterError::Unsupported)?,
                valuation: None,
                recovered: true,
            }),
            None => None,
        };
        fills.push(FillRecord {
            fill_key: FillKey::new(
                query.key.account.clone(),
                query.key.instrument.clone(),
                query.key.client_order_id.clone(),
                trade.id.to_string(),
            ),
            qty,
            quote,
            fee,
            at: TimestampMillis(trade.time.max(0) as u64),
        });
    }
    let complete = page_len < MY_TRADES_LIMIT;
    Ok(FillPage {
        fills,
        next_cursor: if complete {
            None
        } else {
            Some(last_id.unwrap_or(order_id).saturating_add(1).to_string())
        },
        complete,
    })
}

fn snapshot_from_response(
    raw: OrderResponse,
    account: &AccountKey,
    instrument: &InstrumentId,
) -> Result<OrderSnapshot, AdapterError> {
    if raw.symbol != symbol(instrument) || raw.order_id < 0 {
        return Err(AdapterError::Unsupported);
    }
    let client = raw
        .client_order_id
        .filter(|id| !id.is_empty())
        .ok_or(AdapterError::Unsupported)?;
    let original_qty = parse_base(raw.orig_qty.as_deref().ok_or(AdapterError::Unsupported)?)?;
    let filled_qty = parse_base(
        raw.executed_qty
            .as_deref()
            .ok_or(AdapterError::OutcomeUnknown)?,
    )?;
    let cumulative_quote = parse_quote(
        raw.cumulative_quote
            .as_deref()
            .ok_or(AdapterError::OutcomeUnknown)?,
    )?;
    let price = Decimal::from_str(raw.price.as_deref().ok_or(AdapterError::Unsupported)?)
        .map_err(|_| AdapterError::Unsupported)?;
    let side = match raw.side.as_deref() {
        Some("BUY") => OrderSide::Buy,
        Some("SELL") => OrderSide::Sell,
        _ => return Err(AdapterError::Unsupported),
    };
    let status = raw
        .status
        .as_deref()
        .and_then(order_status)
        .ok_or(AdapterError::Unsupported)?;
    if original_qty.get() <= Decimal::ZERO || filled_qty > original_qty || price < Decimal::ZERO {
        return Err(AdapterError::Unsupported);
    }
    Ok(OrderSnapshot {
        key: order_key(account, instrument, &client, Some(raw.order_id)),
        original_qty,
        side,
        price,
        status,
        filled_qty,
        cumulative_quote,
    })
}

fn order_key(
    account: &AccountKey,
    instrument: &InstrumentId,
    client: &str,
    exchange: Option<i64>,
) -> OrderKey {
    OrderKey::new(
        account.clone(),
        instrument.clone(),
        client,
        exchange.map(|id| id.to_string()),
    )
}

fn parse_base(raw: &str) -> Result<BaseQty, AdapterError> {
    BaseQty::from_str(raw).map_err(|_| AdapterError::Unsupported)
}

fn parse_quote(raw: &str) -> Result<QuoteAmount, AdapterError> {
    QuoteAmount::from_str(raw).map_err(|_| AdapterError::Unsupported)
}
