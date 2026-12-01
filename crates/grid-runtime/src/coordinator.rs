//! 每账户唯一串行状态决策入口、生产提交闸门与确定性运行时参数。
//!
//! 提交闸门：候选状态与领域事件先经 `grid-store` 持久化（意图及稳定客户端
//! 标识先于外部动作），`sync_all` 确认后才安装状态并把动作放入待发队列；
//! 提交失败保留原已提交状态、丢弃候选、置账户级账本屏障并禁止动作发送。

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use grid_core::model::amount::QuoteAmount;
use grid_core::model::event::{ActionKind, DomainEvent, ExternalAction, InputEvent};
use grid_core::model::ids::{AccountKey, StrategyId};
use grid_core::model::market::MarketKind;
use grid_core::model::state::{AccountState, WaitReason};
use grid_core::risk::{Permission, check_permission};
use grid_core::strategy::decide;
use grid_store::{DataLayout, Ledger, LedgerConfig};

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
    /// 策略资金上限：必须显式配置，构造器校验必填且为正。
    pub strategy_budget: QuoteAmount,
    pub book_max_age_ms: u64,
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
}

pub struct Coordinator {
    config: RuntimeConfig,
    ledger: Ledger,
    state: AccountState,
    clock: Clock,
    event_queue: VecDeque<InputEvent>,
    pending_actions: VecDeque<QueuedAction>,
    journal_barrier: bool,
    last_snapshot_ms: u64,
    recovered_unresolved: Vec<ExternalAction>,
    commit_fault: CommitFault,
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
        let unresolved = unresolved_actions(&recovered)?;
        let report = RecoveryReport {
            had_snapshot: recovered.snapshot.is_some(),
            replayed_records: recovered.records.len(),
            quarantined: recovered.quarantined.clone(),
            unresolved_actions: unresolved.clone(),
            last_seq: recovered.last_seq,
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
                journal_barrier: false,
                last_snapshot_ms: now,
                recovered_unresolved: unresolved,
                commit_fault: CommitFault::None,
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
    pub fn step(&mut self) -> Result<Option<CommitReceipt>, RuntimeError> {
        let Some(input) = self.event_queue.front().cloned() else {
            return Ok(None);
        };
        let now = self.clock.now();
        let strategy = input.strategy().clone();
        // 核心明确拒绝或持久化映射失败的输入必须移出队首并上抛结构化错误，
        // 否则同一确定性失败会反复阻塞后续所有输入。提交闸门本身不持久化。
        let built = (|| {
            let transition = decide(&self.state, &input, now)?;
            let payload = PersistedBatch::build(&input, &transition)?.encode()?;
            Ok::<_, RuntimeError>((transition, payload))
        })();
        let (transition, payload) = match built {
            Ok(value) => value,
            Err(e) => {
                self.event_queue.pop_front();
                return Err(e);
            }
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
            return Err(RuntimeError::QueueFull {
                capacity: self.config.max_queue_depth,
            });
        }

        if self.commit_fault == CommitFault::FailAppend {
            self.journal_barrier = true;
            return Err(RuntimeError::CommitFailed(
                "injected append fault: intent not persisted".to_owned(),
            ));
        }

        match self.ledger.append(&batch_id, now.0, &payload) {
            Ok(seq) => {
                self.event_queue.pop_front();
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
                Err(RuntimeError::CommitFailed(e.to_string()))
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

    /// 发送前检查：账户级屏障、领域权限、运行代次、盘口有效期与策略资金上限。
    pub fn dispatch_next(&mut self) -> DispatchOutcome {
        let Some(item) = self.pending_actions.pop_front() else {
            return DispatchOutcome::Idle;
        };
        match self.pre_send_check(&item) {
            Ok(()) => DispatchOutcome::Ready(Box::new(item)),
            Err(reason) => {
                self.pending_actions.push_front(item);
                DispatchOutcome::Blocked(reason)
            }
        }
    }

    fn pre_send_check(&self, item: &QueuedAction) -> Result<(), WaitReason> {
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
        let generation_ok = self
            .state
            .strategies
            .get(&item.strategy)
            .is_some_and(|s| s.run_id == action_key.run_id);
        if !generation_ok {
            return Err(WaitReason::Lifecycle);
        }
        if self.clock.now_ms().saturating_sub(item.prepared_at_ms) > self.config.book_max_age_ms {
            return Err(WaitReason::FreshBook);
        }
        if action_key.action == ActionKind::NewBuy
            && let ExternalAction::PlaceMakerOrder { price, qty, .. } = &item.action
        {
            let notional = price
                .get()
                .checked_mul(qty.get())
                .ok_or(WaitReason::Funds)?;
            if notional > self.config.strategy_budget.get() {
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

    pub fn layout(&self) -> &DataLayout {
        self.ledger.layout()
    }

    /// 只失败、不放宽的确定性故障注入（测试与崩溃窗口证据用）。
    pub fn set_commit_fault(&mut self, fault: CommitFault) {
        self.commit_fault = fault;
    }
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
    {
        return Err(RuntimeError::Config(
            "queue depths, snapshot thresholds and book max age must be positive".to_owned(),
        ));
    }
    Ok(())
}
