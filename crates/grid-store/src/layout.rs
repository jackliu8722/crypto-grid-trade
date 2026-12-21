//! 数据目录布局、标识校验、私有文件锁与目录同步。

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::path::Path;

use crate::error::StoreError;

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

/// 以 0600 创建或打开状态文件；已存在文件也校正为 0600。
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

/// 创建（非递归）单级 0700 目录；新建时同步该目录及其父目录，使目录项在
/// 任何文件提交被确认之前已经持久化。已存在目录只校正权限。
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

pub(crate) fn sync_dir(dir: &Path) -> Result<(), StoreError> {
    File::open(dir)
        .map_err(|e| StoreError::Io(format!("open state dir: {e}")))?
        .sync_all()
        .map_err(|e| StoreError::Io(format!("sync state dir: {e}")))
}
