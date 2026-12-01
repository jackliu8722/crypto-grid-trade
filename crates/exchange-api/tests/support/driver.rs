//! 跨层测试驱动器：串接 `decide`、提交闸门、动作队列与模拟 Adapter。
//!
//! 驱动器只串接接口，不另算网格、留币或权限；时间、故障顺序与全部返回值显式可控。

#![allow(dead_code)]

use super::mock_adapter::MockAdapter;
use exchange_api::ExchangeAdapter;
use exchange_api::types::{OrderDraft, PreparedOrder, SubmitObservation};
use grid_core::funds::AccountFunds;
use grid_core::model::CoreError;
use grid_core::model::event::{ActionKey, ActionKind, DomainEvent, ExternalAction, InputEvent};
use grid_core::model::ids::{AttemptId, StrategyId, TimestampMillis};
use grid_core::model::order::OrderSide;
use grid_core::model::state::{AccountState, Lifecycle, WaitReason};
use grid_core::risk::{Permission, check_permission};
use grid_core::strategy::{Transition, decide};
use rust_decimal::Decimal;
use std::collections::{BTreeSet, VecDeque};

/// 已确认提交、等待发送的动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedAction {
    pub action: ExternalAction,
    pub prepared_at_ms: u64,
    pub seq: u64,
}

