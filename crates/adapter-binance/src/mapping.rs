//! 纯映射：标识、订单状态、扣费资产、错误分类。
//!
//! 所有函数不触碰 IO；fixture 测试直接构造 SDK 错误信息或 JSON 值调用。

use binance_sdk::errors::ConnectorError;
use exchange_api::AdapterError;
use grid_core::fees::FeeAsset;
use grid_core::model::ids::InstrumentId;
use grid_core::model::market::MarketKind;
use grid_core::model::state::OrderStatus;

use crate::error::ErrorClass;

/// 契约 G1：领域交易对 → 交易所 symbol，核心不认识交易所字符串格式。
pub fn symbol(instrument: &InstrumentId) -> String {
    format!("{}{}", instrument.base_asset, instrument.quote_asset).to_ascii_uppercase()
}

/// 私有流事件里的 symbol → 领域交易对；只接受调用方显式登记的交易对。
pub fn instrument_from_symbol(symbol: &str, known: &[InstrumentId]) -> Option<InstrumentId> {
    known.iter().find(|i| symbol.eq_ignore_ascii_case(&symbol(i))).cloned()
}

/// 契约 G2：客户端订单 ID 保守校验。字符集与长度的官方出处待核验，
/// 这里只做不接受非法字符与超长的下限校验，Adapter 不改写核心生成的 ID。
pub fn client_order_id_valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 36
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'/'))
}

/// 契约 G8：交易所订单状态 → 标准状态。未知字符串返回 None，不猜测。
pub fn order_status(raw: &str) -> Option<OrderStatus> {
    match raw {
        "NEW" | "PENDING_NEW" => Some(OrderStatus::Open),
        "PARTIALLY_FILLED" => Some(OrderStatus::PartiallyFilled),
        "FILLED" => Some(OrderStatus::Filled),
        "CANCELED" | "PENDING_CANCEL" => Some(OrderStatus::Canceled),
        "EXPIRED" | "EXPIRED_IN_MATCH" => Some(OrderStatus::Expired),
        "REJECTED" => Some(OrderStatus::Rejected),
        _ => None,
    }
}

/// 契约 H1：`commissionAsset` → 扣费资产。缺失或空串交调用方按「费用缺失」处理。
pub fn fee_asset(asset: Option<&str>, instrument: &InstrumentId) -> Option<FeeAsset> {
    let asset = asset?;
    if asset.is_empty() {
        return None;
    }
    if asset.eq_ignore_ascii_case(&instrument.quote_asset) {
        Some(FeeAsset::Quote)
    } else if asset.eq_ignore_ascii_case(&instrument.base_asset) {
        Some(FeeAsset::Base)
    } else {
        Some(FeeAsset::Third(asset.to_uppercase()))
    }
}

const MSG_WOULD_MATCH: &str = "Order would immediately match and take.";
const MSG_INSUFFICIENT: &str = "Account has insufficient balance for requested action.";

/// 契约 G4–G6、G.1：先按数值错误码分类；只有撮合引擎拒单族（-1010/-2010）
/// 再按官方固定文本区分「会立即成交」与「余额不足」，未知文本一律按明确拒单。
pub fn error_class(error: &ConnectorError) -> ErrorClass {
    use ConnectorError::*;
    match error {
        TooManyRequestsError { retry_after, .. } | RateLimitBanError { retry_after, .. } => {
            ErrorClass::RateLimited {
                retry_after_ms: retry_after.unwrap_or(0).saturating_mul(1000) as u64,
            }
        }
        UnauthorizedError { .. } | ForbiddenError { .. } => {
            // -2015/-1002 等权限类；签名错误单独由 BadRequest 的数值码处理。
            match code_of(error) {
                Some(-2014 | -2015 | -1002 | -1022) => ErrorClass::Unauthorized,
                _ => ErrorClass::Unauthorized,
            }
        }
        ServerError { .. } | NetworkError(_) => ErrorClass::OutcomeUnknown,
        NotFoundError { code, .. } => match code {
            Some(-2013 | -2026) => ErrorClass::NotFound,
            _ => ErrorClass::Unavailable("not found".to_owned()),
        },
        BadRequestError { code, msg, .. } | ConnectorClientError { code, msg, .. } => {
            classify_code_msg(*code, msg)
        }
        ConflictError { code, msg, .. } => classify_code_msg(*code, msg),
        _ => ErrorClass::Unavailable("unclassified connector error".to_owned()),
    }
}

