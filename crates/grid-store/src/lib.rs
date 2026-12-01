//! 第二阶段 `grid-store`：追加事件日志、原子快照、SHA-256 校验和与恢复回放。
//!
//! 本 crate 只负责文件持久化格式与完整性，不实现交易策略、不接入账户、
//! 不读取墙上时钟；`batch_id`、`committed_at` 与状态负载均由调用方显式注入。

mod checksum;
pub mod error;
pub mod journal;
pub mod record;
pub mod snapshot;

pub use error::StoreError;
pub use journal::{JournalReplay, JournalWriter, read_journal};
pub use record::{JournalRecord, SCHEMA_VERSION, decode_line, encode_line};
pub use snapshot::{
    SNAPSHOT_FILE, SNAPSHOT_PREVIOUS_FILE, SNAPSHOT_TMP_FILE, Snapshot, read_snapshot,
    write_snapshot,
};
