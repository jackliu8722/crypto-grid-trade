mod state_support;
use grid_store::StoreError;
use grid_store::state_file::{AccountIdentity, StateFile};
use state_support::*;
use std::fs;

#[test]
fn explicit_initialization_round_trips_fixed_grid_stop_and_pending_orders() {
    let dir = TestDir::new("roundtrip");
    let initial = state(1);
    let mut store = StateFile::initialize(dir.path(), identity(), &initial).unwrap();
    let mut updated = state(2);
    updated.strategies.get_mut("BTC-USDT").unwrap().stopped = true;
    store.save(&updated).unwrap();
    assert_eq!(store.load::<Strategy>().unwrap(), updated);
    drop(store);
    let (_, restored) = StateFile::open::<Strategy>(dir.path(), identity()).unwrap();
    assert_eq!(restored, updated);
    assert_eq!(
        restored.strategies["BTC-USDT"].pending_orders,
        vec!["grid-42"]
    );
}

#[test]
fn initialization_creates_a_missing_multilevel_root_and_reopens_saved_state() {
    let dir = TestDir::new("nested-root");
    let root = dir.path().join("new-parent/data");
    let initial = state(1);
    let store = StateFile::initialize(&root, identity(), &initial).unwrap();
    assert_eq!(store.load::<Strategy>().unwrap(), initial);
    drop(store);
    let (_, restored) = StateFile::open::<Strategy>(&root, identity()).unwrap();
    assert_eq!(restored, initial);
}

#[cfg(unix)]
#[test]
fn initialization_preserves_existing_root_and_ancestor_permissions_and_contents() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("root-preserved");
    let root = dir.path().join("data");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(dir.path().join("parent-entry"), b"parent").unwrap();
    fs::write(root.join("root-entry"), b"root").unwrap();
    let _store = StateFile::initialize(&root, identity(), &state(1)).unwrap();
    for (path, mode) in [(dir.path(), 0o750), (root.as_path(), 0o755)] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
    assert_eq!(
        fs::read(dir.path().join("parent-entry")).unwrap(),
        b"parent"
    );
    assert_eq!(fs::read(root.join("root-entry")).unwrap(), b"root");
}

#[cfg(unix)]
#[test]
fn initialization_accepts_a_search_only_external_parent() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("external-parent");
    let parent = dir.path().join("external");
    let root = parent.join("data");
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o111)).unwrap();
    let initialized = StateFile::initialize(&root, identity(), &state(1));
    // Restore before assertions so a failure cannot leave an unremovable test directory.
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    let store = initialized.unwrap();
    assert_eq!(store.load::<Strategy>().unwrap(), state(1));
    drop(store);
    assert_eq!(
        StateFile::open::<Strategy>(&root, identity()).unwrap().1,
        state(1)
    );
}

#[cfg(unix)]
#[test]
fn initialization_returns_an_error_when_the_data_directory_is_not_writable() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("root-not-writable");
    let root = dir.path().join("data");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
    let probe = root.join("write-probe");
    let write_denied = match fs::File::create(&probe) {
        Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
        Ok(file) => {
            drop(file);
            fs::remove_file(&probe).unwrap();
            false // Privileged test users may bypass Unix mode bits.
        }
    };
    let initialized = StateFile::initialize(&root, identity(), &state(1));
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    if write_denied {
        assert!(matches!(initialized, Err(StoreError::Io(_))));
        assert!(!root.join("mock").exists());
    }
}

#[test]
fn initialization_uses_the_child_process_working_directory_for_relative_paths() {
    const CHILD_ROOT: &str = "GRID_STATE_RELATIVE_ROOT";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let store = StateFile::initialize(&root, identity(), &state(1)).unwrap();
        assert_eq!(store.load::<Strategy>().unwrap(), state(1));
        drop(store);
        assert_eq!(
            StateFile::open::<Strategy>(&root, identity()).unwrap().1,
            state(1)
        );
        return;
    }
    for root in [".", "relative/data"] {
        let dir = TestDir::new("relative-root");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "initialization_uses_the_child_process_working_directory_for_relative_paths",
            ])
            .current_dir(dir.path())
            .env(CHILD_ROOT, root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "root {root}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            dir.path()
                .join(root)
                .join("mock/account/state.json")
                .is_file()
        );
    }
}