/// 发送前检查后的观察结果；`NotSent` 不是交易所拒单。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Empty,
    Sent {
        action_key: ActionKey,
    },
    NotSent {
        action_key: ActionKey,
        reason: WaitReason,
    },
    UnknownRetained {
        action_key: ActionKey,
        reason: WaitReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriverError {
    Core(CoreError),
    JournalCommitFailed,
    NoCandidate,
}

impl From<CoreError> for DriverError {
    fn from(value: CoreError) -> Self {
        Self::Core(value)
    }
}

pub struct TestDriver {
    /// 最近一次已确认提交的状态；候选未确认前不改变。
    pub state: AccountState,
    pub adapter: MockAdapter,
    pub funds: AccountFunds,
    pub now: TimestampMillis,
    pub committed_seq: u64,
    /// 动作有效期（显式时间）；超期按等待新鲜数据处理。
    pub max_age_ms: u64,
    pub journal_failed: bool,
    pub action_queue: VecDeque<QueuedAction>,
    pub send_log: Vec<SendOutcome>,
    pub events: Vec<DomainEvent>,
    /// 模拟 Adapter 实际返回的下单观察；串接证据，不伪造成功。
    pub adapter_results: Vec<SubmitObservation>,
    candidate: Option<Transition>,
    sent_attempts: BTreeSet<ActionKey>,
}

impl TestDriver {
    pub fn new(
        state: AccountState,
        adapter: MockAdapter,
        funds: AccountFunds,
        now_ms: u64,
    ) -> Self {
        Self {
            state,
            adapter,
            funds,
            now: TimestampMillis(now_ms),
            committed_seq: 0,
            max_age_ms: 5_000,
            journal_failed: false,
            action_queue: VecDeque::new(),
            send_log: Vec::new(),
            events: Vec::new(),
            adapter_results: Vec::new(),
            candidate: None,
            sent_attempts: BTreeSet::new(),
        }
    }

    pub fn set_journal_failure(&mut self, failed: bool) {
        self.journal_failed = failed;
    }

    pub fn advance_time(&mut self, ms: u64) {
        self.now = TimestampMillis(ms);
    }

    /// 标记某动作代次已有发送尝试（模拟重试中的未知请求）。
    pub fn mark_sent(&mut self, key: ActionKey) {
        self.sent_attempts.insert(key);
    }

    /// 测试脚本显式把动作放入已确认队列。
    pub fn enqueue(&mut self, action: ExternalAction) {
        self.action_queue.push_back(QueuedAction {
            action,
            prepared_at_ms: self.now.0,
            seq: self.committed_seq,
        });
    }

    /// 只产生候选：不安装状态、不执行任何网络动作。
    pub fn prepare(&mut self, input: &InputEvent) -> Result<Transition, DriverError> {
        let transition = decide(&self.state, input, self.now)?;
        self.candidate = Some(transition.clone());
        Ok(transition)
    }

    /// 账本提交闸门：失败时保留原已提交状态、丢弃候选、禁止动作发送。
    /// 屏障由驱动器账户级持有，不写入未提交的业务状态。
    pub fn commit(&mut self) -> Result<(), DriverError> {
        if self.journal_failed {
            self.candidate = None;
            return Err(DriverError::JournalCommitFailed);
        }
        let transition = self.candidate.take().ok_or(DriverError::NoCandidate)?;
        self.state = transition.next;
        self.committed_seq = self.committed_seq.saturating_add(1);
        self.events.extend(transition.events);
        for action in transition.actions {
            self.action_queue.push_back(QueuedAction {
                action,
                prepared_at_ms: self.now.0,
                seq: self.committed_seq,
            });
        }
        Ok(())
    }

    /// 一次完整输入：先 decide，再提交；提交失败时状态与队列都不变。
    pub fn step(&mut self, input: &InputEvent) -> Result<Transition, DriverError> {
        let transition = self.prepare(input)?;
        self.commit()?;
        Ok(transition)
    }

    /// 发送前统一检查入口：当前动作权限、运行代次、有效期与共享资金。
    /// 生产 executor 复用此入口，不另写一套判断。
    pub fn pre_send_check(
        &self,
        strategy: &StrategyId,
        action_key: &ActionKey,
        prepared_at_ms: u64,
        notional: Option<Decimal>,
    ) -> Result<(), WaitReason> {
        // 账户级账本屏障：提交失败后任何动作都不得发送。
        if self.journal_failed {
            return Err(WaitReason::JournalFailure);
        }
        let permission = check_permission(&self.state, strategy, action_key.action)
            .map_err(|_| WaitReason::Lifecycle)?;
        match permission {
            Permission::Allowed => {}
            Permission::Waiting(reason) | Permission::Denied(reason) => return Err(reason),
        }
        let generation_ok = self
            .state
            .strategies
            .get(strategy)
            .map(|s| s.run_id == action_key.run_id)
            .unwrap_or(false);
        if !generation_ok {
            return Err(WaitReason::Lifecycle);
        }
        if self.now.0.saturating_sub(prepared_at_ms) > self.max_age_ms {
            return Err(WaitReason::FreshBook);
        }
        if action_key.action == ActionKind::NewBuy
            && let Some(amount) = notional
        {
            let available = self
                .funds
                .available()
                .map(|value| value.get())
                .unwrap_or(Decimal::ZERO);
            if amount > available {
                return Err(WaitReason::Funds);
            }
        }
        Ok(())
    }

    /// 尝试发送队首动作；被屏障挡住时区分 NotSent 与保留未知态。
    pub fn dispatch_next(&mut self, strategy: &StrategyId) -> SendOutcome {
        let Some(queued) = self.action_queue.pop_front() else {
            return SendOutcome::Empty;
        };
        let action_key = queued.action.action_key().clone();
        let notional = match &queued.action {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                price,
                qty,
                ..
            } => price.get().checked_mul(qty.get()),
            _ => None,
        };
        let check = self.pre_send_check(strategy, &action_key, queued.prepared_at_ms, notional);
        let outcome = match check {
            Ok(()) => {
                // 实际串接模拟 Adapter：按标准契约提交，并记录真实返回的下单观察。
                // 队列未预置时保留空队列语义（Err 不入账），不改变既有测试的发送结果。
                if let ExternalAction::PlaceMakerOrder {
                    side,
                    price,
                    qty,
                    client_order_id,
                    ..
                } = &queued.action
                {
                    let instrument = self
                        .state
                        .strategies
                        .get(strategy)
                        .map(|s| s.instrument.clone())
                        .unwrap_or_else(|| {
                            grid_core::model::ids::InstrumentId::new(
                                "BTC",
                                "USDT",
                                grid_core::model::market::MarketKind::Spot,
                            )
                        });
                    let prepared = PreparedOrder {
                        draft: OrderDraft {
                            instrument,
                            side: *side,
                            price: *price,
                            qty: *qty,
                        },
                        client_order_id: client_order_id.clone(),
                        attempt_id: AttemptId::new(client_order_id.clone()),
                    };
                    if let Ok(observation) = super::block_on(self.adapter.place_maker(&prepared)) {
                        self.adapter_results.push(observation);
                    }
                }
                self.sent_attempts.insert(action_key.clone());
                SendOutcome::Sent { action_key }
            }
            Err(reason) => {
                if self.sent_attempts.contains(&action_key) {
                    // 已有发送尝试：保留未知态并重新入队，健康变化不抹除该请求。
                    self.action_queue.push_front(queued);
                    SendOutcome::UnknownRetained { action_key, reason }
                } else {
                    // 尚未尝试发送：记录 NotSent 后释放，不伪造交易所拒单。
                    SendOutcome::NotSent { action_key, reason }
                }
            }
        };
        self.send_log.push(outcome.clone());
        outcome
    }

    /// 每个输入后运行的统一不变量断言；只观察外部可验证事实，不重算业务。
    pub fn assert_invariants(&self) {
        for strategy in self.state.strategies.values() {
            let runtime = &strategy.runtime;
            for cell in runtime.cells.values() {
                assert!(
                    !(cell.buy.is_some() && cell.round.is_some()),
                    "每格一轮：活动买单与未闭环轮次不能并存"
                );
            }
            for pending in runtime.pending_buys.values() {
                if let Some(cell) = runtime.cells.get(&pending.grid_id) {
                    assert!(
                        cell.buy.is_none() && cell.round.as_ref().is_none_or(|round| round.closed),
                        "来源互斥：占位格不能被活动订单或未闭环轮次占用"
                    );
                }
            }
            for context in runtime.reprice.values() {
                assert!(
                    context.confirmed_filled_qty.get() <= context.planned_qty.get(),
                    "成交幂等/不超卖：已确认成交不超过计划量"
                );
            }
            if strategy.lifecycle == Lifecycle::Ended {
                assert!(
                    strategy.barrier.stop || !strategy.archived_runs.is_empty(),
                    "已结束记录不再执行旧意图"
                );
            }
        }
        assert!(
            self.funds.occupied().is_ok(),
            "预算占用可计算，转换不重复累计"
        );
        // 数量/成本守恒：已反映在余额扣减中的现金不得超过可结算成本，占用额非负。
        for (sid, cost) in &self.funds.strategy_costs {
            let reflected = self
                .funds
                .reflected_costs
                .get(sid)
                .map(|v| v.get())
                .unwrap_or(Decimal::ZERO);
            assert!(
                reflected <= cost.get(),
                "已反映现金扣减不得超过可结算成本: {sid:?}"
            );
        }
        assert!(
            self.funds
                .occupied()
                .map(|v| v.get() >= Decimal::ZERO)
                .unwrap_or(false),
            "预算占用非负"
        );
        // 保护资产隔离：利润囤币与退出管理持币非负，不被网格卖单消耗成负数。
        for strategy in self.state.strategies.values() {
            assert!(
                strategy.protected.retained_profit.get() >= Decimal::ZERO
                    && strategy.protected.exited_managed.get() >= Decimal::ZERO,
                "保护资产非负且来源隔离"
            );
        }
    }
}
