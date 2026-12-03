mod state_support;

use grid_store::StoreError;
use grid_store::state_file::{
    AccountStateLayout, SaveFault, StateFile, StateRoot, read_committed_state,
};
use state_support::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn contents(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn visit(root: &Path, dir: &Path, entries: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                entries.insert(path.strip_prefix(root).unwrap().to_path_buf(), None);
                visit(root, &path, entries);
            } else {
                entries.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    Some(fs::read(path).unwrap()),
                );
            }
        }
    }
    let mut entries = BTreeMap::new();
    visit(root, root, &mut entries);
    entries
}

#[test]
fn committed_reader_works_while_another_process_holds_both_writer_locks() {
    const CHILD_ROOT: &str = "GRID_COMMITTED_READER_CHILD_ROOT";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        assert_eq!(
            read_committed_state::<Strategy>(&root, identity()).unwrap(),
            state(1)
        );
        assert!(matches!(
            StateRoot::open(root),
            Err(StoreError::LockHeld(_))
        ));
        return;
    }
    let dir = TestDir::new("committed-locked");
    let root = Arc::new(StateRoot::create(dir.path()).unwrap());
    let mut writer = StateFile::initialize_in_root(root.clone(), identity(), &state(1)).unwrap();
    let before = contents(dir.path());
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "committed_reader_works_while_another_process_holds_both_writer_locks",
        ])
        .env(CHILD_ROOT, dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        read_committed_state::<Strategy>(dir.path(), identity()).unwrap(),
        state(1)
    );
    assert_eq!(contents(dir.path()), before);
    assert!(matches!(
        StateFile::open_in_root::<Strategy>(root, identity()),
        Err(StoreError::LockHeld(_))
    ));
    writer.save(&state(2)).unwrap();
    assert_eq!(
        read_committed_state::<Strategy>(dir.path(), identity()).unwrap(),
        state(2)
    );
}

#[test]
fn failed_partial_temp_write_does_not_affect_committed_state_or_change_files() {
    let dir = TestDir::new("committed-partial-temp");
    let mut writer = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    assert!(
        writer
            .save_with_fault(&state(2), SaveFault::TempWrite)
            .is_err()
    );
    let before = contents(dir.path());
    assert_eq!(
        read_committed_state::<Strategy>(dir.path(), identity()).unwrap(),
        state(1)
    );
    assert_eq!(contents(dir.path()), before);
}

#[test]
fn concurrent_atomic_commits_only_expose_complete_old_or_new_states() {
    use std::sync::Barrier;
    let dir = TestDir::new("committed-concurrent");
    let mut writer = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    let barrier = Barrier::new(2);
    let mut observed = vec![];
    let mut commits = vec![];
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for version in 2..=33 {
                barrier.wait();
                commits.push(writer.save(&state(version)));
                barrier.wait();
            }
        });
        for version in 2..=33 {
            barrier.wait();
            let actual = read_committed_state::<Strategy>(dir.path(), identity());
            barrier.wait();
            observed.push((version, actual));
        }
    });
    for committed in commits {
        committed.unwrap();
    }
    for (version, actual) in observed {
        let actual = actual.unwrap();
        assert!(actual == state(version - 1) || actual == state(version));
    }
    assert_eq!(
        read_committed_state::<Strategy>(dir.path(), identity()).unwrap(),
        state(33)
    );
}

#[test]
fn missing_root_and_account_are_errors_and_are_never_created() {
    let dir = TestDir::new("committed-missing-root");
    for root in [dir.path().to_path_buf(), dir.path().join("missing/data")] {
        assert!(matches!(
            read_committed_state::<Strategy>(root, identity()),
            Err(StoreError::MissingState)
        ));
        assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
    }
}

#[test]
fn temp_state_never_replaces_a_missing_committed_state() {
    let dir = TestDir::new("committed-missing-state");
    let mut writer = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    assert!(
        writer
            .save_with_fault(&state(2), SaveFault::BeforeRename)
            .is_err()
    );
    fs::remove_file(&writer.layout().state_path).unwrap();
    let before = contents(dir.path());
    assert!(matches!(
        read_committed_state::<Strategy>(dir.path(), identity()),
        Err(StoreError::MissingState)
    ));
    assert_eq!(contents(dir.path()), before);
}