#[test]
fn missing_state_is_never_implicitly_initialized() {
    let dir = TestDir::new("missing");
    assert!(matches!(
        StateFile::open::<Strategy>(dir.path(), identity()),
        Err(StoreError::MissingState)
    ));
    let store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    let path = store.layout().state_path.clone();
    drop(store);
    fs::remove_file(path).unwrap();
    assert!(matches!(
        StateFile::open::<Strategy>(dir.path(), identity()),
        Err(StoreError::MissingState)
    ));
    assert!(StateFile::initialize(dir.path(), identity(), &state(1)).is_err());
}

#[test]
fn unknown_version_wrong_account_and_incomplete_or_corrupt_json_are_rejected() {
    for (tag, change) in [
        ("version", "version"),
        ("account", "account"),
        ("exchange", "exchange"),
        ("missing", "missing"),
        ("payload", "payload"),
        ("corrupt", "corrupt"),
        ("duplicate", "duplicate"),
    ] {
        let dir = TestDir::new(tag);
        let store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
        let path = store.layout().state_path.clone();
        drop(store);
        let mut json = serde_json::to_value(state(1)).unwrap();
        match change {
            "version" => json["schema_version"] = 99.into(),
            "account" => json["identity"]["account_id"] = "other".into(),
            "exchange" => json["identity"]["exchange_id"] = "other".into(),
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
            "corrupt" => "{\"schema_version\":".into(),
            "duplicate" => {
                let mut text = serde_json::to_string(&json).unwrap();
                let entry = serde_json::to_string(&json["strategies"]["BTC-USDT"]).unwrap();
                text = text.replace(
                    "\"strategies\":{",
                    &format!("\"strategies\":{{\"BTC-USDT\":{entry},"),
                );
                text
            }
            _ => serde_json::to_string(&json).unwrap(),
        };
        fs::write(path, text).unwrap();
        let result = StateFile::open::<Strategy>(dir.path(), identity());
        assert!(result.is_err(), "accepted {tag}");
        if change == "version" {
            assert!(matches!(
                result,
                Err(StoreError::UnknownSchemaVersion { version: 99 })
            ));
        }
    }
}

#[test]
fn identifiers_are_validated_before_touching_disk_and_save_identity_cannot_change() {
    let dir = TestDir::new("ids");
    for bad in ["", "../escape", "a/b", "a.b"] {
        let bad_identity = AccountIdentity {
            exchange_id: "mock".into(),
            account_id: bad.into(),
        };
        assert!(StateFile::initialize(dir.path(), bad_identity, &state(1)).is_err());
    }
    assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
    let mut store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    let mut wrong = state(2);
    wrong.identity.account_id = "other".into();
    assert!(store.save(&wrong).is_err());
    assert_eq!(store.load::<Strategy>().unwrap(), state(1));
    let mut invalid = state(2);
    let strategy = invalid.strategies.remove("BTC-USDT").unwrap();
    invalid.strategies.insert("../invalid".into(), strategy);
    assert!(store.save(&invalid).is_err());
}

#[test]
fn exclusive_lock_lasts_until_drop_and_lock_files_are_not_removed() {
    let dir = TestDir::new("locks");
    let store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    let lock = store.layout().account_lock_path.clone();
    assert!(matches!(
        StateFile::open::<Strategy>(dir.path(), identity()),
        Err(StoreError::LockHeld(_))
    ));
    assert!(StateFile::initialize(dir.path(), identity(), &state(1)).is_err());
    assert_eq!(store.load::<Strategy>().unwrap(), state(1));
    drop(store);
    assert!(lock.exists());
    let (store, _) = StateFile::open::<Strategy>(dir.path(), identity()).unwrap();
    drop(store);
    assert!(lock.exists());
}

#[test]
fn legacy_nonempty_account_directory_and_unconfirmed_tmp_are_not_initialized() {
    for file in [
        "snapshot.json",
        "state.json.tmp",
        "initialized",
        "account.lock",
    ] {
        let dir = TestDir::new(file);
        let account_dir = dir.path().join("mock").join("account");
        fs::create_dir_all(&account_dir).unwrap();
        fs::write(account_dir.join(file), b"old data").unwrap();
        assert!(StateFile::initialize(dir.path(), identity(), &state(1)).is_err());
        assert_eq!(fs::read(account_dir.join(file)).unwrap(), b"old data");
    }
    let dir = TestDir::new("legacy-nested");
    let legacy = dir.path().join("mock/account/spot/journal");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("events.jsonl"), b"old facts").unwrap();
    assert!(StateFile::initialize(dir.path(), identity(), &state(1)).is_err());
    assert_eq!(fs::read(legacy.join("events.jsonl")).unwrap(), b"old facts");
}

