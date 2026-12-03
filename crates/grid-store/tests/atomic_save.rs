mod state_support;
use grid_store::state_file::{SaveFault, StateFile};
use state_support::*;
use std::fs;

#[test]
fn every_interruption_keeps_one_complete_state_and_blocks_further_saves_until_reopen() {
    for fault in [
        SaveFault::TempWrite,
        SaveFault::TempSync,
        SaveFault::BeforeRename,
        SaveFault::AfterRename,
        SaveFault::DirectorySync,
    ] {
        let dir = TestDir::new(&format!("{fault:?}"));
        let old = state(1);
        let new = state(2);
        let mut store = StateFile::initialize(dir.path(), identity(), &old).unwrap();
        assert!(store.save_with_fault(&new, fault).is_err());
        assert!(store.save(&state(3)).is_err());
        let actual = store.load::<Strategy>().unwrap();
        if matches!(fault, SaveFault::AfterRename | SaveFault::DirectorySync) {
            assert_eq!(actual, new);
        } else {
            assert_eq!(actual, old);
        }
        let expected = actual.clone();
        drop(store);
        let (mut reopened, restored) = StateFile::open::<Strategy>(dir.path(), identity()).unwrap();
        assert_eq!(restored, expected);
        reopened.save(&state(4)).unwrap();
        assert_eq!(reopened.load::<Strategy>().unwrap(), state(4));
    }
}

#[test]
fn current_state_is_never_removed_during_repeated_replacements() {
    let dir = TestDir::new("replace");
    let mut store = StateFile::initialize(dir.path(), identity(), &state(0)).unwrap();
    for at in 1..8 {
        store.save(&state(at)).unwrap();
        assert_eq!(store.load::<Strategy>().unwrap(), state(at));
        assert!(!store.layout().temp_path.exists());
    }
}

#[test]
fn real_temp_write_failure_does_not_damage_current_or_remove_foreign_entry() {
    let dir = TestDir::new("write-error");
    let mut store = StateFile::initialize(dir.path(), identity(), &state(1)).unwrap();
    fs::create_dir(&store.layout().temp_path).unwrap();
    assert!(store.save(&state(2)).is_err());
    let current: grid_store::state_file::AccountState<Strategy> =
        serde_json::from_slice(&fs::read(&store.layout().state_path).unwrap()).unwrap();
    assert_eq!(current, state(1));
    assert!(store.layout().temp_path.is_dir());
}
