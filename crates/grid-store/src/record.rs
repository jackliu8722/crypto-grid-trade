//! 账本记录：6 个锁定字段、校验和与单行 JSON 编解码。

use serde::{Deserialize, Serialize};

use crate::checksum::{push_field, sha256_hex};
use crate::error::StoreError;

/// 起始 schema 版本；未知版本拒绝写入 / 回放，不自动迁移或跳过。
pub const SCHEMA_VERSION: u32 = 1;

/// 一条已提交的批次记录。
///
/// `payload_json` 是被校验的原始 UTF-8 字符串，内含该批次的事件数组；
/// `batch_id` 与 `committed_at` 由调用方显式注入，不使用随机源或墙上时钟。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalRecord {
    pub schema_version: u32,
    pub seq: u64,
    pub batch_id: String,
    pub committed_at: u64,
    pub payload_json: String,
    pub checksum_sha256: String,
}

impl JournalRecord {
    /// 构造一条记录并按锁定字段顺序计算校验和。
    pub fn new(
        seq: u64,
        batch_id: impl Into<String>,
        committed_at: u64,
        payload_json: impl Into<String>,
    ) -> Self {
        let mut record = Self {
            schema_version: SCHEMA_VERSION,
            seq,
            batch_id: batch_id.into(),
            committed_at,
            payload_json: payload_json.into(),
            checksum_sha256: String::new(),
        };
        record.checksum_sha256 = record.compute_checksum();
        record
    }

    fn checksum_input(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        push_field(&mut buf, self.schema_version.to_string().as_bytes());
        push_field(&mut buf, self.seq.to_string().as_bytes());
        push_field(&mut buf, self.batch_id.as_bytes());
        push_field(&mut buf, self.committed_at.to_string().as_bytes());
        push_field(&mut buf, self.payload_json.as_bytes());
        buf
    }

    fn compute_checksum(&self) -> String {
        sha256_hex(&self.checksum_input())
    }

    /// 校验 schema 版本与校验和；失败时给出结构化错误。
    pub fn verify(&self) -> Result<(), StoreError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(StoreError::UnknownSchemaVersion {
                version: self.schema_version,
            });
        }
        if self.compute_checksum() == self.checksum_sha256 {
            Ok(())
        } else {
            Err(StoreError::ChecksumMismatch { seq: self.seq })
        }
    }
}

/// 编码为单行 JSON（不含换行）；换行由日志写入端追加。
pub fn encode_line(record: &JournalRecord) -> Result<String, StoreError> {
    serde_json::to_string(record)
        .map_err(|e| StoreError::InvalidRecord(format!("serialize record: {e}")))
}

/// 解析一条完整日志行并校验版本与校验和。
pub fn decode_line(line: &str) -> Result<JournalRecord, StoreError> {
    let record: JournalRecord = serde_json::from_str(line)
        .map_err(|e| StoreError::InvalidRecord(format!("parse record: {e}")))?;
    record.verify()?;
    Ok(record)
}