#[test]
fn load_does_not_promote_tmp_and_invalid_payload_never_overwrites_current() {
    let dir = TestDir::new("tmp");
    let store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    fs::write(
        &store.layout().temp_path,
        serde_json::to_vec(&state(2)).unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&store.layout().temp_path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    drop(store);
    let (mut store, restored) = StateFile::open::<Strategy>(dir.path(), identity()).unwrap();
    assert_eq!(restored, state(1));
    let mut invalid = state(2);
    invalid.schema_version = 88;
    assert!(store.save(&invalid).is_err());
    assert_eq!(store.load::<Strategy>().unwrap(), state(1));
    store.save(&state(3)).unwrap();
    assert_eq!(store.load::<Strategy>().unwrap(), state(3));
}

#[cfg(unix)]
#[test]
fn state_directories_and_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("permissions");
    let store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    let l = store.layout();
    for path in [&l.exchange_dir, &l.account_dir] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    for path in [
        &l.state_path,
        &l.initialized_path,
        &l.account_lock_path,
        &l.runtime_lock_path,
    ] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[cfg(unix)]
#[test]
fn symlink_or_shared_state_files_are_rejected_without_modifying_target() {
    use std::os::unix::fs::symlink;
    for hard in [false, true] {
        let dir = TestDir::new("links");
        let store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
        let target = dir.path().join("unrelated");
        fs::write(&target, b"keep").unwrap();
        if hard {
            fs::hard_link(&target, &store.layout().temp_path).unwrap();
        } else {
            symlink(&target, &store.layout().temp_path).unwrap();
        }
        drop(store);
        assert!(StateFile::open::<Strategy>(dir.path(), identity()).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }
}

#[test]
fn another_process_cannot_open_the_locked_account() {
    const CHILD_DIR: &str = "GRID_STATE_LOCK_CHILD_DIR";
    if let Some(root) = std::env::var_os(CHILD_DIR) {
        assert!(matches!(
            StateFile::open::<Strategy>(root, identity()),
            Err(StoreError::LockHeld(_))
        ));
        return;
    }
    let dir = TestDir::new("process-lock");
    let store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "another_process_cannot_open_the_locked_account"])
        .env(CHILD_DIR, dir.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "child did not observe lock contention"
    );
    assert_eq!(store.load::<Strategy>().unwrap(), state(1));
}

#[cfg(unix)]
#[test]
fn deleting_and_replacing_lock_paths_never_allows_existing_writer_to_save() {
    for runtime in [false, true] {
        let dir = TestDir::new("lock-replaced");
        let mut store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
        let lock = if runtime {
            store.layout().runtime_lock_path.clone()
        } else {
            store.layout().account_lock_path.clone()
        };
        fs::remove_file(&lock).unwrap();
        assert!(store.save(&state(2)).is_err());
        fs::write(&lock, b"").unwrap();
        assert!(store.save(&state(2)).is_err());
        let actual: grid_store::state_file::AccountState<Strategy> =
            serde_json::from_slice(&fs::read(&store.layout().state_path).unwrap()).unwrap();
        assert_eq!(actual, state(1));
    }
}

#[cfg(unix)]
#[test]
fn rejected_legacy_initialization_preserves_existing_directory_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("legacy-permissions");
    let account_dir = dir.path().join("mock/account");
    fs::create_dir_all(&account_dir).unwrap();
    fs::set_permissions(&account_dir, fs::Permissions::from_mode(0o750)).unwrap();
    fs::write(account_dir.join("snapshot.json"), b"old").unwrap();
    assert!(StateFile::initialize(dir.path(), identity(), &state(1)).is_err());
    assert_eq!(
        fs::metadata(account_dir).unwrap().permissions().mode() & 0o777,
        0o750
    );
}

#[test]
fn invalid_json_errors_do_not_include_payload_contents() {
    let dir = TestDir::new("redacted-error");
    let store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    fs::write(
        &store.layout().state_path,
        br#"{"schema_version":1,"unexpected_private_field":"private-sentinel"}"#,
    )
    .unwrap();
    let error = store.load::<Strategy>().unwrap_err();
    assert!(!format!("{error:?} {error}").contains("private-sentinel"));
}

#[test]
fn deleting_current_state_during_run_cannot_be_hidden_by_the_next_save() {
    let dir = TestDir::new("lost-during-run");
    let mut store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    fs::remove_file(&store.layout().state_path).unwrap();
    assert!(store.save(&state(2)).is_err());
    assert!(!store.layout().state_path.exists());
}
