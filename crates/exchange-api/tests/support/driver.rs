//! 跨层测试驱动器：串接 `decide`、提交闸门、动作队列与模拟 Adapter。
//!
//! 驱动器只串接接口，不另算网格、留币或权限；时间、故障顺序与全部返回值显式可控。
//!
//! 这是仅用于测试的同步组装，不是生产 executor 或恢复运行时。成交组装仅支持
//! 全量成交、显式零计价币买费和零留币比例，以及实际计价币卖费；其他费用资产、
//! 部分成交结算与正比例留币由对应领域测试覆盖，不能据此宣称完成跨层覆盖。
//! 提交闸门验证候选提交前及已置位失败屏障时不会发送或预占；未模拟持久化预占、
//! 发送中途故障、进程崩溃恢复或异步竞态。Query Found 只确认订单身份，
//! 其成交状态与明细仍须另行显式输入，不构成完整查询恢复流程。

#![allow(dead_code)]

use super::mock_adapter::MockAdapter;
use exchange_api::ExchangeAdapter;
use exchange_api::types::{
    AdapterError, FillRecord, OrderDraft, PreparedOrder, QueryObservation, SubmitObservation,
};
use grid_core::fees::FeeAsset;
use grid_core::funds::AccountFunds;
use grid_core::model::CoreError;
use grid_core::model::amount::{BaseQty, QuoteAmount, RetentionRatio};
use grid_core::model::event::{
    ActionKey, ActionKind, ActionOutcome, ControlCommand, DomainEvent, EnvironmentChange, EventId,
    ExternalAction, InputEvent, Observation,
};
use grid_core::model::ids::{
    AttemptId, FillKey, OrderKey, ReservationId, SliceId, StrategyId, TimestampMillis,
};
use grid_core::model::market::BookSnapshot;
use grid_core::model::order::OrderSide;
use grid_core::model::state::{AccountState, Lifecycle, OrderStatus, WaitReason};
use grid_core::risk::{Permission, check_permission};
use grid_core::settlement::{
    FillAllocator, SellEstimateInput, SliceInput, estimate_sell, settle_slice,
};
use grid_core::strategy::{Transition, decide};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// 已确认提交、等待发送的动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedAction {
    pub strategy: StrategyId,
    pub action: ExternalAction,
    pub prepared_at_ms: u64,
    pub seq: u64,
    /// 查询重试仅由显式时间推进；队列耗尽不能造成即时重查循环。
    pub ready_at_ms: u64,
}

/// 发送前检查后的观察结果；`NotSent` 不是交易所拒单。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Empty,
    Rejected {
        action_key: ActionKey,
    },
    Unknown {
        action_key: ActionKey,
    },
    Failed {
        action_key: ActionKey,
        error: DriverError,
    },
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
    Adapter(AdapterError),
    IdentityMismatch,
    FeeMissing,
    SourceMissing,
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
    pub adapter_errors: Vec<AdapterError>,
    candidate: Option<(InputEvent, Transition)>,
    funds_waiting: VecDeque<QueuedAction>,
    book_waiting: VecDeque<QueuedAction>,
    validated_books: BTreeMap<StrategyId, BookSnapshot>,
    invalidated_unsent: BTreeSet<(StrategyId, String)>,
    sent_attempts: BTreeSet<(StrategyId, String)>,
    placed: BTreeMap<(StrategyId, String), (ActionKey, OrderDraft)>,
    sources: BTreeMap<(StrategyId, ActionKey), (BaseQty, QuoteAmount)>,
    seen_fills: BTreeSet<FillKey>,
    assembled_strategies: BTreeSet<StrategyId>,
    source_orders: BTreeMap<(StrategyId, ActionKey), String>,
    pub bought: Decimal,
    pub sold: Decimal,
    pub retained: Decimal,
    pub quote_spent: Decimal,
    pub quote_returned: Decimal,
    pub quote_fees: Decimal,
    initial_free: Decimal,
}

impl TestDriver {
    pub fn new(
        state: AccountState,
        adapter: MockAdapter,
        funds: AccountFunds,
        now_ms: u64,
    ) -> Self {
        let initial_free = funds.free.get();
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
            adapter_errors: Vec::new(),
            candidate: None,
            funds_waiting: VecDeque::new(),
            book_waiting: VecDeque::new(),
            validated_books: BTreeMap::new(),
            invalidated_unsent: BTreeSet::new(),
            sent_attempts: BTreeSet::new(),
            placed: BTreeMap::new(),
            sources: BTreeMap::new(),
            seen_fills: BTreeSet::new(),
            assembled_strategies: BTreeSet::new(),
            source_orders: BTreeMap::new(),
            bought: Decimal::ZERO,
            sold: Decimal::ZERO,
            retained: Decimal::ZERO,
            quote_spent: Decimal::ZERO,
            quote_returned: Decimal::ZERO,
            quote_fees: Decimal::ZERO,
            initial_free,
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
        let queued = self
            .action_queue
            .iter()
            .find(|q| q.action.action_key() == &key)
            .unwrap();
        self.sent_attempts
            .insert((queued.strategy.clone(), Self::attempt(&queued.action)));
    }

