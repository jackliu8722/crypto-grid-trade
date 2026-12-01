//! 数据目录布局、标识校验与权限（契约 C）。

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::error::StoreError;
use crate::snapshot::{SNAPSHOT_FILE, SNAPSHOT_PREVIOUS_FILE, SNAPSHOT_TMP_FILE};

/// 独占文件锁句柄；持有期间不关闭文件，进程退出时由 OS 释放。
pub struct FileLock {
    _file: File,
}

impl FileLock {
    /// 以独占、非阻塞方式取得锁；已被占用返回 `LockHeld`，不使用 PID 文件替代。
    pub fn acquire(path: &Path) -> Result<Self, StoreError> {
        let mut opts = OpenOptions::new();
        opts.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts
            .open(path)
            .map_err(|e| StoreError::Io(format!("open lock file {}: {e}", path.display())))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(StoreError::LockHeld(format!(
                "exclusive lock held: {}",
                path.display()
            ))),
            Err(std::fs::TryLockError::Error(e)) => {
                Err(StoreError::Io(format!("try_lock {}: {e}", path.display())))
            }
        }
    }
}

/// 校验目录标识：仅 ASCII 字母/数字/`_`/`-`，长度 1–64，天然拒绝路径穿越。
pub fn validate_id(id: &str) -> Result<(), StoreError> {
    let valid = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(StoreError::InvalidIdentifier(format!(
            "identifier must be 1-64 ASCII alphanumeric/_/- characters, got {id:?}"
        )))
    }
}

/// 一账户一本事实账的目录布局；`<exchange>/<account>/<market>` 三级标识。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataLayout {
    pub root: PathBuf,
    pub account_dir: PathBuf,
    pub journal_dir: PathBuf,
    pub quarantine_dir: PathBuf,
    pub runtime_lock_path: PathBuf,
    pub account_lock_path: PathBuf,
    pub snapshot_current: PathBuf,
    pub snapshot_previous: PathBuf,
    pub snapshot_tmp: PathBuf,
}

impl DataLayout {
    /// 单独规范化用户数据根；三个层级标识严格校验，不把数据根当标识。
    pub fn new(
        data_dir: impl Into<PathBuf>,
        exchange: &str,
        account: &str,
        market: &str,
    ) -> Result<Self, StoreError> {
        validate_id(exchange)?;
        validate_id(account)?;
        validate_id(market)?;
        let root = data_dir.into();
        let account_dir = root.join(exchange).join(account).join(market);
        Ok(Self {
            journal_dir: account_dir.join("journal"),
            quarantine_dir: account_dir.join("quarantine"),
            runtime_lock_path: root.join("runtime.lock"),
            account_lock_path: account_dir.join("account.lock"),
            snapshot_current: account_dir.join(SNAPSHOT_FILE),
            snapshot_previous: account_dir.join(SNAPSHOT_PREVIOUS_FILE),
            snapshot_tmp: account_dir.join(SNAPSHOT_TMP_FILE),
            account_dir,
            root,
        })
    }

    /// 创建数据目录（0700）与日志/隔离子目录；已存在时保留原内容。
    /// 数据根由用户指定，只创建、不改写其权限，避免影响外部目录。
    pub fn create_dirs(&self) -> Result<(), StoreError> {
        fs::create_dir_all(&self.root)
            .map_err(|e| StoreError::Io(format!("create data root: {e}")))?;
        create_dir_mode(&self.account_dir)?;
        create_dir_mode(&self.journal_dir)?;
        create_dir_mode(&self.quarantine_dir)?;
        Ok(())
    }
}

fn create_dir_mode(path: &Path) -> Result<(), StoreError> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|e| StoreError::Io(format!("create dir {}: {e}", path.display())))?;
    // 已存在目录也要保证 0700。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path)
            .map_err(|e| StoreError::Io(format!("stat dir {}: {e}", path.display())))?
            .permissions();
        perms.set_mode(0o700);
        fs::set_permissions(path, perms)
            .map_err(|e| StoreError::Io(format!("chmod dir {}: {e}", path.display())))?;
    }
    Ok(())
}
