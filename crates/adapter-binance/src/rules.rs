//! 契约 G11/G12：静态交易规则映射与本地动态校验。

use exchange_api::AdapterError;
use grid_core::model::amount::{BaseQty, Price, QuoteAmount};
use grid_core::model::ids::InstrumentId;
use grid_core::model::market::{BookSnapshot, InstrumentRules, MarketKind};
use http::Method;
use rust_decimal::Decimal;
use serde_json::json;

use crate::mapping::symbol;
use crate::models::{BookTickerResponse, ExchangeInfoResponse, SymbolInfo};
use crate::rate_limit::AcquirePermit;
use crate::transport::{TransportCtx, call, call_with_meta, params};

/// 读取并转换指定交易对的静态规则；能力缺失时明确拒绝对应策略（A42）。
pub async fn instrument_rules(
    ctx: &TransportCtx<'_>,
    instrument: &InstrumentId,
) -> Result<InstrumentRules, AdapterError> {
    let sym = symbol(instrument);
    let (info, meta): (ExchangeInfoResponse, _) = call_with_meta(
        ctx,
        "/api/v3/exchangeInfo",
        Method::GET,
        params([("symbol", json!(sym))]),
        false,
    )
    .await
    .map_err(|e| e.into_adapter_error())?;
    if let Some(limiter) = ctx.limiter {
        let was_bootstrap = meta
            .permit
            .as_ref()
            .is_some_and(AcquirePermit::is_bootstrap);
        let cost = meta.cost.ok_or(AdapterError::Unsupported)?;
        limiter
            .apply_exchange_info(
                ctx.account,
                &info.rate_limits,
                &meta.reported_limits,
                was_bootstrap,
                cost,
                ctx.clock.now_ms(),
            )
            .map_err(|e| e.into_adapter_error())?;
    }
    drop(meta.permit);
    let entry = info
        .symbols
        .iter()
        .find(|s| s.symbol.eq_ignore_ascii_case(&sym))
        .ok_or(AdapterError::Unsupported)?;
    rules_from_symbol(entry, instrument)
}

fn parse_price(raw: Option<String>) -> Option<Price> {
    Price::new(Decimal::from_str_exact(&raw?).ok()?).ok()
}

fn parse_qty(raw: Option<String>) -> Option<BaseQty> {
    BaseQty::new(Decimal::from_str_exact(&raw?).ok()?).ok()
}

fn parse_quote(raw: Option<String>) -> Option<QuoteAmount> {
    QuoteAmount::new(Decimal::from_str_exact(&raw?).ok()?).ok()
}