    /// 测试脚本显式把动作放入已确认队列。
    pub fn enqueue(&mut self, strategy: &StrategyId, action: ExternalAction) {
        if let ExternalAction::QueryOrder { key, .. } = &action
            && self.action_queue.iter().any(|queued| {
                queued.strategy == *strategy
                    && matches!(
                        &queued.action,
                        ExternalAction::QueryOrder { key: existing, .. } if existing == key
                    )
            })
        {
            return;
        }
        self.action_queue.push_back(QueuedAction {
            strategy: strategy.clone(),
            action,
            prepared_at_ms: self.now.0,
            seq: self.committed_seq,
            ready_at_ms: self.now.0,
        });
    }

    /// 只产生候选：不安装状态、不执行任何网络动作。
    pub fn prepare(&mut self, input: &InputEvent) -> Result<Transition, DriverError> {
        let transition = decide(&self.state, input, self.now)?;
        self.candidate = Some((input.clone(), transition.clone()));
        Ok(transition)
    }

    /// 账本提交闸门：失败时保留原已提交状态、丢弃候选、禁止动作发送。
    /// 屏障由驱动器账户级持有，不写入未提交的业务状态。
    pub fn commit(&mut self) -> Result<(), DriverError> {
        if self.journal_failed {
            self.candidate = None;
            return Err(DriverError::JournalCommitFailed);
        }
        let (input, transition) = self.candidate.take().ok_or(DriverError::NoCandidate)?;
        let strategy = input.strategy().clone();
        self.state = transition.next;
        self.committed_seq = self.committed_seq.saturating_add(1);
        self.events.extend(transition.events);
        if matches!(
            input,
            InputEvent::Control {
                command: ControlCommand::Stop,
                ..
            }
        ) {
            for queued in self
                .action_queue
                .iter()
                .chain(&self.funds_waiting)
                .chain(&self.book_waiting)
            {
                let identity = (queued.strategy.clone(), Self::attempt(&queued.action));
                if queued.strategy == strategy
                    && matches!(queued.action, ExternalAction::PlaceMakerOrder { .. })
                    && !self.sent_attempts.contains(&identity)
                {
                    self.invalidated_unsent.insert(identity);
                }
            }
        }
        if matches!(
            input,
            InputEvent::Environment {
                change: EnvironmentChange::Balance,
                ..
            }
        ) {
            // 共享余额恢复唤醒所有策略；发送时仍重新核对原意图和生命周期。
            while let Some(queued) = self.funds_waiting.pop_back() {
                self.action_queue.push_front(queued);
            }
        }
        if let InputEvent::Environment {
            change: EnvironmentChange::Book(book),
            ..
        } = &input
            && self
                .state
                .strategies
                .get(&strategy)
                .is_some_and(|state| state.instrument == book.instrument)
            && book.received_at <= self.now
            && self.now.0.saturating_sub(book.received_at.0) <= self.max_age_ms
            && self
                .validated_books
                .get(&strategy)
                .is_none_or(|previous| book.received_at > previous.received_at)
        {
            self.validated_books.insert(strategy.clone(), book.clone());
            let mut remaining = VecDeque::new();
            let mut resumed = VecDeque::new();
            while let Some(mut queued) = self.book_waiting.pop_front() {
                if queued.strategy == strategy && book.received_at.0 > queued.prepared_at_ms {
                    queued.prepared_at_ms = book.received_at.0;
                    resumed.push_back(queued);
                } else {
                    remaining.push_back(queued);
                }
            }
            self.book_waiting = remaining;
            while let Some(queued) = resumed.pop_back() {
                self.action_queue.push_front(queued);
            }
        }
        for action in transition.actions {
            self.enqueue(&strategy, action);
        }
        Ok(())
    }

    /// 一次完整输入：先 decide，再提交；提交失败时状态与队列都不变。
    pub fn step(&mut self, input: &InputEvent) -> Result<Transition, DriverError> {
        let transition = self.prepare(input)?;
        self.commit()?;
        Ok(transition)
    }

