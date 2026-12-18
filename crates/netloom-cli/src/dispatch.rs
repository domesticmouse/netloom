//! Headless board dispatch using `BoardStore` (Phase 2 adds live `AF_UNIX` IPC before fallback).

use std::path::Path;

use netloom_core::engine::execute;
use netloom_core::persistence::BoardStore;
use netloom_core::protocol::{ExecutionMode, Request, Response, ResponseMeta};

/// Dispatches a `Request` in headless mode against the three-file board at `board_path`.
pub fn dispatch_headless(board_path: &Path, request: Request) -> Response {
    let store = BoardStore::new(board_path);
    match request {
        Request::Batch { .. } => {
            let outcome = store.transact_circuit(|circuit| {
                let resp = execute(circuit, request, ExecutionMode::Headless);
                let should_save = resp.ok;
                Ok((resp, should_save))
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
        Request::Describe { .. } => match store.load_circuit() {
            Ok(mut circuit) => execute(&mut circuit, request, ExecutionMode::Headless),
            Err(err) => Response::failure(
                ResponseMeta {
                    mode: ExecutionMode::Headless,
                    revision: 0,
                    dirty: false,
                },
                &err,
            ),
        },
    }
}
