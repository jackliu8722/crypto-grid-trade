use grid_core::model::amount::BaseQty;
use grid_core::model::event::ActionKind;
use grid_core::model::ids::{AccountKey, InstrumentId, RunId, StrategyId};
use grid_core::model::market::MarketKind;
use grid_core::model::state::{
    AccountState, Lifecycle, ProtectedAssets, RestrictionReason, StrategyBarrier, StrategyRuntime,
    StrategyState, WaitReason,
};
use grid_core::risk::{Permission, check_permission};
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use std::str::FromStr;

fn qty(s: &str) -> BaseQty {
    BaseQty::new(Decimal::from_str(s).unwrap()).unwrap()
}

fn protected() -> ProtectedAssets {
    ProtectedAssets {
        retained_profit: qty("0"),
        dust: qty("0"),
        exited_managed: qty("0"),
    }
}

fn strategy(lifecycle: Lifecycle, reasons: &[RestrictionReason]) -> StrategyState {
    StrategyState {
        instrument: InstrumentId::new("BTC", "USDT", MarketKind::Spot),
        run_id: RunId::new("run-1"),
        lifecycle,
        restrictions: reasons.iter().copied().collect(),
        protected: protected(),
        runtime: StrategyRuntime::default(),
        barrier: StrategyBarrier::default(),
        archived_runs: Vec::new(),
    }
}

fn state(id: &str, s: StrategyState) -> AccountState {
    let mut strategies = BTreeMap::new();
    strategies.insert(StrategyId::new(id), s);
    AccountState {
        account: AccountKey::new("binance", "main", MarketKind::Spot),
        strategies,
    }
}

fn check(s: &AccountState, id: &str, action: ActionKind) -> Permission {
    check_permission(s, &StrategyId::new(id), action).unwrap()
}

#[test]
fn buy_only_restriction_still_allows_source_sell() {
    let s = state(
        "A",
        strategy(Lifecycle::Running, &[RestrictionReason::BuyLimitReached]),
    );
    assert_eq!(
        check(&s, "A", ActionKind::NewBuy),
        Permission::Waiting(WaitReason::BuyLimit)
    );
    assert_eq!(check(&s, "A", ActionKind::SourceSell), Permission::Allowed);
    assert_eq!(check(&s, "A", ActionKind::ReplaceSell), Permission::Allowed);

    let out = state(
        "A",
        strategy(Lifecycle::Running, &[RestrictionReason::OutOfRange]),
    );
    assert_eq!(
        check(&out, "A", ActionKind::NewBuy),
        Permission::Waiting(WaitReason::OutOfRange)
    );
    assert_eq!(
        check(&out, "A", ActionKind::SourceSell),
        Permission::Allowed
    );
}

#[test]
fn stale_data_blocks_new_orders_but_not_query_or_cancel() {
    let stale = state(
        "A",
        strategy(Lifecycle::Running, &[RestrictionReason::StaleBook]),
    );
    assert_eq!(
        check(&stale, "A", ActionKind::NewBuy),
        Permission::Waiting(WaitReason::FreshBook)
    );
    assert_eq!(
        check(&stale, "A", ActionKind::SourceSell),
        Permission::Waiting(WaitReason::FreshBook)
    );
    assert_eq!(
        check(&stale, "A", ActionKind::ReplaceSell),
        Permission::Waiting(WaitReason::FreshBook)
    );
    assert_eq!(check(&stale, "A", ActionKind::Query), Permission::Allowed);
    assert_eq!(check(&stale, "A", ActionKind::Cancel), Permission::Allowed);

    let private = state(
        "A",
        strategy(
            Lifecycle::Running,
            &[RestrictionReason::PrivateStreamUnverified],
        ),
    );
    assert_eq!(
        check(&private, "A", ActionKind::NewBuy),
        Permission::Waiting(WaitReason::PrivateStreamUnverified)
    );
    assert_eq!(
        check(&private, "A", ActionKind::SourceSell),
        Permission::Waiting(WaitReason::PrivateStreamUnverified)
    );
    assert_eq!(check(&private, "A", ActionKind::Query), Permission::Allowed);
}

