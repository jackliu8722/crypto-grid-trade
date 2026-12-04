//! `binance-sdk` 请求返回体的最小本地模型。
//!
//! 只描述本项目需要的字段，交易所原生形状全部留在本模块。
//! 数值字段一律用字符串接收再解析为 `Decimal`，不经过 `f64`。

use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize)]
pub struct OrderResponse {
    pub symbol: String,
    #[serde(rename = "orderId")]
    pub order_id: i64,
    #[serde(rename = "clientOrderId")]
    pub client_order_id: Option<String>,
    #[serde(rename = "origClientOrderId")]
    pub orig_client_order_id: Option<String>,
    #[serde(rename = "transactTime")]
    pub transact_time: Option<i64>,
    pub price: Option<String>,
    #[serde(rename = "origQty")]
    pub orig_qty: Option<String>,
    #[serde(rename = "executedQty")]
    pub executed_qty: Option<String>,
    #[serde(rename = "cummulativeQuoteQty")]
    pub cumulative_quote: Option<String>,
    pub status: Option<String>,
    pub side: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TradeResponse {
    pub id: i64,
    #[serde(rename = "orderId")]
    pub order_id: i64,
    pub symbol: String,
    pub price: String,
    pub qty: String,
    #[serde(rename = "quoteQty")]
    pub quote_qty: String,
    pub commission: Option<String>,
    #[serde(rename = "commissionAsset")]
    pub commission_asset: Option<String>,
    pub time: i64,
    #[serde(rename = "isBuyer")]
    pub is_buyer: bool,
    #[serde(rename = "isMaker")]
    pub is_maker: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BalanceResponse {
    pub asset: String,
    pub free: String,
    pub locked: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AccountResponse {
    pub balances: Vec<BalanceResponse>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CommissionRates {
    pub maker: String,
    pub taker: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CommissionDiscount {
    #[serde(rename = "enabledForAccount", default)]
    pub enabled_for_account: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CommissionResponse {
    #[serde(rename = "standardCommission")]
    pub standard: CommissionRates,
    #[serde(rename = "taxCommission", default)]
    pub tax: Option<CommissionRates>,
    #[serde(default)]
    pub discount: Option<CommissionDiscount>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BookTickerResponse {
    pub symbol: String,
    #[serde(rename = "bidPrice")]
    pub bid_price: String,
    #[serde(rename = "askPrice")]
    pub ask_price: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Filter {
    #[serde(rename = "filterType")]
    pub filter_type: String,
    #[serde(flatten)]
    pub values: BTreeMap<String, serde_json::Value>,
}

impl Filter {
    pub fn str_field(&self, key: &str) -> Option<String> {
        self.values
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct SymbolInfo {
    pub symbol: String,
    pub status: String,
    #[serde(rename = "baseAsset")]
    pub base_asset: String,
    #[serde(rename = "quoteAsset")]
    pub quote_asset: String,
    #[serde(rename = "orderTypes", default)]
    pub order_types: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(rename = "permissionSets", default)]
    pub permission_sets: Vec<Vec<String>>,
    #[serde(rename = "isSpotTradingAllowed")]
    pub is_spot_trading_allowed: Option<bool>,
    #[serde(default)]
    pub filters: Vec<Filter>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RateLimitEntry {
    #[serde(rename = "rateLimitType")]
    pub rate_limit_type: String,
    pub interval: String,
    #[serde(rename = "intervalNum")]
    pub interval_num: u32,
    pub limit: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ExchangeInfoResponse {
    #[serde(rename = "rateLimits", default)]
    pub rate_limits: Vec<RateLimitEntry>,
    pub symbols: Vec<SymbolInfo>,
}
