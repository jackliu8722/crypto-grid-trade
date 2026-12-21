//! Local Unix domain socket control channel owned by `grid run` while holding `StateRoot`.
use std::fmt;
use std::path::Path;

use grid_store::layout::validate_id;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlRequest {
    StopStrategy { strategy_id: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopOutcome {
    Stopping,
    Stopped,
    UnknownStrategy,
    ReopenRequired,
    RuntimeError,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlResponse {
    pub status: StopOutcome,
}

/// Static categories only: never retain socket paths or raw OS errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlError {
    Bind,
    UnsupportedPlatform,
}
impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bind => f.write_str("cannot bind control socket"),
            Self::UnsupportedPlatform => f.write_str("control socket unsupported on this platform"),
        }
    }
}
impl std::error::Error for ControlError {}

/// Static categories only: never retain data_dir paths, socket paths or OS error text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlClientError {
    InvalidStrategyId,
    InvalidDataDir,
    RuntimeNotRunning,
    InvalidSocket,
    Timeout,
    Protocol,
    UnsupportedPlatform,
}
impl fmt::Display for ControlClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidStrategyId => f.write_str("invalid strategy id"),
            Self::InvalidDataDir => f.write_str("invalid data directory"),
            Self::RuntimeNotRunning => f.write_str("runtime not running"),
            Self::InvalidSocket => f.write_str("invalid control socket"),
            Self::Timeout => f.write_str("control channel timed out"),
            Self::Protocol => f.write_str("control channel protocol error"),
            Self::UnsupportedPlatform => f.write_str("control socket unsupported on this platform"),
        }
    }
}
impl std::error::Error for ControlClientError {}

pub const CONTROL_SOCKET_FILE: &str = "control.sock";

