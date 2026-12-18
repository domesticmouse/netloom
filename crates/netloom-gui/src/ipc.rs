//! Zero-Tokio single-instance macOS `AF_UNIX` NDJSON IPC server for `netloom-gui`.
//!
//! Uses `async-net`, a sibling `ipc.lock` (`std::fs::File::try_lock()`), a bounded
//! `async_channel`, and per-request `futures_channel::oneshot` channels bridged onto GPUI's
//! macOS GCD main thread via `cx.spawn` (zero polling, zero `tokio`).

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use async_net::unix::{UnixListener, UnixStream};
use futures_channel::oneshot;
use futures_lite::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use gpui_kit::{App, AsyncApp, Global, Task, WeakEntity};
use netloom_core::error::ErrorCode;
use netloom_core::ipc::{ipc_lock_path, validate_socket_path_len};
use netloom_core::protocol::{ErrorPayload, ExecutionMode, Response, ResponseMeta, WireRequest};

use crate::app::SchematicView;

/// Bounded command channel capacity between background `AF_UNIX` connections and the foreground dispatcher.
const IPC_CHANNEL_CAPACITY: usize = 64;

/// A single NDJSON request received on a client Unix socket paired with its per-request reply channel.
pub struct IpcCommand {
    /// Parsed wire request envelope.
    pub request: WireRequest,
    /// One-shot reply channel awaited by the connection task.
    pub reply: oneshot::Sender<Response>,
}

/// Errors encountered while binding the single-instance `AF_UNIX` IPC server.
#[derive(Debug)]
pub enum IpcBindError {
    /// Another `netloom-gui` instance already holds the exclusive advisory lock on `ipc.lock`.
    AlreadyRunning {
        /// Path to the contended sibling lockfile.
        lock_path: PathBuf,
    },
    /// Socket path exceeds the macOS 104-byte `sun_path` limit.
    PathTooLong(String),
    /// Underlying filesystem or socket bind error.
    Io(io::Error),
}

impl std::fmt::Display for IpcBindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyRunning { lock_path } => write!(
                f,
                "another netloom-gui instance already holds IPC lock '{}'",
                lock_path.display()
            ),
            Self::PathTooLong(msg) => f.write_str(msg),
            Self::Io(err) => write!(f, "IPC socket bind failed: {err}"),
        }
    }
}

impl std::error::Error for IpcBindError {}

/// Holds the single-instance `ipc.lock` file descriptor and cleans up `ipc.sock` on drop.
pub struct IpcSocketLock {
    _lock_file: File,
    sock_path: PathBuf,
}

impl IpcSocketLock {
    /// Returns the bound `AF_UNIX` socket path owned by this lock.
    pub fn sock_path(&self) -> &Path {
        &self.sock_path
    }
}

impl Drop for IpcSocketLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.sock_path);
    }
}

/// Bound single-instance `AF_UNIX` listener ready to accept NDJSON client connections.
pub struct BoundIpcListener {
    /// Active `async_net::unix::UnixListener` bound at `lock.sock_path()` with `0o600` permissions.
    pub listener: UnixListener,
    /// RAII single-instance lockfile guard; keep alive for the entire server lifetime.
    pub lock: IpcSocketLock,
}

/// Acquires the sibling `ipc.lock` non-blockingly (`File::try_lock()`), unlinks any stale
/// `ipc.sock`, and binds a fresh `async_net::unix::UnixListener` with `0o700` dir / `0o600` sock.
pub fn bind_single_instance_listener(sock_path: PathBuf) -> Result<BoundIpcListener, IpcBindError> {
    validate_socket_path_len(&sock_path)
        .map_err(|err| IpcBindError::PathTooLong(err.to_string()))?;

    if let Some(parent) = sock_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(IpcBindError::Io)?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }

    let lock_path = ipc_lock_path(&sock_path);
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(IpcBindError::Io)?;

    match lock_file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(IpcBindError::AlreadyRunning { lock_path });
        }
        Err(TryLockError::Error(err)) => {
            return Err(IpcBindError::Io(err));
        }
    }

    // We are the sole owner of `ipc.lock`; safely remove any stale socket file from a prior crash.
    let _ = fs::remove_file(&sock_path);

    let listener = UnixListener::bind(&sock_path).map_err(IpcBindError::Io)?;
    fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600)).map_err(IpcBindError::Io)?;

    Ok(BoundIpcListener {
        listener,
        lock: IpcSocketLock {
            _lock_file: lock_file,
            sock_path,
        },
    })
}

