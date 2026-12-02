//! 每账户唯一串行状态决策入口、生产提交闸门与确定性运行时参数。
//!
//! 提交闸门：候选状态与领域事件先经 `grid-store` 持久化（意图及稳定客户端
//! 标识先于外部动作），`sync_all` 确认后才安装状态并把动作放入待发队列；
//! 提交失败保留原已提交状态、丢弃候选、置账户级账本屏障并禁止动作发送。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

use grid_core::model::amount::QuoteAmount;
use grid_core::model::event::{
    ActionKind, ActionOutcome, ControlCommand, DomainEvent, EventId, ExternalAction, InputEvent,
};
use grid_core::model::ids::{AccountKey, StrategyId};
use grid_core::model::market::MarketKind;
use grid_core::model::order::RepriceState;
use grid_core::model::state::{AccountState, WaitReason};
use grid_core::risk::{Permission, check_permission};
use grid_core::strategy::decide;
use grid_store::{DataLayout, Ledger, LedgerConfig};
use rust_decimal::Decimal;

use crate::clock::Clock;
use crate::error::RuntimeError;
use crate::persist::{PersistedBatch, recover_state, unresolved_actions};

/// 阶段 2 所需最小参数子集，全部显式注入（契约 D1/D2）；无宽松默认值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeConfig {
    pub data_dir: PathBuf,
    pub exchange: String,
    pub account: String,
    pub market: String,
    /// 每个策略各自的资金上限（按策略独立维护，不跨策略汇总）：必须显式配置，
    /// 构造器校验必填且为正。
    pub strategy_budget: QuoteAmount,
    pub book_max_age_ms: u64,
    /// 卖单挂出后的追价等待周期（毫秒）：必须显式配置且为正，从交易所确认挂出起算。
    pub sell_reprice_wait_ms: u64,
    pub snapshot_every_commits: u64,
    pub snapshot_every_ms: u64,
    pub max_queue_depth: usize,
    pub initial_now_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedAction {
    pub strategy: StrategyId,
    pub action: ExternalAction,
    pub prepared_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitReceipt {
    pub seq: u64,
    pub actions: Vec<QueuedAction>,
    pub events: Vec<DomainEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    Idle,
    Ready(Box<QueuedAction>),
    Blocked(WaitReason),
}

/// 只用于确定性故障场景的「只失败、不绕过」注入点：
/// 任何非 `None` 值只会让持久化失败并置屏障，不会放宽校验或伪造成功。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CommitFault {
    #[default]
    None,
    /// 追加日志前失败：意图未持久化，候选状态被丢弃。
    FailAppend,
    /// 写快照前失败：置账本屏障，须走恢复而非盲目重试。
    FailSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryReport {
    pub had_snapshot: bool,
    pub replayed_records: usize,
    pub quarantined: Vec<PathBuf>,
    pub unresolved_actions: Vec<ExternalAction>,
    pub last_seq: Option<u64>,
    /// 打开时仍需完成已知订单恢复的策略。
    pub pending_recovery: Vec<StrategyId>,
}

/// 需要先核实已知订单才允许继续的生命周期。
fn needs_recovery(lifecycle: grid_core::model::state::Lifecycle) -> bool {
    matches!(
        lifecycle,
        grid_core::model::state::Lifecycle::Running
            | grid_core::model::state::Lifecycle::Recovering
            | grid_core::model::state::Lifecycle::Stopping
    )
}

pub struct Coordinator {
    config: RuntimeConfig,
    ledger: Ledger,
    state: AccountState,
    clock: Clock,
    event_queue: VecDeque<InputEvent>,
    pending_actions: VecDeque<QueuedAction>,
    /// 暂时等待（资金、新鲜盘口等）的动作独立排队，不占据主队首（#9）。
    waiting_actions: VecDeque<QueuedAction>,
    journal_barrier: bool,
    last_snapshot_ms: u64,
    recovered_unresolved: Vec<ExternalAction>,
    commit_fault: CommitFault,
    /// 执行标识计数器；与持久化账本序号组合，避免跨批次/跨重启重复。
    event_tag_counter: u64,
    /// 尚未完成已知订单恢复的策略；非空即保持账户级恢复屏障，
    /// 禁止任何策略发送新交易动作，直到全部策略核实完成。
    recovery_pending: BTreeSet<StrategyId>,
}

impl Coordinator {
    /// 创建目录、取得锁、校验账本并恢复状态；返回协调器与恢复事实。
    pub fn open(config: RuntimeConfig) -> Result<(Self, RecoveryReport), RuntimeError> {
        validate_config(&config)?;
        let ledger_config = LedgerConfig {
            data_dir: config.data_dir.clone(),
            exchange: config.exchange.clone(),
            account: config.account.clone(),
            market: config.market.clone(),
        };
        let (ledger, recovered) = Ledger::open(ledger_config)?;
        let state = match recover_state(&recovered)? {
            Some(s) => s,
            None => AccountState {
                account: AccountKey::new(
                    config.exchange.clone(),
                    config.account.clone(),
                    MarketKind::Spot,
                ),
                strategies: BTreeMap::new(),
            },
        };
        let unresolved = unresolved_actions(&recovered, &state)?;
        let recovery_pending: BTreeSet<StrategyId> = state
            .strategies
            .iter()
            .filter(|(_, s)| needs_recovery(s.lifecycle))
            .map(|(id, _)| id.clone())
            .collect();
        let report = RecoveryReport {
            had_snapshot: recovered.snapshot.is_some(),
            replayed_records: recovered.records.len(),
            quarantined: recovered.quarantined.clone(),
            unresolved_actions: unresolved.clone(),
            last_seq: recovered.last_seq,
            pending_recovery: recovery_pending.iter().cloned().collect(),
        };
        let now = config.initial_now_ms;
        Ok((
            Self {
                config,
                ledger,
                state,
                clock: Clock::new(now),
                event_queue: VecDeque::new(),
                pending_actions: VecDeque::new(),
                waiting_actions: VecDeque::new(),
                journal_barrier: false,
                last_snapshot_ms: now,
                recovered_unresolved: unresolved,
                commit_fault: CommitFault::None,
                // 以持久化账本序号为起点，重启后不会与崩溃前的执行标识重合。
                event_tag_counter: recovered.last_seq.unwrap_or(0),
                // 有运行中的策略 -> 全部核实已知订单后才能放行新动作。
                recovery_pending,
            },
            report,
        ))
    }

    /// 有界事件队列入队。
    pub fn enqueue(&mut self, input: InputEvent) -> Result<(), RuntimeError> {
        if self.event_queue.len() >= self.config.max_queue_depth {
            return Err(RuntimeError::QueueFull {
                capacity: self.config.max_queue_depth,
            });
        }
        self.event_queue.push_back(input);
        Ok(())
    }

    /// 入队后处理队首输入；队列已满返回 `QueueFull`。
    pub fn submit(&mut self, input: InputEvent) -> Result<Option<CommitReceipt>, RuntimeError> {
        self.enqueue(input)?;
        self.step()
    }

    /// 处理队首输入：纯 `decide` → 持久化意图与候选 → 提交成功后安装状态并排队动作。
    /// 卖单的确认回执提交后，紧接着提交同一笔卖单的「已挂出」事实，启动追价计时。
    pub fn step(&mut self) -> Result<Option<CommitReceipt>, RuntimeError> {
        let Some(input) = self.event_queue.front().cloned() else {
            return Ok(None);
        };
        let receipt = match self.commit(&input) {
            Ok(receipt) => receipt,
            Err((e, rejected)) => {
                // 核心明确拒绝或持久化映射失败的输入必须移出队首并上抛结构化错误，
                // 否则同一确定性失败会反复阻塞后续所有输入。
                if rejected {
                    self.event_queue.pop_front();
                }
                return Err(e);
            }
        };
        self.event_queue.pop_front();
        if receipt.is_some() {
            self.report_sell_listed(&input)?;
        }
        Ok(receipt)
    }

    /// 单个输入的提交闸门：`decide` → 持久化 → 安装状态并排队动作。
    /// 错误带 `rejected`：true 表示核心/映射拒绝该输入（应丢弃），false 表示
    /// 提交失败（候选丢弃、账本屏障置位，输入保留给调用方处置）。
    fn commit(
        &mut self,
        input: &InputEvent,
    ) -> Result<Option<CommitReceipt>, (RuntimeError, bool)> {
        let now = self.clock.now();
        let strategy = input.strategy().clone();
        let built = (|| {
            let transition = decide(&self.state, input, now)?;
            let payload = PersistedBatch::build(input, &transition)?.encode()?;
            Ok::<_, RuntimeError>((transition, payload))
        })();
        let (transition, payload) = match built {
            Ok(value) => value,
            Err(e) => return Err((e, true)),
        };
        let batch_id = format!("{}-{}", strategy.as_str(), input.event_id().as_str());
        let queued: Vec<QueuedAction> = transition
            .actions
            .iter()
            .map(|action| QueuedAction {
                strategy: strategy.clone(),
                action: action.clone(),
                prepared_at_ms: now.0,
            })
            .collect();

        if self.pending_actions.len().saturating_add(queued.len()) > self.config.max_queue_depth {
            return Err((
                RuntimeError::QueueFull {
                    capacity: self.config.max_queue_depth,
                },
                false,
            ));
        }

        if self.commit_fault == CommitFault::FailAppend {
            self.journal_barrier = true;
            return Err((
                RuntimeError::CommitFailed(
                    "injected append fault: intent not persisted".to_owned(),
                ),
                false,
            ));
        }

        match self.ledger.append(&batch_id, now.0, &payload) {
            Ok(seq) => {
                self.state = transition.next;
                for item in &queued {
                    self.pending_actions.push_back(item.clone());
                }
                Ok(Some(CommitReceipt {
                    seq,
                    actions: queued,
                    events: transition.events,
                }))
            }
            Err(e) => {
                // 候选状态不安装、动作不发送；账户级屏障阻止后续任何发送。
                self.journal_barrier = true;
                Err((RuntimeError::CommitFailed(e.to_string()), false))
            }
        }
    }

    /// 卖单被交易所接受（确认回执已落账）后，向核心上报同一代次的「已挂出」事实：
    /// 挂出时间取注入时钟，等待周期取配置。核心只在收到该事实后才启动追价计时；
    /// 上下文不处于等待挂出确认（重复回执、代次不符）时不产生输入。
    fn report_sell_listed(&mut self, input: &InputEvent) -> Result<(), RuntimeError> {
        let InputEvent::Control {
            strategy,
            command:
                ControlCommand::ActionResult {
                    action_key,
                    outcome: ActionOutcome::Confirmed,
                    order_key,
                },
            ..
        } = input
        else {
            return Ok(());
        };
        if !matches!(
            action_key.action,
            ActionKind::SourceSell | ActionKind::ReplaceSell
        ) {
            return Ok(());
        }
        let Some(ctx) = self
            .state
            .strategies
            .get(strategy)
            .and_then(|state| state.runtime.reprice.get(&action_key.grid_id))
            .cloned()
        else {
            return Ok(());
        };
        let client_order_id = &order_key.client_order_id;
        if ctx.round_id != action_key.round_id
            || ctx.client_order_id != *client_order_id
            || ctx.state != RepriceState::AwaitingListing
            || ctx.maker_rejected
            || !ctx.old_order_key.matches(order_key)
        {
            return Ok(());
        }
        let Some(qty) = ctx
            .order_progress
            .get(client_order_id)
            .map(|progress| progress.planned_qty)
        else {
            return Ok(());
        };
        let tag = self.allocate_event_tag();
        let listed_at_ms = self.clock.now_ms();
        let wait_ms = self.config.sell_reprice_wait_ms;
        let listed = InputEvent::Observation {
            event_id: EventId::new(format!("{tag}-listed")),
            strategy: strategy.clone(),
            observation: grid_core::model::event::Observation::SellListed {
                grid_id: ctx.grid_id.clone(),
                round_id: ctx.round_id.clone(),
                target_price: ctx.target_price,
                listed_price: ctx.listed_price,
                qty,
                listed_at_ms,
                wait_ms,
                generation: ctx.generation,
                client_order_id: ctx.client_order_id.clone(),
                attempt_id: ctx.attempt_id.clone(),
                order_key: ctx.old_order_key.clone(),
            },
        };
        match self.commit(&listed) {
            // 挂出事实只是登记观察；核心判为过期观察时不算错误。
            Ok(_) => Ok(()),
            Err((e, true)) => Err(e),
            Err((e, false)) => {
                // 提交失败：挂出事实留在事件队列，下一次 `step` 重试，不静默丢失。
                if self.event_queue.len() < self.config.max_queue_depth {
                    self.event_queue.push_back(listed);
                }
                Err(e)
            }
        }
    }

    /// 周期快照触发（契约 B1 的可配置初值）：任一条件满足且有新提交才写。
    /// 快照失败置账本屏障；因追加已成功，调用方须走恢复而非盲目重试。
    pub fn maybe_snapshot(&mut self) -> Result<bool, RuntimeError> {
        let commits = self.ledger.commits_since_snapshot();
        if commits == 0 {
            return Ok(false);
        }
        let elapsed = self.clock.now_ms().saturating_sub(self.last_snapshot_ms);
        let due = commits >= self.config.snapshot_every_commits
            || elapsed >= self.config.snapshot_every_ms;
        if !due {
            return Ok(false);
        }
        if self.commit_fault == CommitFault::FailSnapshot {
            self.journal_barrier = true;
            return Err(RuntimeError::CommitFailed(
                "injected snapshot fault: previous recovery chain retained".to_owned(),
            ));
        }
        let state_json = serde_json::to_string(&self.state)
            .map_err(|e| RuntimeError::Persist(format!("serialize snapshot state: {e}")))?;
        match self.ledger.take_snapshot(&state_json) {
            Ok(()) => {
                self.last_snapshot_ms = self.clock.now_ms();
                Ok(true)
            }
            Err(e) => {
                self.journal_barrier = true;
                Err(RuntimeError::CommitFailed(e.to_string()))
            }
        }
    }

    /// 发送前检查：恢复屏障、账户级屏障、领域权限、运行代次、意图有效性、
    /// 已验证盘口时间与规则、以及策略累计资金占用。
    pub fn dispatch_next(&mut self) -> DispatchOutcome {
        let Some(item) = self.pending_actions.pop_front() else {
            return DispatchOutcome::Idle;
        };
        let item = self.rearm(item);
        match self.pre_send_check(&item) {
            Ok(()) => DispatchOutcome::Ready(Box::new(item)),
            Err(reason) => {
                if reason == WaitReason::Lifecycle {
                    // 已失效任务（停止、代次变更、人工取消、意图消失）直接清除，
                    // 不再压回队首，给撤单/查询留出调度机会（#9）。
                } else {
                    self.waiting_actions.push_back(item);
                }
                DispatchOutcome::Blocked(reason)
            }
        }
    }

    /// 由显式事件/时间推进后重试暂时等待的动作，不造成忙循环。
    pub fn retry_waiting(&mut self) {
        while let Some(item) = self.waiting_actions.pop_front() {
            self.pending_actions.push_back(item);
        }
    }

    pub fn waiting_actions_len(&self) -> usize {
        self.waiting_actions.len()
    }

    fn pre_send_check(&self, item: &QueuedAction) -> Result<(), WaitReason> {
        if self.recovery_barrier() {
            return Err(WaitReason::PrivateStreamUnverified);
        }
        if self.journal_barrier {
            return Err(WaitReason::JournalFailure);
        }
        let action_key = item.action.action_key();
        let permission = check_permission(&self.state, &item.strategy, action_key.action)
            .map_err(|_| WaitReason::Lifecycle)?;
        match permission {
            Permission::Allowed => {}
            Permission::Waiting(reason) | Permission::Denied(reason) => return Err(reason),
        }
        let strategy_state = self
            .state
            .strategies
            .get(&item.strategy)
            .ok_or(WaitReason::Lifecycle)?;
        if strategy_state.run_id != action_key.run_id {
            return Err(WaitReason::Lifecycle);
        }

        // 发送前按动作类型核对意图仍有效：买单查占位/活动买单，卖单查所属轮次的
        // 当前代次，追价替换查追价上下文；人工取消的买单不得发出。
        if let ExternalAction::PlaceMakerOrder {
            client_order_id, ..
        } = &item.action
            && !intent_alive(strategy_state, action_key, client_order_id)
        {
            return Err(WaitReason::Lifecycle);
        }

        // #11：新买/卖/替换必须以已验证盘口与规则为准；查询、撤单不受旧报价阻塞。
        if matches!(
            action_key.action,
            ActionKind::NewBuy | ActionKind::SourceSell | ActionKind::ReplaceSell
        ) {
            if strategy_state.runtime.rules.is_none() {
                return Err(WaitReason::FreshBook);
            }
            let book_at = strategy_state
                .runtime
                .book_at_ms
                .ok_or(WaitReason::FreshBook)?;
            if self.clock.now_ms().saturating_sub(book_at) > self.config.book_max_age_ms {
                return Err(WaitReason::FreshBook);
            }
            if self.clock.now_ms().saturating_sub(item.prepared_at_ms) > self.config.book_max_age_ms
            {
                return Err(WaitReason::FreshBook);
            }
        }

        // 本策略的累计资金占用，不能用单笔比较替代策略预算。候选买单自身的预占已计入
        // 状态（待买占位或活动买单），检查时只计一次。
        if action_key.action == ActionKind::NewBuy
            && let ExternalAction::PlaceMakerOrder {
                price,
                qty,
                client_order_id,
                ..
            } = &item.action
        {
            let notional = price
                .get()
                .checked_mul(qty.get())
                .ok_or(WaitReason::Funds)?;
            let used = occupied_notional(strategy_state)?;
            let own = own_reservation(strategy_state, action_key, client_order_id)?;
            let other = used.checked_sub(own).ok_or(WaitReason::Funds)?;
            let total = other.checked_add(notional).ok_or(WaitReason::Funds)?;
            if total > self.config.strategy_budget.get() {
                return Err(WaitReason::Funds);
            }
        }
        Ok(())
    }

    pub fn state(&self) -> &AccountState {
        &self.state
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn clock_mut(&mut self) -> &mut Clock {
        &mut self.clock
    }

    pub fn journal_barrier(&self) -> bool {
        self.journal_barrier
    }

    pub fn pending_actions_len(&self) -> usize {
        self.pending_actions.len()
    }

    pub fn event_queue_len(&self) -> usize {
        self.event_queue.len()
    }

    pub fn recovered_unresolved(&self) -> &[ExternalAction] {
        &self.recovered_unresolved
    }

    pub fn last_seq(&self) -> Option<u64> {
        self.ledger.last_seq()
    }

    /// 分配跨批次唯一执行标识：账本序号（持久化）+ 本实例递增计数。
    /// 恢复流程每次 `submit` 都会推进账本序号，故后续标识必然不同。
    pub fn allocate_event_tag(&mut self) -> String {
        let seq = self.ledger.last_seq().unwrap_or(0);
        let n = self.event_tag_counter;
        self.event_tag_counter = self.event_tag_counter.saturating_add(1);
        format!("e{seq}-{n}")
    }

    pub fn recovery_barrier(&self) -> bool {
        !self.recovery_pending.is_empty()
    }

    pub fn pending_recovery(&self) -> Vec<StrategyId> {
        self.recovery_pending.iter().cloned().collect()
    }

    /// 恢复核实为「从未发出」的意图，在恢复完成后按原客户端 ID 重新调度；
    /// 仍经过发送闸门（身份、权限、盘口、预算），不绕过任何检查。
    pub(crate) fn redispatch(
        &mut self,
        strategy: &StrategyId,
        actions: Vec<ExternalAction>,
        prepared_at_ms: u64,
    ) -> Result<(), RuntimeError> {
        if self.pending_actions.len().saturating_add(actions.len()) > self.config.max_queue_depth {
            return Err(RuntimeError::QueueFull {
                capacity: self.config.max_queue_depth,
            });
        }
        for action in actions {
            self.pending_actions.push_back(QueuedAction {
                strategy: strategy.clone(),
                action,
                prepared_at_ms,
            });
        }
        Ok(())
    }

    /// 某策略的已知订单核实完成后登记；全部策略完成才解除账户级恢复屏障，
    /// 返回解除后的屏障状态。仅由恢复流程在逐项放行后调用。
    pub fn mark_strategy_recovered(&mut self, strategy: &StrategyId) -> bool {
        self.recovery_pending.remove(strategy);
        !self.recovery_barrier()
    }

    /// 新盘口到达后，等待中的交易动作以最新已验证盘口时间重新核验。
    /// 动作内容与客户端 ID 不变（意图已持久化）；`prepared_at_ms` 只是内存中的
    /// 调度属性，不参与持久化，重启后未发送的动作按未知请求核实而非重发。
    fn rearm(&self, mut item: QueuedAction) -> QueuedAction {
        if !matches!(
            item.action.action_key().action,
            ActionKind::NewBuy | ActionKind::SourceSell | ActionKind::ReplaceSell
        ) {
            return item;
        }
        if let Some(strategy_state) = self.state.strategies.get(&item.strategy)
            && let Some(book_at) = strategy_state.runtime.book_at_ms
            && book_at > item.prepared_at_ms
        {
            item.prepared_at_ms = book_at;
        }
        item
    }

    pub fn layout(&self) -> &DataLayout {
        self.ledger.layout()
    }

    /// 只失败、不放宽的确定性故障注入（测试与崩溃窗口证据用）。
    pub fn set_commit_fault(&mut self, fault: CommitFault) {
        self.commit_fault = fault;
    }
}

/// 发送前判断下单动作对应的意图是否仍然有效（按动作类型分别核对身份）。
fn intent_alive(
    strategy_state: &grid_core::model::state::StrategyState,
    action_key: &grid_core::model::event::ActionKey,
    client_order_id: &str,
) -> bool {
    let rt = &strategy_state.runtime;
    match action_key.action {
        ActionKind::NewBuy => {
            if rt.manual_invalidated.contains(action_key) {
                return false;
            }
            rt.pending_buys
                .values()
                .any(|p| p.client_order_id == client_order_id)
                || rt
                    .cells
                    .get(&action_key.grid_id)
                    .and_then(|cell| cell.buy.as_ref())
                    .is_some_and(|buy| buy.key.client_order_id == client_order_id)
        }
        ActionKind::SourceSell => rt
            .cells
            .get(&action_key.grid_id)
            .and_then(|cell| cell.round.as_ref())
            .is_some_and(|round| {
                !round.closed
                    && !round.sell_terminal
                    && round.round_id == action_key.round_id
                    && round
                        .sell_key
                        .as_ref()
                        .is_some_and(|key| key.client_order_id == client_order_id)
            }),
        ActionKind::ReplaceSell => rt.reprice.get(&action_key.grid_id).is_some_and(|ctx| {
            ctx.round_id == action_key.round_id
                && ctx.client_order_id == client_order_id
                && ctx.old_order_key.client_order_id == client_order_id
        }),
        _ => false,
    }
}

/// 候选买单自身已占用的预占额（待买占位或活动买单），检查预算时只计一次。
fn own_reservation(
    strategy_state: &grid_core::model::state::StrategyState,
    action_key: &grid_core::model::event::ActionKey,
    client_order_id: &str,
) -> Result<Decimal, WaitReason> {
    let rt = &strategy_state.runtime;
    if let Some(pending) = rt
        .pending_buys
        .values()
        .find(|p| p.client_order_id == client_order_id)
    {
        return cost(pending.price.get(), pending.qty.get());
    }
    match rt.cells.get(&action_key.grid_id) {
        Some(cell)
            if cell
                .buy
                .as_ref()
                .is_some_and(|buy| buy.key.client_order_id == client_order_id) =>
        {
            cost(
                cell.price.get(),
                cell.buy
                    .as_ref()
                    .map(|buy| buy.planned_qty.get())
                    .unwrap_or(Decimal::ZERO),
            )
        }
        _ => Ok(Decimal::ZERO),
    }
}

fn cost(price: Decimal, qty: Decimal) -> Result<Decimal, WaitReason> {
    price.checked_mul(qty).ok_or(WaitReason::Funds)
}

/// 单个策略的计价币占用（从已持久化状态重建，跨重启有效）：
/// 待买占位 + 活动买单全额预占 + 未闭环轮次中尚未完成结算的买入成本。
/// 买入成交后预占转为批次成本；只有费用完成且已结算的卖出份额才释放这部分成本，
/// 仅成交而未结算的份额继续占用。每个策略独立维护自己的上限，不跨策略汇总。
fn occupied_notional(
    strategy_state: &grid_core::model::state::StrategyState,
) -> Result<Decimal, WaitReason> {
    let rt = &strategy_state.runtime;
    let mut total = Decimal::ZERO;
    for pending in rt.pending_buys.values() {
        total = total
            .checked_add(cost(pending.price.get(), pending.qty.get())?)
            .ok_or(WaitReason::Funds)?;
    }
    for cell in rt.cells.values() {
        if let Some(buy) = &cell.buy
            && !buy.status.is_terminal()
        {
            total = total
                .checked_add(cost(cell.price.get(), buy.planned_qty.get())?)
                .ok_or(WaitReason::Funds)?;
        }
        if let Some(round) = &cell.round
            && !round.closed
        {
            let settled = round
                .sell_attempts
                .values()
                .flat_map(|attempt| attempt.slices.values())
                .filter(|slice| slice.fee_complete && slice.settled)
                .try_fold(Decimal::ZERO, |sum, slice| sum.checked_add(slice.qty.get()))
                .ok_or(WaitReason::Funds)?;
            let unsold = round
                .batch_qty
                .get()
                .checked_sub(settled)
                .ok_or(WaitReason::Funds)?;
            total = total
                .checked_add(cost(cell.price.get(), unsold)?)
                .ok_or(WaitReason::Funds)?;
        }
    }
    Ok(total)
}

fn validate_config(config: &RuntimeConfig) -> Result<(), RuntimeError> {
    let budget = config.strategy_budget.get();
    if budget.is_zero() || budget.is_sign_negative() {
        return Err(RuntimeError::Config(
            "strategy_budget must be explicitly configured and positive".to_owned(),
        ));
    }
    if config.max_queue_depth == 0
        || config.snapshot_every_commits == 0
        || config.snapshot_every_ms == 0
        || config.book_max_age_ms == 0
        || config.sell_reprice_wait_ms == 0
    {
        return Err(RuntimeError::Config(
            "queue depths, snapshot thresholds, book max age and sell wait must be positive"
                .to_owned(),
        ));
    }
    Ok(())
}
