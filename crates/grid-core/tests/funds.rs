use grid_core::funds::{AccountFunds, BalanceObservation, ReservationState};
use grid_core::model::amount::{BaseQty, QuoteAmount};
use grid_core::model::ids::{AttemptId, ReservationId, StrategyId};
use rust_decimal::Decimal;
use std::str::FromStr;

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn amt(s: &str) -> QuoteAmount {
    QuoteAmount::new(d(s)).unwrap()
}

fn qty(s: &str) -> BaseQty {
    BaseQty::new(d(s)).unwrap()
}

fn rid(s: &str) -> ReservationId {
    ReservationId::new(s)
}

fn sid(s: &str) -> StrategyId {
    StrategyId::new(s)
}

fn reserve(
    f: &mut AccountFunds,
    id: &str,
    strategy: &str,
    amount: &str,
) -> Result<(), grid_core::model::CoreError> {
    f.reserve(rid(id), sid(strategy), AttemptId::new(id), amt(amount))
}

#[test]
fn two_strategies_share_the_same_free_balance() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    assert_eq!(f.available().unwrap().get(), d("150"));
    reserve(&mut f, "r1", "A", "100").unwrap();
    assert_eq!(f.occupied().unwrap().get(), d("100"));
    assert_eq!(f.available().unwrap().get(), d("50"));
    // 第二个策略不能重复使用同一笔余额
    assert!(reserve(&mut f, "r2", "B", "100").is_err());
    assert_eq!(f.occupied().unwrap().get(), d("100"));
}

#[test]
fn definite_rejection_releases_the_reservation() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    reserve(&mut f, "r1", "A", "100").unwrap();
    f.reject(&rid("r1")).unwrap();
    assert_eq!(f.occupied().unwrap().get(), d("0"));
    reserve(&mut f, "r2", "B", "100").unwrap();
    assert_eq!(f.occupied().unwrap().get(), d("100"));
}

#[test]
fn unknown_result_keeps_the_reservation() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    reserve(&mut f, "r1", "A", "100").unwrap();
    f.mark_unknown(&rid("r1")).unwrap();
    assert_eq!(
        f.reservations.get(&rid("r1")).unwrap().state,
        ReservationState::Unknown
    );
    assert_eq!(f.occupied().unwrap().get(), d("100"));
    assert!(reserve(&mut f, "r2", "B", "100").is_err());
}

#[test]
fn confirmed_lock_is_not_deducted_twice() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    reserve(&mut f, "r1", "A", "100").unwrap();
    assert_eq!(f.available().unwrap().get(), d("50"));
    // 交易所 free 已反映 100 锁款；仅当观察能证明时才移除本地扣减
    assert_eq!(
        f.observe_balance(amt("50"), 2, &[rid("r1")]).unwrap(),
        BalanceObservation::Applied
    );
    assert_eq!(
        f.reservations.get(&rid("r1")).unwrap().state,
        ReservationState::Reflected
    );
    assert_eq!(f.occupied().unwrap().get(), d("0"));
    assert_eq!(f.available().unwrap().get(), d("50"));
    // 不能再对同一笔锁款重复扣 100
    assert!(reserve(&mut f, "r2", "B", "100").is_err());
}

#[test]
fn reservation_to_cost_keeps_total_occupancy() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    reserve(&mut f, "r1", "A", "100").unwrap();
    assert_eq!(f.occupied().unwrap().get(), d("100"));
    f.to_cost(&rid("r1")).unwrap();
    // 预占转成本：一边减、一边加，总占用不变
    assert_eq!(f.occupied().unwrap().get(), d("100"));
    assert!(f.reservations.is_empty());
}

#[test]
fn partial_settlement_releases_only_consumed_cost() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    reserve(&mut f, "r1", "A", "100").unwrap();
    f.to_cost(&rid("r1")).unwrap();
    f.release_cost(&sid("A"), amt("30")).unwrap();
    assert_eq!(f.occupied().unwrap().get(), d("70"));
    // 超额释放被拒绝
    assert!(f.release_cost(&sid("A"), amt("1000")).is_err());
    assert_eq!(f.occupied().unwrap().get(), d("70"));
}

