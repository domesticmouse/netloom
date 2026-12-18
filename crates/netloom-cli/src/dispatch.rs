//! Dual-mode CLI command dispatch (ADR-0004):
//! routes requests to a running `netloom-gui` instance over `AF_UNIX` NDJSON IPC (`mode: "ipc"`)
//! and falls back transparently to locked headless disk execution (`mode: "headless"`) when closed.

use std::path::{Path, PathBuf};

use netloom_core::engine::{execute, execute_with_symbols};
use netloom_core::error::ErrorCode;
use netloom_core::ipc::{canonicalize_board_circuit_path, resolve_ipc_socket_path};
use netloom_core::persistence::BoardStore;
use netloom_core::protocol::{
    ErrorPayload, ExecutionMode, IpcEnvelope, Request, Response, ResponseData, ResponseMeta,
    SaveResult, ViewportFocusResult, ViewportHighlightResult, ViewportStateResult,
};

/// Routing options controlling `dispatch_dual_mode()`.
#[derive(Debug, Clone, Default)]
pub struct DispatchOptions {
    /// When `true`, skip `AF_UNIX` IPC probing and execute directly against disk files.
    pub force_headless: bool,
    /// Optional explicit `AF_UNIX` IPC socket path (overrides `NETLOOM_IPC_SOCKET`).
    pub ipc_socket: Option<PathBuf>,
}

/// Dispatches `request` via live `AF_UNIX` NDJSON IPC (`mode: "ipc"`) when `netloom-gui` is
/// running for `board_path`, falling back transparently to locked headless disk execution
/// (`mode: "headless"`) when the GUI is closed or serving a different board.
pub fn dispatch_dual_mode(
    board_path: &Path,
    request: Request,
    options: &DispatchOptions,
) -> Response {
    #[cfg(unix)]
    if !options.force_headless {
        let sock_path = options
            .ipc_socket
            .clone()
            .unwrap_or_else(resolve_ipc_socket_path);
        match try_dispatch_ipc(&sock_path, board_path, &request) {
            IpcAttempt::Responded(resp) => return *resp,
            IpcAttempt::FallbackHeadless => {}
            IpcAttempt::TransportError(message) => {
                return Response::failure_payload(
                    ResponseMeta {
                        mode: ExecutionMode::Ipc,
                        revision: 0,
                        dirty: false,
                    },
                    ErrorPayload {
                        code: ErrorCode::Ipc,
                        message,
                        expected_revision: None,
                        actual_revision: None,
                    },
                );
            }
        }
    }

    dispatch_headless(board_path, request)
}

#[cfg(unix)]
enum IpcAttempt {
    Responded(Box<Response>),
    FallbackHeadless,
    TransportError(String),
}

#[cfg(unix)]
fn try_dispatch_ipc(sock_path: &Path, board_path: &Path, request: &Request) -> IpcAttempt {
    use std::io::{self, BufRead as _, BufReader, BufWriter, Write as _};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let stream = match UnixStream::connect(sock_path) {
        Ok(s) => s,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return IpcAttempt::FallbackHeadless;
        }
        Err(err) => {
            return IpcAttempt::TransportError(format!(
                "failed to connect to IPC socket '{}': {err}",
                sock_path.display()
            ));
        }
    };

    let timeout = Duration::from_secs(15);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let envelope = IpcEnvelope {
        board: Some(canonicalize_board_circuit_path(board_path)),
        request: request.clone(),
    };
    let Ok(mut payload) = serde_json::to_string(&envelope) else {
        return IpcAttempt::TransportError("failed to serialize IPC request envelope".to_owned());
    };
    payload.push('\n');

    {
        let mut writer = BufWriter::new(&stream);
        if let Err(err) = writer
            .write_all(payload.as_bytes())
            .and_then(|()| writer.flush())
        {
            return IpcAttempt::TransportError(format!("failed to write IPC request: {err}"));
        }
    }

    let mut reader = BufReader::new(&stream);
    let mut response_line = String::new();
    match reader.read_line(&mut response_line) {
        Ok(0) => {
            return IpcAttempt::TransportError(
                "IPC server closed connection before sending a response".to_owned(),
            );
        }
        Ok(_) => {}
        Err(err) => {
            return IpcAttempt::TransportError(format!("failed to read IPC response: {err}"));
        }
    }

    let response: Response = match serde_json::from_str(response_line.trim()) {
        Ok(r) => r,
        Err(err) => {
            return IpcAttempt::TransportError(format!(
                "failed to parse NDJSON IPC response: {err}"
            ));
        }
    };

    if !response.ok
        && response
            .error
            .as_ref()
            .is_some_and(|e| e.code == ErrorCode::BoardMismatch)
    {
        return IpcAttempt::FallbackHeadless;
    }

    IpcAttempt::Responded(Box::new(response))
}

/// Dispatches a `Request` in headless mode against the three-file board at `board_path`.
pub fn dispatch_headless(board_path: &Path, request: Request) -> Response {
    let store = BoardStore::new(board_path);
    match request {
        Request::Batch { .. } | Request::ReviewPin { .. } => {
            let outcome = store.transact_board(|circuit, symbols| {
                let resp = execute_with_symbols(circuit, symbols, request, ExecutionMode::Headless);
                let save_circuit = resp.ok;
                Ok((resp, save_circuit, false))
            });
            match outcome {
                Ok(resp) => resp,
                Err(err) => Response::failure(
                    ResponseMeta {
                        mode: ExecutionMode::Headless,
                        revision: 0,
                        dirty: false,
                    },
                    &err,
                ),
            }
        }
        Request::SymbolRefresh { .. } => {
            let outcome = store.transact_board(|circuit, symbols| {
                let resp = execute_with_symbols(circuit, symbols, request, ExecutionMode::Headless);
                let save_symbols = resp.ok;
                Ok((resp, false, save_symbols))
            });
            match outcome {
                Ok(resp) => resp,
                Err(err) => Response::failure(
                    ResponseMeta {
                        mode: ExecutionMode::Headless,
                        revision: 0,
                        dirty: false,
                    },
                    &err,
                ),
            }
        }
        Request::Describe { .. } | Request::Query { .. } | Request::Check => {
            match store.load_circuit() {
                Ok(mut circuit) => execute(&mut circuit, request, ExecutionMode::Headless),
                Err(err) => Response::failure(
                    ResponseMeta {
                        mode: ExecutionMode::Headless,
                        revision: 0,
                        dirty: false,
                    },
                    &err,
                ),
            }
        }
        Request::Save => {
            let revision = store.load_circuit().map_or(0, |c| c.revision);
            Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Headless,
                    revision,
                    dirty: false,
                },
                ResponseData::Save(SaveResult {
                    saved: false,
                    already_saved: true,
                    saved_files: Vec::new(),
                }),
            )
        }
        Request::ViewportState => {
            let revision = store.load_circuit().map_or(0, |c| c.revision);
            Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Headless,
                    revision,
                    dirty: false,
                },
                ResponseData::ViewportState(Box::new(ViewportStateResult::gui_not_running())),
            )
        }
        Request::ViewportFocus { .. } => {
            let revision = store.load_circuit().map_or(0, |c| c.revision);
            Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Headless,
                    revision,
                    dirty: false,
                },
                ResponseData::ViewportFocus(ViewportFocusResult::gui_not_running()),
            )
        }
        Request::ViewportHighlight { .. } => {
            let revision = store.load_circuit().map_or(0, |c| c.revision);
            Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Headless,
                    revision,
                    dirty: false,
                },
                ResponseData::ViewportHighlight(ViewportHighlightResult::gui_not_running()),
            )
        }
    }
}