#[test]
fn stopping_blocks_all_new_trading() {
    for lifecycle in [Lifecycle::Stopping, Lifecycle::Stopped, Lifecycle::Ended] {
        let s = state("A", strategy(lifecycle, &[]));
        for action in [
            ActionKind::NewBuy,
            ActionKind::SourceSell,
            ActionKind::ReplaceSell,
        ] {
            assert_eq!(
                check(&s, "A", action),
                Permission::Denied(WaitReason::Lifecycle)
            );
        }
        assert_eq!(check(&s, "A", ActionKind::Query), Permission::Allowed);
        assert_eq!(check(&s, "A", ActionKind::Cancel), Permission::Allowed);
    }
}

#[test]
fn journal_failure_is_an_account_level_barrier() {
    let s = state(
        "A",
        strategy(
            Lifecycle::Running,
            &[
                RestrictionReason::JournalFailure,
                RestrictionReason::StaleBook,
            ],
        ),
    );
    assert_eq!(
        check(&s, "A", ActionKind::NewBuy),
        Permission::Denied(WaitReason::JournalFailure)
    );
    assert_eq!(
        check(&s, "A", ActionKind::SourceSell),
        Permission::Denied(WaitReason::JournalFailure)
    );
    assert_eq!(check(&s, "A", ActionKind::Query), Permission::Allowed);

    // 普通重连解除行情原因后，账本故障仍单独禁止提交
    let reconnected = state(
        "A",
        strategy(Lifecycle::Running, &[RestrictionReason::JournalFailure]),
    );
    assert_eq!(
        check(&reconnected, "A", ActionKind::NewBuy),
        Permission::Denied(WaitReason::JournalFailure)
    );
}

#[test]
fn non_running_lifecycle_waits_with_a_stable_reason() {
    for lifecycle in [Lifecycle::Starting, Lifecycle::Recovering, Lifecycle::Error] {
        let s = state("A", strategy(lifecycle, &[]));
        assert_eq!(
            check(&s, "A", ActionKind::NewBuy),
            Permission::Waiting(WaitReason::Lifecycle)
        );
        assert_eq!(check(&s, "A", ActionKind::Query), Permission::Allowed);
    }
}

#[test]
fn missing_state_is_rejected_not_assumed_allowed() {
    let s = state("A", strategy(Lifecycle::Running, &[]));
    assert!(check_permission(&s, &StrategyId::new("B"), ActionKind::NewBuy).is_err());
    assert!(check_permission(&s, &StrategyId::new("B"), ActionKind::Query).is_err());
}

#[test]
fn funds_shortage_only_blocks_that_task() {
    use grid_core::funds::AccountFunds;
    use grid_core::model::amount::QuoteAmount;
    use grid_core::model::ids::{AttemptId, ReservationId};

    let mut s = state("A", strategy(Lifecycle::Running, &[]));
    s.strategies
        .insert(StrategyId::new("B"), strategy(Lifecycle::Running, &[]));

    let mut funds = AccountFunds::new(
        QuoteAmount::new(Decimal::from_str("150").unwrap()).unwrap(),
        1,
    )
    .unwrap();
    funds
        .reserve(
            ReservationId::new("r1"),
            StrategyId::new("A"),
            AttemptId::new("r1"),
            QuoteAmount::new(Decimal::from_str("100").unwrap()).unwrap(),
        )
        .unwrap();
    // B 的资金申请失败，但 B 的策略生命周期与权限不受影响
    assert!(
        funds
            .reserve(
                ReservationId::new("r2"),
                StrategyId::new("B"),
                AttemptId::new("r2"),
                QuoteAmount::new(Decimal::from_str("100").unwrap()).unwrap(),
            )
            .is_err()
    );
    assert_eq!(check(&s, "B", ActionKind::NewBuy), Permission::Allowed);
    assert_eq!(
        s.strategies.get(&StrategyId::new("B")).unwrap().lifecycle,
        Lifecycle::Running
    );
}
