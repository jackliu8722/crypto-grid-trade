//! 周期快照：临时文件刷盘 → 当前移到上一快照 → 临时移到当前，每次变更同步父目录。

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::checksum::{push_field, sha256_hex};
use crate::error::StoreError;
use crate::record::SCHEMA_VERSION;

pub const SNAPSHOT_FILE: &str = "snapshot.json";
pub const SNAPSHOT_PREVIOUS_FILE: &str = "snapshot.previous.json";
pub const SNAPSHOT_TMP_FILE: &str = "snapshot.json.tmp";

/// 一份已提交快照。`state_json` 是不透明负载，承载账户身份、完整已提交状态、
/// 全部去重信息与按 `StrategyId + RunId` 分区的内容（契约 B.2）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema_version: u32,
    pub last_seq: u64,
    pub state_json: String,
    pub checksum_sha256: String,
}

impl Snapshot {
    /// 构造快照并计算校验和。
    pub fn new(last_seq: u64, state_json: impl Into<String>) -> Self {
        let mut snapshot = Self {
            schema_version: SCHEMA_VERSION,
            last_seq,
            state_json: state_json.into(),
            checksum_sha256: String::new(),
        };
        snapshot.checksum_sha256 = snapshot.compute_checksum();
        snapshot
    }

    fn checksum_input(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        push_field(&mut buf, self.schema_version.to_string().as_bytes());
        push_field(&mut buf, self.last_seq.to_string().as_bytes());
        push_field(&mut buf, self.state_json.as_bytes());
        buf
    }

    fn compute_checksum(&self) -> String {
        sha256_hex(&self.checksum_input())
    }

    /// 校验版本与校验和。
    pub fn verify(&self) -> Result<(), StoreError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(StoreError::UnknownSchemaVersion {
                version: self.schema_version,
            });
        }
        if self.compute_checksum() == self.checksum_sha256 {
            Ok(())
        } else {
            Err(StoreError::SnapshotCorrupt("checksum mismatch".to_owned()))
        }
    }
}

/// 原子写入快照：临时文件刷盘 → 有效当前移到上一快照 → 临时移到当前；
/// 每次目录变更同步父目录。任意步骤失败都不删除上一有效恢复链。
pub fn write_snapshot(dir: &Path, snapshot: &Snapshot) -> Result<(), StoreError> {
    fs::create_dir_all(dir).map_err(|e| StoreError::Io(format!("create snapshot dir: {e}")))?;
    let current = dir.join(SNAPSHOT_FILE);
    let previous = dir.join(SNAPSHOT_PREVIOUS_FILE);
    let tmp = dir.join(SNAPSHOT_TMP_FILE);

    let body = serde_json::to_string(snapshot)
        .map_err(|e| StoreError::SnapshotCorrupt(format!("serialize snapshot: {e}")))?;
    {
        let mut file =
            File::create(&tmp).map_err(|e| StoreError::Io(format!("create snapshot tmp: {e}")))?;
        file.write_all(body.as_bytes())
            .map_err(|e| StoreError::Io(format!("write snapshot tmp: {e}")))?;
        file.sync_all()
            .map_err(|e| StoreError::Io(format!("sync snapshot tmp: {e}")))?;
    }

    if current.exists() {
        fs::rename(&current, &previous)
            .map_err(|e| StoreError::Io(format!("demote current snapshot: {e}")))?;
        sync_dir(dir)?;
    }
    fs::rename(&tmp, &current).map_err(|e| StoreError::Io(format!("promote snapshot tmp: {e}")))?;
    sync_dir(dir)?;
    Ok(())
}

/// 读取当前快照；无当前文件时回退上一有效快照；两者皆无返回 `MissingSnapshot`，
/// 不把文件缺失当作空账户。损坏的当前文件按错误保护，不静默跳过。
pub fn read_snapshot(dir: &Path) -> Result<Snapshot, StoreError> {
    let current = dir.join(SNAPSHOT_FILE);
    if current.exists() {
        return read_snapshot_file(&current);
    }
    let previous = dir.join(SNAPSHOT_PREVIOUS_FILE);
    if previous.exists() {
        return read_snapshot_file(&previous);
    }
    Err(StoreError::MissingSnapshot)
}

fn read_snapshot_file(path: &Path) -> Result<Snapshot, StoreError> {
    let bytes = fs::read(path).map_err(|e| StoreError::Io(format!("read snapshot: {e}")))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| StoreError::SnapshotCorrupt(format!("non-UTF-8 snapshot: {e}")))?;
    let snapshot: Snapshot = serde_json::from_str(text)
        .map_err(|e| StoreError::SnapshotCorrupt(format!("parse snapshot: {e}")))?;
    snapshot.verify()?;
    Ok(snapshot)
}

pub(crate) fn sync_dir(dir: &Path) -> Result<(), StoreError> {
    File::open(dir)
        .map_err(|e| StoreError::Io(format!("open snapshot dir: {e}")))?
        .sync_all()
        .map_err(|e| StoreError::Io(format!("sync snapshot dir: {e}")))
}
