//! 存储层结构化错误：区分 IO、损坏、校验、序号、版本与缺失快照。

use std::fmt;

/// 账本 / 快照读写失败的分类，供调用方决定拒绝、隔离或重试，不靠字符串匹配。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// 文件 IO 失败（带操作上下文）。
    Io(String),
    /// 新版账户状态缺失，不自动初始化。
    MissingState,
    /// 状态版本之外的结构或负载损坏。
    StateCorrupt(String),
    StateIdentityMismatch,
    IncompatibleStateDirectory,
    /// IO 提交失败后须重新打开并核实磁盘实际状态。
    StateReopenRequired,
    /// 一条完整日志行无法解析，或字段缺失 / 非 UTF-8。
    InvalidRecord(String),
    /// 日志行校验和与锁定字段不一致。
    ChecksumMismatch {
        seq: u64,
    },
    /// 日志序号不连续。
    SequenceGap {
        expected: u64,
        found: u64,
    },
    /// 序号自增溢出。
    SequenceOverflow,
    /// 未知 schema 版本，拒绝写入 / 回放，不自动迁移或跳过。
    UnknownSchemaVersion {
        version: u32,
    },
    /// 当前与上一快照都不存在；不得当作空账户。
    MissingSnapshot,
    /// 快照解析或校验失败。
    SnapshotCorrupt(String),
    /// 独占文件锁已被其它进程/句柄持有。
    LockHeld(String),
    /// 目录标识非法（字符、长度或路径穿越）。
    InvalidIdentifier(String),
    /// 日志段文件名或长度不符合布局约定。
    InvalidSegment(String),
    /// 恢复链缺少开头历史，或段名首序号与内容不一致。
    MissingHistory(String),
    /// 状态文件/目录权限不符合契约 C3（目录 0700、文件 0600）。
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
            Self::InvalidRecord(s) => write!(f, "invalid record: {s}"),
            Self::ChecksumMismatch { seq } => write!(f, "checksum mismatch at seq {seq}"),
            Self::SequenceGap { expected, found } => {
                write!(f, "sequence gap: expected {expected}, found {found}")
            }
            Self::SequenceOverflow => write!(f, "sequence number overflow"),
            Self::UnknownSchemaVersion { version } => {
                write!(f, "unknown schema version {version}")
            }
            Self::MissingSnapshot => write!(f, "no current or previous snapshot available"),
            Self::SnapshotCorrupt(s) => write!(f, "snapshot corrupt: {s}"),
            Self::LockHeld(s) => write!(f, "lock held: {s}"),
            Self::InvalidIdentifier(s) => write!(f, "invalid identifier: {s}"),
            Self::InvalidSegment(s) => write!(f, "invalid segment: {s}"),
            Self::MissingHistory(s) => write!(f, "missing ledger history: {s}"),
            Self::Permission(s) => write!(f, "permission violation: {s}"),
        }
    }
}

impl std::error::Error for StoreError {}
