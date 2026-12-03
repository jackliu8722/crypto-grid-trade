//! 单账户 JSON 状态文件。不解释策略算法；调用方提供完整、可反序列化的负载类型。
//! 旧账本不迁移；失败后必须重新打开并核实实际文件，不能继续确认交易提交。
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::{DeserializeOwned, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::StoreError;
use crate::layout::{FileLock, create_dir_mode_with_sync, create_private_file, validate_id};
use crate::snapshot::sync_dir;

pub const STATE_SCHEMA_VERSION: u32 = 1;
const STATE_FILE: &str = "state.json";
const TEMP_FILE: &str = "state.json.tmp";
const INITIALIZED_FILE: &str = "initialized";
const ACCOUNT_LOCK: &str = "account.lock";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountIdentity {
    pub exchange_id: String,
    pub account_id: String,
}
impl AccountIdentity {
    fn validate(&self) -> Result<(), StoreError> {
        validate_id(&self.exchange_id)?;
        validate_id(&self.account_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountState<T> {
    pub schema_version: u32,
    pub identity: AccountIdentity,
    /// 稳定交易对标识 → 完整策略状态；重复键不能静默覆盖旧持仓。
    #[serde(
        deserialize_with = "unique_strategies",
        bound(deserialize = "T: Deserialize<'de>")
    )]
    pub strategies: BTreeMap<String, T>,
    pub last_saved_at: u64,
}
impl<T> AccountState<T> {
    pub fn new(
        identity: AccountIdentity,
        strategies: BTreeMap<String, T>,
        last_saved_at: u64,
    ) -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            identity,
            strategies,
            last_saved_at,
        }
    }
    fn validate(&self, expected: &AccountIdentity) -> Result<(), StoreError> {
        if self.schema_version != STATE_SCHEMA_VERSION {
            return Err(StoreError::UnknownSchemaVersion {
                version: self.schema_version,
            });
        }
        self.identity.validate()?;
        if &self.identity != expected {
            return Err(StoreError::StateIdentityMismatch);
        }
        for id in self.strategies.keys() {
            validate_id(id)?;
        }
        Ok(())
    }
}
fn unique_strategies<'de, D, T>(deserializer: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Unique<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Unique<T> {
        type Value = BTreeMap<String, T>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unique strategy identifiers")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut values = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, T>()? {
                if values.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate strategy identifier"));
                }
            }
            Ok(values)
        }
    }
    deserializer.deserialize_map(Unique(std::marker::PhantomData))
}

/// 不按单交易对分文件；与旧 DataLayout 分开，不改变旧账本路径。
#[derive(Clone, Debug)]
pub struct AccountStateLayout {
    pub root: PathBuf,
    pub exchange_dir: PathBuf,
    pub account_dir: PathBuf,
    pub state_path: PathBuf,
    pub temp_path: PathBuf,
    pub initialized_path: PathBuf,
    pub runtime_lock_path: PathBuf,
    pub account_lock_path: PathBuf,
}
impl AccountStateLayout {
    pub fn new(root: impl Into<PathBuf>, identity: &AccountIdentity) -> Result<Self, StoreError> {
        identity.validate()?;
        let root = root.into();
        let exchange_dir = root.join(&identity.exchange_id);
        let account_dir = exchange_dir.join(&identity.account_id);
        Ok(Self {
            state_path: account_dir.join(STATE_FILE),
            temp_path: account_dir.join(TEMP_FILE),
            initialized_path: account_dir.join(INITIALIZED_FILE),
            account_lock_path: account_dir.join(ACCOUNT_LOCK),
            runtime_lock_path: root.join("runtime.lock"),
            root,
            exchange_dir,
            account_dir,
        })
    }
    fn check_directories(&self) -> Result<(), StoreError> {
        for dir in [&self.root, &self.exchange_dir, &self.account_dir] {
            if let Ok(meta) = fs::symlink_metadata(dir)
                && (meta.file_type().is_symlink() || !meta.is_dir())
            {
                return Err(StoreError::StateCorrupt(
                    "state directory is not a plain directory".into(),
                ));
            }
        }
        Ok(())
    }
    fn check_entries(&self) -> Result<(), StoreError> {
        self.check_directories()?;
        for entry in fs::read_dir(&self.account_dir).map_err(|_| io("read account directory"))? {
            let entry = entry.map_err(|_| io("read account entry"))?;
            let name = entry.file_name();
            if ![STATE_FILE, TEMP_FILE, INITIALIZED_FILE, ACCOUNT_LOCK]
                .iter()
                .any(|s| name == *s)
            {
                return Err(StoreError::IncompatibleStateDirectory);
            }
            plain_file(&entry.path())?;
        }
        plain_file(&self.runtime_lock_path)
    }
}