fn code_of(error: &ConnectorError) -> Option<i64> {
    use ConnectorError::*;
    match error {
        ConnectorClientError { code, .. }
        | UnauthorizedError { code, .. }
        | ForbiddenError { code, .. }
        | TooManyRequestsError { code, .. }
        | RateLimitBanError { code, .. }
        | NotFoundError { code, .. }
        | BadRequestError { code, .. }
        | ConflictError { code, .. } => *code,
        _ => None,
    }
}

fn classify_code_msg(code: Option<i64>, msg: &str) -> ErrorClass {
    match code {
        Some(-2013 | -2026) => ErrorClass::NotFound,
        Some(-2010 | -1010) => {
            if msg == MSG_WOULD_MATCH {
                ErrorClass::MakerWouldTake
            } else if msg == MSG_INSUFFICIENT {
                ErrorClass::InsufficientFunds
            } else {
                ErrorClass::DefinitivelyRejected
            }
        }
        Some(-1000 | -1001 | -1006 | -1007) => ErrorClass::OutcomeUnknown,
        Some(-1003) => ErrorClass::RateLimited { retry_after_ms: 0 },
        Some(-1021) => ErrorClass::Unavailable("timestamp outside recvWindow".to_owned()),
        Some(-2014 | -2015 | -1002 | -1022) => ErrorClass::Unauthorized,
        Some(-2011) => ErrorClass::NotFound,
        Some(_) => ErrorClass::DefinitivelyRejected,
        None => {
            if msg.contains("timed out") || msg.contains("error sending request") {
                ErrorClass::OutcomeUnknown
            } else {
                ErrorClass::Unavailable("connector error without structured code".to_owned())
            }
        }
    }
}

/// 任何 SDK 请求错误（含 `send_*` 直接返回的 anyhow 错误）转成类别。
pub fn classify_anyhow(error: &dyn std::error::Error) -> ErrorClass {
    let mut source: Option<&dyn std::error::Error> = Some(error);
    while let Some(current) = source {
        if let Some(connector) = current.downcast_ref::<ConnectorError>() {
            return error_class(connector);
        }
        source = current.source();
    }
    let text = error.to_string();
    if text.contains("timed out") || text.contains("error sending request") {
        ErrorClass::OutcomeUnknown
    } else {
        ErrorClass::Unavailable("network or transport error".to_owned())
    }
}

/// 私有流 `executionReport.r` 是机器可读拒单原因，优先于文本。
pub fn reject_reason_from_stream(r: &str) -> Option<ErrorClass> {
    match r {
        "WOULD_MATCH_IMMEDIATELY" => Some(ErrorClass::MakerWouldTake),
        "INSUFFICIENT_BALANCES" => Some(ErrorClass::InsufficientFunds),
        "NONE" | "" => None,
        _ => Some(ErrorClass::DefinitivelyRejected),
    }
}

/// 把类别转成标准错误（供只读入口使用）；交易入口另行转成三态观察。
pub fn adapter_error(class: ErrorClass) -> AdapterError {
    class.into_adapter_error()
}

/// 新秤：仅用于 fixture 测试，构造带数值码与消息的 SDK 错误。
#[cfg(test)]
pub fn connector_error(code: i64, msg: &str) -> ConnectorError {
    ConnectorError::BadRequestError {
        msg: msg.to_owned(),
        code: Some(code),
        body: None,
    }
}
