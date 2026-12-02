//! Task 2 行为测试：锁、标识、目录权限、段轮换、尾部隔离与恢复回放。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use grid_store::{
    DataLayout, FileLock, JournalRecord, JournalWriter, Ledger, LedgerConfig, StoreError,
    encode_line, list_segments, read_snapshot, recover, rotate, segment_name, validate_id,
};

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("grid-store-t2-{tag}-{pid}-{n}"));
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

fn config(dir: &TestDir) -> LedgerConfig {
    LedgerConfig {
        data_dir: dir.path().to_path_buf(),
        exchange: "sim-exchange".to_owned(),
        account: "acct-1".to_owned(),
        market: "BTCUSDT".to_owned(),
    }
}

fn payload(tag: &str) -> String {
    format!(r#"{{"events":[{{"kind":"{tag}"}}]}}"#)
}

fn line(seq: u64) -> String {
    encode_line(&JournalRecord::new(
        seq,
        format!("b-{seq}"),
        seq * 10,
        payload("fact"),
    ))
    .unwrap()
}

fn write_lines(path: &Path, seqs: &[u64]) {
    let mut content = String::new();
    for seq in seqs {
        content.push_str(&line(*seq));
        content.push('\n');
    }
    fs::write(path, content).unwrap();
}

// ---------- 标识与权限 ----------

#[test]
fn identifier_rules_reject_traversal_and_invalid_chars() {
    assert!(validate_id("acct-1").is_ok());
    assert!(validate_id("A_9").is_ok());
    assert!(validate_id("a".repeat(64).as_str()).is_ok());
    for bad in [
        "",
        "a".repeat(65).as_str(),
        "../etc",
        "a/b",
        "a.b",
        "账户",
        " a",
    ] {
        assert!(matches!(
            validate_id(bad),
            Err(StoreError::InvalidIdentifier(_))
        ));
    }
    assert!(matches!(
        DataLayout::new("/tmp", "sim", "../escape", "BTCUSDT"),
        Err(StoreError::InvalidIdentifier(_))
    ));
}

#[test]
fn second_exclusive_lock_is_rejected() {
    let dir = TestDir::new("lock");
    let path = dir.path().join("runtime.lock");
    let _first = FileLock::acquire(&path).unwrap();
    assert!(matches!(
        FileLock::acquire(&path),
        Err(StoreError::LockHeld(_))
    ));
}

#[test]
fn ledger_refuses_second_instance_on_same_account() {
    let dir = TestDir::new("ledger-lock");
    let _first = Ledger::open(config(&dir)).unwrap();
    assert!(matches!(
        Ledger::open(config(&dir)),
        Err(StoreError::LockHeld(_))
    ));
}

#[cfg(unix)]
#[test]
fn directories_and_lock_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("perms");
    let (ledger, _) = Ledger::open(config(&dir)).unwrap();
    let layout = ledger.layout();
    for p in [
        &layout.account_dir,
        &layout.journal_dir,
        &layout.quarantine_dir,
    ] {
        assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o700);
    }
    for p in [&layout.runtime_lock_path, &layout.account_lock_path] {
        assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

// ---------- 段命名与轮换 ----------

#[test]
fn segment_names_are_zero_padded_and_sorted() {
    assert_eq!(segment_name(1), "events-00000000000000000001.jsonl");
    assert_eq!(segment_name(1001), "events-00000000000000001001.jsonl");
    assert!(segment_name(1) < segment_name(1001));
}

#[test]
fn rotation_creates_next_segment_named_last_seq_plus_one() {
    let dir = TestDir::new("rotate");
    let journal = dir.path().join("journal");
    fs::create_dir_all(&journal).unwrap();
    let path = rotate(&journal, 5).unwrap();
    assert_eq!(
        path.file_name().unwrap(),
        "events-00000000000000000006.jsonl"
    );
    let segments = list_segments(&journal).unwrap();
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].0, 6);
}

#[test]
fn malformed_segment_name_is_not_silently_skipped() {
    let dir = TestDir::new("bad-segment");
    let journal = dir.path().join("journal");
    fs::create_dir_all(&journal).unwrap();
    fs::write(journal.join("events-oops.jsonl"), b"").unwrap();
    assert!(matches!(
        list_segments(&journal),
        Err(StoreError::InvalidSegment(_))
    ));
}

// ---------- 恢复与回放 ----------

#[test]
fn fresh_ledger_has_no_snapshot_and_starts_at_seq_one() {
    let dir = TestDir::new("fresh");
    let (ledger, recovered) = Ledger::open(config(&dir)).unwrap();
    assert!(recovered.snapshot.is_none());
    assert!(recovered.records.is_empty());
    assert!(recovered.quarantined.is_empty());
    assert_eq!(recovered.last_seq, None);
    assert_eq!(ledger.last_seq(), None);
    let segments = list_segments(&ledger.layout().journal_dir).unwrap();
    assert_eq!(segments[0].0, 1);
}

