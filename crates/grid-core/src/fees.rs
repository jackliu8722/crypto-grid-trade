//! 费用模型：估算、实际费用、第三币估值证据与等待状态。
//!
//! 全部为领域内表达，不依赖交易所字段或 IO。

use crate::model::amount::{Price, QuoteAmount};
use crate::model::ids::TimestampMillis;
use crate::model::order::OrderSide;
use rust_decimal::Decimal;
use std::collections::BTreeSet;

/// 扣费资产；第三币以币种标识表示，核心不解析交易所专属字段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeeAsset {
    Base,
    Quote,
    Third(String),
}

/// 费用估算：方向、扣费资产、保守费率上界与有效期。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeeEstimate {
    pub side: OrderSide,
    pub asset: FeeAsset,
    pub conservative_rate: Decimal,
    pub valid_until: TimestampMillis,
}

impl FeeEstimate {
    pub fn is_expired(&self, now: TimestampMillis) -> bool {
        now.0 > self.valid_until.0
    }
}

/// 费用/估值缺失时的稳定等待原因，供结算返回待结算状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeeWait {
    EstimateMissing,
    EstimateExpired,
    ActualFeeMissing,
    ValuationPathMissing,
}

/// 估值来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValuationSource {
    FreshBook,
    Recovered,
}

/// 第三币费用折算证据：计价币估值、价格、路径、来源、时点及补算标记。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeeValuation {
    pub quote_value: QuoteAmount,
    pub price: Price,
    pub path: Vec<String>,
    pub source: ValuationSource,
    pub recovered: bool,
    pub at: TimestampMillis,
}

/// 实际费用：原币种数量与估值证据；恢复补算单独标记。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActualFee {
    pub asset: FeeAsset,
    pub amount: Decimal,
    pub valuation: Option<FeeValuation>,
    pub recovered: bool,
}

/// 换算路径的一跳：1 单位 from = price 单位 to。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversionLeg {
    pub from_asset: String,
    pub to_asset: String,
    pub price: Price,
}

/// 把第三币费用折算到计价币；优先直接路径，路径须连续、无环且终点为计价币。
pub fn value_third_fee(
    amount: Decimal,
    candidates: &[Vec<ConversionLeg>],
    from_asset: &str,
    quote_asset: &str,
) -> Result<(QuoteAmount, Vec<String>), FeeWait> {
    let mut valid: Vec<&Vec<ConversionLeg>> = candidates
        .iter()
        .filter(|legs| path_is_valid(legs, from_asset, quote_asset))
        .collect();
    valid.sort_by_key(|legs| legs.len());
    let legs = *valid.first().ok_or(FeeWait::ValuationPathMissing)?;

    let mut factor = Decimal::ONE;
    for leg in legs {
        factor = factor
            .checked_mul(leg.price.get())
            .ok_or(FeeWait::ValuationPathMissing)?;
    }
    let value = amount
        .checked_mul(factor)
        .ok_or(FeeWait::ValuationPathMissing)?;
    let value = QuoteAmount::new(value).map_err(|_| FeeWait::ValuationPathMissing)?;

    let mut path = vec![from_asset.to_owned()];
    for leg in legs {
        path.push(leg.to_asset.clone());
    }
    Ok((value, path))
}

/// 结算前费用就绪检查：估算缺失、过期、实际费用缺失或第三币估值缺失各返回稳定等待原因。
pub fn check_fee_readiness(
    estimate: Option<&FeeEstimate>,
    actual: Option<&ActualFee>,
    now: TimestampMillis,
) -> Result<(), FeeWait> {
    let estimate = estimate.ok_or(FeeWait::EstimateMissing)?;
    if estimate.is_expired(now) {
        return Err(FeeWait::EstimateExpired);
    }
    let actual = actual.ok_or(FeeWait::ActualFeeMissing)?;
    if matches!(actual.asset, FeeAsset::Third(_)) && actual.valuation.is_none() {
        return Err(FeeWait::ValuationPathMissing);
    }
    Ok(())
}

/// 从卖出费估算取计价币卖出费率上界；方向/资产不符、过期或缺失返回等待原因。
pub fn quote_sell_fee_rate(
    estimate: Option<&FeeEstimate>,
    now: TimestampMillis,
) -> Result<Decimal, FeeWait> {
    let estimate = estimate.ok_or(FeeWait::EstimateMissing)?;
    if estimate.side != OrderSide::Sell || estimate.asset != FeeAsset::Quote {
        return Err(FeeWait::EstimateMissing);
    }
    if estimate.is_expired(now) {
        return Err(FeeWait::EstimateExpired);
    }
    if estimate.conservative_rate < Decimal::ZERO || estimate.conservative_rate >= Decimal::ONE {
        return Err(FeeWait::EstimateMissing);
    }
    Ok(estimate.conservative_rate)
}

fn path_is_valid(legs: &[ConversionLeg], from_asset: &str, quote_asset: &str) -> bool {
    if legs.is_empty() {
        return false;
    }
    let mut seen = BTreeSet::new();
    seen.insert(from_asset.to_owned());
    let mut current = from_asset.to_owned();
    for leg in legs {
        if leg.from_asset != current {
            return false;
        }
        if !seen.insert(leg.to_asset.clone()) {
            return false;
        }
        current = leg.to_asset.clone();
    }
    current == quote_asset
}