/// 故障注入只会令保存失败，不能绕过写入或持久化确认。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveFault {
    TempWrite,
    TempSync,
    BeforeRename,
    AfterRename,
    DirectorySync,
}

pub struct StateFile {
    layout: AccountStateLayout,
    identity: AccountIdentity,
    runtime_lock: FileLock,
    account_lock: FileLock,
    failed: bool,
    has_state: bool,
}
impl StateFile {
    /// 仅空账户目录允许显式初始化；先持久化初始化标记，失败后不把账户当全新。
    pub fn initialize<T: Serialize>(
        root: impl Into<PathBuf>,
        identity: AccountIdentity,
        state: &AccountState<T>,
    ) -> Result<Self, StoreError> {
        Self::initialize_with_sync(root, identity, state, sync_dir)
    }
    fn initialize_with_sync<T: Serialize>(
        root: impl Into<PathBuf>,
        identity: AccountIdentity,
        state: &AccountState<T>,
        mut sync: impl FnMut(&Path) -> Result<(), StoreError>,
    ) -> Result<Self, StoreError> {
        let layout = AccountStateLayout::new(root, &identity)?;
        state.validate(&identity)?;
        // 序列化先于写入，避免不可序列化负载留下初始化痕迹。
        serialize(state)?;
        layout.check_directories()?;
        create_state_root(&layout.root, &mut sync)?;
        plain_file(&layout.runtime_lock_path)?;
        let runtime_lock = FileLock::acquire(&layout.runtime_lock_path)?;
        if layout.account_dir.exists()
            && fs::read_dir(&layout.account_dir)
                .map_err(|_| io("read initialization directory"))?
                .next()
                .is_some()
        {
            return Err(StoreError::IncompatibleStateDirectory);
        }
        create_dir_mode_with_sync(&layout.exchange_dir, &mut sync)?;
        create_dir_mode_with_sync(&layout.account_dir, &mut sync)?;
        let account_lock = FileLock::acquire(&layout.account_lock_path)?;
        let mut store = Self {
            layout,
            identity,
            runtime_lock,
            account_lock,
            failed: false,
            has_state: false,
        };
        let marker = serde_json::to_vec(&store.identity)
            .map_err(|_| StoreError::StateCorrupt("serialize identity".into()))?;
        let mut file = create_private_file(&store.layout.initialized_path, false)?;
        file.write_all(&marker)
            .map_err(|_| io("write initialization marker"))?;
        file.sync_all()
            .map_err(|_| io("sync initialization marker"))?;
        sync(&store.layout.account_dir)?;
        // 既有空账户目录也可能是创建后同步失败的残留，必须确认其父目录项。
        sync(&store.layout.exchange_dir)?;
        sync(&store.layout.root)?;
        store.save(state)?;
        Ok(store)
    }
    /// 已有账户必须存在有效状态与初始化标记，不创建空仓，不提升未确认临时文件。
    pub fn open<T: DeserializeOwned>(
        root: impl Into<PathBuf>,
        identity: AccountIdentity,
    ) -> Result<(Self, AccountState<T>), StoreError> {
        let layout = AccountStateLayout::new(root, &identity)?;
        layout.check_directories()?;
        if !layout.account_dir.exists() {
            return Err(StoreError::MissingState);
        }
        layout.check_entries()?;
        if !layout.state_path.exists() {
            return Err(StoreError::MissingState);
        }
        let runtime_lock = FileLock::acquire(&layout.runtime_lock_path)?;
        let account_lock = FileLock::acquire(&layout.account_lock_path)?;
        let store = Self {
            layout,
            identity,
            runtime_lock,
            account_lock,
            failed: false,
            has_state: true,
        };
        let state = store.load()?;
        Ok((store, state))
    }
    pub fn layout(&self) -> &AccountStateLayout {
        &self.layout
    }
    pub fn load<T: DeserializeOwned>(&self) -> Result<AccountState<T>, StoreError> {
        self.check_locked_files()?;
        let bytes = fs::read(&self.layout.state_path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                StoreError::MissingState
            } else {
                io("read account state")
            }
        })?;
        // 不回传解析器上下文，避免损坏负载中的私有内容进入错误日志。
        let state: AccountState<T> = serde_json::from_slice(&bytes)
            .map_err(|_| StoreError::StateCorrupt("invalid or incomplete JSON state".into()))?;
        state.validate(&self.identity)?;
        Ok(state)
    }
    pub fn save<T: Serialize>(&mut self, state: &AccountState<T>) -> Result<(), StoreError> {
        self.save_inner(state, None)
    }
    pub fn save_with_fault<T: Serialize>(
        &mut self,
        state: &AccountState<T>,
        fault: SaveFault,
    ) -> Result<(), StoreError> {
        self.save_inner(state, Some(fault))
    }
    fn save_inner<T: Serialize>(
        &mut self,
        state: &AccountState<T>,
        fault: Option<SaveFault>,
    ) -> Result<(), StoreError> {
        if self.failed {
            return Err(StoreError::StateReopenRequired);
        }
        state.validate(&self.identity)?;
        let bytes = serialize(state)?;
        let result = self.write_atomic(&bytes, fault);
        if result.is_err() {
            self.failed = true;
        } else {
            self.has_state = true;
        }
        result
    }
    fn check_locked_files(&self) -> Result<(), StoreError> {
        self.layout.check_entries()?;
        self.runtime_lock
            .verify_path(&self.layout.runtime_lock_path)?;
        self.account_lock
            .verify_path(&self.layout.account_lock_path)?;
        verify_mode(&self.layout.exchange_dir, 0o700)?;
        verify_mode(&self.layout.account_dir, 0o700)?;
        for path in [
            &self.layout.state_path,
            &self.layout.initialized_path,
            &self.layout.temp_path,
            &self.layout.runtime_lock_path,
            &self.layout.account_lock_path,
        ] {
            if path.exists() {
                verify_mode(path, 0o600)?;
            }
        }
        let bytes = fs::read(&self.layout.initialized_path)
            .map_err(|_| StoreError::StateCorrupt("initialization marker missing".into()))?;
        let recorded: AccountIdentity = serde_json::from_slice(&bytes)
            .map_err(|_| StoreError::StateCorrupt("invalid initialization marker".into()))?;
        if recorded != self.identity {
            return Err(StoreError::StateIdentityMismatch);
        }
        Ok(())
    }
    fn write_atomic(&self, bytes: &[u8], fault: Option<SaveFault>) -> Result<(), StoreError> {
        self.check_locked_files()?;
        if self.has_state && !self.layout.state_path.exists() {
            return Err(StoreError::MissingState);
        }
        let mut file = create_private_file(&self.layout.temp_path, true)?;
        if fault == Some(SaveFault::TempWrite) {
            file.write_all(&bytes[..bytes.len() / 2])
                .map_err(|_| io("write partial state temporary file"))?;
            return Err(io("injected temporary write failure"));
        }
        file.write_all(bytes)
            .map_err(|_| io("write state temporary file"))?;
        if fault == Some(SaveFault::TempSync) {
            return Err(io("injected temporary sync failure"));
        }
        file.sync_all()
            .map_err(|_| io("sync state temporary file"))?;
        drop(file);
        if fault == Some(SaveFault::BeforeRename) {
            return Err(io("injected failure before rename"));
        }
        fs::rename(&self.layout.temp_path, &self.layout.state_path)
            .map_err(|_| io("rename account state"))?;
        if fault == Some(SaveFault::AfterRename) {
            return Err(io("injected failure after rename"));
        }
        if fault == Some(SaveFault::DirectorySync) {
            return Err(io("injected state directory sync failure"));
        }
        sync_dir(&self.layout.account_dir)
    }
}
fn create_state_root(
    root: &Path,
    mut sync: impl FnMut(&Path) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    let ancestors: Vec<_> = root
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    for path in ancestors.into_iter().rev() {
        match fs::metadata(path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(io("state root ancestor is not a directory")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(path).map_err(|_| io("create state root directory"))?;
            }
            Err(_) => return Err(io("inspect state root ancestor")),
        }
        // 既有目录也可能来自中断的初始化，不能把“存在”当作目录项已刷盘。
        sync(path)?;
        if let Some(parent) = path.parent() {
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            sync(parent)?;
        }
    }
    Ok(())
}
fn serialize<T: Serialize>(state: &AccountState<T>) -> Result<Vec<u8>, StoreError> {
    serde_json::to_vec(state)
        .map_err(|_| StoreError::StateCorrupt("state serialization failed".into()))
}
fn io(operation: &str) -> StoreError {
    StoreError::Io(operation.into())
}
fn plain_file(path: &Path) -> Result<(), StoreError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(StoreError::StateCorrupt(
                    "state entry is not a plain file".into(),
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() != 1 {
                    return Err(StoreError::StateCorrupt(
                        "state entry is hard linked".into(),
                    ));
                }
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(io("inspect state entry")),
    }
}
fn verify_mode(path: &Path, mode: u32) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(path)
            .map_err(|_| io("inspect state permissions"))?
            .permissions()
            .mode()
            & 0o777
            != mode
        {
            return Err(StoreError::Permission(
                "state entry has excessive permissions".into(),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "grid-state-root-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn state_root_syncs_each_new_directory_and_its_parent_before_creating_descendants() {
        let dir = TestDir::new();
        let parent = dir.0.join("new-parent");
        let root = parent.join("data");
        let expected = vec![parent.clone(), dir.0.clone(), root.clone(), parent];
        let mut synced = vec![];
        create_state_root(&root, |path| {
            if path == expected[0] && !synced.contains(&expected[0]) {
                assert!(
                    !root.exists(),
                    "descendant created before parent was synced"
                );
            }
            sync_dir(path)?;
            synced.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert!(
            synced
                .windows(expected.len())
                .any(|paths| paths == expected)
        );
    }

    #[test]
    fn state_root_sync_failure_stops_before_creating_further_directories() {
        let probe = TestDir::new();
        let mut calls = 0;
        create_state_root(&probe.0.join("new-parent/data"), |path| {
            sync_dir(path)?;
            calls += 1;
            Ok(())
        })
        .unwrap();
        for failure in 0..calls {
            let dir = TestDir::new();
            let parent = dir.0.join("new-parent");
            let root = parent.join("data");
            let mut synced = vec![];
            let result = create_state_root(&root, |path| {
                synced.push(path.to_path_buf());
                if synced.len() == failure + 1 {
                    return Err(io("injected state root sync failure"));
                }
                sync_dir(path)
            });
            assert!(result.is_err(), "failure {failure} was ignored");
            assert_eq!(synced.len(), failure + 1);
            if failure + 1 < calls - 1 {
                assert!(
                    !root.exists(),
                    "created descendant after failed ancestor sync"
                );
            }
            assert!(!root.join("runtime.lock").exists());
        }
    }

    #[test]
    fn state_root_retry_confirms_ancestors_left_by_a_failed_sync() {
        let dir = TestDir::new();
        let parent = dir.0.join("new-parent");
        let root = parent.join("data");
        assert!(
            create_state_root(&root, |path| {
                if path == parent {
                    Err(io("injected sync failure"))
                } else {
                    sync_dir(path)
                }
            })
            .is_err()
        );
        assert!(parent.is_dir());
        assert!(!root.exists());
        let mut synced = vec![];
        create_state_root(&root, |path| {
            sync_dir(path)?;
            synced.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert!(
            synced
                .windows(2)
                .any(|paths| paths == [parent.clone(), dir.0.clone()]),
            "retry never confirmed the existing ancestor directory entry"
        );
    }

    #[test]
    fn state_root_confirms_an_existing_complete_path_before_initialization() {
        let dir = TestDir::new();
        let parent = dir.0.join("new-parent");
        let root = parent.join("data");
        fs::create_dir_all(&root).unwrap();
        let mut synced = vec![];
        create_state_root(&root, |path| {
            sync_dir(path)?;
            synced.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert!(
            synced
                .windows(2)
                .any(|paths| paths == [parent.clone(), dir.0.clone()])
        );
        assert!(
            synced
                .windows(2)
                .any(|paths| paths == [root.clone(), parent.clone()])
        );
    }

    #[test]
    fn initialization_confirms_the_parent_of_an_empty_residual_account_directory() {
        let dir = TestDir::new();
        let root = dir.0.join("data");
        let exchange = root.join("mock");
        let account = exchange.join("account");
        // A failed directory sync in create_dir_mode leaves exactly this empty path.
        fs::create_dir_all(&account).unwrap();
        let identity = AccountIdentity {
            exchange_id: "mock".into(),
            account_id: "account".into(),
        };
        let state: AccountState<()> = AccountState::new(identity.clone(), BTreeMap::new(), 1);
        let mut synced = vec![];
        let store = StateFile::initialize_with_sync(&root, identity, &state, |path| {
            sync_dir(path)?;
            synced.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(store.load::<()>().unwrap(), state);
        for required in [account, exchange, root] {
            assert!(
                synced.contains(&required),
                "unconfirmed directory: {required:?}"
            );
        }
    }

    #[test]
    fn initialization_retries_after_each_account_creation_sync_failure() {
        for fail_parent in [false, true] {
            let dir = TestDir::new();
            let root = dir.0.join("data");
            let exchange = root.join("mock");
            let account = exchange.join("account");
            let identity = AccountIdentity {
                exchange_id: "mock".into(),
                account_id: "account".into(),
            };
            let state: AccountState<()> = AccountState::new(identity.clone(), BTreeMap::new(), 1);
            let failure_path = if fail_parent { &exchange } else { &account };
            assert!(
                StateFile::initialize_with_sync(&root, identity.clone(), &state, |path| {
                    if account.exists() && path == failure_path {
                        return Err(io("injected account creation sync failure"));
                    }
                    sync_dir(path)
                })
                .is_err()
            );
            assert!(fs::read_dir(&account).unwrap().next().is_none());
            let mut synced = vec![];
            let store = StateFile::initialize_with_sync(&root, identity, &state, |path| {
                sync_dir(path)?;
                synced.push(path.to_path_buf());
                Ok(())
            })
            .unwrap();
            assert_eq!(store.load::<()>().unwrap(), state);
            for required in [&account, &exchange, &root] {
                assert!(
                    synced.contains(required),
                    "unconfirmed directory: {required:?}"
                );
            }
        }
    }
}
