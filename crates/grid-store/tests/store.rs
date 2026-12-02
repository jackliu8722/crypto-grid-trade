//! `grid-store` 行为测试：日志行完整性、序号、校验和、快照原子替换与崩溃回退。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use grid_store::{
    JournalRecord, JournalWriter, SCHEMA_VERSION, SNAPSHOT_FILE, SNAPSHOT_PREVIOUS_FILE,
    SNAPSHOT_TMP_FILE, Snapshot, StoreError, decode_line, encode_line, read_journal, read_snapshot,
    write_snapshot,
};

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("grid-store-{tag}-{pid}-{n}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn payload(tag: &str) -> String {
    format!(r#"{{"events":[{{"kind":"{tag}"}}]}}"#)
}

// ---------- 日志 ----------

#[test]
fn append_acks_after_sync_and_replays_in_order() {
    let dir = TestDir::new("append");
    let path = dir.path().join("events.jsonl");
    let mut writer = JournalWriter::open(&path, 1).unwrap();
    assert_eq!(writer.append("b-1", 100, &payload("a")).unwrap(), 1);
    assert_eq!(writer.append("b-2", 200, &payload("b")).unwrap(), 2);
    assert_eq!(writer.append("b-3", 300, &payload("c")).unwrap(), 3);

    let replay = read_journal(&path).unwrap();
    assert!(replay.trailing_bytes.is_empty());
    let seqs: Vec<u64> = replay.records.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3]);
    assert_eq!(replay.records[0].batch_id, "b-1");
    assert_eq!(replay.records[2].payload_json, payload("c"));
    for r in &replay.records {
        r.verify().unwrap();
    }
}

#[test]
fn reopen_resumes_after_last_sequence() {
    let dir = TestDir::new("resume");
    let path = dir.path().join("events.jsonl");
    {
        let mut writer = JournalWriter::open(&path, 10).unwrap();
        writer.append("b-10", 1, &payload("a")).unwrap();
        writer.append("b-11", 2, &payload("b")).unwrap();
    }
    let mut writer = JournalWriter::open(&path, 10).unwrap();
    assert_eq!(writer.next_seq(), 12);
    assert_eq!(writer.append("b-12", 3, &payload("c")).unwrap(), 12);
    assert_eq!(read_journal(&path).unwrap().records.len(), 3);
}

#[test]
fn every_committed_line_is_newline_terminated() {
    let dir = TestDir::new("newline");
    let path = dir.path().join("events.jsonl");
    let mut writer = JournalWriter::open(&path, 1).unwrap();
    writer.append("b-1", 1, &payload("a")).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert!(bytes.ends_with(b"\n"));
    let text = std::str::from_utf8(&bytes[..bytes.len() - 1]).unwrap();
    decode_line(text).unwrap();
}

#[test]
fn reordered_record_keys_still_verify() {
    // 契约 A.2：校验和按字段值顺序计算，重新序列化改变键顺序不应使记录失效。
    let record = JournalRecord::new(7, "b-7", 700, payload("a"));
    let line = encode_line(&record).unwrap();
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    let reordered = serde_json::to_string(&value).unwrap();

    let dir = TestDir::new("reorder");
    let path = dir.path().join("events.jsonl");
    fs::write(&path, format!("{reordered}\n")).unwrap();
    let replay = read_journal(&path).unwrap();
    assert_eq!(replay.records.len(), 1);
    assert_eq!(replay.records[0], record);
}

