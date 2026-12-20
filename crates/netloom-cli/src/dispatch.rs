//! Dual-mode CLI command dispatch (ADR-0004):
//! routes requests to a running `netloom-gui` instance over `AF_UNIX` NDJSON IPC (`mode: "ipc"`)
//! and falls back transparently to locked headless disk execution (`mode: "headless"`) when closed.

use std::path::{Path, PathBuf};

use netloom_core::engine::{execute, execute_with_symbols};
use netloom_core::error::ErrorCode;
use netloom_core::export::{ExportOptions, export_to_dir};
use netloom_core::ipc::{canonicalize_circuit_path, resolve_ipc_socket_path};
use netloom_core::persistence::CircuitStore;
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
    circuit_path: &Path,
    request: Request,
    options: &DispatchOptions,
) -> Response {
    #[cfg_attr(not(unix), allow(unused_variables))]
    let canonical_circuit = match canonicalize_circuit_path(circuit_path) {
        Ok(path) => path,
        Err(err) => {
            return Response::failure(
                ResponseMeta {
                    mode: ExecutionMode::Headless,
                    revision: 0,
                    dirty: false,
                },
                &err,
            );
        }
    };

    #[cfg(unix)]
    if !options.force_headless {
        let save_requested = matches!(request, Request::Batch { save: true, .. });
        let sock_path = options
            .ipc_socket
            .clone()
            .unwrap_or_else(resolve_ipc_socket_path);
        match try_dispatch_ipc(&sock_path, &canonical_circuit, &request) {
            IpcAttempt::Responded(resp) => {
                if save_requested
                    && resp.ok
                    && resp.meta.mode == ExecutionMode::Ipc
                    && resp.meta.dirty
                {
                    return Response::failure_payload(
                        resp.meta,
                        ErrorPayload {
                            code: ErrorCode::Ipc,
                            message: "batch applied in memory, but target netloom-gui did not save (version mismatch); restart netloom-gui or run netloom save".to_owned(),
                            expected_revision: None,
                            actual_revision: None,
                        },
                    );
                }
                return *resp;
            }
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

    dispatch_headless(circuit_path, request)
}

#[cfg(unix)]
enum IpcAttempt {
    Responded(Box<Response>),
    FallbackHeadless,
    TransportError(String),
}

#[cfg(unix)]
fn try_dispatch_ipc(sock_path: &Path, canonical_circuit: &Path, request: &Request) -> IpcAttempt {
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
        circuit: Some(canonical_circuit.to_path_buf()),
        request: request.clone(),
    };
    let mut payload = match serde_json::to_string(&envelope) {
        Ok(json) => json,
        Err(err) => {
            return IpcAttempt::TransportError(format!(
                "failed to serialize IPC request envelope: {err}"
            ));
        }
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
            .is_some_and(|e| e.code == ErrorCode::CircuitMismatch)
    {
        return IpcAttempt::FallbackHeadless;
    }

    IpcAttempt::Responded(Box::new(response))
}

/// Dispatches a `Request` in headless mode against the three-file board at `board_path`.
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
pub fn dispatch_headless(circuit_path: &Path, request: Request) -> Response {
    let store = CircuitStore::new(circuit_path);
    match request {
        Request::Batch { .. } | Request::ReviewPin { .. } => {
            let outcome = store.transact_with_symbols(|circuit, symbols| {
                let resp = execute_with_symbols(circuit, symbols, request, ExecutionMode::Headless);
                let persist = netloom_core::persistence::PersistCircuit {
                    circuit: resp.ok,
                    ..Default::default()
                };
                Ok((resp, persist))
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
            let outcome = store.transact_with_symbols(|circuit, symbols| {
                let resp = execute_with_symbols(circuit, symbols, request, ExecutionMode::Headless);
                let persist = netloom_core::persistence::PersistCircuit {
                    symbols: resp.ok,
                    ..Default::default()
                };
                Ok((resp, persist))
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
        Request::Export {
            net,
            sch,
            bom,
            out_dir,
        } => dispatch_headless_export(&store, net, sch, bom, out_dir.as_deref()),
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

fn dispatch_headless_export(
    store: &CircuitStore,
    net: bool,
    sch: bool,
    bom: bool,
    out_dir: Option<&str>,
) -> Response {
    let circuit = match store.load_circuit() {
        Ok(c) => c,
        Err(err) => {
            return Response::failure(
                ResponseMeta {
                    mode: ExecutionMode::Headless,
                    revision: 0,
                    dirty: false,
                },
                &err,
            );
        }
    };
    let symbols = match store.load_symbol_library() {
        Ok(s) => s,
        Err(err) => {
            return Response::failure(
                ResponseMeta {
                    mode: ExecutionMode::Headless,
                    revision: circuit.revision,
                    dirty: false,
                },
                &err,
            );
        }
    };
    let layout = match store.load_layout() {
        Ok(l) => l,
        Err(err) => {
            return Response::failure(
                ResponseMeta {
                    mode: ExecutionMode::Headless,
                    revision: circuit.revision,
                    dirty: false,
                },
                &err,
            );
        }
    };
    let target_dir = resolve_export_out_dir(out_dir, store);
    let meta = ResponseMeta {
        mode: ExecutionMode::Headless,
        revision: circuit.revision,
        dirty: false,
    };
    match export_to_dir(
        &circuit,
        &symbols,
        layout.as_ref(),
        &store.paths().circuit_name(),
        &target_dir,
        ExportOptions { net, sch, bom },
    ) {
        Ok(result) => Response::success(meta, ResponseData::Export(result)),
        Err(err) => Response::failure(meta, &err),
    }
}

fn resolve_export_out_dir(out_dir: Option<&str>, store: &CircuitStore) -> PathBuf {
    out_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                store
                    .paths()
                    .circuit_yaml
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf()
            },
            PathBuf::from,
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_export_out_dir_prefers_explicit_non_empty_and_falls_back_to_board_parent() {
        let store = CircuitStore::new("/tmp/circuits/demo.circuit.yaml");
        assert_eq!(
            resolve_export_out_dir(Some("  /tmp/out  "), &store),
            PathBuf::from("/tmp/out")
        );
        assert_eq!(
            resolve_export_out_dir(Some("   "), &store),
            PathBuf::from("/tmp/circuits")
        );
        assert_eq!(
            resolve_export_out_dir(None, &store),
            PathBuf::from("/tmp/circuits")
        );

        let bare_store = CircuitStore::new("demo.circuit.yaml");
        assert_eq!(
            resolve_export_out_dir(None, &bare_store),
            PathBuf::from(".")
        );
    }

    #[test]
    fn dispatch_dual_mode_rejects_invalid_circuit_path_upfront() {
        let resp = dispatch_dual_mode(
            Path::new("/tmp/netloom_missing_dir/../demo"),
            Request::Describe { search: None },
            &DispatchOptions::default(),
        );
        assert!(!resp.ok);
        assert_eq!(resp.meta.mode, ExecutionMode::Headless);
        assert_eq!(
            resp.error.as_ref().map(|e| e.code),
            Some(ErrorCode::Validation)
        );
    }
}