    /// 测试内发送前检查：复用领域权限判断，并核对运行代次、有效期与共享资金。
    /// 此入口没有生产持久化或异步执行保证。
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

    fn attempt(action: &ExternalAction) -> String {
        match action {
            ExternalAction::PlaceMakerOrder {
                client_order_id, ..
            } => client_order_id.clone(),
            ExternalAction::QueryOrder { key, .. } | ExternalAction::CancelOrder { key, .. } => {
                key.client_order_id.clone()
            }
            _ => format!("{:?}", action.action_key()),
        }
    }

    fn queued_intent_is_current(&self, queued: &QueuedAction) -> bool {
        let ExternalAction::PlaceMakerOrder {
            action_key,
            side,
            price,
            qty,
            client_order_id,
            ..
        } = &queued.action
        else {
            return true;
        };
        let identity = (queued.strategy.clone(), client_order_id.clone());
        if self.invalidated_unsent.contains(&identity) {
            return false;
        }
        let Some(strategy) = self.state.strategies.get(&queued.strategy) else {
            return false;
        };
        let runtime = &strategy.runtime;
        if runtime.manual_invalidated.contains(action_key) {
            return false;
        }
        match side {
            OrderSide::Buy => {
                runtime.pending_buys.get(action_key).is_some_and(|pending| {
                    pending.client_order_id == *client_order_id
                        && pending.price == *price
                        && pending.qty == *qty
                }) || runtime.cells.get(&action_key.grid_id).is_some_and(|cell| {
                    cell.buy.as_ref().is_some_and(|buy| {
                        buy.key.client_order_id == *client_order_id
                            && buy.planned_qty == *qty
                            && cell.price == *price
                            && !buy.status.is_terminal()
                    })
                })
            }
            OrderSide::Sell => runtime
                .cells
                .get(&action_key.grid_id)
                .and_then(|cell| cell.round.as_ref())
                .is_some_and(|round| {
                    round.round_id == action_key.round_id
                        && !round.closed
                        && !round.sell_terminal
                        && round
                            .sell_key
                            .as_ref()
                            .is_some_and(|key| key.client_order_id == *client_order_id)
                }),
        }
    }

    fn check_order_rules_and_book(&self, queued: &QueuedAction) -> Result<(), WaitReason> {
        let ExternalAction::PlaceMakerOrder {
            side,
            price,
            qty,
            maker_only,
            ..
        } = &queued.action
        else {
            return Ok(());
        };
        let rules = self
            .state
            .strategies
            .get(&queued.strategy)
            .and_then(|strategy| strategy.runtime.rules.as_ref())
            .ok_or(WaitReason::Rules)?;
        let notional = price
            .get()
            .checked_mul(qty.get())
            .ok_or(WaitReason::Rules)?;
        if !maker_only
            || rules.price_tick.get() <= Decimal::ZERO
            || rules.qty_step.get() <= Decimal::ZERO
            || price.get().checked_rem(rules.price_tick.get()) != Some(Decimal::ZERO)
            || qty.get().checked_rem(rules.qty_step.get()) != Some(Decimal::ZERO)
            || qty.get() <= Decimal::ZERO
            || qty < &rules.min_qty
            || qty > &rules.max_qty
            || notional < rules.min_quote_amount.get()
            || notional > rules.max_quote_amount.get()
        {
            return Err(WaitReason::Rules);
        }
        if let Some(book) = self.validated_books.get(&queued.strategy)
            && (book.received_at > self.now
                || self.now.0.saturating_sub(book.received_at.0) > self.max_age_ms
                || match side {
                    OrderSide::Buy => *price >= book.best_ask,
                    OrderSide::Sell => *price <= book.best_bid,
                })
        {
            return Err(WaitReason::FreshBook);
        }
        Ok(())
    }

    /// 稳定、无分隔符歧义地编码完整成交身份；事件类型另加前缀。
    fn fill_identity(fill: &FillKey) -> String {
        let account_market = format!("{:?}", fill.account.market);
        let instrument_market = format!("{:?}", fill.instrument.market);
        [
            fill.account.exchange_id.as_str(),
            fill.account.account_id.as_str(),
            account_market.as_str(),
            fill.instrument.base_asset.as_str(),
            fill.instrument.quote_asset.as_str(),
            instrument_market.as_str(),
            fill.client_order_id.as_str(),
            fill.exchange_fill_id.as_str(),
        ]
        .iter()
        .map(|part| format!("{}:{part}", part.len()))
        .collect()
    }

