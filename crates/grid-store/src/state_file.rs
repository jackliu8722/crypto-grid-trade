//! 单账户 JSON 状态文件。不解释策略算法；调用方提供完整、可反序列化的负载类型。
//! 旧账本不迁移；失败后必须重新打开并核实实际文件，不能继续确认交易提交。
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
    fn check_state_files(&self, identity: &AccountIdentity) -> Result<(), StoreError> {
        verify_mode(&self.exchange_dir, 0o700)?;
        verify_mode(&self.account_dir, 0o700)?;
        for path in [
            &self.state_path,
            &self.initialized_path,
            &self.temp_path,
            &self.runtime_lock_path,
            &self.account_lock_path,
        ] {
            // 临时文件可能正在被原子重命名；一次 metadata 检查避免正常提交造成误报。
            if let Some(metadata) = plain_file_metadata(path)? {
                verify_metadata_mode(&metadata, 0o600)?;
            }
        }
        let bytes = fs::read(&self.initialized_path)
            .map_err(|_| StoreError::StateCorrupt("initialization marker missing".into()))?;
        let recorded: AccountIdentity = serde_json::from_slice(&bytes)
            .map_err(|_| StoreError::StateCorrupt("invalid initialization marker".into()))?;
        if &recorded != identity {
            return Err(StoreError::StateIdentityMismatch);
        }
        Ok(())
    }
}

/// 只读取已原子提交的账户状态；不取得写锁、不创建或修改文件。
/// 临时文件仅校验安全属性，不解析或提升；策略负载的业务校验仍由调用方负责。
pub fn read_committed_state<T: DeserializeOwned>(
    root: impl Into<PathBuf>,
    identity: AccountIdentity,
) -> Result<AccountState<T>, StoreError> {
    let layout = AccountStateLayout::new(root, &identity)?;
    layout.check_directories()?;
    if !layout.account_dir.exists() {
        return Err(StoreError::MissingState);
    }
    layout.check_entries()?;
    // 初始化必然留下这两个文件；只读入口不能通过创建它们修补不完整目录。
    for path in [&layout.runtime_lock_path, &layout.account_lock_path] {
        fs::symlink_metadata(path).map_err(|_| io("inspect existing state lock"))?;
    }
    layout.check_state_files(&identity)?;
    read_state(&layout.state_path, &identity)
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

/// 一份数据根的一把进程独占锁；同进程账户通过 `Arc` 共享，路径不由调用方另行指定。
pub struct StateRoot {
    root: PathBuf,
    runtime_lock: FileLock,
}
impl StateRoot {
    /// 允许创建缺失的数据根，但不初始化任何账户。
    pub fn create(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Self::create_with_sync(root.into(), sync_dir)
    }
    fn create_with_sync(
        root: PathBuf,
        mut sync: impl FnMut(&Path) -> Result<(), StoreError>,
    ) -> Result<Self, StoreError> {
        check_root_directory(&root)?;
        create_state_root(&root, &mut sync)?;
        Self::open(root)
    }
    /// 只打开已存在的数据根，不创建根目录或账户状态。
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        check_root_directory(&root)?;
        if !root.exists() {
            return Err(StoreError::MissingState);
        }
        let path = root.join("runtime.lock");
        plain_file(&path)?;
        let runtime_lock = FileLock::acquire(&path)?;
        let guard = Self { root, runtime_lock };
        guard.check_locked_file()?;
        Ok(guard)
    }
    /// Derive an account layout from this held root; never accept a second root path.
    pub fn account_layout(
        &self,
        identity: &AccountIdentity,
    ) -> Result<AccountStateLayout, StoreError> {
        self.check_locked_file()?;
        let layout = AccountStateLayout::new(self.root.clone(), identity)?;
        layout.check_directories()?;
        Ok(layout)
    }
    fn check_locked_file(&self) -> Result<(), StoreError> {
        check_root_directory(&self.root)?;
        let path = self.root.join("runtime.lock");
        plain_file(&path)?;
        self.runtime_lock.verify_path(&path)?;
        verify_mode(&path, 0o600)
    }
}