/// Handles one `AF_UNIX` client stream, reading newline-delimited JSON (`WireRequest`),
/// forwarding each command over `tx`, and writing back a single-line JSON `Response` + `\n`.
pub async fn handle_ipc_connection(stream: UnixStream, tx: async_channel::Sender<IpcCommand>) {
    let reader_stream = stream.clone();
    let mut writer_stream = stream;
    let mut reader = BufReader::new(reader_stream);
    let mut line = String::new();

    loop {
        line.clear();
        let Ok(bytes_read) = reader.read_line(&mut line).await else {
            break;
        };
        if bytes_read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let response = match serde_json::from_str::<WireRequest>(trimmed) {
            Ok(wire_req) => {
                let (reply_tx, reply_rx) = oneshot::channel();
                let cmd = IpcCommand {
                    request: wire_req,
                    reply: reply_tx,
                };
                if tx.send(cmd).await.is_err() {
                    Response::failure_payload(
                        ResponseMeta {
                            mode: ExecutionMode::Ipc,
                            revision: 0,
                            dirty: false,
                        },
                        ErrorPayload {
                            code: ErrorCode::Ipc,
                            message: "netloom-gui IPC dispatcher is shutting down".to_owned(),
                            expected_revision: None,
                            actual_revision: None,
                        },
                    )
                } else {
                    match reply_rx.await {
                        Ok(resp) => resp,
                        Err(_) => Response::failure_payload(
                            ResponseMeta {
                                mode: ExecutionMode::Ipc,
                                revision: 0,
                                dirty: false,
                            },
                            ErrorPayload {
                                code: ErrorCode::Ipc,
                                message: "netloom-gui closed before replying to IPC request"
                                    .to_owned(),
                                expected_revision: None,
                                actual_revision: None,
                            },
                        ),
                    }
                }
            }
            Err(err) => Response::failure_payload(
                ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: 0,
                    dirty: false,
                },
                ErrorPayload {
                    code: ErrorCode::Validation,
                    message: format!("invalid NDJSON IPC request: {err}"),
                    expected_revision: None,
                    actual_revision: None,
                },
            ),
        };

        let Ok(mut payload) = serde_json::to_string(&response) else {
            break;
        };
        payload.push('\n');
        if writer_stream.write_all(payload.as_bytes()).await.is_err() {
            break;
        }
        if writer_stream.flush().await.is_err() {
            break;
        }
    }
}

/// GPUI `Global` owning the single-instance `ipc.lock` handle and foreground GCD dispatcher `Task`.
///
/// Registering this via `cx.set_global(...)` keeps the IPC server alive for the lifetime of the
/// application and cleanly releases `ipc.lock` + `ipc.sock` on exit.
pub struct IpcRuntime {
    lock: IpcSocketLock,
    _dispatcher_task: Task<()>,
}

impl Global for IpcRuntime {}

impl IpcRuntime {
    /// Returns the bound socket path for this live IPC server.
    pub fn sock_path(&self) -> &Path {
        self.lock.sock_path()
    }
}

/// Starts the single-instance `AF_UNIX` NDJSON IPC server on GPUI's `BackgroundExecutor` and
/// bridges requests onto the macOS GCD foreground main thread via `async_channel` + `oneshot`.
pub fn start_gpui_ipc_server(
    sock_path: PathBuf,
    view: WeakEntity<SchematicView>,
    cx: &mut App,
) -> Result<IpcRuntime, IpcBindError> {
    let bound = bind_single_instance_listener(sock_path)?;
    let (tx, rx) = async_channel::bounded::<IpcCommand>(IPC_CHANNEL_CAPACITY);

    let bg = cx.background_executor().clone();
    let conn_bg = bg.clone();
    let listener = bound.listener;

    bg.spawn(async move {
        while let Ok((stream, _addr)) = listener.accept().await {
            let tx = tx.clone();
            conn_bg.spawn(handle_ipc_connection(stream, tx)).detach();
        }
    })
    .detach();

    let dispatcher_task = cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok(cmd) = rx.recv().await {
            let response = match view.update(cx, |this, cx| {
                let resp = this.handle_ipc_wire_request(cmd.request);
                cx.notify();
                resp
            }) {
                Ok(resp) => resp,
                Err(_) => Response::failure_payload(
                    ResponseMeta {
                        mode: ExecutionMode::Ipc,
                        revision: 0,
                        dirty: false,
                    },
                    ErrorPayload {
                        code: ErrorCode::Ipc,
                        message: "netloom-gui window is no longer active".to_owned(),
                        expected_revision: None,
                        actual_revision: None,
                    },
                ),
            };
            let _ = cmd.reply.send(response);
        }
    });

    Ok(IpcRuntime {
        lock: bound.lock,
        _dispatcher_task: dispatcher_task,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_creates_nested_parent_dir_and_drop_removes_socket_file() {
        let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let sock_path = dir.path().join("nested").join("ipc.sock");
        assert!(!sock_path.parent().unwrap().exists());

        let bound = bind_single_instance_listener(sock_path.clone()).unwrap();
        assert!(sock_path.exists());
        assert_eq!(bound.lock.sock_path(), sock_path.as_path());

        drop(bound);
        assert!(
            !sock_path.exists(),
            "dropping IpcSocketLock should remove socket file"
        );
    }
}
