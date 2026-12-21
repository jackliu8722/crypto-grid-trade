//! 存储层结构化错误：区分 IO、缺失、损坏、版本不兼容、锁竞争与权限保护。

use std::fmt;

/// 状态持久化与读取失败的分类，供调用方决定拒绝、阻断或重开核实。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// 文件 IO 失败（带操作上下文）。
    Io(String),
    /// 账户状态缺失，不自动初始化。
    MissingState,
    /// 状态版本之外的结构或负载损坏。
    StateCorrupt(String),
    StateIdentityMismatch,
    IncompatibleStateDirectory,
    /// IO 提交失败后须重新打开并核实磁盘实际状态。
    StateReopenRequired,
    /// 未知 schema 版本，拒绝写入或读取，不自动迁移或跳过。
    UnknownSchemaVersion {
        version: u32,
    },
    /// 独占文件锁已被其它进程/句柄持有。
    LockHeld(String),
    /// 目录标识非法（字符、长度或路径穿越）。
    InvalidIdentifier(String),
    /// 状态文件/目录权限不符合私有约束（目录 0700、文件 0600）。
    Permission(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingState => write!(f, "account state is missing"),
            Self::StateCorrupt(s) => write!(f, "account state corrupt: {s}"),
            Self::StateIdentityMismatch => write!(f, "account state identity mismatch"),
            Self::IncompatibleStateDirectory => {
                write!(f, "account directory is nonempty or incompatible")
            }
            Self::StateReopenRequired => {
                write!(f, "state save failed; reopen and verify before proceeding")
            }
            Self::Io(s) => write!(f, "store io error: {s}"),
            Self::UnknownSchemaVersion { version } => {
                write!(f, "unknown schema version {version}")
            }
            Self::LockHeld(s) => write!(f, "lock held: {s}"),
            Self::InvalidIdentifier(s) => write!(f, "invalid identifier: {s}"),
            Self::Permission(s) => write!(f, "permission violation: {s}"),
        }
    }
}

impl std::error::Error for StoreError {}
