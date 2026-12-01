//! 共享资金预占、余额版本与证明关系；纯状态转换，无 IO 或时钟。

use crate::model::CoreError;
use crate::model::amount::{BaseQty, QuoteAmount};
use crate::model::ids::{AttemptId, ReservationId, StrategyId};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

fn ov(value: Option<Decimal>) -> Result<Decimal, CoreError> {
    value.ok_or_else(|| CoreError::AssetAnomaly("decimal overflow".to_owned()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReservationState {
    /// 已预占但交易所未证实锁款；本地扣减生效。
    Pending,
    /// 锁款已反映在交易所 free 中；不再重复扣减。
    Reflected,
    /// 结果未知：保留预占，不释放、不推断失败。
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub id: ReservationId,
    pub attempt_id: AttemptId,
    pub strategy_id: StrategyId,
    pub amount: QuoteAmount,
    pub state: ReservationState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountFunds {
    /// 最近核实的交易所可用余额。
    pub free: QuoteAmount,
    /// 余额观察版本；乱序观察不可应用。
    pub version: u64,
    pub reservations: BTreeMap<ReservationId, Reservation>,
    /// 未闭环批次的成本占用（按策略）。
    pub strategy_costs: BTreeMap<StrategyId, QuoteAmount>,
    /// 已反映在交易所 free 扣减中的现金成本；保留可结算成本但不重复占用。
    pub reflected_costs: BTreeMap<StrategyId, QuoteAmount>,
    /// 利润囤币单独展示，不计入未闭环本金。
    pub retained_profit: BaseQty,
    /// 卖出来源预占（基础币），与计价币预占分开。
    pub source_reserved: BaseQty,
    /// 第三币手续费预留，不消费保护资产。
    pub third_fee_reserve: QuoteAmount,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BalanceObservation {
    Applied,
    RefreshRequired,
}

impl AccountFunds {
    pub fn new(free: QuoteAmount, version: u64) -> Result<Self, CoreError> {
        Ok(Self {
            free,
            version,
            reservations: BTreeMap::new(),
            strategy_costs: BTreeMap::new(),
            reflected_costs: BTreeMap::new(),
            retained_profit: BaseQty::new(Decimal::ZERO)?,
            source_reserved: BaseQty::new(Decimal::ZERO)?,
            third_fee_reserve: QuoteAmount::new(Decimal::ZERO)?,
        })
    }

    /// 尚未反映在余额中的本地预占 + 未闭环成本 = 总占用。
    pub fn occupied(&self) -> Result<QuoteAmount, CoreError> {
        let mut total = Decimal::ZERO;
        for reservation in self.reservations.values() {
            if reservation.state != ReservationState::Reflected {
                total = ov(total.checked_add(reservation.amount.get()))?;
            }
        }
        for (sid, cost) in &self.strategy_costs {
            let reflected = self
                .reflected_costs
                .get(sid)
                .map(|value| value.get())
                .unwrap_or(Decimal::ZERO);
            let net = cost
                .get()
                .checked_sub(reflected)
                .unwrap_or(Decimal::ZERO)
                .max(Decimal::ZERO);
            total = ov(total.checked_add(net))?;
        }
        Ok(QuoteAmount::new(total)?)
    }

    /// 可用额 = free - 总占用；并发扣款导致为负时按 0 处理，不掩盖为可申请额度。
    pub fn available(&self) -> Result<QuoteAmount, CoreError> {
        let occupied = self.occupied()?.get();
        let remaining = self
            .free
            .get()
            .checked_sub(occupied)
            .unwrap_or(Decimal::ZERO)
            .max(Decimal::ZERO);
        Ok(QuoteAmount::new(remaining)?)
    }

    /// 新增计价币预占；额度不足返回明确错误，只阻塞该任务。
    pub fn reserve(
        &mut self,
        id: ReservationId,
        strategy_id: StrategyId,
        attempt_id: AttemptId,
        amount: QuoteAmount,
    ) -> Result<(), CoreError> {
        if self.reservations.contains_key(&id) {
            return Err(CoreError::StateConflict(
                "duplicate reservation id".to_owned(),
            ));
        }
        if amount.get() > self.available()?.get() {
            return Err(CoreError::RuleViolation(
                "insufficient available funds".to_owned(),
            ));
        }
        self.reservations.insert(
            id.clone(),
            Reservation {
                id,
                attempt_id,
                strategy_id,
                amount,
                state: ReservationState::Pending,
            },
        );
        Ok(())
    }

    /// 明确拒绝 → 释放预占。
    pub fn reject(&mut self, id: &ReservationId) -> Result<(), CoreError> {
        self.reservations
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| CoreError::StateConflict("reservation not found".to_owned()))
    }

    /// 结果未知 → 保留预占，不释放、不推断失败。
    pub fn mark_unknown(&mut self, id: &ReservationId) -> Result<(), CoreError> {
        let reservation = self
            .reservations
            .get_mut(id)
            .ok_or_else(|| CoreError::StateConflict("reservation not found".to_owned()))?;
        reservation.state = ReservationState::Unknown;
        Ok(())
    }

    /// 成交 → 预占转为该策略未闭环成本；总占用不变，不两边同时计入。
    /// 锁款已反映在交易所 free 时，成本记录仍保留（供 release_cost 结算），
    /// 但把该额标记为「已反映」，由 occupied() 扣除，避免 free 与占用双重扣减。
    pub fn to_cost(&mut self, id: &ReservationId) -> Result<(), CoreError> {
        let reservation = self
            .reservations
            .remove(id)
            .ok_or_else(|| CoreError::StateConflict("reservation not found".to_owned()))?;
        let reflected = reservation.state == ReservationState::Reflected;
        let sid = reservation.strategy_id.clone();
        let current = self
            .strategy_costs
            .get(&sid)
            .map(|value| value.get())
            .unwrap_or(Decimal::ZERO);
        let next = ov(current.checked_add(reservation.amount.get()))?;
        self.strategy_costs
            .insert(sid.clone(), QuoteAmount::new(next)?);
        if reflected {
            let current_reflected = self
                .reflected_costs
                .get(&sid)
                .map(|value| value.get())
                .unwrap_or(Decimal::ZERO);
            let next_reflected = ov(current_reflected.checked_add(reservation.amount.get()))?;
            self.reflected_costs
                .insert(sid, QuoteAmount::new(next_reflected)?);
        }
        Ok(())
    }

    /// 部分卖出结算只释放本份额已消耗成本，不释放未回收本金。
    pub fn release_cost(
        &mut self,
        strategy_id: &StrategyId,
        amount: QuoteAmount,
    ) -> Result<(), CoreError> {
        let current = self
            .strategy_costs
            .get(strategy_id)
            .map(|value| value.get())
            .unwrap_or(Decimal::ZERO);
        if amount.get() > current {
            return Err(CoreError::AssetAnomaly(
                "releasing more cost than occupied".to_owned(),
            ));
        }
        let next = ov(current.checked_sub(amount.get()))?;
        if next == Decimal::ZERO {
            self.strategy_costs.remove(strategy_id);
            self.reflected_costs.remove(strategy_id);
        } else {
            self.strategy_costs
                .insert(strategy_id.clone(), QuoteAmount::new(next)?);
            if let Some(reflected) = self.reflected_costs.get_mut(strategy_id)
                && reflected.get() > next
            {
                *reflected = QuoteAmount::new(next)?;
            }
        }
        Ok(())
    }

    /// 卖出来源预占与计价币预占分开累加。
    pub fn reserve_source(&mut self, quantity: BaseQty) -> Result<(), CoreError> {
        let next = ov(self.source_reserved.get().checked_add(quantity.get()))?;
        self.source_reserved = BaseQty::new(next)?;
        Ok(())
    }

    /// 第三币手续费预留单独累加，不消费保护资产。
    pub fn reserve_third_fee(&mut self, amount: QuoteAmount) -> Result<(), CoreError> {
        let next = ov(self.third_fee_reserve.get().checked_add(amount.get()))?;
        self.third_fee_reserve = QuoteAmount::new(next)?;
        Ok(())
    }

    /// 余额观察：仅当版本更新且所有被声明的预占都可证明时，才移除相应本地扣减。
    /// 乱序、未知 id、free 与可证明扣减不符（并发外部扣款/余额增长）时保守保留并请求刷新；
    /// 不凭余额增长推断未知请求失败。
    pub fn observe_balance(
        &mut self,
        free: QuoteAmount,
        version: u64,
        reflected: &[ReservationId],
    ) -> Result<BalanceObservation, CoreError> {
        if version <= self.version {
            return Ok(BalanceObservation::RefreshRequired);
        }
        let mut proven = Decimal::ZERO;
        for id in reflected {
            match self.reservations.get(id) {
                Some(reservation) if reservation.state != ReservationState::Reflected => {
                    proven = ov(proven.checked_add(reservation.amount.get()))?;
                }
                _ => return Ok(BalanceObservation::RefreshRequired),
            }
        }
        let expected_free = ov(self.free.get().checked_sub(proven))?;
        if free.get() != expected_free {
            return Ok(BalanceObservation::RefreshRequired);
        }
        for id in reflected {
            if let Some(reservation) = self.reservations.get_mut(id) {
                reservation.state = ReservationState::Reflected;
            }
        }
        self.free = free;
        self.version = version;
        // 仍有未确认（含未知）预占时保守请求刷新。
        let remaining = self
            .reservations
            .values()
            .any(|reservation| reservation.state != ReservationState::Reflected);
        if remaining {
            Ok(BalanceObservation::RefreshRequired)
        } else {
            Ok(BalanceObservation::Applied)
        }
    }
}
