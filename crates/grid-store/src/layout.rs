//! 数据目录布局、标识校验与权限（契约 C）。

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::error::StoreError;
use crate::snapshot::{SNAPSHOT_FILE, SNAPSHOT_PREVIOUS_FILE, SNAPSHOT_TMP_FILE, sync_dir};

/// 独占文件锁句柄；持有期间不关闭文件，进程退出时由 OS 释放。
pub struct FileLock {
    _file: File,
}

impl FileLock {
    /// 检查路径仍指向本句柄锁定的文件，防止删锁文件后继续保存。
    pub(crate) fn verify_path(&self, path: &Path) -> Result<(), StoreError> {
        let current = fs::symlink_metadata(path)
            .map_err(|_| StoreError::LockHeld("lock path missing".into()))?;
        if !current.is_file() || current.file_type().is_symlink() {
            return Err(StoreError::LockHeld("lock path replaced".into()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let held = self
                ._file
                .metadata()
                .map_err(|_| StoreError::LockHeld("cannot inspect held lock".into()))?;
            if current.dev() != held.dev() || current.ino() != held.ino() || current.nlink() != 1 {
                return Err(StoreError::LockHeld("lock path replaced".into()));
            }
        }
        Ok(())
    }

    /// 以独占、非阻塞方式取得锁；已被占用返回 `LockHeld`，不使用 PID 文件替代。
    pub fn acquire(path: &Path) -> Result<Self, StoreError> {
        let file = create_private_file(path, false)?;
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
    /// 新建的每一级目录都同步自身与父目录：首批提交被确认前，目录项必须已持久化。
    pub fn create_dirs(&self) -> Result<(), StoreError> {
        let root_existed = self.root.exists();
        fs::create_dir_all(&self.root)
            .map_err(|e| StoreError::Io(format!("create data root: {e}")))?;
        if !root_existed {
            sync_parent(&self.root)?;
        }
        let relative = self.account_dir.strip_prefix(&self.root).map_err(|_| {
            StoreError::Io(format!(
                "account dir {} is not under data root {}",
                self.account_dir.display(),
                self.root.display()
            ))
        })?;
        let mut current = self.root.clone();
        for component in relative.components() {
            current.push(component.as_os_str());
            create_dir_mode(&current)?;
        }
        create_dir_mode(&self.journal_dir)?;
        create_dir_mode(&self.quarantine_dir)?;
        Ok(())
    }
}

/// 以 0600 创建或打开状态文件；已存在文件也校正为 0600（契约 C3）。
pub(crate) fn create_private_file(path: &Path, truncate: bool) -> Result<File, StoreError> {
    let file = private_options(false, truncate)
        .open(path)
        .map_err(|e| StoreError::Io(format!("open state file {}: {e}", path.display())))?;
    enforce_private(&file, path)?;
    Ok(file)
}

/// 状态文件的打开选项：新建即 0600，不受进程 umask 影响。
pub(crate) fn private_options(append: bool, truncate: bool) -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true);
    if append {
        opts.append(true);
    }
    if truncate {
        opts.truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts
}

/// 已存在的状态文件同样必须是 0600，否则校正。
pub(crate) fn enforce_private(file: &File, path: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = file
            .metadata()
            .map_err(|e| StoreError::Io(format!("stat state file {}: {e}", path.display())))?;
        if metadata.permissions().mode() & 0o777 != 0o600 {
            let mut perms = metadata.permissions();
            perms.set_mode(0o600);
            file.set_permissions(perms)
                .map_err(|e| StoreError::Io(format!("chmod state file {}: {e}", path.display())))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (file, path);
    Ok(())
}

/// 校验已有状态文件与目录权限（目录 0700、文件 0600），不满足则错误保护。
pub fn verify_permissions(layout: &DataLayout) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for dir in [
            &layout.account_dir,
            &layout.journal_dir,
            &layout.quarantine_dir,
        ] {
            if !dir.exists() {
                continue;
            }
            let mode = fs::metadata(dir)
                .map_err(|e| StoreError::Io(format!("stat dir {}: {e}", dir.display())))?
                .permissions()
                .mode()
                & 0o777;
            if mode != 0o700 {
                return Err(StoreError::Permission(format!(
                    "{} is {mode:o}, expected 700",
                    dir.display()
                )));
            }
        }
        let mut files: Vec<PathBuf> = vec![
            layout.runtime_lock_path.clone(),
            layout.account_lock_path.clone(),
            layout.snapshot_current.clone(),
            layout.snapshot_previous.clone(),
            layout.snapshot_tmp.clone(),
        ];
        for dir in [&layout.journal_dir, &layout.quarantine_dir] {
            if !dir.exists() {
                continue;
            }
            for entry in fs::read_dir(dir)
                .map_err(|e| StoreError::Io(format!("read dir {}: {e}", dir.display())))?
            {
                files.push(
                    entry
                        .map_err(|e| StoreError::Io(format!("read dir entry: {e}")))?
                        .path(),
                );
            }
        }
        for file in files {
            if !file.exists() {
                continue;
            }
            let mode = fs::metadata(&file)
                .map_err(|e| StoreError::Io(format!("stat file {}: {e}", file.display())))?
                .permissions()
                .mode()
                & 0o777;
            if mode != 0o600 {
                return Err(StoreError::Permission(format!(
                    "{} is {mode:o}, expected 600",
                    file.display()
                )));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = layout;
    Ok(())
}

/// 创建（非递归）单级 0700 目录；新建时同步该目录及其父目录，使目录项在
/// 任何文件提交被确认之前已经持久化。已存在目录只校正权限。
pub(crate) fn create_dir_mode(path: &Path) -> Result<(), StoreError> {
    create_dir_mode_with_sync(path, sync_dir)
}

pub(crate) fn create_dir_mode_with_sync(
    path: &Path,
    mut sync: impl FnMut(&Path) -> Result<(), StoreError>,
) -> Result<(), StoreError> {
    let existed = path.exists();
    if !existed {
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(path)
            .map_err(|e| StoreError::Io(format!("create dir {}: {e}", path.display())))?;
        sync(path)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            sync(parent)?;
        }
    }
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

/// 同步 `path` 的父目录，使 `path` 自身的目录项持久化；无父目录时忽略。
fn sync_parent(path: &Path) -> Result<(), StoreError> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => sync_dir(parent),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_dirs_builds_the_full_chain() {
        let root = std::env::temp_dir().join(format!(
            "grid-store-layout-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = fs::remove_dir_all(&root);
        let layout = DataLayout::new(&root, "sim", "acct-1", "BTCUSDT").unwrap();
        layout.create_dirs().unwrap();
        layout.create_dirs().unwrap();
        assert!(layout.quarantine_dir.is_dir());
        assert!(layout.journal_dir.is_dir());
        let _ = fs::remove_dir_all(&root);
    }
}