#[test]
fn invalid_committed_states_are_rejected_without_changing_files_or_exposing_payloads() {
    for change in [
        "version",
        "account",
        "exchange",
        "strategy",
        "duplicate",
        "missing",
        "payload",
        "corrupt",
    ] {
        let dir = TestDir::new("committed-invalid");
        let writer = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
        let mut json = serde_json::to_value(state(1)).unwrap();
        match change {
            "version" => json["schema_version"] = 99.into(),
            "account" => json["identity"]["account_id"] = "other".into(),
            "exchange" => json["identity"]["exchange_id"] = "other".into(),
            "strategy" => {
                let strategy = json["strategies"]
                    .as_object_mut()
                    .unwrap()
                    .remove("BTC-USDT")
                    .unwrap();
                json["strategies"]["../invalid"] = strategy;
            }
            "missing" => {
                json.as_object_mut().unwrap().remove("last_saved_at");
            }
            "payload" => {
                json["strategies"]["BTC-USDT"]
                    .as_object_mut()
                    .unwrap()
                    .remove("pending_orders");
            }
            _ => {}
        }
        let text = match change {
            "corrupt" => "{\"private-sentinel\":".into(),
            "duplicate" => serde_json::to_string(&json).unwrap().replace(
                "\"strategies\":{",
                &format!(
                    "\"strategies\":{{\"BTC-USDT\":{},",
                    json["strategies"]["BTC-USDT"]
                ),
            ),
            _ => serde_json::to_string(&json).unwrap(),
        };
        fs::write(&writer.layout().state_path, text).unwrap();
        let before = contents(dir.path());
        let error = read_committed_state::<Strategy>(dir.path(), identity()).unwrap_err();
        assert!(!format!("{error:?} {error}").contains("private-sentinel"));
        match change {
            "version" => assert!(matches!(
                error,
                StoreError::UnknownSchemaVersion { version: 99 }
            )),
            "account" | "exchange" => assert!(matches!(error, StoreError::StateIdentityMismatch)),
            "strategy" => assert!(matches!(error, StoreError::InvalidIdentifier(_))),
            _ => assert!(matches!(error, StoreError::StateCorrupt(_))),
        }
        assert_eq!(contents(dir.path()), before, "changed files for {change}");
    }
}