#[cfg(unix)]
mod imp {
    use super::*;
    use std::fs::{self, DirBuilder, Permissions};
    use std::future::Future;
    use std::io::ErrorKind;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixListener as StdUnixListener;
    use std::path::PathBuf;
    use std::time::Duration;

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};

    const MAX_LINE_BYTES: u64 = 1024;
    const SERVER_IO_TIMEOUT: Duration = Duration::from_secs(2);
    const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(5);
    const STAGING_DIR_NAME: &str = ".cs.tmp";

    pub struct ControlServer {
        path: PathBuf,
        listener: UnixListener,
        closed: bool,
    }

    pub struct ControlConnection {
        stream: UnixStream,
    }

    fn bind_std(data_dir: &Path) -> Result<(PathBuf, StdUnixListener), ControlError> {
        let dir_meta = fs::symlink_metadata(data_dir).map_err(|_| ControlError::Bind)?;
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return Err(ControlError::Bind);
        }
        let path = data_dir.join(CONTROL_SOCKET_FILE);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                let ft = meta.file_type();
                if ft.is_symlink() || !ft.is_socket() || meta.nlink() != 1 {
                    return Err(ControlError::Bind);
                }
                fs::remove_file(&path).map_err(|_| ControlError::Bind)?;
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(ControlError::Bind),
        }

        // Bind inside a private `0700` staging directory, set `0600` before publishing, then
        // atomically rename to `<data_dir>/control.sock`. The staging path `<data_dir>/.cs.tmp/s`
        // is shorter than `<data_dir>/control.sock` so macOS 104-byte sun_path stays safe.
        let staging_dir = data_dir.join(STAGING_DIR_NAME);
        match fs::symlink_metadata(&staging_dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(ControlError::Bind);
                }
                let _ = fs::remove_file(staging_dir.join("s"));
                fs::remove_dir(&staging_dir).map_err(|_| ControlError::Bind)?;
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(ControlError::Bind),
        }
        DirBuilder::new()
            .mode(0o700)
            .create(&staging_dir)
            .map_err(|_| ControlError::Bind)?;
        let staging_sock = staging_dir.join("s");
        let bind_res = (|| -> Result<StdUnixListener, ControlError> {
            let std_listener =
                StdUnixListener::bind(&staging_sock).map_err(|_| ControlError::Bind)?;
            fs::set_permissions(&staging_sock, Permissions::from_mode(0o600))
                .map_err(|_| ControlError::Bind)?;
            std_listener
                .set_nonblocking(true)
                .map_err(|_| ControlError::Bind)?;
            fs::rename(&staging_sock, &path).map_err(|_| ControlError::Bind)?;
            Ok(std_listener)
        })();
        if bind_res.is_err() {
            let _ = fs::remove_file(&staging_sock);
        }
        let _ = fs::remove_dir(&staging_dir);
        let std_listener = bind_res?;
        Ok((path, std_listener))
    }

    fn remove_socket_sync(path: &Path) {
        if let Ok(meta) = fs::symlink_metadata(path) {
            let ft = meta.file_type();
            if ft.is_socket() && !ft.is_symlink() {
                let _ = fs::remove_file(path);
            }
        }
    }

    impl ControlServer {
        /// Bind `<data_dir>/control.sock` with mode `0600` (must run inside a Tokio runtime context).
        /// Caller must hold `StateRoot` exclusively before invoking `bind`, so removing an
        /// existing non-symlink Unix socket file cannot race or unlink a live owner's socket.
        pub fn bind(data_dir: &Path) -> Result<Self, ControlError> {
            let (path, std_listener) = bind_std(data_dir)?;
            let listener = UnixListener::from_std(std_listener).map_err(|_| {
                remove_socket_sync(&path);
                ControlError::Bind
            })?;
            Ok(Self {
                path,
                listener,
                closed: false,
            })
        }

        /// Non-blocking async variant performing staging bind and directory checks on `spawn_blocking`.
        pub async fn bind_async(data_dir: PathBuf) -> Result<Self, ControlError> {
            let (path, std_listener) = tokio::task::spawn_blocking(move || bind_std(&data_dir))
                .await
                .map_err(|_| ControlError::Bind)??;
            let listener = UnixListener::from_std(std_listener).map_err(|_| {
                remove_socket_sync(&path);
                ControlError::Bind
            })?;
            Ok(Self {
                path,
                listener,
                closed: false,
            })
        }

        pub fn socket_path(&self) -> &Path {
            &self.path
        }

        pub async fn accept(&self) -> Result<ControlConnection, ()> {
            let (stream, _) = self.listener.accept().await.map_err(|_| ())?;
            Ok(ControlConnection { stream })
        }

        /// Remove `<data_dir>/control.sock` on the blocking pool instead of async Drop.
        pub async fn close(mut self) {
            self.closed = true;
            let path = self.path.clone();
            let _ = tokio::task::spawn_blocking(move || remove_socket_sync(&path)).await;
        }
    }

    impl Drop for ControlServer {
        fn drop(&mut self) {
            if !self.closed {
                remove_socket_sync(&self.path);
            }
        }
    }

    impl ControlConnection {
        /// Handle one bounded request/response without allowing slow/malformed clients
        /// to stall or crash the owner loop.
        pub async fn handle<F, Fut>(mut self, handler: F) -> Option<(String, StopOutcome)>
        where
            F: FnOnce(String) -> Fut,
            Fut: Future<Output = StopOutcome>,
        {
            let line = match tokio::time::timeout(
                SERVER_IO_TIMEOUT,
                read_bounded_line(&mut self.stream, MAX_LINE_BYTES),
            )
            .await
            {
                Ok(Ok(line)) => line,
                _ => return None,
            };
            let request: ControlRequest = serde_json::from_str(&line).ok()?;
            let ControlRequest::StopStrategy { strategy_id } = request;
            let (outcome, reported_id) = if validate_id(&strategy_id).is_ok() {
                let outcome = handler(strategy_id.clone()).await;
                (outcome, Some(strategy_id))
            } else {
                (StopOutcome::UnknownStrategy, None)
            };
            let Ok(mut payload) = serde_json::to_vec(&ControlResponse { status: outcome }) else {
                return reported_id.map(|id| (id, outcome));
            };
            payload.push(b'\n');
            let _ = tokio::time::timeout(SERVER_IO_TIMEOUT, async {
                self.stream.write_all(&payload).await?;
                self.stream.flush().await
            })
            .await;
            reported_id.map(|id| (id, outcome))
        }
    }

    pub async fn request_strategy_stop(
        data_dir: &Path,
        strategy_id: &str,
    ) -> Result<StopOutcome, ControlClientError> {
        if validate_id(strategy_id).is_err() {
            return Err(ControlClientError::InvalidStrategyId);
        }
        let dir_meta =
            fs::symlink_metadata(data_dir).map_err(|_| ControlClientError::InvalidDataDir)?;
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return Err(ControlClientError::InvalidDataDir);
        }
        let sock = data_dir.join(CONTROL_SOCKET_FILE);
        match fs::symlink_metadata(&sock) {
            Ok(meta) => {
                let ft = meta.file_type();
                if ft.is_symlink() || !ft.is_socket() || meta.nlink() != 1 {
                    return Err(ControlClientError::InvalidSocket);
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Err(ControlClientError::RuntimeNotRunning);
            }
            Err(_) => return Err(ControlClientError::InvalidSocket),
        }
        let mut stream =
            match tokio::time::timeout(CLIENT_IO_TIMEOUT, UnixStream::connect(&sock)).await {
                Ok(Ok(stream)) => stream,
                Ok(Err(err))
                    if matches!(
                        err.kind(),
                        ErrorKind::ConnectionRefused | ErrorKind::NotFound
                    ) =>
                {
                    return Err(ControlClientError::RuntimeNotRunning);
                }
                Ok(Err(_)) => return Err(ControlClientError::Protocol),
                Err(_) => return Err(ControlClientError::Timeout),
            };
        let mut request = serde_json::to_vec(&ControlRequest::StopStrategy {
            strategy_id: strategy_id.to_owned(),
        })
        .map_err(|_| ControlClientError::Protocol)?;
        request.push(b'\n');
        match tokio::time::timeout(CLIENT_IO_TIMEOUT, async {
            stream.write_all(&request).await?;
            stream.flush().await
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err(ControlClientError::Protocol),
            Err(_) => return Err(ControlClientError::Timeout),
        }
        let line = match tokio::time::timeout(
            CLIENT_IO_TIMEOUT,
            read_bounded_line(&mut stream, MAX_LINE_BYTES),
        )
        .await
        {
            Ok(Ok(line)) => line,
            Ok(Err(_)) => return Err(ControlClientError::Protocol),
            Err(_) => return Err(ControlClientError::Timeout),
        };
        let response: ControlResponse =
            serde_json::from_str(&line).map_err(|_| ControlClientError::Protocol)?;
        Ok(response.status)
    }

    async fn read_bounded_line(stream: &mut UnixStream, limit: u64) -> Result<String, ()> {
        let mut reader = BufReader::new(stream.take(limit));
        let mut line = String::new();
        let read = reader.read_line(&mut line).await.map_err(|_| ())?;
        if read == 0 || !line.ends_with('\n') {
            return Err(());
        }
        Ok(line)
    }
}

