//! 账户事实账本：独占锁、恢复、追加提交与快照切换。
//!
//! 一账户一本事实账（契约 C1）：数据根独占锁 + 账户锁，日志分段追加，
//! 快照与日志共同构成恢复链。本层不解释 `state_json` 内容。

use std::path::PathBuf;

use crate::error::StoreError;
use crate::journal::{JournalReplay, JournalWriter, read_journal};
use crate::layout::{DataLayout, FileLock};
use crate::record::JournalRecord;
use crate::segments::{list_segments, quarantine_tail, rotate};
use crate::snapshot::{Snapshot, read_snapshot, write_snapshot};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerConfig {
    pub data_dir: PathBuf,
    pub exchange: String,
    pub account: String,
    pub market: String,
}

/// 恢复结果：快照、快照之后的有效记录、已隔离的残段与最后序号。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recovered {
    pub snapshot: Option<Snapshot>,
    pub records: Vec<JournalRecord>,
    pub quarantined: Vec<PathBuf>,
    pub last_seq: Option<u64>,
}

pub struct Ledger {
    layout: DataLayout,
    _runtime_lock: FileLock,
    _account_lock: FileLock,
    writer: JournalWriter,
    last_seq: Option<u64>,
    commits_since_snapshot: u64,
}

impl Ledger {
    /// 创建目录、取得两级独占锁、校验并回放账本，返回账本与恢复事实。
    pub fn open(config: LedgerConfig) -> Result<(Self, Recovered), StoreError> {
        let layout = DataLayout::new(
            config.data_dir,
            &config.exchange,
            &config.account,
            &config.market,
        )?;
        layout.create_dirs()?;
        let runtime_lock = FileLock::acquire(&layout.runtime_lock_path)?;
        let account_lock = FileLock::acquire(&layout.account_lock_path)?;

        let recovered = recover(&layout)?;
        let last_seq = recovered.last_seq;
        let next = last_seq
            .map(|s| s.checked_add(1).ok_or(StoreError::SequenceOverflow))
            .transpose()?
            .unwrap_or(1);

        let segments = list_segments(&layout.journal_dir)?;
        let active = match segments.last() {
            Some((_, path)) => path.clone(),
            None => rotate(&layout.journal_dir, last_seq.unwrap_or(0))?,
        };
        let writer = JournalWriter::open(&active, next)?;

        Ok((
            Self {
                layout,
                _runtime_lock: runtime_lock,
                _account_lock: account_lock,
                writer,
                last_seq,
                commits_since_snapshot: 0,
            },
            recovered,
        ))
    }

    /// 追加一批次：`sync_all` 成功后应答序号（契约 A2 / 需求 §8.2）。
    pub fn append(
        &mut self,
        batch_id: &str,
        committed_at: u64,
        payload_json: &str,
    ) -> Result<u64, StoreError> {
        let seq = self.writer.append(batch_id, committed_at, payload_json)?;
        self.last_seq = Some(seq);
        self.commits_since_snapshot = self
            .commits_since_snapshot
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?;
        Ok(seq)
    }

    /// 写入当前快照后轮换到 `last_seq + 1` 命名的日志段，再恢复提交（技术设计 §8.2）。
    /// 完成新快照持久化前不删除旧日志；阶段 2 不清理任何历史段（契约 B5）。
    pub fn take_snapshot(&mut self, state_json: &str) -> Result<(), StoreError> {
        let last = self.last_seq.unwrap_or(0);
        let snapshot = Snapshot::new(last, state_json);
        write_snapshot(&self.layout.account_dir, &snapshot)?;
        let new_path = rotate(&self.layout.journal_dir, last)?;
        let next = last.checked_add(1).ok_or(StoreError::SequenceOverflow)?;
        self.writer = JournalWriter::open(&new_path, next)?;
        self.commits_since_snapshot = 0;
        Ok(())
    }

    pub fn commits_since_snapshot(&self) -> u64 {
        self.commits_since_snapshot
    }

    pub fn last_seq(&self) -> Option<u64> {
        self.last_seq
    }

    pub fn layout(&self) -> &DataLayout {
        &self.layout
    }
}

/// 读取当前/上一有效快照，回放 `last_seq` 之后的完整有效记录。
/// 末段无换行尾部复制到 `quarantine/` 后移除；完整行校验失败、序号断裂、
/// 中段损坏或非末段残段一律进入错误保护，不静默跳过。
pub fn recover(layout: &DataLayout) -> Result<Recovered, StoreError> {
    let snapshot = match read_snapshot(&layout.account_dir) {
        Ok(s) => Some(s),
        Err(StoreError::MissingSnapshot) => None,
        Err(e) => return Err(e),
    };
    let since = snapshot.as_ref().map(|s| s.last_seq);
    let segments = list_segments(&layout.journal_dir)?;
    let last_index = segments.len().saturating_sub(1);
    let mut expected = since
        .map(|s| s.checked_add(1).ok_or(StoreError::SequenceOverflow))
        .transpose()?;
    let mut records = Vec::new();
    let mut quarantined = Vec::new();

    for (index, (_first, path)) in segments.iter().enumerate() {
        let mut replay: JournalReplay = read_journal(path)?;
        if !replay.trailing_bytes.is_empty() {
            if index != last_index {
                return Err(StoreError::InvalidRecord(format!(
                    "incomplete trailing line in non-last segment {}",
                    path.display()
                )));
            }
            let dest = quarantine_tail(path, &layout.quarantine_dir, &replay.trailing_bytes)?;
            quarantined.push(dest);
        }
        for record in replay.records.drain(..) {
            if since.is_some_and(|s| record.seq <= s) {
                continue;
            }
            if let Some(exp) = expected
                && record.seq != exp
            {
                return Err(StoreError::SequenceGap {
                    expected: exp,
                    found: record.seq,
                });
            }
            expected = Some(
                record
                    .seq
                    .checked_add(1)
                    .ok_or(StoreError::SequenceOverflow)?,
            );
            records.push(record);
        }
    }

    let last_seq = records.last().map(|r| r.seq).or(since);
    Ok(Recovered {
        snapshot,
        records,
        quarantined,
        last_seq,
    })
}