#[test]
fn reflected_reservation_to_cost_does_not_double_count_occupancy() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    reserve(&mut f, "r1", "A", "100").unwrap();
    // 交易所确认锁款：free 下调，预占反映在余额中，不再重复本地扣减。
    assert_eq!(
        f.observe_balance(amt("50"), 2, &[rid("r1")]).unwrap(),
        BalanceObservation::Applied
    );
    assert_eq!(f.available().unwrap().get(), d("50"));
    // 成交：预占转成本。锁款已反映在 free，不得再次计入占用。
    f.to_cost(&rid("r1")).unwrap();
    assert_eq!(f.occupied().unwrap().get(), d("0"), "不得二次计入占用");
    assert_eq!(f.available().unwrap().get(), d("50"), "可用额不应被腰斩");
    assert!(
        reserve(&mut f, "r2", "B", "40").is_ok(),
        "共享余额的第二个策略不应被误拒"
    );
}

#[test]
fn balance_observation_requires_proof() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    reserve(&mut f, "r1", "A", "100").unwrap();
    f.mark_unknown(&rid("r1")).unwrap();
    let before = f.clone();

    // 乱序版本
    assert_eq!(
        f.observe_balance(amt("50"), 1, &[rid("r1")]).unwrap(),
        BalanceObservation::RefreshRequired
    );
    assert_eq!(f, before);
    // 未知的预占 id
    assert_eq!(
        f.observe_balance(amt("50"), 2, &[rid("rX")]).unwrap(),
        BalanceObservation::RefreshRequired
    );
    assert_eq!(f, before);
    // free 与可证明的扣减不符（并发外部扣款或余额增长）
    assert_eq!(
        f.observe_balance(amt("200"), 2, &[rid("r1")]).unwrap(),
        BalanceObservation::RefreshRequired
    );
    assert_eq!(f, before);
    // 不凭余额增长推断未知请求失败
    assert_eq!(
        f.reservations.get(&rid("r1")).unwrap().state,
        ReservationState::Unknown
    );
}

#[test]
fn partial_confirmation_only_removes_proven_reservations() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    reserve(&mut f, "r1", "A", "60").unwrap();
    reserve(&mut f, "r2", "A", "40").unwrap();
    let obs = f.observe_balance(amt("90"), 2, &[rid("r1")]).unwrap();
    assert_eq!(obs, BalanceObservation::RefreshRequired);
    assert_eq!(
        f.reservations.get(&rid("r1")).unwrap().state,
        ReservationState::Reflected
    );
    assert_eq!(
        f.reservations.get(&rid("r2")).unwrap().state,
        ReservationState::Pending
    );
    assert_eq!(f.occupied().unwrap().get(), d("40"));
}

#[test]
fn profit_source_and_third_fee_reserves_are_separate() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    f.retained_profit = qty("0.5");
    f.reserve_source(qty("0.2")).unwrap();
    f.reserve_third_fee(amt("3")).unwrap();
    assert_eq!(f.source_reserved.get(), d("0.2"));
    assert_eq!(f.third_fee_reserve.get(), d("3"));
    // 这些资产单独展示，不参与计价币可用额
    assert_eq!(f.available().unwrap().get(), d("150"));
    assert_eq!(f.occupied().unwrap().get(), d("0"));
}

#[test]
fn concurrent_external_debit_never_makes_available_negative() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    reserve(&mut f, "r1", "A", "100").unwrap();
    assert_eq!(f.available().unwrap().get(), d("50"));
    // 模拟并发外部扣款：交易所 free 下降，本地预占仍未释放。
    f.free = amt("20");
    assert_eq!(
        f.available().unwrap().get(),
        d("0"),
        "占用超过 free 时按 0 处理，不返回非结构化金额错误"
    );
    // 明确资金不足，而不是 Amount(NegativeQuantity)。
    assert!(matches!(
        reserve(&mut f, "r2", "B", "1"),
        Err(grid_core::model::CoreError::RuleViolation(_))
    ));
}

#[test]
fn reflected_cost_stays_releasable_without_double_occupancy() {
    let mut f = AccountFunds::new(amt("150"), 1).unwrap();
    reserve(&mut f, "r1", "A", "100").unwrap();
    assert_eq!(
        f.observe_balance(amt("50"), 2, &[rid("r1")]).unwrap(),
        BalanceObservation::Applied
    );
    f.to_cost(&rid("r1")).unwrap();
    assert_eq!(
        f.occupied().unwrap().get(),
        d("0"),
        "锁款已反映，不再重复占用"
    );
    f.release_cost(&sid("A"), amt("30")).unwrap();
    assert_eq!(f.occupied().unwrap().get(), d("0"));
    assert!(
        f.release_cost(&sid("A"), amt("1000")).is_err(),
        "超额释放仍被拒绝"
    );
}
