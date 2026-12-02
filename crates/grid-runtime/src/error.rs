//! 运行时结构化错误：区分存储、领域、配置、持久化映射与屏障。

use std::fmt;

use grid_core::model::CoreError;
use grid_core::model::state::WaitReason;
use grid_store::StoreError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeError {
    /// 文件账本读写失败。
    Store(StoreError),
    /// 纯领域状态转换拒绝。
    Core(CoreError),
    /// 运行时参数非法或缺失（资金上限等）。
    Config(String),
    /// 持久化事件映射 / 序列化失败。
    Persist(String),
    /// 有界队列已满。
    QueueFull { capacity: usize },
    /// 提交闸门失败：候选状态被丢弃、动作被禁止发送。
    CommitFailed(String),
    /// 账户级账本屏障置位，禁止发送动作。
    JournalBarrier,
    /// 发送前权限 / 代次 / 有效期 / 资金检查未通过。
    Blocked(WaitReason),
    /// 恢复状态与领域不变量不一致。
    Recovery(String),
    /// 模拟 Adapter 未就绪或结果不可用。
    Adapter(String),
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Core(e) => write!(f, "core error: {e}"),
            Self::Config(s) => write!(f, "invalid runtime config: {s}"),
            Self::Persist(s) => write!(f, "persist error: {s}"),
            Self::QueueFull { capacity } => write!(f, "bounded queue full (capacity {capacity})"),
            Self::CommitFailed(s) => write!(f, "commit gate failed: {s}"),
            Self::JournalBarrier => write!(f, "account journal barrier is set"),
            Self::Blocked(r) => write!(f, "pre-send check blocked: {r:?}"),
            Self::Recovery(s) => write!(f, "recovery error: {s}"),
            Self::Adapter(s) => write!(f, "adapter error: {s}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

impl From<StoreError> for RuntimeError {
    fn from(value: StoreError) -> Self {
        Self::Store(value)
    }
}

impl From<CoreError> for RuntimeError {
    fn from(value: CoreError) -> Self {
        Self::Core(value)
    }
}
