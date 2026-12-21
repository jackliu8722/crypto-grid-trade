//! 网格生成与启动选格；全部为纯数值转换，无 IO、网络或墙上时钟。

use crate::model::CoreError;
use crate::model::amount::{Price, align_price_up};
use crate::model::market::{BookSnapshot, InstrumentRules};
use rust_decimal::Decimal;

fn ov(value: Option<Decimal>) -> Result<Decimal, CoreError> {
    value.ok_or_else(|| CoreError::AssetAnomaly("decimal overflow".to_owned()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridMode {
    Arithmetic,
    Geometric,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridParams {
    pub mode: GridMode,
    pub lower: Price,
    pub upper: Price,
    pub grid_count: u32,
}

/// 已规范化、固定保存的价格表；普通重启不重新求根。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridDefinition {
    pub mode: GridMode,
    pub lower: Price,
    pub upper: Price,
    pub grid_count: u32,
    /// 严格递增，长度 grid_count + 1。
    pub prices: Vec<Price>,
}

pub fn generate_grid(
    params: &GridParams,
    rules: &InstrumentRules,
) -> Result<GridDefinition, CoreError> {
    let l = params.lower.get();
    let u = params.upper.get();
    let n = params.grid_count;
    if l <= Decimal::ZERO || u <= l || n == 0 {
        return Err(CoreError::RuleViolation(
            "grid requires 0 < L < U and a positive grid count".to_owned(),
        ));
    }
    let raw = match params.mode {
        GridMode::Arithmetic => arithmetic_prices(l, u, n)?,
        GridMode::Geometric => geometric_prices(l, u, n, rules.price_tick)?,
    };
    let mut prices: Vec<Price> = Vec::with_capacity(raw.len());
    for value in raw {
        let aligned = align_price_up(Price::new(value)?, rules.price_tick)?;
        if aligned.get() < l || aligned.get() > u || !rules.allows_price(aligned) {
            return Err(CoreError::RuleViolation(
                "normalized price falls outside [L, U]".to_owned(),
            ));
        }
        if let Some(previous) = prices.last()
            && aligned.get() <= previous.get()
        {
            return Err(CoreError::RuleViolation(
                "normalized prices are not strictly increasing".to_owned(),
            ));
        }
        prices.push(aligned);
    }
    if prices.len() != n as usize + 1 {
        return Err(CoreError::RuleViolation(
            "price table length does not match grid count".to_owned(),
        ));
    }
    Ok(GridDefinition {
        mode: params.mode,
        lower: params.lower,
        upper: params.upper,
        grid_count: n,
        prices,
    })
}

fn arithmetic_prices(l: Decimal, u: Decimal, n: u32) -> Result<Vec<Decimal>, CoreError> {
    let step = ov(ov(u.checked_sub(l))?.checked_div(Decimal::from(n)))?;
    let mut prices = Vec::with_capacity(n as usize + 1);
    for i in 0..=n {
        let offset = ov(step.checked_mul(Decimal::from(i)))?;
        prices.push(ov(l.checked_add(offset))?);
    }
    Ok(prices)
}

/// 二分求 ratio = (U/L)^(1/N)，最多 128 次。
/// 精确命中可表示的根，或上下界生成的全部内部规范化价格相同才接受；不猜测 tick 边界的结果。
fn geometric_prices(
    l: Decimal,
    u: Decimal,
    n: u32,
    tick: Price,
) -> Result<Vec<Decimal>, CoreError> {
    let target = ov(u.checked_div(l))?;
    let mut lo = Decimal::ONE;
    let mut hi = target;
    let mut exact: Option<Decimal> = None;
    for _ in 0..128 {
        let mid = ov(ov(lo.checked_add(hi))?.checked_div(Decimal::from(2)))?;
        if mid <= lo || mid >= hi {
            break;
        }
        let power = ratio_power(mid, n)?;
        if power == target {
            exact = Some(mid);
            break;
        }
        if power < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    if exact.is_none() {
        let lo_inner = normalized_inner(lo, l, u, n, tick)?;
        let hi_inner = normalized_inner(hi, l, u, n, tick)?;
        if lo_inner != hi_inner {
            return Err(CoreError::RuleViolation(
                "geometric root is not resolvable at the tick boundary".to_owned(),
            ));
        }
    }
    table_from_ratio(exact.unwrap_or(lo), l, u, n)
}

fn ratio_power(ratio: Decimal, n: u32) -> Result<Decimal, CoreError> {
    let mut acc = Decimal::ONE;
    for _ in 0..n {
        acc = ov(acc.checked_mul(ratio))?;
    }
    Ok(acc)
}

/// 两端点直接取 L/U，只对内部点做累乘，避免端点漂移。
fn table_from_ratio(
    ratio: Decimal,
    l: Decimal,
    u: Decimal,
    n: u32,
) -> Result<Vec<Decimal>, CoreError> {
    let mut prices = Vec::with_capacity(n as usize + 1);
    prices.push(l);
    let mut value = l;
    for _ in 1..n {
        value = ov(value.checked_mul(ratio))?;
        prices.push(value);
    }
    prices.push(u);
    Ok(prices)
}

fn normalized_inner(
    ratio: Decimal,
    l: Decimal,
    u: Decimal,
    n: u32,
    tick: Price,
) -> Result<Vec<Price>, CoreError> {
    let table = table_from_ratio(ratio, l, u, n)?;
    let mut inner = Vec::new();
    for value in table.iter().skip(1).take(n as usize - 1) {
        inner.push(align_price_up(Price::new(*value)?, tick)?);
    }
    Ok(inner)
}

/// 启动选格结果；候选不足与区间外都记为等待，不是静态配置错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuySelection {
    pub prices: Vec<Price>,
    pub gap: u32,
    pub in_range: bool,
}

/// 区间判断包含上下边界；选格仍严格低于新鲜买一，向下取最近空闲买点。
pub fn select_initial_buys(
    def: &GridDefinition,
    book: &BookSnapshot,
    count: u32,
) -> Result<BuySelection, CoreError> {
    let bid = book.best_bid.get();
    let in_range = bid >= def.lower.get() && bid <= def.upper.get();
    if !in_range {
        return Ok(BuySelection {
            prices: Vec::new(),
            gap: count,
            in_range: false,
        });
    }
    let mut prices = Vec::new();
    for price in def.prices.iter().rev() {
        if price.get() >= bid {
            continue;
        }
        if prices.len() >= count as usize {
            break;
        }
        prices.push(*price);
    }
    Ok(BuySelection {
        gap: count.saturating_sub(prices.len() as u32),
        prices,
        in_range: true,
    })
}
