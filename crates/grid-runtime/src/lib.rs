//! 第二阶段 `grid-runtime`：每账户串行协调器与生产提交闸门。
//!
//! 状态决策入口是单账户串行、纯内存、确定性的；时间由显式注入，
//! 不读取墙上时钟、不连接真实账户。真实网络与磁盘写入由 `TaskRunner`（Task 4）
//! 作为独立工作任务执行，结果重新进入协调器。

pub mod clock;
pub mod coordinator;
pub mod error;
pub mod persist;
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