#[test]
fn appended_batches_replay_after_reopen() {
    let dir = TestDir::new("replay");
    {
        let (mut ledger, _) = Ledger::open(config(&dir)).unwrap();
        assert_eq!(ledger.append("b-1", 10, &payload("a")).unwrap(), 1);
        assert_eq!(ledger.append("b-2", 20, &payload("b")).unwrap(), 2);
        assert_eq!(ledger.append("b-3", 30, &payload("c")).unwrap(), 3);
        assert_eq!(ledger.commits_since_snapshot(), 3);
    }
    let (_ledger, recovered) = Ledger::open(config(&dir)).unwrap();
    assert_eq!(recovered.records.len(), 3);
    assert_eq!(recovered.last_seq, Some(3));
    assert!(recovered.quarantined.is_empty());
    let seqs: Vec<u64> = recovered.records.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3]);
}

#[test]
fn incomplete_trailing_line_is_quarantined_then_clean() {
    let dir = TestDir::new("quarantine");
    let tail = b"{\"partial\"";
    {
        let (mut ledger, _) = Ledger::open(config(&dir)).unwrap();
        ledger.append("b-1", 10, &payload("a")).unwrap();
        ledger.append("b-2", 20, &payload("b")).unwrap();
        let segments = list_segments(&ledger.layout().journal_dir).unwrap();
        let active = &segments.last().unwrap().1;
        let mut bytes = fs::read(active).unwrap();
        bytes.extend_from_slice(tail);
        fs::write(active, bytes).unwrap();
    }
    {
        let (_ledger, recovered) = Ledger::open(config(&dir)).unwrap();
        assert_eq!(recovered.records.len(), 2);
        assert_eq!(recovered.last_seq, Some(2));
        assert_eq!(recovered.quarantined.len(), 1);
        assert_eq!(fs::read(&recovered.quarantined[0]).unwrap(), tail);
    }
    let (_ledger, recovered) = Ledger::open(config(&dir)).unwrap();
    assert_eq!(recovered.records.len(), 2);
    assert!(recovered.quarantined.is_empty());
}

#[test]
fn snapshot_then_replay_only_after_last_seq() {
    let dir = TestDir::new("snapshot-replay");
    {
        let (mut ledger, _) = Ledger::open(config(&dir)).unwrap();
        ledger.append("b-1", 10, &payload("a")).unwrap();
        ledger.append("b-2", 20, &payload("b")).unwrap();
        ledger.append("b-3", 30, &payload("c")).unwrap();
        ledger.take_snapshot(r#"{"state":"after-3"}"#).unwrap();
        assert_eq!(ledger.commits_since_snapshot(), 0);
        assert_eq!(ledger.append("b-4", 40, &payload("d")).unwrap(), 4);
        assert_eq!(ledger.append("b-5", 50, &payload("e")).unwrap(), 5);
    }
    let (ledger, recovered) = Ledger::open(config(&dir)).unwrap();
    assert_eq!(recovered.snapshot.as_ref().unwrap().last_seq, 3);
    assert_eq!(
        recovered.snapshot.as_ref().unwrap().state_json,
        r#"{"state":"after-3"}"#
    );
    let seqs: Vec<u64> = recovered.records.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, vec![4, 5]);
    assert_eq!(recovered.last_seq, Some(5));
    assert_eq!(
        read_snapshot(&ledger.layout().account_dir)
            .unwrap()
            .last_seq,
        3
    );
}

#[test]
fn sequence_gap_across_segments_is_rejected() {
    let dir = TestDir::new("gap");
    let layout = DataLayout::new(dir.path(), "sim", "acct", "BTCUSDT").unwrap();
    layout.create_dirs().unwrap();
    write_lines(&layout.journal_dir.join(segment_name(1)), &[1, 2]);
    write_lines(&layout.journal_dir.join(segment_name(4)), &[4]);
    assert_eq!(
        recover(&layout).unwrap_err(),
        StoreError::SequenceGap {
            expected: 3,
            found: 4
        }
    );
}

#[test]
fn bad_complete_line_is_error_protected() {
    let dir = TestDir::new("bad-line");
    let layout = DataLayout::new(dir.path(), "sim", "acct", "BTCUSDT").unwrap();
    layout.create_dirs().unwrap();
    let mut content = line(1);
    content.push('\n');
    let mut broken = line(2);
    broken.pop(); // 完整行但 JSON 损坏
    content.push_str(&broken);
    content.push('\n');
    fs::write(layout.journal_dir.join(segment_name(1)), content).unwrap();
    assert!(matches!(
        recover(&layout).unwrap_err(),
        StoreError::InvalidRecord(_)
    ));
}

