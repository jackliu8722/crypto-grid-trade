//! 网格生成、启动选格与静态盈利检查；全部为纯数值转换，无 IO、网络或墙上时钟。

use crate::fees::{FeeEstimate, FeeWait, quote_sell_fee_rate};
use crate::model::CoreError;
use crate::model::amount::{
    BaseQty, Price, QuoteAmount, QuotePnl, RetentionRatio, align_price_up, align_qty_down,
};
use crate::model::ids::{GridId, TimestampMillis};
use crate::model::market::{BookSnapshot, InstrumentRules};
use crate::settlement::{SellEstimateInput, estimate_sell};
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

pub struct StaticCheckInput<'a> {
    pub grid: &'a GridDefinition,
    pub rules: &'a InstrumentRules,
    pub grid_quote_amount: QuoteAmount,
    pub retention: RetentionRatio,
    /// maker 卖出费估算；None 表示远端依赖未就绪，必须等待而非当作零费率。
    pub fee_estimate: Option<&'a FeeEstimate>,
    pub now: TimestampMillis,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StaticVerdict {
    Ready { per_grid: Vec<GridStaticResult> },
    Wait(FeeWait),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridStaticResult {
    pub grid_id: GridId,
    pub buy_price: Price,
    pub sell_price: Price,
    pub buy_qty: BaseQty,
    pub estimated_net: QuotePnl,
}

/// 逐格静态检查：买量 floor_to_step(单格金额/买价)、名义额不超单格金额、
/// 静态数量/名义额规则，以及复用 Task 3 估算的保守净盈余；不借更优卖价救亏损格。
pub fn check_static_profit(input: &StaticCheckInput) -> Result<StaticVerdict, CoreError> {
    let fee_rate = match quote_sell_fee_rate(input.fee_estimate, input.now) {
        Ok(rate) => rate,
        Err(wait) => return Ok(StaticVerdict::Wait(wait)),
    };
    if input.grid_quote_amount.get() <= Decimal::ZERO {
        return Err(CoreError::RuleViolation(
            "grid quote amount must be positive".to_owned(),
        ));
    }
    let mut per_grid = Vec::with_capacity(input.grid.grid_count as usize);
    for i in 0..input.grid.grid_count as usize {
        let buy_price = input.grid.prices[i];
        let sell_price = input.grid.prices[i + 1];
        let grid_id = GridId::new(format!("grid-{i}"));
        if !input.rules.allows_price(buy_price) || !input.rules.allows_price(sell_price) {
            return Err(CoreError::RuleViolation(format!(
                "{grid_id}: price violates static rules"
            )));
        }

        let raw_qty = ov(input.grid_quote_amount.get().checked_div(buy_price.get()))?;
        let buy_qty = align_qty_down(BaseQty::new(raw_qty)?, input.rules.qty_step)?;
        let notional = ov(buy_price.get().checked_mul(buy_qty.get()))?;
        if notional > input.grid_quote_amount.get() {
            return Err(CoreError::RuleViolation(format!(
                "{grid_id}: notional exceeds grid quote amount"
            )));
        }
        if buy_qty.get() < input.rules.min_qty.get() || buy_qty.get() > input.rules.max_qty.get() {
            return Err(CoreError::RuleViolation(format!(
                "{grid_id}: quantity violates static rules"
            )));
        }
        if notional < input.rules.min_quote_amount.get()
            || notional > input.rules.max_quote_amount.get()
        {
            return Err(CoreError::RuleViolation(format!(
                "{grid_id}: notional violates static rules"
            )));
        }

        // 买入费按保守 maker 上界计入成本；卖出费由估算公式处理，费用单独预留。
        let cost = ov(input
            .grid_quote_amount
            .get()
            .checked_mul(ov(Decimal::ONE.checked_add(fee_rate))?))?;
        let estimate = estimate_sell(&SellEstimateInput {
            source_qty: buy_qty,
            cost: QuoteAmount::new(cost)?,
            price: sell_price,
            retention: input.retention,
            quote_fee_rate: fee_rate,
            qty_step: Some(input.rules.qty_step),
        })
        .map_err(|error| {
            CoreError::RuleViolation(format!("{grid_id}: sell estimate failed: {error}"))
        })?;
        // 数量步长可能把计划卖量压到 0；此时净盈余只是按卖价估值的账面数，
        // 该格实际挂不出卖单，必须拒绝配置而不是放行。
        if estimate.planned_sell.get() <= Decimal::ZERO
            || estimate.planned_sell.get() < input.rules.min_qty.get()
        {
            return Err(CoreError::RuleViolation(format!(
                "{grid_id}: planned sell quantity is zero or below minimum quantity"
            )));
        }
        if estimate.estimated_net.get() <= Decimal::ZERO {
            return Err(CoreError::RuleViolation(format!(
                "{grid_id}: non-positive estimated surplus"
            )));
        }
        per_grid.push(GridStaticResult {
            grid_id,
            buy_price,
            sell_price,
            buy_qty,
            estimated_net: estimate.estimated_net,
        });
    }
    Ok(StaticVerdict::Ready { per_grid })
}
