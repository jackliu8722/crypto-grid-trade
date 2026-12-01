//! 独立工作任务：把已提交的外部动作交给 Adapter 执行，结果转成核心 `InputEvent`。
//!
//! 阶段 2 只用立即就绪的模拟 Adapter 与 current-thread 执行器，不读墙上时钟、
//! 不 `sleep`、不持同步锁跨 `.await`。Adapter 异常按结构化错误上抛，不伪造成
//! `NotFound` / `Confirmed` / 零费用，也不凭「已重连」放行。

use exchange_api::{
    AdapterFuture, CancelObservation, ExchangeAdapter, FillPage, OrderDraft, OrderFillQuery,
    PreparedOrder, QueryObservation, SubmitObservation,
};
use grid_core::fees::FeeAsset;
use grid_core::model::amount::QuoteAmount;
use grid_core::model::event::{
    ActionOutcome, ControlCommand, EnvironmentChange, EventId, ExternalAction, InputEvent,
    Observation,
};
use grid_core::model::ids::{AccountKey, AttemptId, InstrumentId, OrderKey};
use grid_core::model::order::{FillObservation, StatusObservation};

use std::sync::atomic::{AtomicU64, Ordering};

use crate::coordinator::QueuedAction;
use crate::error::RuntimeError;

/// 单个动作执行失败（脱敏诊断），不影响同批次其它动作的结果交付。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskFailure {
    pub action_index: usize,
    pub detail: String,
}

/// 一批动作的执行结果：已发生的外部事实全部保留，失败逐项记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOutcome {
    pub events: Vec<InputEvent>,
    pub failed: Vec<TaskFailure>,
}

pub struct TaskRunner {
    runtime: tokio::runtime::Runtime,
    max_tasks: usize,
    /// 跨 `run()` 累加，保证同一实例内不会因局部计数器重置产生重复身份。
    execution_counter: AtomicU64,
}

impl TaskRunner {
    pub fn new(max_tasks: usize) -> Result<Self, RuntimeError> {
        if max_tasks == 0 {
            return Err(RuntimeError::Config(
                "task queue capacity must be positive".to_owned(),
            ));
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .map_err(|e| RuntimeError::Config(format!("build current-thread executor: {e}")))?;
        Ok(Self {
            runtime,
            max_tasks,
            execution_counter: AtomicU64::new(0),
        })
    }

    pub fn max_tasks(&self) -> usize {
        self.max_tasks
    }

    /// 分配一个跨批次、跨重启唯一的执行标识。
    /// `namespace` 应来自持久化账本序号（由调用方注入），`execution_counter`
    /// 保证同一实例内多次 `run()` 不重置。
    pub fn allocate_tag(&self, namespace: &str) -> String {
        let n = self.execution_counter.fetch_add(1, Ordering::Relaxed);
        format!("{namespace}-{n}")
    }

    /// 在当前线程上解析一个 Adapter future；不在锁内等待，也不使用墙上时间。
    pub fn resolve<'a, T>(&self, future: AdapterFuture<'a, T>) -> Result<T, RuntimeError> {
        self.runtime
            .block_on(future)
            .map_err(|e| RuntimeError::Adapter(format!("{e:?}")))
    }

    /// 顺序执行一批已提交动作：逐动作交付结果，后续失败不丢弃前序成功回执。
    /// `namespace` 必须由调用方从持久化账本序号注入，保证跨批次、跨重启唯一。
    pub fn run(
        &self,
        adapter: &dyn ExchangeAdapter,
        account: &AccountKey,
        instrument: &InstrumentId,
        actions: &[QueuedAction],
        namespace: &str,
    ) -> Result<RunOutcome, RuntimeError> {
        if actions.len() > self.max_tasks {
            return Err(RuntimeError::QueueFull {
                capacity: self.max_tasks,
            });
        }
        // 批内唯一前缀：外部 namespace + 本实例单调递增执行号 + 动作序号。
        let batch = self.execution_counter.fetch_add(1, Ordering::Relaxed);
        let prefix = format!("{namespace}-x{batch}");
        let mut outcome = RunOutcome {
            events: Vec::new(),
            failed: Vec::new(),
        };
        for (index, item) in actions.iter().enumerate() {
            let tag = format!("{prefix}-a{index}");
            let mut counter = 0u64;
            match self.run_one(adapter, account, instrument, item, &tag, &mut counter) {
                Ok(mut generated) => outcome.events.append(&mut generated),
                Err(e) => outcome.failed.push(TaskFailure {
                    action_index: index,
                    detail: format!("{e}"),
                }),
            }
        }
        Ok(outcome)
    }

    /// 严格模式：任一个动作失败即返回错误（测试与需要全成/全败的调用方使用）。
    /// 内部仍使用跨批次唯一标识，避免局部计数器重置产生重复事件身份。
    pub fn run_strict(
        &self,
        adapter: &dyn ExchangeAdapter,
        account: &AccountKey,
        instrument: &InstrumentId,
        actions: &[QueuedAction],
        now_ms: u64,
    ) -> Result<Vec<InputEvent>, RuntimeError> {
        let namespace = format!("strict-{now_ms}");
        let outcome = self.run(adapter, account, instrument, actions, &namespace)?;
        if let Some(failure) = outcome.failed.first() {
            return Err(RuntimeError::Adapter(format!(
                "action {} failed: {}",
                failure.action_index, failure.detail
            )));
        }
        Ok(outcome.events)
    }

    fn event_id(&self, tag: &str, counter: &mut u64) -> EventId {
        let id = format!("{tag}-{counter}");
        *counter += 1;
        EventId::new(id)
    }