    fn feed_result(
        &mut self,
        strategy: &StrategyId,
        action_key: &ActionKey,
        outcome: ActionOutcome,
        key: OrderKey,
    ) -> Result<(), DriverError> {
        self.step(&InputEvent::Control {
            event_id: EventId::new(format!("driver-result-{}", self.committed_seq)),
            strategy: strategy.clone(),
            command: ControlCommand::ActionResult {
                action_key: action_key.clone(),
                outcome,
                order_key: key,
            },
        })?;
        Ok(())
    }

    /// 同步测试中先检查提交屏障，再预占和发送；回执提交成功后安装核心与资金状态。
    /// 未知请求只查原 ID；不验证预占写盘与外部发送之间的崩溃窗口。
    pub fn dispatch_next(&mut self, strategy: &StrategyId) -> SendOutcome {
        let Some(position) = self
            .action_queue
            .iter()
            .position(|queued| queued.ready_at_ms <= self.now.0)
        else {
            return SendOutcome::Empty;
        };
        let mut queued = self.action_queue.remove(position).unwrap();
        let action_key = queued.action.action_key().clone();
        let attempt = Self::attempt(&queued.action);
        let identity = (queued.strategy.clone(), attempt.clone());
        let notional = match &queued.action {
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                price,
                qty,
                ..
            } => price.get().checked_mul(qty.get()),
            _ => None,
        };
        if matches!(
            &queued.action,
            ExternalAction::PlaceMakerOrder {
                side: OrderSide::Buy,
                ..
            }
        ) && notional.is_none()
        {
            return SendOutcome::Failed {
                action_key,
                error: DriverError::Core(CoreError::AssetAnomaly("notional overflow".to_owned())),
            };
        }
        if &queued.strategy != strategy {
            self.action_queue.push_front(queued);
            let outcome = SendOutcome::NotSent {
                action_key,
                reason: WaitReason::Lifecycle,
            };
            self.send_log.push(outcome.clone());
            return outcome;
        }
        let mut permission_key = action_key.clone();
        let checked_at = if matches!(queued.action, ExternalAction::QueryOrder { .. }) {
            // 关联的业务键仍是原提交；查询本身使用查询权限且不因原报价过期停止核实。
            permission_key.action = ActionKind::Query;
            self.now.0
        } else {
            queued.prepared_at_ms
        };
        let check = self
            .pre_send_check(strategy, &permission_key, checked_at, notional)
            .and_then(|()| {
                if self.queued_intent_is_current(&queued) {
                    Ok(())
                } else {
                    Err(WaitReason::Lifecycle)
                }
            })
            .and_then(|()| self.check_order_rules_and_book(&queued));
        let outcome = if let Err(reason) = check {
            if matches!(queued.action, ExternalAction::QueryOrder { .. }) {
                queued.ready_at_ms = self.now.0.saturating_add(1);
                self.action_queue.push_back(queued);
                SendOutcome::UnknownRetained { action_key, reason }
            } else if self.sent_attempts.contains(&identity) {
                self.action_queue.push_front(queued);
                SendOutcome::UnknownRetained { action_key, reason }
            } else {
                if reason == WaitReason::Funds {
                    self.funds_waiting.push_back(queued);
                } else if matches!(reason, WaitReason::FreshBook | WaitReason::Rules) {
                    self.book_waiting.push_back(queued);
                }
                SendOutcome::NotSent { action_key, reason }
            }
        } else if matches!(&queued.action, ExternalAction::PlaceMakerOrder { .. })
            && self.sent_attempts.contains(&identity)
        {
            SendOutcome::UnknownRetained {
                action_key,
                reason: WaitReason::QueryOutcome,
            }
        } else {
            match self.send_action(strategy, &queued.action, notional) {
                Ok(outcome) => outcome,
                Err(error) => {
                    if matches!(queued.action, ExternalAction::QueryOrder { .. }) {
                        let delay = match &error {
                            DriverError::Adapter(AdapterError::RateLimited { retry_after_ms }) => {
                                Some((*retry_after_ms).max(1))
                            }
                            DriverError::Adapter(
                                AdapterError::Unavailable(_) | AdapterError::OutcomeUnknown,
                            ) => Some(1),
                            _ => None,
                        };
                        if let Some(delay) = delay {
                            // 暂时查询失败不证明原请求不存在；保留原动作及预占，
                            // 只在显式时间到期后查同一身份，不重新提交订单。
                            queued.ready_at_ms = self.now.0.saturating_add(delay);
                            self.action_queue.push_back(queued);
                        }
                    }
                    SendOutcome::Failed { action_key, error }
                }
            }
        };
        self.send_log.push(outcome.clone());
        outcome
    }

    fn send_action(
        &mut self,
        strategy: &StrategyId,
        action: &ExternalAction,
        notional: Option<Decimal>,
    ) -> Result<SendOutcome, DriverError> {
        let action_key = action.action_key().clone();
        if let ExternalAction::QueryOrder { key, .. } = action {
            return match super::block_on(self.adapter.query_order(key)) {
                Ok(QueryObservation::Found(found)) => {
                    if !key.matches(&found.key) {
                        return Err(DriverError::IdentityMismatch);
                    }
                    self.feed_result(strategy, &action_key, ActionOutcome::Confirmed, found.key)?;
                    Ok(SendOutcome::Sent { action_key })
                }
                Ok(QueryObservation::NotFound) => {
                    self.feed_result(
                        strategy,
                        &action_key,
                        ActionOutcome::StillNotFound,
                        key.clone(),
                    )?;
                    // 核心卖单路径可能已经产生下一次查询；统一延后并补齐买单路径。
                    if let Some(queued) = self.action_queue.iter_mut().find(|queued| {
                        queued.strategy == *strategy
                            && matches!(&queued.action, ExternalAction::QueryOrder { key: existing, .. } if existing == key)
                    }) {
                        queued.ready_at_ms = self.now.0.saturating_add(1);
                    } else {
                        self.enqueue(strategy, action.clone());
                        if let Some(queued) = self.action_queue.back_mut() {
                            queued.ready_at_ms = self.now.0.saturating_add(1);
                        }
                    }
                    Ok(SendOutcome::Unknown { action_key })
                }
                Err(error) => Err(DriverError::Adapter(error)),
            };
        }
        let ExternalAction::PlaceMakerOrder {
            side,
            price,
            qty,
            client_order_id,
            ..
        } = action
        else {
            return Err(DriverError::Adapter(AdapterError::Unsupported));
        };
        let instrument = self
            .state
            .strategies
            .get(strategy)
            .ok_or(DriverError::IdentityMismatch)?
            .instrument
            .clone();
        let prepared = PreparedOrder {
            draft: OrderDraft {
                instrument: instrument.clone(),
                side: *side,
                price: *price,
                qty: *qty,
            },
            client_order_id: client_order_id.clone(),
            attempt_id: AttemptId::new(client_order_id.clone()),
        };
        let reservation = ReservationId::new(format!("{}:{}", strategy.as_str(), client_order_id));
        let mut source_key = action_key.clone();
        source_key.action = ActionKind::NewBuy;
        if *side == OrderSide::Sell {
            let (source, _) = self
                .sources
                .get(&(strategy.clone(), source_key.clone()))
                .ok_or(DriverError::SourceMissing)?;
            if qty > source
                || self
                    .source_orders
                    .contains_key(&(strategy.clone(), source_key.clone()))
            {
                return Err(DriverError::SourceMissing);
            }
            self.funds.reserve_source(*qty)?;
            self.source_orders.insert(
                (strategy.clone(), source_key.clone()),
                client_order_id.clone(),
            );
        }
        if let Some(amount) = notional {
            self.funds.reserve(
                reservation.clone(),
                strategy.clone(),
                prepared.attempt_id.clone(),
                QuoteAmount::new(amount).map_err(CoreError::from)?,
            )?;
        }
        self.sent_attempts
            .insert((strategy.clone(), client_order_id.clone()));
        self.placed.insert(
            (strategy.clone(), client_order_id.clone()),
            (action_key.clone(), prepared.draft.clone()),
        );
        let raw = super::block_on(self.adapter.place_maker(&prepared));
        let observation = match raw {
            Ok(observation) => observation,
            Err(
                error @ (AdapterError::MakerWouldTake
                | AdapterError::InsufficientFunds
                | AdapterError::InvalidOrder(_)
                | AdapterError::Unsupported),
            ) => {
                let reason = match &error {
                    AdapterError::MakerWouldTake => exchange_api::RejectReason::MakerWouldTake,
                    AdapterError::InsufficientFunds => {
                        exchange_api::RejectReason::InsufficientFunds
                    }
                    AdapterError::Unsupported => exchange_api::RejectReason::Unsupported,
                    _ => exchange_api::RejectReason::InvalidOrder,
                };
                self.adapter_errors.push(error);
                SubmitObservation::DefinitivelyRejected { reason }
            }
            Err(error) => {
                self.adapter_errors.push(error.clone());
                // 网络错误不能证明未下单；保留同一 attempt 与预占，记录原始分类。
                if notional.is_some() {
                    self.funds.mark_unknown(&reservation)?;
                }
                self.feed_result(
                    strategy,
                    &action_key,
                    ActionOutcome::SentUnknown,
                    OrderKey::new(
                        self.state.account.clone(),
                        instrument.clone(),
                        client_order_id.clone(),
                        None,
                    ),
                )?;
                let key = OrderKey::new(
                    self.state.account.clone(),
                    instrument.clone(),
                    client_order_id.clone(),
                    None,
                );
                self.enqueue(strategy, ExternalAction::QueryOrder { action_key, key });
                return Err(DriverError::Adapter(error));
            }
        };
        self.adapter_results.push(observation.clone());
        let mut funds = self.funds.clone();
        let (result, key, outcome) = match observation {
            SubmitObservation::Accepted { key } => {
                let expected = OrderKey::new(
                    self.state.account.clone(),
                    instrument,
                    client_order_id,
                    None,
                );
                if !expected.matches(&key) {
                    return Err(DriverError::IdentityMismatch);
                }
                (
                    ActionOutcome::Confirmed,
                    key,
                    SendOutcome::Sent {
                        action_key: action_key.clone(),
                    },
                )
            }
            SubmitObservation::DefinitivelyRejected { .. } => {
                if notional.is_some() {
                    funds.reject(&reservation)?;
                }
                if *side == OrderSide::Sell {
                    funds.source_reserved = funds
                        .source_reserved
                        .checked_sub(*qty)
                        .map_err(CoreError::from)?;
                }
                (
                    ActionOutcome::DefinitivelyRejected,
                    OrderKey::new(
                        self.state.account.clone(),
                        instrument.clone(),
                        client_order_id.clone(),
                        None,
                    ),
                    SendOutcome::Rejected {
                        action_key: action_key.clone(),
                    },
                )
            }
            SubmitObservation::OutcomeUnknown { attempt_id } => {
                if attempt_id != prepared.attempt_id {
                    return Err(DriverError::IdentityMismatch);
                }
                if notional.is_some() {
                    funds.mark_unknown(&reservation)?;
                }
                (
                    ActionOutcome::SentUnknown,
                    OrderKey::new(
                        self.state.account.clone(),
                        instrument.clone(),
                        client_order_id.clone(),
                        None,
                    ),
                    SendOutcome::Unknown {
                        action_key: action_key.clone(),
                    },
                )
            }
        };
        self.feed_result(strategy, &action_key, result, key)?;
        self.funds = funds;
        if matches!(outcome, SendOutcome::Rejected { .. }) && *side == OrderSide::Sell {
            self.source_orders.remove(&(strategy.clone(), source_key));
        }
        if matches!(outcome, SendOutcome::Unknown { .. }) {
            let key = OrderKey::new(
                self.state.account.clone(),
                prepared.draft.instrument,
                client_order_id.clone(),
                None,
            );
            if !self.action_queue.iter().any(|q| matches!(&q.action, ExternalAction::QueryOrder { key: existing, .. } if existing == &key)) {
                self.enqueue(strategy, ExternalAction::QueryOrder { action_key, key });
            }
        }
        Ok(outcome)
    }

    /// 全量买成交与完整费用事实：同一次提交安装批次成本和核心成交通知。
    pub fn buy_fill(
        &mut self,
        strategy: &StrategyId,
        fill: &FillRecord,
    ) -> Result<(), DriverError> {
        if self.seen_fills.contains(&fill.fill_key) {
            return Ok(());
        }
        let (action_key, draft) = self
            .placed
            .get(&(strategy.clone(), fill.fill_key.client_order_id.clone()))
            .cloned()
            .ok_or(DriverError::SourceMissing)?;
        let fee = fill.fee.as_ref().ok_or(DriverError::FeeMissing)?;
        if fill.fill_key.account != self.state.account
            || fill.fill_key.instrument != draft.instrument
            || draft.side != OrderSide::Buy
            || fill.qty != draft.qty
            || fee.asset != FeeAsset::Quote
            || fee.amount != Decimal::ZERO
            || fill.quote.get() != draft.price.get() * fill.qty.get()
        {
            return Err(DriverError::SourceMissing);
        }
        let mut funds = self.funds.clone();
        funds.to_cost(&ReservationId::new(format!(
            "{}:{}",
            strategy.as_str(),
            fill.fill_key.client_order_id
        )))?;
        self.step(&InputEvent::Observation {
            event_id: EventId::new(format!(
                "driver-buy-{}",
                Self::fill_identity(&fill.fill_key)
            )),
            strategy: strategy.clone(),
            observation: Observation::Order(grid_core::model::order::StatusObservation {
                key: OrderKey::new(
                    fill.fill_key.account.clone(),
                    fill.fill_key.instrument.clone(),
                    fill.fill_key.client_order_id.clone(),
                    None,
                ),
                status: OrderStatus::Filled,
                cumulative_qty: Some(fill.qty),
                action_key: action_key.clone(),
            }),
        })?;
        self.funds = funds;
        self.sources
            .insert((strategy.clone(), action_key), (fill.qty, fill.quote));
        self.seen_fills.insert(fill.fill_key.clone());
        self.assembled_strategies.insert(strategy.clone());
        self.bought += fill.qty.get();
        self.quote_spent += fill.quote.get();
        Ok(())
    }

    /// 一笔完整卖成交通过同一份来源与成本结算，不借用账户已有资产。
    /// 当前核心尚未接入留币卖量规划，本集成入口显式使用 retention=0。
    pub fn sell_fill(
        &mut self,
        strategy: &StrategyId,
        fill: &FillRecord,
        retention: RetentionRatio,
        quote_fee_rate: Decimal,
    ) -> Result<(), DriverError> {
        if self.seen_fills.contains(&fill.fill_key) {
            return Ok(());
        }
        let (action_key, draft) = self
            .placed
            .get(&(strategy.clone(), fill.fill_key.client_order_id.clone()))
            .cloned()
            .ok_or(DriverError::SourceMissing)?;
        let mut source_key = action_key.clone();
        source_key.action = ActionKind::NewBuy;
        let (source_qty, cost) = *self
            .sources
            .get(&(strategy.clone(), source_key.clone()))
            .ok_or(DriverError::SourceMissing)?;
        let fee = fill.fee.as_ref().ok_or(DriverError::FeeMissing)?;
        if fill.fill_key.account != self.state.account
            || fill.fill_key.instrument != draft.instrument
            || draft.side != OrderSide::Sell
            || fee.asset != FeeAsset::Quote
            || fill.qty != draft.qty
            || fill.quote.get() != draft.price.get() * fill.qty.get()
        {
            return Err(DriverError::SourceMissing);
        }
        let plan = estimate_sell(&SellEstimateInput {
            source_qty,
            cost,
            price: draft.price,
            retention,
            quote_fee_rate,
            qty_step: None,
        })?;
        if plan.planned_sell != draft.qty {
            return Err(DriverError::SourceMissing);
        }
        let share =
            FillAllocator::new(source_qty, cost, plan.planned_sell)?.take(fill.qty, true)?;
        let result = settle_slice(&SliceInput {
            source_qty: share.source_qty,
            cost: share.cost,
            sell_qty: share.sell_qty,
            base_fee: BaseQty::new(Decimal::ZERO).map_err(CoreError::from)?,
            quote_fee: QuoteAmount::new(fee.amount).map_err(CoreError::from)?,
            third_fee_quote: QuoteAmount::new(Decimal::ZERO).map_err(CoreError::from)?,
            price: draft.price,
            retention,
        })?;
        if result.remaining_qty.get() != Decimal::ZERO
            || result.remaining_cost.get() != Decimal::ZERO
        {
            return Err(DriverError::SourceMissing);
        }
        let mut funds = self.funds.clone();
        funds.release_cost(strategy, result.used_cost)?;
        funds.source_reserved = funds
            .source_reserved
            .checked_sub(fill.qty)
            .map_err(CoreError::from)?;
        funds.free = QuoteAmount::new(
            funds.free.get() + fill.quote.get() - fee.amount - result.used_cost.get(),
        )
        .map_err(CoreError::from)?;
        funds.retained_profit = funds
            .retained_profit
            .checked_add(result.retained)
            .map_err(CoreError::from)?;
        let fill_identity = Self::fill_identity(&fill.fill_key);
        let order_key = OrderKey::new(
            fill.fill_key.account.clone(),
            fill.fill_key.instrument.clone(),
            fill.fill_key.client_order_id.clone(),
            None,
        );
        let slice_id = SliceId::new(fill_identity.clone());
        // 终态与具体份额的费用、结算分别回灌，不用汇总完成标记关闭轮次。
        let terminal = InputEvent::Observation {
            event_id: EventId::new(format!("driver-sell-terminal-{fill_identity}")),
            strategy: strategy.clone(),
            observation: Observation::SellTerminal {
                run_id: action_key.run_id.clone(),
                grid_id: action_key.grid_id.clone(),
                round_id: action_key.round_id.clone(),
                order_key: order_key.clone(),
                final_filled_qty: fill.qty,
                residual: result.remaining_qty,
            },
        };
        let fee_completed = InputEvent::Observation {
            event_id: EventId::new(format!("driver-sell-fee-{fill_identity}")),
            strategy: strategy.clone(),
            observation: Observation::FeeCompleted {
                run_id: action_key.run_id.clone(),
                grid_id: action_key.grid_id.clone(),
                round_id: action_key.round_id.clone(),
                order_key: order_key.clone(),
                slice_id: slice_id.clone(),
                qty: fill.qty,
            },
        };
        let settlement_completed = InputEvent::Observation {
            event_id: EventId::new(format!("driver-sell-settlement-{fill_identity}")),
            strategy: strategy.clone(),
            observation: Observation::SettlementCompleted {
                run_id: action_key.run_id,
                grid_id: action_key.grid_id,
                round_id: action_key.round_id,
                order_key,
                slice_id,
                qty: fill.qty,
            },
        };
        // 测试内一笔完整成交仍只提交一次；任何后续观察错误都不安装部分候选。
        let mut combined = decide(&self.state, &terminal, self.now)?;
        for input in [&fee_completed, &settlement_completed] {
            let transition = decide(&combined.next, input, self.now)?;
            combined.next = transition.next;
            combined.events.extend(transition.events);
            combined.actions.extend(transition.actions);
        }
        self.candidate = Some((settlement_completed, combined));
        self.commit()?;
        self.funds = funds;
        self.sources.remove(&(strategy.clone(), source_key.clone()));
        self.source_orders.remove(&(strategy.clone(), source_key));
        self.seen_fills.insert(fill.fill_key.clone());
        self.sold += fill.qty.get();
        self.retained += result.retained.get();
        self.quote_returned += fill.quote.get() - fee.amount;
        self.quote_fees += fee.amount;
        Ok(())
    }

    /// 每个输入后运行的统一不变量断言；只观察外部可验证事实，不重算业务。
    pub fn assert_invariants(&self) {
        let managed = self
            .sources
            .values()
            .map(|(quantity, _)| quantity.get())
            .sum::<Decimal>();
        assert_eq!(
            self.bought,
            self.sold + self.retained + managed,
            "成交来源数量守恒"
        );
        let source_cost = self
            .sources
            .values()
            .map(|(_, cost)| cost.get())
            .sum::<Decimal>();
        let occupied_cost = self
            .funds
            .strategy_costs
            .values()
            .map(|cost| cost.get())
            .sum::<Decimal>();
        assert_eq!(source_cost, occupied_cost, "已确认批次成本与资金模型一致");
        for (strategy_id, cost) in &self.funds.strategy_costs {
            let source_cost = self
                .sources
                .iter()
                .filter(|((source_strategy, _), _)| source_strategy == strategy_id)
                .map(|(_, (_, cost))| cost.get())
                .sum::<Decimal>();
            assert_eq!(source_cost, cost.get(), "各策略的来源成本独立对应");
        }
        for ((strategy_id, source_key), (quantity, _)) in &self.sources {
            let strategy = &self.state.strategies[strategy_id];
            assert_eq!(strategy.run_id, source_key.run_id, "来源属于当前运行");
            let round = strategy.runtime.cells[&source_key.grid_id]
                .round
                .as_ref()
                .expect("每个已记账来源必须有核心活动轮次");
            assert_eq!(round.round_id, source_key.round_id, "来源轮次身份一致");
            assert!(!round.closed, "已结算关闭轮次不得继续占用来源");
            assert_eq!(round.batch_qty, *quantity, "批次总量与来源逐项一致");
            assert_eq!(round.remaining_qty, *quantity, "未售来源与核心逐项一致");
        }
        // 直接 step 输入的状态机用例没有组装资金；仅对成交组装的策略做反向核对。
        for strategy_id in &self.assembled_strategies {
            let strategy = &self.state.strategies[strategy_id];
            for cell in strategy.runtime.cells.values() {
                if let Some(round) = &cell.round
                    && !round.closed
                {
                    let source_key = ActionKey {
                        run_id: strategy.run_id.clone(),
                        grid_id: cell.grid_id.clone(),
                        round_id: round.round_id.clone(),
                        action: ActionKind::NewBuy,
                    };
                    assert!(
                        self.sources
                            .contains_key(&(strategy_id.clone(), source_key)),
                        "每个核心活动轮次必须有独立已记账来源"
                    );
                }
            }
        }
        assert_eq!(
            self.funds.free.get(),
            self.initial_free + self.quote_returned - self.quote_spent + source_cost,
            "已结算净回款、实际费用及未闭环成本与现金一致"
        );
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