#[test]
fn missing_invalid_or_foreign_initialization_markers_are_rejected() {
    for marker in [
        None,
        Some(b"invalid".as_slice()),
        Some(br#"{"exchange_id":"mock","account_id":"other"}"#.as_slice()),
    ] {
        let dir = TestDir::new("committed-marker");
        let writer = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
        if let Some(bytes) = marker {
            fs::write(&writer.layout().initialized_path, bytes).unwrap();
        } else {
            fs::remove_file(&writer.layout().initialized_path).unwrap();
        }
        let before = contents(dir.path());
        assert!(matches!(
            read_committed_state::<Strategy>(dir.path(), identity()),
            Err(StoreError::StateCorrupt(_) | StoreError::StateIdentityMismatch)
        ));
        assert_eq!(contents(dir.path()), before);
    }
}

#[test]
fn missing_lock_files_are_not_created() {
    for runtime in [false, true] {
        let dir = TestDir::new("committed-no-lock");
        let writer = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
        let path = if runtime {
            &writer.layout().runtime_lock_path
        } else {
            &writer.layout().account_lock_path
        };
        fs::remove_file(path).unwrap();
        let before = contents(dir.path());
        assert!(read_committed_state::<Strategy>(dir.path(), identity()).is_err());
        assert_eq!(contents(dir.path()), before);
    }
}

#[test]
fn legacy_account_directories_are_rejected_even_when_committed_state_exists() {
    for initialized in [false, true] {
        let dir = TestDir::new("committed-legacy");
        let _writer =
            initialized.then(|| StateFile::initialize(dir.path(), identity(), &state(1)).unwrap());
        let layout = AccountStateLayout::new(dir.path(), &identity()).unwrap();
        fs::create_dir_all(layout.account_dir.join("spot/journal")).unwrap();
        fs::write(
            layout.account_dir.join("spot/journal/events.jsonl"),
            b"old facts",
        )
        .unwrap();
        let before = contents(dir.path());
        assert!(matches!(
            read_committed_state::<Strategy>(dir.path(), identity()),
            Err(StoreError::IncompatibleStateDirectory)
        ));
        assert_eq!(contents(dir.path()), before);
    }
}

#[test]
fn committed_reader_accepts_relative_paths_and_dot() {
    const CHILD_ROOT: &str = "GRID_COMMITTED_RELATIVE_ROOT";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let _writer = StateFile::initialize(&root, identity(), &state(1)).unwrap();
        let before = contents(Path::new(&root));
        assert_eq!(
            read_committed_state::<Strategy>(&root, identity()).unwrap(),
            state(1)
        );
        assert_eq!(contents(Path::new(&root)), before);
        return;
    }
    for root in [".", "relative/data"] {
        let dir = TestDir::new("committed-relative");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "committed_reader_accepts_relative_paths_and_dot"])
            .current_dir(dir.path())
            .env(CHILD_ROOT, root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

#[cfg(unix)]
#[test]
fn unsafe_permissions_are_rejected_without_being_repaired() {
    use std::os::unix::fs::PermissionsExt;
    for entry in [
        "mock",
        "mock/account",
        "mock/account/state.json",
        "mock/account/initialized",
        "mock/account/state.json.tmp",
        "mock/account/account.lock",
        "runtime.lock",
    ] {
        let dir = TestDir::new("committed-permissions");
        let mut writer = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
        assert!(
            writer
                .save_with_fault(&state(2), SaveFault::BeforeRename)
                .is_err()
        );
        let path = dir.path().join(entry);
        let mode = if path.is_dir() { 0o750 } else { 0o640 };
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        let before = contents(dir.path());
        assert!(
            matches!(
                read_committed_state::<Strategy>(dir.path(), identity()),
                Err(StoreError::Permission(_))
            ),
            "accepted {entry}"
        );
        assert_eq!(contents(dir.path()), before);
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
}

#[cfg(unix)]
#[test]
fn external_parent_and_root_permissions_are_preserved() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("committed-external-permissions");
    let root = dir.path().join("data");
    let _writer = StateFile::initialize(&root, identity(), &state(1)).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o111)).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    let result = read_committed_state::<Strategy>(&root, identity());
    let parent_mode = fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(result.unwrap(), state(1));
    assert_eq!(parent_mode, 0o111);
    assert_eq!(
        fs::metadata(root).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[cfg(unix)]
#[test]
fn symlink_directories_and_files_and_hard_linked_files_are_rejected() {
    use std::os::unix::fs::symlink;
    for entry in [
        ".",
        "mock",
        "mock/account",
        "mock/account/state.json",
        "mock/account/initialized",
        "mock/account/state.json.tmp",
        "mock/account/account.lock",
        "runtime.lock",
    ] {
        let dir = TestDir::new("committed-symlink");
        let root = dir.path().join("data");
        let mut writer = StateFile::initialize(&root, identity(), &state(1)).unwrap();
        assert!(
            writer
                .save_with_fault(&state(2), SaveFault::BeforeRename)
                .is_err()
        );
        let path = root.join(entry);
        let target = dir.path().join("target");
        // Avoid the trailing `/.` when replacing the root itself.
        let path = if entry == "." { root.clone() } else { path };
        fs::rename(&path, &target).unwrap();
        symlink(&target, &path).unwrap();
        let before = contents(dir.path());
        assert!(
            matches!(
                read_committed_state::<Strategy>(&root, identity()),
                Err(StoreError::StateCorrupt(_))
            ),
            "accepted {entry}"
        );
        assert_eq!(contents(dir.path()), before);
    }
    let dir = TestDir::new("committed-hardlink");
    let writer = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    fs::hard_link(&writer.layout().state_path, dir.path().join("shared")).unwrap();
    let before = contents(dir.path());
    assert!(matches!(
        read_committed_state::<Strategy>(dir.path(), identity()),
        Err(StoreError::StateCorrupt(_))
    ));
    assert_eq!(contents(dir.path()), before);
}
