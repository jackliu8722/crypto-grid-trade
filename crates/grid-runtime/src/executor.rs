//! 新版单账户串行执行：持久化整轮意图 → 逐笔请求 → 每笔持久化回执。
//! 磁盘工作在 blocking pool 执行；取消本 future 或任何保存失败后须重开核实。
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::time::Duration;

use exchange_api::{
    AdapterError, CancelObservation, ExchangeAdapter, OrderDraft, PreparedOrder, RejectReason,
    SubmitObservation,
};
use grid_core::model::amount::{BaseQty, QuoteAmount};
use grid_core::model::ids::{AttemptId, TimestampMillis};
use grid_core::model::market::{BookSnapshot, InstrumentRules};
use grid_core::model::order::OrderSide;
use grid_core::polling::{
    PlaceRejection, PollingAction, PollingOrder, PollingReceipt, PollingState, PollingStatus,
    budget_used, legal_order,
};
use grid_store::{
    StoreError,
    state_file::{AccountIdentity, AccountState, StateFile},
};

use crate::poller::{
    PairCycle, PairPollingConfig, PollError, Poller, ReadOnlyCycle, validate_account_config,
    validate_account_state,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecutionError {
    Store(StoreError),
    Core(grid_core::model::CoreError),
    InvalidState(PollError),
    WorkerFailed,
    ReopenRequired,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairExecution {
    NotDue {
        next_due: TimestampMillis,
    },
    QueryFailed(PollError),
    Executed {
        receipts: Vec<(String, PollingReceipt)>,
    },
    /// 仅发送前本地限频延后产生：已保存的剩余动作留在内存队列，不记未知或拒单。
    Deferred {
        retry_at: TimestampMillis,
        receipts: Vec<(String, PollingReceipt)>,
    },
}

struct DeferredPair {
    retry_at: TimestampMillis,
    book: BookSnapshot,
    rules: InstrumentRules,
    actions: VecDeque<PollingAction>,
}

/// 停止标记与已保存的订单事实共同决定进度，不另存一份可能失配的生命周期。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrategyStatus {
    Running,
    Stopping,
    Stopped,
}

/// 独占状态文件及账户内存；不接受外部候选计划，避免重放旧计划或覆盖新状态。
pub struct PollingRuntime {
    store: Option<StateFile>,
    state: AccountState<PollingState>,
    poller: Poller,
    deferred: BTreeMap<String, DeferredPair>,
    blocked: bool,
}
impl PollingRuntime {
    pub async fn open(root: PathBuf, identity: AccountIdentity) -> Result<Self, ExecutionError> {
        let (store, state) = tokio::task::spawn_blocking(move || StateFile::open(root, identity))
            .await
            .map_err(|_| ExecutionError::WorkerFailed)?
            .map_err(ExecutionError::Store)?;
        validate_account_state(&state).map_err(ExecutionError::InvalidState)?;
        let poller = Poller::for_restart(&state);
        Ok(Self {
            store: Some(store),
            state,
            poller,
            deferred: BTreeMap::new(),
            blocked: false,
        })
    }
    pub async fn from_store(store: StateFile) -> Result<Self, ExecutionError> {
        let (store, state) = tokio::task::spawn_blocking(move || {
            let state = store.load();
            (store, state)
        })
        .await
        .map_err(|_| ExecutionError::WorkerFailed)?;
        let state = state.map_err(ExecutionError::Store)?;
        validate_account_state(&state).map_err(ExecutionError::InvalidState)?;
        let poller = Poller::for_restart(&state);
        Ok(Self {
            store: Some(store),
            state,
            poller,
            deferred: BTreeMap::new(),
            blocked: false,
        })
    }
    pub fn state(&self) -> &AccountState<PollingState> {
        &self.state
    }

    pub fn is_blocked(&self) -> bool {
        self.blocked || self.store.is_none()
    }

    pub fn has_deferred(&self, id: &str) -> bool {
        self.deferred.contains_key(id)
    }

    pub fn next_due_at(
        &self,
        configs: &BTreeMap<String, PairPollingConfig>,
    ) -> Option<TimestampMillis> {
        if self.is_blocked() {
            return None;
        }
        self.state
            .strategies
            .keys()
            .filter(|id| !self.is_strategy_stopped_facts(id))
            .map(|id| {
                if let Some(deferred) = self.deferred.get(id) {
                    self.deferred_wake_at(id, deferred, configs)
                } else {
                    self.poller
                        .next_due_for(&self.state.identity, id)
                        .unwrap_or(TimestampMillis(0))
                }
            })
            .min()
    }

    fn deferred_wake_at(
        &self,
        id: &str,
        deferred: &DeferredPair,
        configs: &BTreeMap<String, PairPollingConfig>,
    ) -> TimestampMillis {
        match (deferred.actions.front(), configs.get(id)) {
            (Some(PollingAction::Place { .. }), Some(config)) => {
                if self.state.strategies.get(id).is_some_and(|s| s.stopped) {
                    TimestampMillis(0)
                } else {
                    let stale_at = TimestampMillis(
                        deferred
                            .book
                            .received_at
                            .0
                            .saturating_add(config.book_max_age_ms)
                            .saturating_add(1),
                    );
                    deferred.retry_at.min(stale_at)
                }
            }
            _ => deferred.retry_at,
        }
    }

    fn is_strategy_stopped_facts(&self, id: &str) -> bool {
        self.state.strategies.get(id).is_some_and(|state| {
            state.stopped
                && !self.deferred.contains_key(id)
                && state.orders.iter().all(|order| {
                    !order.request_pending
                        && !order.cancel_pending
                        && order.facts_complete().unwrap_or(false)
                })
        })
    }

    pub fn strategy_status(&self, id: &str) -> Option<StrategyStatus> {
        let state = self.state.strategies.get(id)?;
        Some(if !state.stopped {
            StrategyStatus::Running
        } else if !self.blocked && self.is_strategy_stopped_facts(id) {
            StrategyStatus::Stopped
        } else {
            StrategyStatus::Stopping
        })
    }

    /// 只保存停止意图；随后由 run_once 查询、撤单和保存最终成交。
    /// 成功返回仅表示停止意图已持久化，不表示订单已全部终结。
    pub async fn request_stop(
        &mut self,
        id: &str,
        at: TimestampMillis,
    ) -> Result<(), ExecutionError> {
        if self.blocked || self.store.is_none() {
            return Err(ExecutionError::ReopenRequired);
        }
        let Some(state) = self.state.strategies.get(id) else {
            return Err(ExecutionError::Core(
                grid_core::model::CoreError::StateConflict("unknown strategy".into()),
            ));
        };
        if state.stopped {
            return Ok(());
        }
        let mut candidate = self.state.clone();
        if let Some(state) = candidate.strategies.get_mut(id) {
            state.stopped = true;
        }
        candidate.last_saved_at = at.0;
        // 和 run_once 共用失败/取消屏障；保存失败不能继续发出任何交易请求。
        self.blocked = true;
        self.save(candidate.clone()).await?;
        self.state = candidate;
        self.poller.wake_now(&self.state.identity, id);
        self.blocked = false;
        Ok(())
    }

    /// 正常运行与重启共用。每对完整查询、保存、执行后才处理下一对。
    /// 错误或 future 被取消后保留屏障；必须重开读取实际文件，不能继续发送。
    pub async fn run_once(
        &mut self,
        adapter: &dyn ExchangeAdapter,
        clock: impl Fn() -> TimestampMillis,
        configs: &BTreeMap<String, PairPollingConfig>,
    ) -> Result<BTreeMap<String, PairExecution>, ExecutionError> {
        if self.blocked || self.store.is_none() {
            return Err(ExecutionError::ReopenRequired);
        }
        self.blocked = true;
        let result = self.run_inner(adapter, &clock, configs).await;
        if result.is_ok() {
            self.blocked = false;
        }
        result
    }
    async fn run_inner(
        &mut self,
        adapter: &dyn ExchangeAdapter,
        clock: &impl Fn() -> TimestampMillis,
        configs: &BTreeMap<String, PairPollingConfig>,
    ) -> Result<BTreeMap<String, PairExecution>, ExecutionError> {
        validate_account_config(&self.state, configs).map_err(ExecutionError::InvalidState)?;
        let ids: BTreeSet<_> = self
            .state
            .strategies
            .keys()
            .chain(configs.keys())
            .cloned()
            .collect();
        let mut reports = BTreeMap::new();
        for id in ids {
            let report = if self.is_strategy_stopped_facts(&id) {
                PairExecution::Executed { receipts: vec![] }
            } else if let Some(deferred) = self.deferred.get(&id) {
                let now = clock();
                let wake_at = self.deferred_wake_at(&id, deferred, configs);
                let clock_rollback_place =
                    matches!(deferred.actions.front(), Some(PollingAction::Place { .. }))
                        && now < deferred.book.received_at;
                if now < wake_at && !clock_rollback_place {
                    PairExecution::NotDue { next_due: wake_at }
                } else {
                    let Some(config) = configs.get(&id) else {
                        return Err(ExecutionError::ReopenRequired);
                    };
                    let Some(deferred) = self.deferred.remove(&id) else {
                        return Err(ExecutionError::ReopenRequired);
                    };
                    self.execute_actions(
                        &id,
                        deferred.book,
                        deferred.rules,
                        deferred.actions,
                        adapter,
                        clock,
                        config,
                    )
                    .await?
                }
            } else {
                match self
                    .poller
                    .poll_pair(&self.state, &id, adapter, clock, configs)
                    .await
                {
                    PairCycle::NotDue { next_due } => PairExecution::NotDue { next_due },
                    PairCycle::Failed(error) => PairExecution::QueryFailed(error),
                    PairCycle::Planned(cycle) => {
                        let Some(config) = configs.get(&id) else {
                            return Err(ExecutionError::ReopenRequired);
                        };
                        self.execute(&id, *cycle, adapter, clock, config).await?
                    }
                }
            };
            reports.insert(id, report);
        }
        Ok(reports)
    }
    async fn save(&mut self, candidate: AccountState<PollingState>) -> Result<(), ExecutionError> {
        let Some(mut store) = self.store.take() else {
            return Err(ExecutionError::ReopenRequired);
        };
        let (store, result) = tokio::task::spawn_blocking(move || {
            let result = store.save(&candidate);
            (store, result)
        })
        .await
        .map_err(|_| ExecutionError::WorkerFailed)?;
        self.store = Some(store);
        result.map_err(ExecutionError::Store)
    }
    async fn execute(
        &mut self,
        id: &str,
        cycle: ReadOnlyCycle,
        adapter: &dyn ExchangeAdapter,
        clock: &impl Fn() -> TimestampMillis,
        config: &PairPollingConfig,
    ) -> Result<PairExecution, ExecutionError> {
        if cycle.plan.actions.is_empty() && self.state.strategies.get(id) == Some(&cycle.plan.state)
        {
            return Ok(PairExecution::Executed { receipts: vec![] });
        }
        let mut candidate = self.state.clone();
        candidate
            .strategies
            .insert(id.into(), cycle.plan.state.clone());
        candidate.last_saved_at = clock().0;
        self.save(candidate.clone()).await?;
        self.state = candidate;
        let mut actions = cycle.plan.actions;
        actions.sort_by_key(|action| match action {
            PollingAction::Cancel { .. } => 0,
            PollingAction::Place { order, .. } if order.side == OrderSide::Sell => 1,
            _ => 2,
        });
        self.execute_actions(
            id,
            cycle.observation.book,
            cycle.rules,
            actions.into(),
            adapter,
            clock,
            config,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_actions(
        &mut self,
        id: &str,
        book: BookSnapshot,
        rules: InstrumentRules,
        mut actions: VecDeque<PollingAction>,
        adapter: &dyn ExchangeAdapter,
        clock: &impl Fn() -> TimestampMillis,
        config: &PairPollingConfig,
    ) -> Result<PairExecution, ExecutionError> {
        let mut receipts = vec![];
        while let Some(action) = actions.pop_front() {
            let (key, receipt) = match &action {
                PollingAction::Place { order, .. } => {
                    let guard = place_guard(
                        order,
                        &self.state.strategies[id],
                        &book,
                        &rules,
                        clock(),
                        config,
                        adapter.capabilities().maker_only,
                    );
                    let receipt = if let Some(reason) = guard {
                        PollingReceipt::PlaceRejected { reason }
                    } else {
                        let request = PreparedOrder {
                            draft: OrderDraft {
                                instrument: order.key.instrument.clone(),
                                side: order.side,
                                price: order.price,
                                qty: order.qty,
                            },
                            client_order_id: order.key.client_order_id.clone(),
                            attempt_id: AttemptId::new(&order.key.client_order_id),
                        };
                        let result = tokio::time::timeout(
                            Duration::from_millis(config.request_timeout_ms),
                            adapter.place_maker(&request),
                        )
                        .await;
                        match result {
                            Ok(Err(AdapterError::LocalDeferred { retry_after_ms })) => {
                                let retry_at =
                                    TimestampMillis(clock().0.saturating_add(retry_after_ms));
                                actions.push_front(action);
                                self.deferred.insert(
                                    id.into(),
                                    DeferredPair {
                                        retry_at,
                                        book,
                                        rules,
                                        actions,
                                    },
                                );
                                return Ok(PairExecution::Deferred { retry_at, receipts });
                            }
                            Ok(Ok(SubmitObservation::Accepted { key }))
                                if order.key.matches(&key) =>
                            {
                                if let Some(local) =
                                    self.state.strategies.get_mut(id).and_then(|s| {
                                        s.orders.iter_mut().find(|o| {
                                            o.key.client_order_id == order.key.client_order_id
                                        })
                                    })
                                {
                                    local.key = key;
                                    local.listed_at = clock();
                                }
                                PollingReceipt::PlaceAccepted
                            }
                            Ok(Ok(SubmitObservation::DefinitivelyRejected { reason })) => {
                                PollingReceipt::PlaceRejected {
                                    reason: map_reject(reason),
                                }
                            }
                            Ok(Err(AdapterError::MakerWouldTake)) => {
                                PollingReceipt::PlaceRejected {
                                    reason: PlaceRejection::MakerWouldTake,
                                }
                            }
                            Ok(Err(AdapterError::InsufficientFunds)) => {
                                PollingReceipt::PlaceRejected {
                                    reason: PlaceRejection::InsufficientFunds,
                                }
                            }
                            Ok(Err(AdapterError::Unsupported)) => PollingReceipt::PlaceRejected {
                                reason: PlaceRejection::Unsupported,
                            },
                            // 异常回执、超时和不可判定错误（含真实发送后 429/418）均不证明请求未被接受，绝不入延后队列。
                            _ => PollingReceipt::PlaceUnknown,
                        }
                    };
                    (order.key.clone(), receipt)
                }
                PollingAction::Cancel { key } => {
                    let result = tokio::time::timeout(
                        Duration::from_millis(config.request_timeout_ms),
                        adapter.cancel_order(key),
                    )
                    .await;
                    let receipt = match result {
                        Ok(Err(AdapterError::LocalDeferred { retry_after_ms })) => {
                            let retry_at =
                                TimestampMillis(clock().0.saturating_add(retry_after_ms));
                            actions.push_front(action);
                            self.deferred.insert(
                                id.into(),
                                DeferredPair {
                                    retry_at,
                                    book,
                                    rules,
                                    actions,
                                },
                            );
                            return Ok(PairExecution::Deferred { retry_at, receipts });
                        }
                        Ok(Ok(CancelObservation::Canceled {
                            key: observed,
                            final_filled_qty,
                        })) if key.matches(&observed)
                            && self.state.strategies[id].orders.iter().any(|o| {
                                o.key.matches(&observed)
                                    && final_filled_qty <= o.qty
                                    && o.gross_qty().is_ok_and(|q| q <= final_filled_qty)
                            }) =>
                        {
                            PollingReceipt::CancelConfirmed {
                                filled_qty: final_filled_qty,
                            }
                        }
                        _ => PollingReceipt::CancelUnknown,
                    };
                    (key.clone(), receipt)
                }
            };
            let Some(order) = self.state.strategies.get_mut(id).and_then(|s| {
                s.orders
                    .iter_mut()
                    .find(|o| o.key.client_order_id == key.client_order_id)
            }) else {
                return Err(ExecutionError::ReopenRequired);
            };
            apply_receipt(order, &receipt)?;
            self.state.last_saved_at = clock().0;
            // 先保留内存中的实际结果；保存失败不能回滚已发生请求。
            self.save(self.state.clone()).await?;
            receipts.push((key.client_order_id, receipt));
        }
        Ok(PairExecution::Executed { receipts })
    }
}
fn map_reject(reason: RejectReason) -> PlaceRejection {
    match reason {
        RejectReason::MakerWouldTake => PlaceRejection::MakerWouldTake,
        RejectReason::InsufficientFunds => PlaceRejection::InsufficientFunds,
        RejectReason::InvalidOrder => PlaceRejection::InvalidOrder,
        RejectReason::Unsupported => PlaceRejection::Unsupported,
    }
}
fn apply_receipt(order: &mut PollingOrder, receipt: &PollingReceipt) -> Result<(), ExecutionError> {
    match receipt {
        PollingReceipt::PlaceAccepted => {
            order.status = PollingStatus::Open;
            order.request_pending = false;
        }
        PollingReceipt::PlaceRejected { .. } => {
            order.status = PollingStatus::Rejected;
            order.request_pending = false;
            order.final_qty = Some(
                BaseQty::new(rust_decimal::Decimal::ZERO)
                    .map_err(|e| ExecutionError::Core(e.into()))?,
            );
            order.final_quote = Some(
                QuoteAmount::new(rust_decimal::Decimal::ZERO)
                    .map_err(|e| ExecutionError::Core(e.into()))?,
            );
            order.details_complete = true;
        }
        PollingReceipt::PlaceUnknown => {
            order.status = PollingStatus::Unknown;
            order.request_pending = true;
        }
        PollingReceipt::CancelConfirmed { .. } | PollingReceipt::CancelUnknown => {
            order.status = PollingStatus::PendingCancel;
            order.cancel_pending = true;
        }
    }
    order.last_receipt = Some(receipt.clone());
    Ok(())
}
fn place_guard(
    order: &PollingOrder,
    state: &PollingState,
    book: &grid_core::model::market::BookSnapshot,
    rules: &grid_core::model::market::InstrumentRules,
    now: TimestampMillis,
    config: &PairPollingConfig,
    maker: bool,
) -> Option<PlaceRejection> {
    if !maker {
        return Some(PlaceRejection::Unsupported);
    }
    if now < book.received_at || now.0.saturating_sub(book.received_at.0) > config.book_max_age_ms {
        return Some(PlaceRejection::StaleBook);
    }
    if state.stopped
        || order.key.account != state.account
        || order.key.instrument != state.instrument
        || !legal_order(order.price, order.qty, rules).unwrap_or(false)
    {
        return Some(PlaceRejection::InvalidOrder);
    }
    if (order.side == OrderSide::Buy
        && (order.price >= book.best_ask
            || book.best_bid < state.prices[0]
            || book.best_bid > state.prices[state.prices.len() - 1]
            || budget_used(state).map_or(true, |used| used > config.strategy.strategy_budget)))
        || (order.side == OrderSide::Sell && order.price <= book.best_bid)
    {
        return Some(PlaceRejection::InvalidOrder);
    }
    None
}