pub struct StateFile {
    layout: AccountStateLayout,
    identity: AccountIdentity,
    root: Arc<StateRoot>,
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
        let root = Arc::new(StateRoot::create_with_sync(layout.root.clone(), &mut sync)?);
        Self::initialize_locked(root, layout, identity, state, sync)
    }
    /// 共享进程根锁，仍为每个账户取得独占锁；只允许显式初始化空账户目录。
    pub fn initialize_in_root<T: Serialize>(
        root: Arc<StateRoot>,
        identity: AccountIdentity,
        state: &AccountState<T>,
    ) -> Result<Self, StoreError> {
        let layout = AccountStateLayout::new(root.root.clone(), &identity)?;
        state.validate(&identity)?;
        serialize(state)?;
        layout.check_directories()?;
        Self::initialize_locked(root, layout, identity, state, sync_dir)
    }
    fn initialize_locked<T: Serialize>(
        root: Arc<StateRoot>,
        layout: AccountStateLayout,
        identity: AccountIdentity,
        state: &AccountState<T>,
        mut sync: impl FnMut(&Path) -> Result<(), StoreError>,
    ) -> Result<Self, StoreError> {
        root.check_locked_file()?;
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
        // 等待账户锁期间可能已有另一初始化完成；持锁后必须重新确认空账户。
        root.check_locked_file()?;
        layout.check_directories()?;
        account_lock.verify_path(&layout.account_lock_path)?;
        for entry in fs::read_dir(&layout.account_dir)
            .map_err(|_| io("read locked initialization directory"))?
        {
            let entry = entry.map_err(|_| io("read locked initialization entry"))?;
            if entry.file_name() != ACCOUNT_LOCK {
                return Err(StoreError::IncompatibleStateDirectory);
            }
        }
        let mut store = Self {
            layout,
            identity,
            root,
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
        let root = Arc::new(StateRoot::open(layout.root.clone())?);
        Self::open_locked(root, layout, identity)
    }
    /// 使用同一进程根锁打开已有账户；不创建空状态，不提升临时文件。
    pub fn open_in_root<T: DeserializeOwned>(
        root: Arc<StateRoot>,
        identity: AccountIdentity,
    ) -> Result<(Self, AccountState<T>), StoreError> {
        root.check_locked_file()?;
        let layout = AccountStateLayout::new(root.root.clone(), &identity)?;
        layout.check_directories()?;
        if !layout.account_dir.exists() {
            return Err(StoreError::MissingState);
        }
        layout.check_entries()?;
        if !layout.state_path.exists() {
            return Err(StoreError::MissingState);
        }
        Self::open_locked(root, layout, identity)
    }
    fn open_locked<T: DeserializeOwned>(
        root: Arc<StateRoot>,
        layout: AccountStateLayout,
        identity: AccountIdentity,
    ) -> Result<(Self, AccountState<T>), StoreError> {
        let account_lock = FileLock::acquire(&layout.account_lock_path)?;
        let store = Self {
            layout,
            identity,
            root,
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
        read_state(&self.layout.state_path, &self.identity)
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
        self.root.check_locked_file()?;
        self.account_lock
            .verify_path(&self.layout.account_lock_path)?;
        self.layout.check_state_files(&self.identity)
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
fn read_state<T: DeserializeOwned>(
    path: &Path,
    identity: &AccountIdentity,
) -> Result<AccountState<T>, StoreError> {
    let bytes = fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            StoreError::MissingState
        } else {
            io("read account state")
        }
    })?;
    // 不回传解析器上下文，避免损坏负载中的私有内容进入错误日志。
    let state: AccountState<T> = serde_json::from_slice(&bytes)
        .map_err(|_| StoreError::StateCorrupt("invalid or incomplete JSON state".into()))?;
    state.validate(identity)?;
    Ok(state)
}
fn check_root_directory(root: &Path) -> Result<(), StoreError> {
    if let Ok(meta) = fs::symlink_metadata(root)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(StoreError::StateCorrupt(
            "state directory is not a plain directory".into(),
        ));
    }
    Ok(())
}
fn create_state_root(
    root: &Path,
    mut sync: impl FnMut(&Path) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    fs::create_dir_all(root).map_err(|_| io("create data directory"))?;
    // 启动时提供的数据目录就是操作范围；外层路径由启动环境管理。
    sync(root)
}
fn serialize<T: Serialize>(state: &AccountState<T>) -> Result<Vec<u8>, StoreError> {
    serde_json::to_vec(state)
        .map_err(|_| StoreError::StateCorrupt("state serialization failed".into()))
}
fn io(operation: &str) -> StoreError {
    StoreError::Io(operation.into())
}
fn plain_file(path: &Path) -> Result<(), StoreError> {
    plain_file_metadata(path).map(|_| ())
}
fn plain_file_metadata(path: &Path) -> Result<Option<fs::Metadata>, StoreError> {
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
            Ok(Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(io("inspect state entry")),
    }
}
fn verify_mode(path: &Path, mode: u32) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        let metadata = fs::metadata(path).map_err(|_| io("inspect state permissions"))?;
        verify_metadata_mode(&metadata, mode)?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}
