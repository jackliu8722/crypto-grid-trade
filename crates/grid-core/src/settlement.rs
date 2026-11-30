//! 卖量估算与逐笔独立结算；全部为纯数值转换，无 IO、网络或墙上时钟。

use crate::model::CoreError;
use crate::model::amount::{BaseQty, Price, QuoteAmount, QuotePnl, RetentionRatio};
use rust_decimal::Decimal;

fn ov(value: Option<Decimal>) -> Result<Decimal, CoreError> {
    value.ok_or_else(|| CoreError::AssetAnomaly("decimal overflow".to_owned()))
}

/// 按"合法且不超卖 → 尽量满足计划净回款 → 接近留币比例"选择临近合法步长。
/// 不超卖指不超过来源 Q；允许上探下一合法步长，但必须落在来源边界内。
fn choose_legal_sell(ideal: Decimal, q: Decimal, step: BaseQty) -> Result<BaseQty, CoreError> {
    let step_value = step.get();
    if step_value <= Decimal::ZERO {
        return Err(CoreError::RuleViolation(
            "quantity step must be positive".to_owned(),
        ));
    }
    let units = ov(ideal.checked_div(step_value))?;
    let lower = ov(units.floor().checked_mul(step_value))?;
    let upper = ov(units.ceil().checked_mul(step_value))?;
    let mut candidates = vec![lower];
    if upper != lower {
        candidates.push(upper);
    }
    let best = candidates
        .into_iter()
        .filter(|value| *value >= Decimal::ZERO && *value <= q)
        .min_by(|left, right| {
            let dl = (*left - ideal).abs();
            let dr = (*right - ideal).abs();
            dl.cmp(&dr).then_with(|| left.cmp(right))
        })
        .ok_or_else(|| CoreError::AssetAnomaly("no legal sell quantity".to_owned()))?;
    Ok(BaseQty::new(best)?)
}

/// 下单前估算输入；仅适用于卖出费仅按计价币收取的特例。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SellEstimateInput {
    /// 分配本卖单的净来源 Q。
    pub source_qty: BaseQty,
    /// 该份额买入成本 C（买入费用已体现在 Q/C 中）。
    pub cost: QuoteAmount,
    /// 计划挂价 p。
    pub price: Price,
    /// 留币比例 a。
    pub retention: RetentionRatio,
    /// 计价币卖出费率 f。
    pub quote_fee_rate: Decimal,
    /// 数量步长；None 表示不做数量量化。
    pub qty_step: Option<BaseQty>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SellEstimate {
    /// 未量化的目标卖量 S。
    pub ideal_sell: Decimal,
    /// 合法且不超卖的实际计划卖量。
    pub planned_sell: BaseQty,
    /// 计划留币 R = Q - planned_sell。
    pub planned_retained: BaseQty,
    /// 按计划卖量估算的净盈余 E。
    pub estimated_net: QuotePnl,
    /// 量化造成的卖量偏差（非负）。
    pub quantization_bias: Decimal,
    /// 计价币卖出费预留 = p × planned_sell × f。
    pub fee_reserve: QuoteAmount,
}