#[cfg(not(unix))]
mod imp {
    use super::*;
    use std::future::Future;
    use std::path::PathBuf;

    pub struct ControlServer;
    pub struct ControlConnection;

    impl ControlServer {
        pub fn bind(_data_dir: &Path) -> Result<Self, ControlError> {
            Err(ControlError::UnsupportedPlatform)
        }
        pub async fn bind_async(_data_dir: PathBuf) -> Result<Self, ControlError> {
            Err(ControlError::UnsupportedPlatform)
        }
        pub fn socket_path(&self) -> &Path {
            Path::new("")
        }
        pub async fn accept(&self) -> Result<ControlConnection, ()> {
            std::future::pending().await
        }
        pub async fn close(self) {}
    }

    impl ControlConnection {
        pub async fn handle<F, Fut>(self, _handler: F) -> Option<(String, StopOutcome)>
        where
            F: FnOnce(String) -> Fut,
            Fut: Future<Output = StopOutcome>,
        {
            None
        }
    }

    pub async fn request_strategy_stop(
        _data_dir: &Path,
        _strategy_id: &str,
    ) -> Result<StopOutcome, ControlClientError> {
        Err(ControlClientError::UnsupportedPlatform)
    }
}

pub use imp::{ControlConnection, ControlServer, request_strategy_stop};
