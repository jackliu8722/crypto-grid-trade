//! `grid-store`：新版单账户 JSON 原子状态文件，以及迁移期间暂留的旧事件账本。
//!
//! 本 crate 只负责文件持久化格式与完整性，不实现交易策略、不接入账户、
//! 不读取墙上时钟；身份、时间与状态负载均由调用方显式注入。

mod checksum;
pub mod error;
pub mod journal;
pub mod layout;
pub mod ledger;
pub mod record;
pub mod segments;
pub mod snapshot;

pub use error::StoreError;
pub use journal::{JournalReplay, JournalWriter, read_journal};
pub use layout::{DataLayout, FileLock, validate_id};
pub use ledger::{Ledger, LedgerConfig, Recovered, recover};
pub use record::{JournalRecord, SCHEMA_VERSION, decode_line, encode_line};
pub use segments::{list_segments, quarantine_tail, rotate, segment_name};
pub use snapshot::{
    SNAPSHOT_FILE, SNAPSHOT_PREVIOUS_FILE, SNAPSHOT_TMP_FILE, Snapshot, read_snapshot,
    write_snapshot,
};

pub mod state_file;