/// 仅计价币卖出费的下单前估算：
/// S = ((1-a)Q + aC/p) / (1-af)，R = Q-S，E = pS(1-f) + pR - C。
/// 其他扣费资产通过费用模型消耗来源或费用余额，不套用此特例。
pub fn estimate_sell(input: &SellEstimateInput) -> Result<SellEstimate, CoreError> {
    let q = input.source_qty.get();
    let c = input.cost.get();
    let p = input.price.get();
    let a = input.retention.get();
    let f = input.quote_fee_rate;

    if f < Decimal::ZERO || f >= Decimal::ONE {
        return Err(CoreError::RuleViolation(
            "quote fee rate must be within [0, 1)".to_owned(),
        ));
    }
    let denom = ov(Decimal::ONE.checked_sub(ov(a.checked_mul(f))?))?;
    if denom <= Decimal::ZERO {
        return Err(CoreError::RuleViolation(
            "non-positive sell estimate denominator".to_owned(),
        ));
    }
    let c_over_p = ov(c.checked_div(p))?;
    let one_minus_a = Decimal::ONE - a;
    let term1 = ov(one_minus_a.checked_mul(q))?;
    let term2 = ov(a.checked_mul(c_over_p))?;
    let ideal_sell = ov(ov(term1.checked_add(term2))?.checked_div(denom))?;
    if ideal_sell < Decimal::ZERO || ideal_sell > q {
        return Err(CoreError::AssetAnomaly(
            "estimated sell quantity is negative or exceeds source".to_owned(),
        ));
    }

    let planned_sell = match input.qty_step {
        Some(step) => choose_legal_sell(ideal_sell, q, step)?,
        None => BaseQty::new(ideal_sell)?,
    };
    let planned_retained = BaseQty::new(ov(q.checked_sub(planned_sell.get()))?)?;
    // 量化偏差取绝对值：候选可能上探到下一合法步长。
    let quantization_bias = (ideal_sell - planned_sell.get()).abs();

    let one_minus_f = Decimal::ONE - f;
    let gross_proceeds = ov(p.checked_mul(planned_sell.get()))?;
    let net_proceeds = ov(gross_proceeds.checked_mul(one_minus_f))?;
    let retained_value = ov(p.checked_mul(planned_retained.get()))?;
    let estimated_net = ov(ov(net_proceeds.checked_add(retained_value))?.checked_sub(c))?;
    let fee_reserve = ov(gross_proceeds.checked_mul(f))?;

    Ok(SellEstimate {
        ideal_sell,
        planned_sell,
        planned_retained,
        estimated_net: QuotePnl::new(estimated_net)?,
        quantization_bias,
        fee_reserve: QuoteAmount::new(fee_reserve)?,
    })
}

/// 逐笔成交按计划卖量比例冻结的来源与成本份额。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FillShare {
    pub source_qty: BaseQty,
    pub cost: QuoteAmount,
    pub sell_qty: BaseQty,
}

/// 份额分配器：按 fill_qty/planned_sell 冻结各自份额，最后一笔只吸收算术尾差。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FillAllocator {
    source_qty: BaseQty,
    cost: QuoteAmount,
    planned_sell: BaseQty,
    allocated_source: BaseQty,
    allocated_cost: QuoteAmount,
    allocated_sell: BaseQty,
}

impl FillAllocator {
    pub fn new(
        source_qty: BaseQty,
        cost: QuoteAmount,
        planned_sell: BaseQty,
    ) -> Result<Self, CoreError> {
        Ok(Self {
            source_qty,
            cost,
            planned_sell,
            allocated_source: BaseQty::new(Decimal::ZERO)?,
            allocated_cost: QuoteAmount::new(Decimal::ZERO)?,
            allocated_sell: BaseQty::new(Decimal::ZERO)?,
        })
    }

    pub fn take(&mut self, fill_qty: BaseQty, is_last: bool) -> Result<FillShare, CoreError> {
        let remaining_sell = ov(self
            .planned_sell
            .get()
            .checked_sub(self.allocated_sell.get()))?;
        if fill_qty.get() > remaining_sell {
            return Err(CoreError::AssetAnomaly(
                "fill quantity exceeds remaining planned sell".to_owned(),
            ));
        }
        let (source_share, cost_share) = if is_last {
            (
                ov(self
                    .source_qty
                    .get()
                    .checked_sub(self.allocated_source.get()))?,
                ov(self.cost.get().checked_sub(self.allocated_cost.get()))?,
            )
        } else {
            let fraction = ov(fill_qty.get().checked_div(self.planned_sell.get()))?;
            (
                ov(self.source_qty.get().checked_mul(fraction))?,
                ov(self.cost.get().checked_mul(fraction))?,
            )
        };
        self.allocated_source =
            BaseQty::new(ov(self.allocated_source.get().checked_add(source_share))?)?;
        self.allocated_cost =
            QuoteAmount::new(ov(self.allocated_cost.get().checked_add(cost_share))?)?;
        self.allocated_sell =
            BaseQty::new(ov(self.allocated_sell.get().checked_add(fill_qty.get()))?)?;
        Ok(FillShare {
            source_qty: BaseQty::new(source_share)?,
            cost: QuoteAmount::new(cost_share)?,
            sell_qty: fill_qty,
        })
    }
}