    fn run_one(
        &self,
        adapter: &dyn ExchangeAdapter,
        account: &AccountKey,
        instrument: &InstrumentId,
        item: &QueuedAction,
        tag: &str,
        counter: &mut u64,
    ) -> Result<Vec<InputEvent>, RuntimeError> {
        let strategy = item.strategy.clone();
        match &item.action {
            ExternalAction::PlaceMakerOrder {
                action_key,
                side,
                price,
                qty,
                client_order_id,
                ..
            } => {
                let draft = OrderDraft {
                    instrument: instrument.clone(),
                    side: *side,
                    price: *price,
                    qty: *qty,
                };
                let prepared = PreparedOrder {
                    draft,
                    client_order_id: client_order_id.clone(),
                    attempt_id: AttemptId::new(format!("att-{tag}-{}", *counter)),
                };
                let local_key = OrderKey::new(
                    account.clone(),
                    instrument.clone(),
                    client_order_id.clone(),
                    None,
                );
                let observation = self.resolve(adapter.place_maker(&prepared))?;
                let (outcome, order_key) = match observation {
                    SubmitObservation::Accepted { key } => (ActionOutcome::Confirmed, key),
                    SubmitObservation::DefinitivelyRejected { .. } => {
                        (ActionOutcome::DefinitivelyRejected, local_key)
                    }
                    SubmitObservation::OutcomeUnknown { .. } => {
                        (ActionOutcome::SentUnknown, local_key)
                    }
                };
                Ok(vec![InputEvent::Control {
                    event_id: self.event_id(tag, counter),
                    strategy,
                    command: ControlCommand::ActionResult {
                        action_key: action_key.clone(),
                        outcome,
                        order_key,
                    },
                }])
            }
            ExternalAction::QueryOrder { action_key, key } => {
                let observation = self.resolve(adapter.query_order(key))?;
                Ok(vec![match observation {
                    QueryObservation::Found(snapshot) => InputEvent::Observation {
                        event_id: self.event_id(tag, counter),
                        strategy,
                        observation: Observation::Order(StatusObservation {
                            key: snapshot.key,
                            status: snapshot.status,
                            cumulative_qty: Some(snapshot.filled_qty),
                            action_key: action_key.clone(),
                        }),
                    },
                    QueryObservation::NotFound => InputEvent::Control {
                        event_id: self.event_id(tag, counter),
                        strategy,
                        command: ControlCommand::ActionResult {
                            action_key: action_key.clone(),
                            outcome: ActionOutcome::StillNotFound,
                            order_key: key.clone(),
                        },
                    },
                }])
            }
            ExternalAction::CancelOrder { action_key, key } => {
                let observation = self.resolve(adapter.cancel_order(key))?;
                Ok(vec![match observation {
                    CancelObservation::Canceled {
                        key,
                        final_filled_qty,
                    } => InputEvent::Observation {
                        event_id: self.event_id(tag, counter),
                        strategy,
                        observation: Observation::CancelOutcome {
                            order_key: key,
                            grid_id: action_key.grid_id.clone(),
                            round_id: action_key.round_id.clone(),
                            terminal: true,
                            final_filled_qty,
                            // 费用未核实时如实标记未完成，仍在恢复集合。
                            fees_complete: false,
                        },
                    },
                    CancelObservation::NotFound => InputEvent::Control {
                        event_id: self.event_id(tag, counter),
                        strategy,
                        command: ControlCommand::ActionResult {
                            action_key: action_key.clone(),
                            outcome: ActionOutcome::StillNotFound,
                            order_key: key.clone(),
                        },
                    },
                    CancelObservation::OutcomeUnknown => InputEvent::Control {
                        event_id: self.event_id(tag, counter),
                        strategy,
                        command: ControlCommand::ActionResult {
                            action_key: action_key.clone(),
                            outcome: ActionOutcome::SentUnknown,
                            order_key: key.clone(),
                        },
                    },
                }])
            }
            ExternalAction::QueryFillDetails { fill, .. } => {
                let query = OrderFillQuery {
                    key: OrderKey::new(
                        fill.account.clone(),
                        fill.instrument.clone(),
                        fill.client_order_id.clone(),
                        None,
                    ),
                    cursor: None,
                };
                let page: FillPage = self.resolve(adapter.order_fills(&query))?;
                if !page.complete {
                    return Err(RuntimeError::Adapter(
                        "fill page incomplete; cannot settle fees".to_owned(),
                    ));
                }
                let mut events = Vec::with_capacity(page.fills.len());
                for record in page.fills {
                    let fee = match record.fee {
                        Some(actual) if actual.recovered && actual.asset == FeeAsset::Quote => {
                            QuoteAmount::new(actual.amount).map_err(|e| {
                                RuntimeError::Adapter(format!("invalid quote fee: {e:?}"))
                            })?
                        }
                        _ => {
                            return Err(RuntimeError::Adapter(
                                "fill fee not recovered in quote asset".to_owned(),
                            ));
                        }
                    };
                    events.push(InputEvent::Observation {
                        event_id: self.event_id(tag, counter),
                        strategy: strategy.clone(),
                        observation: Observation::Fill(FillObservation {
                            fill_key: record.fill_key,
                            qty: record.qty,
                            quote: record.quote,
                            fee,
                        }),
                    });
                }
                Ok(events)
            }
            ExternalAction::RefreshBalance { .. } => {
                let balances = self.resolve(adapter.balances())?;
                if balances.is_empty() {
                    return Err(RuntimeError::Adapter("empty balance snapshot".to_owned()));
                }
                Ok(vec![InputEvent::Environment {
                    event_id: self.event_id(tag, counter),
                    strategy,
                    change: EnvironmentChange::Balance,
                }])
            }
        }
    }
}
