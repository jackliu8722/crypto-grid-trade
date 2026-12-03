//! 第二阶段 `grid-runtime`：新版轮询/持久化执行入口与兼容保留的旧运行时。
//!
//! 新版 `poller` 完成 REST 查询后返回候选计划，`executor::PollingRuntime`
//! 原子保存整轮意图后逐笔执行并保存回执；网络由显式注入的 Adapter 提供。
//! 以下协调器与任务执行描述仅适用于旧入口，待阶段 3 切换清理。
//!
//! 状态决策入口是单账户串行、纯内存、确定性的；时间由显式注入，
//! 不读取墙上时钟、不连接真实账户。真实网络与磁盘写入由 `TaskRunner`（Task 4）
//! 作为独立工作任务执行，结果重新进入协调器。

pub mod clock;
pub mod coordinator;
pub mod error;
pub mod executor;
pub mod persist;
pub mod poller;
pub mod recovery;
pub mod tasks;

pub use clock::Clock;
pub use coordinator::{
    CommitFault, CommitReceipt, Coordinator, DispatchOutcome, QueuedAction, RecoveryReport,
    RuntimeConfig,
};
pub use error::RuntimeError;
pub use persist::{PersistedBatch, PersistedEvent, recover_state, unresolved_actions};
pub use recovery::{RecoveryOutcome, recover_known_orders, recovery_queries_from_state};
pub use tasks::{RunOutcome, TaskFailure, TaskRunner};
