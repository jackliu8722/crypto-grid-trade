mod state_support;
use grid_store::StoreError;
use grid_store::state_file::{SaveFault, StateFile, StateRoot};
use state_support::*;
use std::fs;
use std::sync::Arc;

#[test]
fn one_process_can_hold_state_for_two_accounts() {
    let dir = TestDir::new("shared-root");
    let root = Arc::new(StateRoot::create(dir.path()).unwrap());
    let mut first = StateFile::initialize_in_root(root.clone(), identity(), &state(1)).unwrap();
    let mut second_state = state(2);
    second_state.identity.account_id = "second".into();
    let mut second =
        StateFile::initialize_in_root(root.clone(), second_state.identity.clone(), &second_state)
            .unwrap();
    first.save(&state(3)).unwrap();
    second_state.last_saved_at = 4;
    second.save(&second_state).unwrap();
    drop(first);
    let (first, restored) = StateFile::open_in_root::<Strategy>(root, identity()).unwrap();
    assert_eq!(restored, state(3));
    assert_eq!(first.load::<Strategy>().unwrap(), state(3));
    assert_eq!(second.load::<Strategy>().unwrap(), second_state);
}

#[test]
fn shared_root_keeps_each_account_exclusive() {
    let dir = TestDir::new("shared-account-lock");
    let root = Arc::new(StateRoot::create(dir.path()).unwrap());
    let store = StateFile::initialize_in_root(root.clone(), identity(), &state(1)).unwrap();
    assert!(matches!(
        StateFile::open_in_root::<Strategy>(root.clone(), identity()),
        Err(StoreError::LockHeld(_))
    ));
    assert!(StateFile::initialize_in_root(root.clone(), identity(), &state(1)).is_err());
    drop(store);
    assert!(StateFile::open_in_root::<Strategy>(root, identity()).is_ok());
}

#[test]
fn root_lock_lasts_until_the_last_guard_or_store_is_dropped() {
    let dir = TestDir::new("root-lifetime");
    let root = Arc::new(StateRoot::create(dir.path()).unwrap());
    let store = StateFile::initialize_in_root(root.clone(), identity(), &state(1)).unwrap();
    assert!(matches!(
        StateRoot::open(dir.path()),
        Err(StoreError::LockHeld(_))
    ));
    drop(root);
    assert!(matches!(
        StateRoot::create(dir.path()),
        Err(StoreError::LockHeld(_))
    ));
    assert!(matches!(
        StateFile::open::<Strategy>(dir.path(), identity()),
        Err(StoreError::LockHeld(_))
    ));
    drop(store);
    let root = Arc::new(StateRoot::open(dir.path()).unwrap());
    let (store, _) = StateFile::open_in_root::<Strategy>(root.clone(), identity()).unwrap();
    drop(store);
    assert!(matches!(
        StateRoot::open(dir.path()),
        Err(StoreError::LockHeld(_))
    ));
    drop(root);
    assert!(dir.path().join("runtime.lock").exists());
    assert!(dir.path().join("mock/account/account.lock").exists());
    assert!(StateRoot::open(dir.path()).is_ok());
}

#[test]
fn another_process_cannot_acquire_a_shared_root() {
    const CHILD_DIR: &str = "GRID_SHARED_ROOT_CHILD_DIR";
    if let Some(root) = std::env::var_os(CHILD_DIR) {
        assert!(matches!(
            StateRoot::open(root),
            Err(StoreError::LockHeld(_))
        ));
        return;
    }
    let dir = TestDir::new("root-process-lock");
    let root = Arc::new(StateRoot::create(dir.path()).unwrap());
    let store = StateFile::initialize_in_root(root, identity(), &state(1)).unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "another_process_cannot_acquire_a_shared_root"])
        .env(CHILD_DIR, dir.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "child did not observe contention");
    assert_eq!(store.load::<Strategy>().unwrap(), state(1));
}

#[cfg(unix)]
#[test]
fn deleted_or_replaced_root_lock_blocks_all_shared_writers_and_new_accounts() {
    use std::os::unix::fs::PermissionsExt;
    for replace in [false, true] {
        let dir = TestDir::new("shared-root-replaced");
        let root = Arc::new(StateRoot::create(dir.path()).unwrap());
        let mut first = StateFile::initialize_in_root(root.clone(), identity(), &state(1)).unwrap();
        let mut second_state = state(2);
        second_state.identity.account_id = "second".into();
        let mut second = StateFile::initialize_in_root(
            root.clone(),
            second_state.identity.clone(),
            &second_state,
        )
        .unwrap();
        let lock = dir.path().join("runtime.lock");
        fs::remove_file(&lock).unwrap();
        if replace {
            fs::write(&lock, b"").unwrap();
            fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(first.load::<Strategy>().is_err());
        assert!(second.load::<Strategy>().is_err());
        assert!(first.save(&state(3)).is_err());
        assert!(second.save(&second_state).is_err());
        let mut third = state(3);
        third.identity.account_id = "third".into();
        assert!(
            StateFile::initialize_in_root(root.clone(), third.identity.clone(), &third).is_err()
        );
        assert!(!dir.path().join("mock/third").exists());
        drop(first);
        assert!(StateFile::open_in_root::<Strategy>(root, identity()).is_err());
    }
}

#[test]
fn opening_a_root_or_account_never_initializes_missing_state() {
    let dir = TestDir::new("shared-missing");
    let missing = dir.path().join("missing");
    assert!(matches!(
        StateRoot::open(&missing),
        Err(StoreError::MissingState)
    ));
    assert!(!missing.exists());
    let root = Arc::new(StateRoot::create(&missing).unwrap());
    assert!(matches!(
        StateFile::open_in_root::<Strategy>(root.clone(), identity()),
        Err(StoreError::MissingState)
    ));
    assert!(!missing.join("mock").exists());
    let store = StateFile::initialize_in_root(root.clone(), identity(), &state(1)).unwrap();
    let state_path = store.layout().state_path.clone();
    drop(store);
    fs::remove_file(&state_path).unwrap();
    assert!(matches!(
        StateFile::open_in_root::<Strategy>(root.clone(), identity()),
        Err(StoreError::MissingState)
    ));
    assert!(StateFile::initialize_in_root(root, identity(), &state(1)).is_err());
    assert!(!state_path.exists());
}

#[test]
fn shared_root_preserves_failed_save_barrier_and_requires_account_reopen() {
    let dir = TestDir::new("shared-failed-save");
    let root = Arc::new(StateRoot::create(dir.path()).unwrap());
    let mut store = StateFile::initialize_in_root(root.clone(), identity(), &state(1)).unwrap();
    assert!(
        store
            .save_with_fault(&state(2), SaveFault::AfterRename)
            .is_err()
    );
    assert!(matches!(
        store.save(&state(3)),
        Err(StoreError::StateReopenRequired)
    ));
    drop(store);
    let (mut store, restored) = StateFile::open_in_root::<Strategy>(root, identity()).unwrap();
    assert_eq!(restored, state(2));
    store.save(&state(3)).unwrap();
    assert_eq!(store.load::<Strategy>().unwrap(), state(3));
}
