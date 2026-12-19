//! Zero-Tokio single-instance macOS `AF_UNIX` NDJSON IPC server for `netloom-gui`.
//!
//! Uses `async-net`, a sibling `ipc.lock` (`std::fs::File::try_lock()`), a bounded
//! `async_channel`, and per-request `futures_channel::oneshot` channels bridged onto GPUI's
//! macOS GCD main thread via `cx.spawn` (zero polling, zero `tokio`).

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use async_net::unix::{UnixListener, UnixStream};
use futures_channel::oneshot;
use futures_lite::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use gpui_kit::{App, AsyncApp, Global, Task, WeakEntity};
use netloom_core::error::ErrorCode;
use netloom_core::ipc::{ipc_lock_path, validate_socket_path_len};
use netloom_core::protocol::{ErrorPayload, ExecutionMode, Response, ResponseMeta, WireRequest};

use crate::app::SchematicView;

/// Bounded command channel capacity between background `AF_UNIX` connections and the foreground dispatcher.
const IPC_CHANNEL_CAPACITY: usize = 64;

/// Maximum raw wire byte length of a single NDJSON IPC request line (including trailing `\n`).
pub const MAX_IPC_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Raw Unix `EBADF` errno value (`9` on macOS and Linux; `ipc.rs` is Unix-only).
const EBADF: i32 = 9;

/// Initial backoff duration after a transient fd-exhaustion or unrecognized `accept()` error.
const ACCEPT_BACKOFF_INITIAL: Duration = Duration::from_millis(50);

/// Maximum capped backoff duration for consecutive `accept()` retries.
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(2);