fn verify_metadata_mode(metadata: &fs::Metadata, mode: u32) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o777 != mode {
            return Err(StoreError::Permission(
                "state entry has excessive permissions".into(),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = (metadata, mode);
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
    fn state_root_only_syncs_the_supplied_data_directory() {
        let dir = TestDir::new();
        let root = dir.0.join("new-parent/data");
        let mut synced = vec![];
        create_state_root(&root, |path| {
            assert_eq!(path, root);
            assert!(root.is_dir());
            sync_dir(path)?;
            synced.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(synced, vec![root]);
    }

    #[test]
    fn state_root_sync_failure_is_returned_before_account_files_are_created() {
        let dir = TestDir::new();
        let root = dir.0.join("new-parent/data");
        let mut calls = 0;
        assert!(
            create_state_root(&root, |path| {
                assert_eq!(path, root);
                calls += 1;
                Err(io("injected data directory sync failure"))
            })
            .is_err()
        );
        assert_eq!(calls, 1);
        assert!(root.is_dir());
        assert!(!root.join("runtime.lock").exists());
    }

    #[test]
    fn state_root_retry_reconfirms_the_supplied_directory() {
        let dir = TestDir::new();
        let root = dir.0.join("new-parent/data");
        assert!(create_state_root(&root, |_| Err(io("injected sync failure"))).is_err());
        assert!(root.is_dir());
        let mut synced = vec![];
        create_state_root(&root, |path| {
            sync_dir(path)?;
            synced.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(synced, vec![root]);
    }

    #[test]
    fn existing_data_directory_does_not_require_syncing_external_paths() {
        let dir = TestDir::new();
        let root = dir.0.join("data");
        fs::create_dir(&root).unwrap();
        let mut synced = vec![];
        create_state_root(&root, |path| {
            sync_dir(path)?;
            synced.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(synced, vec![root]);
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

    #[test]
    fn concurrent_initialization_never_overwrites_an_account_completed_while_waiting() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = TestDir::new();
        let root = Arc::new(StateRoot::create(&dir.0).unwrap());
        let identity = AccountIdentity {
            exchange_id: "mock".into(),
            account_id: "account".into(),
        };
        let layout = AccountStateLayout::new(&dir.0, &identity).unwrap();
        let (paused_tx, paused_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let first_root = root.clone();
        let first_identity = identity.clone();
        let account = layout.account_dir.clone();
        let worker = std::thread::spawn(move || {
            let state: AccountState<()> =
                AccountState::new(first_identity.clone(), BTreeMap::new(), 1);
            let mut paused = false;
            StateFile::initialize_locked(first_root, layout, first_identity, &state, |path| {
                if path == account && !paused {
                    paused = true;
                    paused_tx.send(()).unwrap();
                    resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                }
                sync_dir(path)
            })
        });
        paused_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let completed = AccountState::<()>::new(identity.clone(), BTreeMap::new(), 2);
        let store =
            StateFile::initialize_in_root(root.clone(), identity.clone(), &completed).unwrap();
        drop(store);
        resume_tx.send(()).unwrap();
        let late_result = worker.join().unwrap();
        let accepted = late_result.is_ok();
        drop(late_result);
        let (_, restored) = StateFile::open_in_root::<()>(root, identity).unwrap();
        assert!(
            !accepted,
            "late initializer overwrote completed state: {restored:?}"
        );
        assert_eq!(restored, completed);
    }
}
