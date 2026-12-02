//! 追加事件日志：完整行 + 换行 + `sync_all` 成功后应答；恢复时严格回放。

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use crate::error::StoreError;
use crate::layout::{enforce_private, private_options};
use crate::record::{JournalRecord, decode_line, encode_line};

/// 一个日志文件的写入端；序号由写入端严格递增维护。
pub struct JournalWriter {
    file: File,
    next_seq: u64,
}

/// 日志回放结果：完整有效记录与末尾未以换行结束的崩溃残段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalReplay {
    pub records: Vec<JournalRecord>,
    /// 末段残字节，供调用方隔离到 `quarantine/` 后再移除（阶段 2 Task 2）。
    pub trailing_bytes: Vec<u8>,
}

impl JournalWriter {
    /// 打开（或创建）日志段。`start_seq` 为空文件时首个序号。
    ///
    /// 已存在内容时先回放校验：若存在未隔离的残段或未通过校验的完整行，
    /// 拒绝续写，避免在损坏的日志上追加。
    pub fn open(path: &Path, start_seq: u64) -> Result<Self, StoreError> {
        // 与其余状态文件一致：新建即 0600，已存在文件也校正为 0600（契约 C3）。
        let file = private_options(true, false)
            .open(path)
            .map_err(|e| StoreError::Io(format!("open journal: {e}")))?;
        enforce_private(&file, path)?;
        let replay = read_journal(path)?;
        if !replay.trailing_bytes.is_empty() {
            return Err(StoreError::InvalidRecord(
                "journal has incomplete trailing line; quarantine it before reopening".to_owned(),
            ));
        }
        let next_seq = match replay.records.last() {
            Some(last) => last
                .seq
                .checked_add(1)
                .ok_or(StoreError::SequenceOverflow)?,
            None => start_seq,
        };
        Ok(Self { file, next_seq })
    }

    /// 追加一个批次：编码完整行 + 换行 → `write_all` → `sync_all`，成功后返回序号（应答）。
    pub fn append(
        &mut self,
        batch_id: &str,
        committed_at: u64,
        payload_json: &str,
    ) -> Result<u64, StoreError> {
        let seq = self.next_seq;
        let record = JournalRecord::new(seq, batch_id, committed_at, payload_json);
        let mut line = encode_line(&record)?;
        line.push('\n');
        self.file
            .write_all(line.as_bytes())
            .map_err(|e| StoreError::Io(format!("write journal line: {e}")))?;
        self.file
            .sync_all()
            .map_err(|e| StoreError::Io(format!("sync journal: {e}")))?;
        self.next_seq = seq.checked_add(1).ok_or(StoreError::SequenceOverflow)?;
        Ok(seq)
    }

    /// 当前下一个序号（测试与恢复定位用）。
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }
}

/// 回放一个日志文件：完整有效行按序返回；末尾无换行的残段交给调用方隔离。
pub fn read_journal(path: &Path) -> Result<JournalReplay, StoreError> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| StoreError::Io(format!("open journal for replay: {e}")))?
        .read_to_end(&mut bytes)
        .map_err(|e| StoreError::Io(format!("read journal: {e}")))?;

    let mut records = Vec::new();
    let mut trailing_bytes = Vec::new();
    let mut line_start = 0usize;
    let mut expected_seq: Option<u64> = None;

    for (index, &byte) in bytes.iter().enumerate() {
        if byte != b'\n' {
            continue;
        }
        records.push(parse_line(&bytes[line_start..index], &mut expected_seq)?);
        line_start = index + 1;
    }
    if line_start < bytes.len() {
        trailing_bytes.extend_from_slice(&bytes[line_start..]);
    }

    Ok(JournalReplay {
        records,
        trailing_bytes,
    })
}

fn parse_line(line: &[u8], expected_seq: &mut Option<u64>) -> Result<JournalRecord, StoreError> {
    let text = std::str::from_utf8(line)
        .map_err(|e| StoreError::InvalidRecord(format!("non-UTF-8 line: {e}")))?;
    let record = decode_line(text)?;
    if let Some(expected) = *expected_seq
        && record.seq != expected
    {
        return Err(StoreError::SequenceGap {
            expected,
            found: record.seq,
        });
    }
    *expected_seq = Some(
        record
            .seq
            .checked_add(1)
            .ok_or(StoreError::SequenceOverflow)?,
    );
    Ok(record)
}