/// Minimum interval between repeated `stderr` logs for transient `accept()` errors.
const ACCEPT_LOG_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineRead {
    Eof,
    Line,
    TooLong,
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<LineRead> {
    buf.clear();

    loop {
        let chunk = match reader.fill_buf().await {
            Ok(chunk) => chunk,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };

        if chunk.is_empty() {
            return Ok(if buf.is_empty() {
                LineRead::Eof
            } else {
                LineRead::Line
            });
        }

        if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
            if buf.len() + pos + 1 > max_bytes {
                return Ok(LineRead::TooLong);
            }
            buf.extend_from_slice(&chunk[..=pos]);
            reader.consume(pos + 1);
            return Ok(LineRead::Line);
        }

        if buf.len() + chunk.len() > max_bytes {
            return Ok(LineRead::TooLong);
        }
        let len = chunk.len();
        buf.extend_from_slice(chunk);
        reader.consume(len);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcceptErrorAction {
    Continue,
    Backoff,
    Fatal,
}

fn classify_accept_error(err: &io::Error) -> AcceptErrorAction {
    match err.kind() {
        io::ErrorKind::Interrupted
        | io::ErrorKind::WouldBlock
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::ConnectionReset => AcceptErrorAction::Continue,
        io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported | io::ErrorKind::BrokenPipe => {
            AcceptErrorAction::Fatal
        }
        _ if err.raw_os_error() == Some(EBADF) => AcceptErrorAction::Fatal,
        _ => AcceptErrorAction::Backoff,
    }
}

#[derive(Debug, Clone, Copy)]
struct AcceptBackoffState {
    backoff: Duration,
    last_log: Option<Instant>,
}

impl AcceptBackoffState {
    fn new() -> Self {
        Self {
            backoff: ACCEPT_BACKOFF_INITIAL,
            last_log: None,
        }
    }

    fn reset(&mut self) {
        self.backoff = ACCEPT_BACKOFF_INITIAL;
    }

    fn should_log(&mut self, now: Instant) -> bool {
        let log = self
            .last_log
            .is_none_or(|prev| now.duration_since(prev) >= ACCEPT_LOG_INTERVAL);
        if log {
            self.last_log = Some(now);
        }
        log
    }

    fn current_delay(&self) -> Duration {
        self.backoff
    }

    fn advance(&mut self) {
        self.backoff = (self.backoff * 2).min(ACCEPT_BACKOFF_MAX);
    }
}

/// A single NDJSON request received on a client Unix socket paired with its per-request reply channel.
pub struct IpcCommand {
    /// Parsed wire request envelope.
    pub request: WireRequest,
    /// One-shot reply channel awaited by the connection task.
    pub reply: oneshot::Sender<Response>,
}

/// Errors encountered while binding the single-instance `AF_UNIX` IPC server.
#[derive(Debug, thiserror::Error)]
pub enum IpcBindError {
    /// Another `netloom-gui` instance already holds the exclusive advisory lock on `ipc.lock`.
    #[error("another netloom-gui instance already holds IPC lock '{}'", lock_path.display())]
    AlreadyRunning {
        /// Path to the contended sibling lockfile.
        lock_path: PathBuf,
    },
    /// Socket path exceeds the macOS 104-byte `sun_path` limit.
    #[error("{0}")]
    PathTooLong(String),
    /// Underlying filesystem or socket bind error.
    #[error("IPC socket bind failed: {0}")]
    Io(#[source] io::Error),
}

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
    match fs::remove_file(&sock_path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(IpcBindError::Io(err)),
    }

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

fn ipc_error_response(code: ErrorCode, message: impl Into<String>) -> Response {
    Response::failure_payload(
        ResponseMeta {
            mode: ExecutionMode::Ipc,
            revision: 0,
            dirty: false,
        },
        ErrorPayload {
            code,
            message: message.into(),
            expected_revision: None,
            actual_revision: None,
        },
    )
}

/// Handles one `AF_UNIX` client stream, reading bounded newline-delimited JSON (`WireRequest`),
/// forwarding each command over `tx`, and writing back a single-line JSON `Response` + `\n`.
///
/// Races reads against `shutdown` (polled first) so dropping `IpcRuntime` wakes and closes idle
/// client connections without waiting for peer input.
pub async fn handle_ipc_connection(
    stream: UnixStream,
    tx: async_channel::Sender<IpcCommand>,
    shutdown: async_channel::Receiver<()>,
) {
    enum ReadStep {
        Shutdown,
        Read(io::Result<LineRead>),
    }

    let reader_stream = stream.clone();
    let mut writer_stream = stream;
    let mut reader = BufReader::new(reader_stream);
    let mut buf = Vec::new();

    loop {
        let step = {
            let shutdown_fut = async {
                let _ = shutdown.recv().await;
                ReadStep::Shutdown
            };
            let read_fut = async {
                ReadStep::Read(read_bounded_line(&mut reader, &mut buf, MAX_IPC_LINE_BYTES).await)
            };
            // `futures_lite::future::or` is left-biased: poll `shutdown_fut` first so
            // continuous client traffic cannot starve shutdown.
            futures_lite::future::or(shutdown_fut, read_fut).await
        };

        let mut close_after_write = false;
        let response = match step {
            ReadStep::Shutdown | ReadStep::Read(Err(_) | Ok(LineRead::Eof)) => break,
            ReadStep::Read(Ok(LineRead::TooLong)) => {
                close_after_write = true;
                ipc_error_response(
                    ErrorCode::Validation,
                    format!(
                        "IPC request line exceeds maximum length of {MAX_IPC_LINE_BYTES} bytes"
                    ),
                )
            }
            ReadStep::Read(Ok(LineRead::Line)) => match std::str::from_utf8(&buf) {
                Err(err) => {
                    close_after_write = true;
                    ipc_error_response(
                        ErrorCode::Validation,
                        format!("invalid UTF-8 in NDJSON IPC request: {err}"),
                    )
                }
                Ok(line_str) => {
                    let trimmed = line_str.trim();
                    if trimmed.is_empty() {
                        continue;
                    }

                    match serde_json::from_str::<WireRequest>(trimmed) {
                        Ok(wire_req) => {
                            let (reply_tx, reply_rx) = oneshot::channel();
                            let cmd = IpcCommand {
                                request: wire_req,
                                reply: reply_tx,
                            };
                            if tx.send(cmd).await.is_err() {
                                close_after_write = true;
                                ipc_error_response(
                                    ErrorCode::Ipc,
                                    "netloom-gui IPC dispatcher is shutting down",
                                )
                            } else if let Ok(resp) = reply_rx.await {
                                resp
                            } else {
                                close_after_write = true;
                                ipc_error_response(
                                    ErrorCode::Ipc,
                                    "netloom-gui closed before replying to IPC request",
                                )
                            }
                        }
                        Err(err) => ipc_error_response(
                            ErrorCode::Validation,
                            format!("invalid NDJSON IPC request: {err}"),
                        ),
                    }
                }
            },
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
        if close_after_write {
            break;
        }
    }
}

/// GPUI `Global` owning the IPC shutdown broadcast, accept task, foreground GCD dispatcher `Task`,
/// and single-instance `ipc.lock` handle.
///
/// Field declaration order enforces the teardown sequence on `Drop`:
/// 1. `_shutdown_tx` closes first, waking detached client connection tasks to close their streams.
/// 2. `_accept_task` cancels next, closing the listening `UnixListener` fd.
/// 3. `_dispatcher_task` cancels next, stopping the foreground dispatcher and dropping `rx`.
/// 4. `lock` drops last, unlinking `ipc.sock` and releasing `ipc.lock`.
pub struct IpcRuntime {
    _shutdown_tx: async_channel::Sender<()>,
    _accept_task: Task<()>,
    _dispatcher_task: Task<()>,
    lock: IpcSocketLock,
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
    let (shutdown_tx, shutdown_rx) = async_channel::bounded::<()>(1);

    let bg = cx.background_executor().clone();
    let conn_bg = bg.clone();
    let timer_bg = bg.clone();
    let listener = bound.listener;

    let accept_task = bg.spawn(async move {
        enum AcceptStep {
            Shutdown,
            Accepted(io::Result<UnixStream>),
        }

        let mut backoff_state = AcceptBackoffState::new();

        loop {
            let step = {
                let shutdown_fut = async {
                    let _ = shutdown_rx.recv().await;
                    AcceptStep::Shutdown
                };
                let accept_fut = async {
                    AcceptStep::Accepted(listener.accept().await.map(|(stream, _addr)| stream))
                };
                // `futures_lite::future::or` is left-biased: poll `shutdown_fut` first.
                futures_lite::future::or(shutdown_fut, accept_fut).await
            };

            match step {
                AcceptStep::Shutdown => break,
                AcceptStep::Accepted(Ok(stream)) => {
                    backoff_state.reset();
                    let tx = tx.clone();
                    let shutdown = shutdown_rx.clone();
                    conn_bg
                        .spawn(handle_ipc_connection(stream, tx, shutdown))
                        .detach();
                }
                AcceptStep::Accepted(Err(err)) => match classify_accept_error(&err) {
                    AcceptErrorAction::Continue => {}
                    AcceptErrorAction::Fatal => {
                        eprintln!("netloom-gui: fatal IPC accept error, stopping listener: {err}");
                        break;
                    }
                    AcceptErrorAction::Backoff => {
                        if backoff_state.should_log(Instant::now()) {
                            eprintln!("netloom-gui: transient IPC accept error (retrying): {err}");
                        }

                        let delay = backoff_state.current_delay();
                        let stop_during_backoff = {
                            let shutdown_fut = async {
                                let _ = shutdown_rx.recv().await;
                                true
                            };
                            let timer_fut = async {
                                timer_bg.timer(delay).await;
                                false
                            };
                            futures_lite::future::or(shutdown_fut, timer_fut).await
                        };
                        if stop_during_backoff {
                            break;
                        }
                        backoff_state.advance();
                    }
                },
            }
        }
    });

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
        _shutdown_tx: shutdown_tx,
        _accept_task: accept_task,
        _dispatcher_task: dispatcher_task,
        lock: bound.lock,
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

    #[test]
    fn bind_preserves_existing_parent_dir_permissions() {
        let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let parent = dir.path().join("existing");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let sock_path = parent.join("ipc.sock");
        let _bound = bind_single_instance_listener(sock_path.clone()).unwrap();

        assert_eq!(
            fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
            0o755,
            "existing parent directory permissions must not be modified"
        );
        assert_eq!(
            fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777,
            0o600,
            "bound socket file must have 0o600 permissions"
        );
    }

    #[test]
    fn bind_propagates_non_not_found_stale_socket_remove_error() {
        let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let sock_path = dir.path().join("ipc.sock");
        fs::create_dir(&sock_path).unwrap();
        fs::write(sock_path.join("sentinel"), b"keep").unwrap();

        let Err(err) = bind_single_instance_listener(sock_path) else {
            panic!("expected remove_file error when sock_path is a non-empty directory");
        };
        assert!(std::error::Error::source(&err).is_some());
        let IpcBindError::Io(io_err) = err else {
            panic!("expected IpcBindError::Io, got {err:?}");
        };
        assert_ne!(
            io_err.kind(),
            io::ErrorKind::AddrInUse,
            "remove_file error must propagate before UnixListener::bind runs"
        );
        assert!(
            matches!(
                io_err.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::IsADirectory
            ),
            "expected remove_file directory error, got {:?}",
            io_err.kind()
        );
    }

    #[test]
    fn ipc_bind_error_source_exposes_io_error_only() {
        let io_err = IpcBindError::Io(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        let source = std::error::Error::source(&io_err).expect("Io variant must expose source");
        assert_eq!(source.to_string(), "denied");
        assert!(
            io_err
                .to_string()
                .contains("IPC socket bind failed: denied")
        );

        let running = IpcBindError::AlreadyRunning {
            lock_path: PathBuf::from("/tmp/ipc.lock"),
        };
        assert!(std::error::Error::source(&running).is_none());
        assert_eq!(
            running.to_string(),
            "another netloom-gui instance already holds IPC lock '/tmp/ipc.lock'"
        );

        let too_long = IpcBindError::PathTooLong("too long".to_owned());
        assert!(std::error::Error::source(&too_long).is_none());
        assert_eq!(too_long.to_string(), "too long");
    }

    #[test]
    fn read_bounded_line_enforces_exact_boundaries_and_utf8_overflow() {
        use futures_lite::io::Cursor;

        futures_lite::future::block_on(async {
            let mut buf = Vec::new();

            // max_bytes - 1 with newline
            let mut r = Cursor::new(b"abc\n".as_slice());
            assert_eq!(
                read_bounded_line(&mut r, &mut buf, 5).await.unwrap(),
                LineRead::Line
            );
            assert_eq!(buf, b"abc\n");

            // exact max_bytes with newline
            let mut r = Cursor::new(b"abcd\n".as_slice());
            assert_eq!(
                read_bounded_line(&mut r, &mut buf, 5).await.unwrap(),
                LineRead::Line
            );
            assert_eq!(buf, b"abcd\n");

            // exact max_bytes at EOF without newline
            let mut r = Cursor::new(b"abcde".as_slice());
            assert_eq!(
                read_bounded_line(&mut r, &mut buf, 5).await.unwrap(),
                LineRead::Line
            );
            assert_eq!(buf, b"abcde");

            // max_bytes + 1 with newline
            let mut r = Cursor::new(b"abcde\n".as_slice());
            assert_eq!(
                read_bounded_line(&mut r, &mut buf, 5).await.unwrap(),
                LineRead::TooLong
            );

            // max_bytes + 1 without newline
            let mut r = Cursor::new(b"abcdef".as_slice());
            assert_eq!(
                read_bounded_line(&mut r, &mut buf, 5).await.unwrap(),
                LineRead::TooLong
            );

            // Multi-byte UTF-8 straddling the cap must return TooLong, not InvalidData.
            // "aaa🦀\n" is 3 + 4 + 1 = 8 bytes; cap=5 cuts through the 4-byte emoji.
            let mut r = Cursor::new("aaa🦀\n".as_bytes());
            assert_eq!(
                read_bounded_line(&mut r, &mut buf, 5).await.unwrap(),
                LineRead::TooLong
            );

            // Multi-line stream followed by EOF.
            let mut r = Cursor::new(b"first\nsecond\n".as_slice());
            assert_eq!(
                read_bounded_line(&mut r, &mut buf, 16).await.unwrap(),
                LineRead::Line
            );
            assert_eq!(buf, b"first\n");
            assert_eq!(
                read_bounded_line(&mut r, &mut buf, 16).await.unwrap(),
                LineRead::Line
            );
            assert_eq!(buf, b"second\n");
            assert_eq!(
                read_bounded_line(&mut r, &mut buf, 16).await.unwrap(),
                LineRead::Eof
            );
        });
    }

    #[test]
    fn read_bounded_line_retries_eintr() {
        use std::pin::Pin;
        use std::task::{Context, Poll};

        struct InterruptedOnceReader {
            interrupted: bool,
            data: &'static [u8],
            pos: usize,
        }

        impl futures_lite::io::AsyncRead for InterruptedOnceReader {
            fn poll_read(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &mut [u8],
            ) -> Poll<io::Result<usize>> {
                Poll::Ready(Ok(0))
            }
        }

        impl AsyncBufRead for InterruptedOnceReader {
            fn poll_fill_buf(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<io::Result<&[u8]>> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "transient EINTR",
                    )));
                }
                let pos = self.pos;
                Poll::Ready(Ok(&self.data[pos..]))
            }

            fn consume(mut self: Pin<&mut Self>, amt: usize) {
                self.pos += amt;
            }
        }

        futures_lite::future::block_on(async {
            let mut reader = InterruptedOnceReader {
                interrupted: false,
                data: b"ok\n",
                pos: 0,
            };
            let mut buf = Vec::new();
            assert_eq!(
                read_bounded_line(&mut reader, &mut buf, 16).await.unwrap(),
                LineRead::Line
            );
            assert_eq!(buf, b"ok\n");
        });
    }

    #[test]
    fn classify_accept_error_covers_continue_fatal_and_backoff() {
        for kind in [
            io::ErrorKind::Interrupted,
            io::ErrorKind::WouldBlock,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionReset,
        ] {
            assert_eq!(
                classify_accept_error(&io::Error::new(kind, "transient")),
                AcceptErrorAction::Continue
            );
        }

        for kind in [
            io::ErrorKind::InvalidInput,
            io::ErrorKind::Unsupported,
            io::ErrorKind::BrokenPipe,
        ] {
            assert_eq!(
                classify_accept_error(&io::Error::new(kind, "fatal")),
                AcceptErrorAction::Fatal
            );
        }
        assert_eq!(
            classify_accept_error(&io::Error::from_raw_os_error(EBADF)),
            AcceptErrorAction::Fatal
        );

        assert_eq!(
            classify_accept_error(&io::Error::other("EMFILE")),
            AcceptErrorAction::Backoff
        );
        assert_eq!(
            classify_accept_error(&io::Error::new(io::ErrorKind::OutOfMemory, "ENOMEM")),
            AcceptErrorAction::Backoff
        );
    }

    #[test]
    fn max_ipc_line_bytes_is_16_mib() {
        assert_eq!(MAX_IPC_LINE_BYTES, 16_777_216);
    }

    #[test]
    fn read_bounded_line_propagates_non_eintr_error() {
        use std::pin::Pin;
        use std::task::{Context, Poll};

        struct ErrorOnceReader {
            errored: bool,
        }

        impl futures_lite::io::AsyncRead for ErrorOnceReader {
            fn poll_read(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &mut [u8],
            ) -> Poll<io::Result<usize>> {
                Poll::Ready(Ok(0))
            }
        }

        impl AsyncBufRead for ErrorOnceReader {
            fn poll_fill_buf(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<io::Result<&[u8]>> {
                if !self.errored {
                    self.errored = true;
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "peer closed",
                    )));
                }
                Poll::Ready(Ok(b"should-not-retry\n"))
            }

            fn consume(self: Pin<&mut Self>, _amt: usize) {}
        }

        futures_lite::future::block_on(async {
            let mut reader = ErrorOnceReader { errored: false };
            let mut buf = Vec::new();
            let err = read_bounded_line(&mut reader, &mut buf, 16)
                .await
                .expect_err("non-EINTR error must not be retried");
            assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        });
    }

    #[test]
    fn accept_backoff_state_doubles_caps_resets_and_rate_limits_logs() {
        let mut state = AcceptBackoffState::new();
        assert_eq!(state.current_delay(), Duration::from_millis(50));

        state.advance();
        assert_eq!(state.current_delay(), Duration::from_millis(100));
        state.advance();
        assert_eq!(state.current_delay(), Duration::from_millis(200));
        state.advance();
        assert_eq!(state.current_delay(), Duration::from_millis(400));
        state.advance();
        assert_eq!(state.current_delay(), Duration::from_millis(800));
        state.advance();
        assert_eq!(state.current_delay(), Duration::from_millis(1600));
        state.advance();
        assert_eq!(state.current_delay(), ACCEPT_BACKOFF_MAX);
        state.advance();
        assert_eq!(state.current_delay(), ACCEPT_BACKOFF_MAX);

        state.reset();
        assert_eq!(state.current_delay(), ACCEPT_BACKOFF_INITIAL);

        let t0 = Instant::now();
        assert!(state.should_log(t0), "first transient error should log");
        assert!(
            !state.should_log(t0 + ACCEPT_LOG_INTERVAL.saturating_sub(Duration::from_millis(1))),
            "log must be suppressed before ACCEPT_LOG_INTERVAL elapses"
        );
        assert!(
            state.should_log(t0 + ACCEPT_LOG_INTERVAL),
            "log must trigger at exact ACCEPT_LOG_INTERVAL boundary"
        );
        assert!(
            !state.should_log(t0 + ACCEPT_LOG_INTERVAL + Duration::from_millis(1)),
            "last_log timestamp must advance after logging"
        );
        assert!(
            state.should_log(t0 + ACCEPT_LOG_INTERVAL * 2 + Duration::from_secs(1)),
            "log must trigger after interval elapses beyond boundary"
        );
    }
}