/// 一个预分配份额的逐笔结算输入（买入费用已体现在 q/c 中）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SliceInput {
    pub source_qty: BaseQty,
    pub cost: QuoteAmount,
    pub sell_qty: BaseQty,
    /// 本份额实际基础币卖出费 b。
    pub base_fee: BaseQty,
    /// 本份额实际计价币卖出费 u。
    pub quote_fee: QuoteAmount,
    /// 本份额第三币卖出费的计价币估值 v。
    pub third_fee_quote: QuoteAmount,
    pub price: Price,
    pub retention: RetentionRatio,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SliceOutcome {
    /// 实际确认的利润留币 r。
    pub retained: BaseQty,
    /// clamp 到 [0,h] 前的目标留币量。
    pub target_retained: Decimal,
    /// 目标与实际留币的比例偏差（非负）。
    pub bias: Decimal,
    pub used_cost: QuoteAmount,
    pub net_surplus: QuotePnl,
    /// 仍受管理的待售数量（不含已结算留币）。
    pub remaining_qty: BaseQty,
    pub remaining_cost: QuoteAmount,
}

/// 逐笔独立结算（技术设计第 6.3 节）：
/// k=c/q，h=q-s-b，r_target=a(ps-u-v-k(s+b))/((1-a)p+ak)，
/// r=clamp(r_target,0,h)，used_cost=k(s+b+r)，
/// E=ps-u-v+pr-used_cost，remaining_qty=h-r，remaining_cost=c-used_cost。
pub fn settle_slice(input: &SliceInput) -> Result<SliceOutcome, CoreError> {
    let q = input.source_qty.get();
    let c = input.cost.get();
    let s = input.sell_qty.get();
    let b = input.base_fee.get();
    let u = input.quote_fee.get();
    let v = input.third_fee_quote.get();
    let p = input.price.get();
    let a = input.retention.get();

    if q <= Decimal::ZERO || c <= Decimal::ZERO {
        return Err(CoreError::AssetAnomaly(
            "source quantity and cost must be positive".to_owned(),
        ));
    }
    let h = ov(ov(q.checked_sub(s))?.checked_sub(b))?;
    if h < Decimal::ZERO {
        return Err(CoreError::AssetAnomaly(
            "sold quantity plus base fee exceeds source".to_owned(),
        ));
    }
    let k = ov(c.checked_div(q))?;
    let one_minus_a = Decimal::ONE - a;
    let denom = ov(ov(one_minus_a.checked_mul(p))?.checked_add(ov(a.checked_mul(k))?))?;
    if denom <= Decimal::ZERO {
        return Err(CoreError::AssetAnomaly(
            "non-positive settlement denominator".to_owned(),
        ));
    }

    let consumed_base = ov(s.checked_add(b))?;
    let base_cost = ov(k.checked_mul(consumed_base))?;
    let proceeds = ov(p.checked_mul(s))?;
    let after_fees = ov(ov(proceeds.checked_sub(u))?.checked_sub(v))?;
    let numerator = ov(after_fees.checked_sub(base_cost))?;
    let r_target = ov(ov(a.checked_mul(numerator))?.checked_div(denom))?;
    // Decimal 运算本身截断到内部精度，等价于向下取整；clamp 只在本份额余量内。
    let target = r_target.max(Decimal::ZERO);
    let r = target.min(h);
    let bias = target - r;

    let used_cost = ov(k.checked_mul(ov(consumed_base.checked_add(r))?))?;
    let retained_value = ov(p.checked_mul(r))?;
    let net_surplus = ov(ov(after_fees.checked_add(retained_value))?.checked_sub(used_cost))?;
    let remaining_qty = ov(h.checked_sub(r))?;
    let remaining_cost = ov(c.checked_sub(used_cost))?;

    Ok(SliceOutcome {
        retained: BaseQty::new(r)?,
        target_retained: target,
        bias,
        used_cost: QuoteAmount::new(used_cost)?,
        net_surplus: QuotePnl::new(net_surplus)?,
        remaining_qty: BaseQty::new(remaining_qty)?,
        remaining_cost: QuoteAmount::new(remaining_cost)?,
    })
}