#[test]
fn tampered_payload_is_rejected() {
    let record = JournalRecord::new(1, "b-1", 100, payload("original"));
    let mut value: serde_json::Value =
        serde_json::from_str(&encode_line(&record).unwrap()).unwrap();
    value["payload_json"] = serde_json::json!(r#"{"events":[{"kind":"tampered"}]}"#);
    let line = serde_json::to_string(&value).unwrap();

    let dir = TestDir::new("tamper");
    let path = dir.path().join("events.jsonl");
    fs::write(&path, format!("{line}\n")).unwrap();
    assert_eq!(
        read_journal(&path).unwrap_err(),
        StoreError::ChecksumMismatch { seq: 1 }
    );
}

#[test]
fn bad_checksum_is_rejected() {
    let mut record = JournalRecord::new(1, "b-1", 100, payload("a"));
    record.checksum_sha256 = "0".repeat(64);
    let line = encode_line(&record).unwrap();

    let dir = TestDir::new("badsum");
    let path = dir.path().join("events.jsonl");
    fs::write(&path, format!("{line}\n")).unwrap();
    assert_eq!(
        read_journal(&path).unwrap_err(),
        StoreError::ChecksumMismatch { seq: 1 }
    );
}

#[test]
fn sequence_gap_is_rejected_not_skipped() {
    let lines = [
        JournalRecord::new(1, "b-1", 1, payload("a")),
        JournalRecord::new(2, "b-2", 2, payload("b")),
        JournalRecord::new(4, "b-4", 4, payload("c")),
    ];
    let mut content = String::new();
    for r in &lines {
        content.push_str(&encode_line(r).unwrap());
        content.push('\n');
    }
    let dir = TestDir::new("gap");
    let path = dir.path().join("events.jsonl");
    fs::write(&path, content).unwrap();
    assert_eq!(
        read_journal(&path).unwrap_err(),
        StoreError::SequenceGap {
            expected: 3,
            found: 4
        }
    );
}

#[test]
fn unknown_schema_version_is_rejected() {
    let mut record = JournalRecord::new(1, "b-1", 1, payload("a"));
    record.schema_version = SCHEMA_VERSION + 1;
    let line = encode_line(&record).unwrap();
    let dir = TestDir::new("version");
    let path = dir.path().join("events.jsonl");
    fs::write(&path, format!("{line}\n")).unwrap();
    assert_eq!(
        read_journal(&path).unwrap_err(),
        StoreError::UnknownSchemaVersion { version: 2 }
    );
}

#[test]
fn mid_segment_corruption_is_rejected() {
    let line1 = encode_line(&JournalRecord::new(1, "b-1", 1, payload("a"))).unwrap();
    let mut line2 = encode_line(&JournalRecord::new(2, "b-2", 2, payload("b"))).unwrap();
    line2.pop(); // 破坏中间行的 JSON 结构，但该行仍以换行结束
    let line3 = encode_line(&JournalRecord::new(3, "b-3", 3, payload("c"))).unwrap();

    let dir = TestDir::new("mid");
    let path = dir.path().join("events.jsonl");
    fs::write(&path, format!("{line1}\n{line2}\n{line3}\n")).unwrap();
    assert!(matches!(
        read_journal(&path).unwrap_err(),
        StoreError::InvalidRecord(_)
    ));
}

#[test]
fn incomplete_trailing_line_is_surfaced_not_dropped() {
    let line = encode_line(&JournalRecord::new(1, "b-1", 1, payload("a"))).unwrap();
    let dir = TestDir::new("halftail");
    let path = dir.path().join("events.jsonl");
    fs::write(&path, format!("{line}\n{{\"partial\"")).unwrap();

    let replay = read_journal(&path).unwrap();
    assert_eq!(replay.records.len(), 1);
    assert!(!replay.trailing_bytes.is_empty());
}

#[test]
fn writer_refuses_to_reopen_with_unquarantined_tail() {
    let line = encode_line(&JournalRecord::new(1, "b-1", 1, payload("a"))).unwrap();
    let dir = TestDir::new("reopen-tail");
    let path = dir.path().join("events.jsonl");
    fs::write(&path, format!("{line}\n{{\"partial\"")).unwrap();
    assert!(matches!(
        JournalWriter::open(&path, 2),
        Err(StoreError::InvalidRecord(_))
    ));
}

// ---------- 快照 ----------

#[test]
fn snapshot_round_trip_and_previous_chain() {
    let dir = TestDir::new("snap-round");
    let s1 = Snapshot::new(10, r#"{"account":"a","strategies":{}}"#);
    write_snapshot(dir.path(), &s1).unwrap();
    let s2 = Snapshot::new(20, r#"{"account":"a","strategies":{"x":1}}"#);
    write_snapshot(dir.path(), &s2).unwrap();

    assert_eq!(read_snapshot(dir.path()).unwrap(), s2);
    let previous: Snapshot =
        serde_json::from_slice(&fs::read(dir.path().join(SNAPSHOT_PREVIOUS_FILE)).unwrap())
            .unwrap();
    assert_eq!(previous, s1);
}

#[test]
fn snapshot_checksum_tamper_is_rejected() {
    let dir = TestDir::new("snap-tamper");
    let s = Snapshot::new(5, r#"{"account":"a"}"#);
    write_snapshot(dir.path(), &s).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join(SNAPSHOT_FILE)).unwrap()).unwrap();
    value["state_json"] = serde_json::json!(r#"{"account":"tampered"}"#);
    fs::write(
        dir.path().join(SNAPSHOT_FILE),
        serde_json::to_string(&value).unwrap(),
    )
    .unwrap();
    assert_eq!(
        read_snapshot(dir.path()).unwrap_err(),
        StoreError::SnapshotCorrupt("checksum mismatch".to_owned())
    );
}

#[test]
fn missing_snapshots_are_not_an_empty_account() {
    let dir = TestDir::new("snap-missing");
    assert_eq!(
        read_snapshot(dir.path()).unwrap_err(),
        StoreError::MissingSnapshot
    );
}

#[test]
fn atomic_replace_failure_preserves_old_recovery_chain() {
    // 契约 B.2 崩溃窗口：当前快照已移到上一快照、临时文件已刷盘但尚未提升为当前。
    // 构造该落盘状态，验证读取回退到上一有效快照、不返回 MissingSnapshot，且可继续提升。
    let dir = TestDir::new("snap-crash");
    let s1 = Snapshot::new(1, r#"{"account":"a","v":1}"#);
    let s2 = Snapshot::new(2, r#"{"account":"a","v":2}"#);
    let s3 = Snapshot::new(3, r#"{"account":"a","v":3}"#);
    write_snapshot(dir.path(), &s1).unwrap();
    write_snapshot(dir.path(), &s2).unwrap();

    let current = dir.path().join(SNAPSHOT_FILE);
    let previous = dir.path().join(SNAPSHOT_PREVIOUS_FILE);
    let tmp = dir.path().join(SNAPSHOT_TMP_FILE);
    fs::write(&tmp, serde_json::to_string(&s3).unwrap()).unwrap();
    fs::rename(&current, &previous).unwrap(); // 崩溃点：current 已不存在

    assert_eq!(read_snapshot(dir.path()).unwrap(), s2);
    assert!(!current.exists());
    fs::rename(&tmp, &current).unwrap();
    assert_eq!(read_snapshot(dir.path()).unwrap(), s3);
}
