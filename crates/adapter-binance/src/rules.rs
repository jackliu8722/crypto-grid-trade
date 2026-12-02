//! 契约 G11/G12：静态交易规则映射与本地动态校验。

use std::str::FromStr;

use binance_sdk::spot::rest_api::RestApi;
use exchange_api::{AdapterError, ValidationReason, ValidationResult};
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::ids::InstrumentId;
use grid_core::model::market::{BookSnapshot, InstrumentRules};
use grid_core::model::order::OrderSide;
use http::Method;
use rust_decimal::Decimal;
use serde_json::json;

use crate::config::Clock;
use crate::mapping::symbol;
use crate::models::{BookTickerResponse, ExchangeInfoResponse, SymbolInfo};
use crate::transport::{call, params};

/// 读取并转换指定交易对的静态规则；能力缺失时明确拒绝对应策略（A42）。
pub async fn instrument_rules(
    rest: &RestApi,
    instrument: &InstrumentId,
) -> Result<InstrumentRules, AdapterError> {
    let sym = symbol(instrument);
    let info: ExchangeInfoResponse = call(
        rest,
        "/api/v3/exchangeInfo",
        Method::GET,
        params([("symbol", json!(sym))]),
        false,
    )
    .await
    .map_err(|e| e.into_adapter_error())?;
    let entry = info
        .symbols
        .iter()
        .find(|s| s.symbol.eq_ignore_ascii_case(&sym))
        .ok_or_else(|| AdapterError::Unsupported)?;
    rules_from_symbol(entry, instrument)
}

fn parse_price(raw: Option<String>) -> Option<Price> {
    Price::from_str(&raw?).ok()
}

fn parse_qty(raw: Option<String>) -> Option<BaseQty> {
    BaseQty::from_str(&raw?).ok()
}

fn parse_quote(raw: Option<String>) -> Option<QuoteAmount> {
    QuoteAmount::from_str(&raw?).ok()
}

/// 过滤器为 0 表示规则禁用，无法安全映射到领域模型的字段时返回 Unsupported。
pub fn rules_from_symbol(
    entry: &SymbolInfo,
    instrument: &InstrumentId,
) -> Result<InstrumentRules, AdapterError> {
    if entry.status != "TRADING"
        || !entry.order_types.iter().any(|t| t == "LIMIT_MAKER")
        || !entry.permissions.iter().any(|p| p == "SPOT")
    {
        return Err(AdapterError::Unsupported);
    }
    let filter = |name: &str| entry.filters.iter().find(|f| f.filter_type == name);
    let price = filter("PRICE_FILTER").ok_or(AdapterError::Unsupported)?;
    let lot = filter("LOT_SIZE").ok_or(AdapterError::Unsupported)?;
    let price_tick = parse_price(price.str_field("tickSize")).ok_or(AdapterError::Unsupported)?;
    if price_tick.get() == Decimal::ZERO {
        return Err(AdapterError::Unsupported);
    }
    let qty_step = parse_qty(lot.str_field("stepSize")).ok_or(AdapterError::Unsupported)?;
    let min_qty = parse_qty(lot.str_field("minQty")).ok_or(AdapterError::Unsupported)?;
    let max_qty = parse_qty(lot.str_field("maxQty")).ok_or(AdapterError::Unsupported)?;
    if qty_step.get() == Decimal::ZERO {
        return Err(AdapterError::Unsupported);
    }
    let notional = filter("NOTIONAL").or_else(|| filter("MIN_NOTIONAL"));
    let min_quote_amount = notional
        .and_then(|f| f.str_field("minNotional"))
        .and_then(|raw| parse_quote(Some(raw)))
        .ok_or(AdapterError::Unsupported)?;
    let max_quote_amount = match filter("NOTIONAL").and_then(|f| f.str_field("maxNotional")) {
        Some(raw) => parse_quote(Some(raw)).ok_or(AdapterError::Unsupported)?,
        None => {
            let max_price = parse_price(price.str_field("maxPrice"));
            let (Some(max_price), Some(max_qty)) = (max_price, Some(max_qty)) else {
                return Err(AdapterError::Unsupported);
            };
            let product = max_price
                .get()
                .checked_mul(max_qty.get())
                .ok_or(AdapterError::Unsupported)?;
            QuoteAmount::new(product).map_err(|_| AdapterError::Unsupported)?
        }
    };
    // 领域模型只保留精度与范围；交易对身份与权限已在本函数入口校验。
    let _ = instrument;
    Ok(InstrumentRules {
        price_tick,
        qty_step,
        min_qty,
        max_qty,
        min_quote_amount,
        max_quote_amount,
    })
}

