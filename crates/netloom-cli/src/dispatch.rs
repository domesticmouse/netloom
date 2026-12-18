//! Headless board dispatch using `BoardStore` (Phase 2 adds live `AF_UNIX` IPC before fallback).

use std::path::Path;

use netloom_core::engine::{execute, execute_with_symbols};
use netloom_core::persistence::BoardStore;
use netloom_core::protocol::{ExecutionMode, Request, Response, ResponseMeta};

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
    }
}