#[test]
fn tail_in_non_last_segment_is_error_protected() {
    let dir = TestDir::new("non-last-tail");
    let layout = DataLayout::new(dir.path(), "sim", "acct", "BTCUSDT").unwrap();
    layout.create_dirs().unwrap();
    let mut content = line(1);
    content.push('\n');
    content.push_str("{\"partial\"");
    fs::write(layout.journal_dir.join(segment_name(1)), content).unwrap();
    fs::write(layout.journal_dir.join(segment_name(2)), b"").unwrap();
    assert!(matches!(
        recover(&layout).unwrap_err(),
        StoreError::InvalidRecord(_)
    ));
}

#[test]
fn missing_opening_history_is_error_protected() {
    // 无快照时首条已提交记录被删除：段名仍为 1，但内容从 seq 2 开始。
    let dir = TestDir::new("hist-a");
    let layout = DataLayout::new(dir.path(), "sim", "acct", "BTCUSDT").unwrap();
    layout.create_dirs().unwrap();
    write_lines(&layout.journal_dir.join(segment_name(1)), &[2, 3]);
    assert!(matches!(
        recover(&layout),
        Err(StoreError::MissingHistory(_))
    ));

    // 删除快照与旧段、只留空的 seq-2 段：不得当作全新账户。
    let dir = TestDir::new("hist-b");
    let layout = DataLayout::new(dir.path(), "sim-exchange", "acct-1", "BTCUSDT").unwrap();
    layout.create_dirs().unwrap();
    let empty_segment = layout.journal_dir.join(segment_name(2));
    fs::write(&empty_segment, b"").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&empty_segment).unwrap().permissions();
        perms.set_mode(0o600);
        fs::set_permissions(&empty_segment, perms).unwrap();
    }
    assert!(matches!(
        recover(&layout),
        Err(StoreError::MissingHistory(_))
    ));
    assert!(matches!(
        Ledger::open(config(&dir)),
        Err(StoreError::MissingHistory(_))
    ));
}

#[cfg(unix)]
#[test]
fn all_state_files_are_created_0600() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("priv");
    let (mut ledger, _) = Ledger::open(config(&dir)).unwrap();
    ledger.append("b-1", 10, r#"{"events":[]}"#).unwrap();
    ledger.take_snapshot(r#"{"s":1}"#).unwrap();
    let layout = ledger.layout();
    let mut paths = vec![
        layout.runtime_lock_path.clone(),
        layout.account_lock_path.clone(),
        layout.snapshot_current.clone(),
    ];
    for dir_path in [&layout.journal_dir, &layout.quarantine_dir] {
        for entry in fs::read_dir(dir_path).unwrap() {
            paths.push(entry.unwrap().path());
        }
    }
    for p in paths {
        if !p.exists() {
            continue;
        }
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600,
            "{} must be 0600",
            p.display()
        );
    }
}

#[cfg(unix)]
#[test]
fn loose_existing_state_file_permissions_are_rejected() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("loose");
    {
        let (mut ledger, _) = Ledger::open(config(&dir)).unwrap();
        ledger.append("b-1", 10, r#"{"events":[]}"#).unwrap();
        let segment = list_segments(&ledger.layout().journal_dir)
            .unwrap()
            .pop()
            .unwrap()
            .1;
        let mut perms = fs::metadata(&segment).unwrap().permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&segment, perms).unwrap();
    }
    assert!(matches!(
        Ledger::open(config(&dir)),
        Err(StoreError::Permission(_))
    ));
}

#[test]
fn snapshot_fallback_when_current_missing_keeps_recovery_chain() {
    let dir = TestDir::new("fallback");
    let layout = DataLayout::new(dir.path(), "sim", "acct", "BTCUSDT").unwrap();
    layout.create_dirs().unwrap();
    write_lines(&layout.journal_dir.join(segment_name(1)), &[1, 2, 3]);
    grid_store::write_snapshot(
        &layout.account_dir,
        &grid_store::Snapshot::new(2, r#"{"s":2}"#),
    )
    .unwrap();
    // 模拟快照替换中崩溃：current 不存在，previous 保留 seq=2。
    fs::rename(
        layout.account_dir.join(grid_store::SNAPSHOT_FILE),
        layout.account_dir.join(grid_store::SNAPSHOT_PREVIOUS_FILE),
    )
    .unwrap();
    let recovered = recover(&layout).unwrap();
    assert_eq!(recovered.snapshot.as_ref().unwrap().last_seq, 2);
    let seqs: Vec<u64> = recovered.records.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, vec![3]);
}