/// 纯本地动态校验：静态过滤器 + 可选的新鲜盘口做提示性预判。
/// 交易所原生 `LIMIT_MAKER` 仍是唯一保证，本地预判不替代它。
pub fn validate_with_rules(
    rules: &InstrumentRules,
    draft: &exchange_api::OrderDraft,
    book: Option<&BookSnapshot>,
) -> ValidationResult {
    let price = draft.price.get();
    let qty = draft.qty.get();
    let tick = rules.price_tick.get();
    let step = rules.qty_step.get();
    if tick <= Decimal::ZERO || step <= Decimal::ZERO {
        return ValidationResult::Rejected(ValidationReason::Unsupported);
    }
    if price % tick != Decimal::ZERO {
        return ValidationResult::Rejected(ValidationReason::PriceStep);
    }
    if qty % step != Decimal::ZERO || qty < rules.min_qty.get() || qty > rules.max_qty.get() {
        return ValidationResult::Rejected(ValidationReason::QtyStep);
    }
    let Some(notional) = price.checked_mul(qty) else {
        return ValidationResult::Rejected(ValidationReason::Unsupported);
    };
    if notional < rules.min_quote_amount.get() {
        return ValidationResult::Rejected(ValidationReason::BelowMinimum);
    }
    if notional > rules.max_quote_amount.get() {
        return ValidationResult::Rejected(ValidationReason::AboveMaximum);
    }
    if let Some(book) = book {
        let crosses = match draft.side {
            OrderSide::Buy => price >= book.best_ask.get(),
            OrderSide::Sell => price <= book.best_bid.get(),
        };
        if crosses {
            return ValidationResult::Rejected(ValidationReason::MakerWouldTake);
        }
    }
    ValidationResult::Allowed
}

/// REST 重新确认盘口；`received_at` 取本地接收时间（bookTicker 无事件时间）。
pub async fn fetch_book(
    rest: &RestApi,
    instrument: &InstrumentId,
    clock: &Clock,
) -> Result<BookSnapshot, AdapterError> {
    let ticker: BookTickerResponse = call(
        rest,
        "/api/v3/ticker/bookTicker",
        Method::GET,
        params([("symbol", json!(symbol(instrument)))]),
        false,
    )
    .await
    .map_err(|e| e.into_adapter_error())?;
    let best_bid = Price::from_str(&ticker.bid_price).map_err(|_| AdapterError::Unsupported)?;
    let best_ask = Price::from_str(&ticker.ask_price).map_err(|_| AdapterError::Unsupported)?;
    Ok(BookSnapshot {
        instrument: instrument.clone(),
        best_bid,
        best_ask,
        received_at: grid_core::model::ids::TimestampMillis(clock.now_ms()),
    })
}

/// 契约 G12：静态规则 + 最近盘口的提示性预判；不替代交易所原生 maker-only。
pub async fn validate_order(
    rest: &RestApi,
    draft: &exchange_api::OrderDraft,
    clock: &Clock,
) -> Result<ValidationResult, AdapterError> {
    let rules = instrument_rules(rest, &draft.instrument).await?;
    let book = match fetch_book(rest, &draft.instrument, clock).await {
        Ok(book) => Some(book),
        // 盘口不可用不伪造新鲜时间，只做静态校验。
        Err(_) => None,
    };
    Ok(validate_with_rules(&rules, draft, book.as_ref()))
}