/// 过滤器为 0 表示规则禁用，无法安全映射到领域模型的字段时返回 Unsupported。
pub fn rules_from_symbol(
    entry: &SymbolInfo,
    instrument: &InstrumentId,
) -> Result<InstrumentRules, AdapterError> {
    let spot_permission = if entry.permission_sets.is_empty() {
        entry.permissions.iter().any(|p| p == "SPOT")
    } else {
        entry
            .permission_sets
            .iter()
            .all(|set| set.iter().any(|p| p == "SPOT"))
    };
    if entry.status != "TRADING"
        || !entry.order_types.iter().any(|t| t == "LIMIT_MAKER")
        || entry.is_spot_trading_allowed != Some(true)
        || !spot_permission
        || instrument.market != MarketKind::Spot
        || !entry.symbol.eq_ignore_ascii_case(&symbol(instrument))
        || !entry
            .base_asset
            .eq_ignore_ascii_case(&instrument.base_asset)
        || !entry
            .quote_asset
            .eq_ignore_ascii_case(&instrument.quote_asset)
    {
        return Err(AdapterError::Unsupported);
    }
    let mut seen = std::collections::BTreeSet::new();
    for filter in &entry.filters {
        if !seen.insert(&filter.filter_type)
            || !matches!(
                filter.filter_type.as_str(),
                "PRICE_FILTER"
                    | "LOT_SIZE"
                    | "NOTIONAL"
                    | "MIN_NOTIONAL"
                    | "MARKET_LOT_SIZE"
                    | "ICEBERG_PARTS"
                    | "MAX_NUM_ALGO_ORDERS"
                    | "MAX_NUM_ICEBERG_ORDERS"
                    | "TRAILING_DELTA"
                    | "MAX_NUM_ORDER_LISTS"
                    | "PERCENT_PRICE"
                    | "PERCENT_PRICE_BY_SIDE"
                    | "MAX_NUM_ORDERS"
                    | "MAX_POSITION"
                    | "MAX_NUM_ORDER_AMENDS"
            )
        {
            return Err(AdapterError::Unsupported);
        }
        // 已知动态限制由交易所最终执行；这里只验证协议结构，不承诺本地动态合法性。
        let positive = |key: &str| {
            filter
                .str_field(key)
                .and_then(|v| Decimal::from_str_exact(&v).ok())
                .is_some_and(|v| v > Decimal::ZERO)
        };
        let valid = match filter.filter_type.as_str() {
            "PERCENT_PRICE" => {
                positive("multiplierUp")
                    && positive("multiplierDown")
                    && filter
                        .values
                        .get("avgPriceMins")
                        .and_then(|v| v.as_u64())
                        .is_some()
            }
            "PERCENT_PRICE_BY_SIDE" => {
                [
                    "bidMultiplierUp",
                    "bidMultiplierDown",
                    "askMultiplierUp",
                    "askMultiplierDown",
                ]
                .iter()
                .all(|key| positive(key))
                    && filter
                        .values
                        .get("avgPriceMins")
                        .and_then(|v| v.as_u64())
                        .is_some()
            }
            "MAX_POSITION" => positive("maxPosition"),
            "MAX_NUM_ORDERS" => filter
                .values
                .get("maxNumOrders")
                .and_then(|v| v.as_u64())
                .is_some_and(|v| v > 0),
            "MAX_NUM_ORDER_AMENDS" => filter
                .values
                .get("maxNumOrderAmends")
                .and_then(|v| v.as_u64())
                .is_some_and(|v| v > 0),
            _ => true,
        };
        if !valid {
            return Err(AdapterError::Unsupported);
        }
    }
    let filter = |name: &str| entry.filters.iter().find(|f| f.filter_type == name);
    let price = filter("PRICE_FILTER").ok_or(AdapterError::Unsupported)?;
    let lot = filter("LOT_SIZE").ok_or(AdapterError::Unsupported)?;
    let price_bound = |key| -> Result<Option<Price>, AdapterError> {
        let raw = price.str_field(key).ok_or(AdapterError::Unsupported)?;
        let value = Decimal::from_str_exact(&raw).map_err(|_| AdapterError::Unsupported)?;
        if value == Decimal::ZERO {
            Ok(None)
        } else {
            Price::new(value)
                .map(Some)
                .map_err(|_| AdapterError::Unsupported)
        }
    };
    let min_price = price_bound("minPrice")?;
    let max_price = price_bound("maxPrice")?;
    if matches!((min_price, max_price), (Some(min), Some(max)) if min > max) {
        return Err(AdapterError::Unsupported);
    }

    let price_tick = parse_price(price.str_field("tickSize")).ok_or(AdapterError::Unsupported)?;
    if price_tick.get() == Decimal::ZERO {
        return Err(AdapterError::Unsupported);
    }
    let qty_step = parse_qty(lot.str_field("stepSize")).ok_or(AdapterError::Unsupported)?;
    let min_qty = parse_qty(lot.str_field("minQty")).ok_or(AdapterError::Unsupported)?;
    let max_qty = parse_qty(lot.str_field("maxQty")).ok_or(AdapterError::Unsupported)?;
    if qty_step.get() == Decimal::ZERO || min_qty.get() == Decimal::ZERO || max_qty < min_qty {
        return Err(AdapterError::Unsupported);
    }
    let mut minimums = Vec::new();
    for name in ["NOTIONAL", "MIN_NOTIONAL"] {
        if let Some(filter) = filter(name) {
            let amount =
                parse_quote(filter.str_field("minNotional")).ok_or(AdapterError::Unsupported)?;
            if amount.get() == Decimal::ZERO {
                return Err(AdapterError::Unsupported);
            }
            minimums.push(amount);
        }
    }
    let min_quote_amount = minimums
        .into_iter()
        .max()
        .ok_or(AdapterError::Unsupported)?;
    let max_quote_amount = match filter("NOTIONAL") {
        Some(filter) => {
            parse_quote(filter.str_field("maxNotional")).ok_or(AdapterError::Unsupported)?
        }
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
    if max_quote_amount < min_quote_amount {
        return Err(AdapterError::Unsupported);
    }
    Ok(InstrumentRules {
        min_price,
        max_price,
        price_tick,
        qty_step,
        min_qty,
        max_qty,
        min_quote_amount,
        max_quote_amount,
    })
}

/// REST 重新确认盘口；`received_at` 取本地接收时间（bookTicker 无事件时间）。
pub async fn fetch_book(
    ctx: &TransportCtx<'_>,
    instrument: &InstrumentId,
) -> Result<BookSnapshot, AdapterError> {
    let ticker: BookTickerResponse = call(
        ctx,
        "/api/v3/ticker/bookTicker",
        Method::GET,
        params([("symbol", json!(symbol(instrument)))]),
        false,
    )
    .await
    .map_err(|e| e.into_adapter_error())?;
    let invalid_book = || AdapterError::Unavailable("invalid REST book facts".to_owned());
    if ticker.symbol != symbol(instrument) {
        return Err(invalid_book());
    }
    let best_bid = parse_price(Some(ticker.bid_price)).ok_or_else(invalid_book)?;
    let best_ask = parse_price(Some(ticker.ask_price)).ok_or_else(invalid_book)?;
    Ok(BookSnapshot {
        instrument: instrument.clone(),
        best_bid,
        best_ask,
        received_at: grid_core::model::ids::TimestampMillis(ctx.clock.now_ms()),
    })
}