// ---------- 第二轮回归：快照锚定、日志落后于快照、公开写入端权限 ----------

/// 三段布局：段 1 含 seq1，快照 seq1 后段 2 含 seq2，快照 seq2 后段 3 含 seq3。
fn three_segment_ledger(dir: &TestDir) -> grid_store::DataLayout {
    let (mut ledger, _) = Ledger::open(config(dir)).unwrap();
    ledger.append("b-1", 10, r#"{"events":[]}"#).unwrap();
    ledger.take_snapshot(r#"{"s":1}"#).unwrap();
    ledger.append("b-2", 20, r#"{"events":[]}"#).unwrap();
    ledger.take_snapshot(r#"{"s":2}"#).unwrap();
    ledger.append("b-3", 30, r#"{"events":[]}"#).unwrap();
    DataLayout::new(dir.path(), "sim-exchange", "acct-1", "BTCUSDT").unwrap()
}

#[test]
fn journal_gap_right_after_snapshot_is_error_protected() {
    // 回退到 seq1 快照、seq2 日志缺失、仅保留 seq3：不能静默回放 [3]。
    let dir = TestDir::new("anchor-gap");
    let layout = three_segment_ledger(&dir);
    fs::remove_file(layout.journal_dir.join(segment_name(1))).unwrap();
    fs::remove_file(layout.journal_dir.join(segment_name(2))).unwrap();
    // 当前快照丢失，回退到上一快照（seq1）。
    fs::remove_file(layout.account_dir.join(grid_store::SNAPSHOT_FILE)).unwrap();
    assert!(matches!(
        recover(&layout),
        Err(StoreError::MissingHistory(_))
    ));
}

#[test]
fn snapshot_anchored_history_still_replays_when_contiguous() {
    // 对照：回退 seq1 快照但 seq2、seq3 连续，正常回放 [2, 3]。
    let dir = TestDir::new("anchor-ok");
    let layout = three_segment_ledger(&dir);
    fs::remove_file(layout.account_dir.join(grid_store::SNAPSHOT_FILE)).unwrap();
    let recovered = recover(&layout).unwrap();
    let seqs: Vec<u64> = recovered.records.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, vec![2, 3]);
    assert_eq!(recovered.last_seq, Some(3));
}

#[test]
fn journal_behind_snapshot_is_rejected_not_resumed() {
    // 快照 seq2、日志只剩 seq1：不得返回 last_seq=1 并从 2 续写。
    let dir = TestDir::new("behind");
    let layout = three_segment_ledger(&dir);
    fs::remove_file(layout.journal_dir.join(segment_name(2))).unwrap();
    fs::remove_file(layout.journal_dir.join(segment_name(3))).unwrap();
    assert!(matches!(
        Ledger::open(config(&dir)),
        Err(StoreError::MissingHistory(_))
    ));
}

#[test]
fn snapshot_written_before_rotation_resumes_in_place() {
    // 对照：快照已持久化、轮换前崩溃（段 2 含 seq2 且是活动段），续写 seq3 并可恢复。
    let dir = TestDir::new("in-place");
    {
        let (mut ledger, _) = Ledger::open(config(&dir)).unwrap();
        ledger.append("b-1", 10, r#"{"events":[]}"#).unwrap();
        ledger.take_snapshot(r#"{"s":1}"#).unwrap();
        ledger.append("b-2", 20, r#"{"events":[]}"#).unwrap();
        // 不调用 take_snapshot，直接丢弃：活动段仍是含 seq2 的段。
    }
    let (mut ledger, recovered) = Ledger::open(config(&dir)).unwrap();
    assert_eq!(recovered.last_seq, Some(2));
    assert_eq!(ledger.append("b-3", 30, r#"{"events":[]}"#).unwrap(), 3);
    drop(ledger);
    let (_, recovered) = Ledger::open(config(&dir)).unwrap();
    let seqs: Vec<u64> = recovered.records.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, vec![2, 3]);
}

#[cfg(unix)]
#[test]
fn journal_writer_creates_and_corrects_private_files() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("writer-perms");
    let fresh = dir.path().join("fresh.jsonl");
    assert!(JournalWriter::open(&fresh, 1).is_ok());
    assert_eq!(
        fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // 已存在的宽松文件也必须被校正为 0600。
    let loose = dir.path().join("loose.jsonl");
    fs::write(&loose, "").unwrap();
    let mut perms = fs::metadata(&loose).unwrap().permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&loose, perms).unwrap();
    assert!(JournalWriter::open(&loose, 1).is_ok());
    assert_eq!(
        fs::metadata(&loose).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
