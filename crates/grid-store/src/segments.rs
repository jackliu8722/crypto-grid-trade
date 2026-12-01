//! 日志段：命名、列举、轮换与尾部隔离（契约 B.2 / 技术设计 §8.2）。

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::error::StoreError;
use crate::snapshot::sync_dir;

const PREFIX: &str = "events-";
const SUFFIX: &str = ".jsonl";

/// 段名以段内首个序号命名，20 位零填充，便于按字典序即序号排序。
pub fn segment_name(first_seq: u64) -> String {
    format!("{PREFIX}{first_seq:020}{SUFFIX}")
}

fn parse_name(name: &str) -> Option<u64> {
    let stem = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    if stem.len() != 20 || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stem.parse().ok()
}

/// 按序号升序列举日志段；`journal/` 内出现无法解析的 `.jsonl` 视为布局错误，不静默跳过。
pub fn list_segments(journal_dir: &Path) -> Result<Vec<(u64, PathBuf)>, StoreError> {
    let mut found = Vec::new();
    let entries =
        fs::read_dir(journal_dir).map_err(|e| StoreError::Io(format!("read journal dir: {e}")))?;
    for entry in entries {
        let entry = entry.map_err(|e| StoreError::Io(format!("read journal dir entry: {e}")))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.ends_with(SUFFIX) {
            continue;
        }
        let first = parse_name(&name).ok_or_else(|| {
            StoreError::InvalidSegment(format!("unexpected journal file name: {name}"))
        })?;
        found.push((first, entry.path()));
    }
    found.sort_by_key(|(first, _)| *first);
    Ok(found)
}

/// 快照切换后新建以 `last_seq + 1` 命名的段并同步目录，再恢复提交。
pub fn rotate(journal_dir: &Path, last_seq: u64) -> Result<PathBuf, StoreError> {
    let next = last_seq
        .checked_add(1)
        .ok_or(StoreError::SequenceOverflow)?;
    let path = journal_dir.join(segment_name(next));
    let file =
        File::create(&path).map_err(|e| StoreError::Io(format!("create journal segment: {e}")))?;
    file.sync_all()
        .map_err(|e| StoreError::Io(format!("sync journal segment: {e}")))?;
    sync_dir(journal_dir)?;
    Ok(path)
}

/// 把末段无换行的未提交尾部复制到 `quarantine/` 后从段中移除；返回隔离文件路径。
pub fn quarantine_tail(
    segment: &Path,
    quarantine_dir: &Path,
    trailing: &[u8],
) -> Result<PathBuf, StoreError> {
    fs::create_dir_all(quarantine_dir)
        .map_err(|e| StoreError::Io(format!("create quarantine dir: {e}")))?;
    let name = segment
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| StoreError::InvalidSegment("segment has no valid file name".to_owned()))?;
    let dest = quarantine_dir.join(format!("{name}.tail"));
    fs::write(&dest, trailing)
        .map_err(|e| StoreError::Io(format!("write quarantine copy: {e}")))?;
    File::open(&dest)
        .map_err(|e| StoreError::Io(format!("open quarantine copy: {e}")))?
        .sync_all()
        .map_err(|e| StoreError::Io(format!("sync quarantine copy: {e}")))?;

    let file = OpenOptions::new()
        .write(true)
        .open(segment)
        .map_err(|e| StoreError::Io(format!("open segment for truncation: {e}")))?;
    let full_len = file
        .metadata()
        .map_err(|e| StoreError::Io(format!("stat segment: {e}")))?
        .len();
    let keep = full_len.checked_sub(trailing.len() as u64).ok_or_else(|| {
        StoreError::InvalidSegment("trailing bytes exceed segment length".to_owned())
    })?;
    file.set_len(keep)
        .map_err(|e| StoreError::Io(format!("truncate segment tail: {e}")))?;
    file.sync_all()
        .map_err(|e| StoreError::Io(format!("sync truncated segment: {e}")))?;
    sync_dir(quarantine_dir)?;
    Ok(dest)
}
