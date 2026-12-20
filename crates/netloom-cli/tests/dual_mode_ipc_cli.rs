//! End-to-end dual-mode CLI integration tests verifying `dispatch_dual_mode()` in `netloom`:
//! - Routes `describe`, `query`, `check`, `batch`, `save`, `review-pin`, and `batch --save`
//!   over `AF_UNIX` NDJSON IPC (`mode: "ipc"`) when a live GUI socket is listening.
//! - Falls back transparently to locked headless disk execution (`mode: "headless"`) when the
//!   GUI is closed, when `--headless` is passed, or when the GUI has a different board open.

#![cfg(unix)]

use std::fs;
use std::io::{BufRead as _, BufReader, BufWriter, Write as _};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

use netloom_core::engine::execute_with_projection;
use netloom_core::error::ErrorCode;
use netloom_core::ipc::{IPC_SOCKET_ENV, canonicalize_circuit_path};
use netloom_core::model::Circuit;
use netloom_core::persistence::CircuitStore;
use netloom_core::projection::CircuitProjection;
use netloom_core::protocol::{
    ErrorPayload, ExecutionMode, QueryValue, Request, Response, ResponseData, ResponseMeta,
    SaveResult, WireRequest,
};
use netloom_core::symbol::SymbolLibrary;
use tempfile::TempDir;

fn netloom_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_netloom"))
}

fn fixture_board_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower-u1/envelope_follower_u1.circuit.yaml")
}

fn copy_u1_fixture_to(dir: &Path) -> PathBuf {
    let src_dir = fixture_board_path()
        .parent()
        .expect("fixture dir")
        .to_path_buf();
    for file_name in [
        "envelope_follower_u1.circuit.yaml",
        "envelope_follower_u1.symbols.kicad_sym",
        "envelope_follower_u1.layout.yaml",
    ] {
        let src = src_dir.join(file_name);
        if src.exists() {
            fs::copy(&src, dir.join(file_name)).expect("copy fixture file");
        }
    }
    dir.join("envelope_follower_u1.circuit.yaml")
}

struct MockLiveGuiState {
    store: CircuitStore,
    canonical_circuit: PathBuf,
    circuit: Circuit,
    symbols: SymbolLibrary,
    projection: CircuitProjection,
    dirty: bool,
}

impl MockLiveGuiState {
    fn open(board_path: &Path) -> Self {
        let store = CircuitStore::new(board_path);
        let circuit = store.load_circuit().expect("load circuit");
        let symbols = store.load_symbol_library().expect("load symbols");
        let projection = CircuitProjection::from_circuit(&circuit).expect("init projection");
        let canonical_circuit = canonicalize_circuit_path(board_path).expect("canonicalize board");
        Self {
            store,
            canonical_circuit,
            circuit,
            symbols,
            projection,
            dirty: false,
        }
    }

    fn handle(&mut self, wire: WireRequest) -> Response {
        let env = wire.into_envelope();
        if let Some(target) = &env.circuit
            && canonicalize_circuit_path(target).ok().as_ref() != Some(&self.canonical_circuit)
        {
            return Response::failure_payload(
                ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: self.circuit.revision,
                    dirty: self.dirty,
                },
                ErrorPayload {
                    code: ErrorCode::CircuitMismatch,
                    message: "different board open".to_owned(),
                    expected_revision: None,
                    actual_revision: None,
                },
            );
        }

        match env.request {
            Request::Save => {
                let mut saved_files = Vec::new();
                if self.dirty {
                    self.store
                        .save_circuit(&self.circuit)
                        .expect("save circuit");
                    self.dirty = false;
                    saved_files.push("envelope_follower_u1.circuit.yaml".to_owned());
                }
                let saved = !saved_files.is_empty();
                Response::success(
                    ResponseMeta {
                        mode: ExecutionMode::Ipc,
                        revision: self.circuit.revision,
                        dirty: self.dirty,
                    },
                    ResponseData::Save(SaveResult {
                        saved,
                        already_saved: !saved,
                        saved_files,
                    }),
                )
            }
            other => {
                let save_after = matches!(other, Request::Batch { save: true, .. });
                let is_mut = matches!(other, Request::Batch { .. } | Request::ReviewPin { .. });
                let mut resp = execute_with_projection(
                    &mut self.circuit,
                    &mut self.symbols,
                    &mut self.projection,
                    other,
                    ExecutionMode::Ipc,
                );
                if is_mut && resp.ok {
                    self.dirty = true;
                }
                if save_after && resp.ok {
                    self.store
                        .save_circuit(&self.circuit)
                        .expect("save circuit");
                    self.dirty = false;
                }
                resp.meta.dirty = self.dirty;
                resp
            }
        }
    }
}

struct MockIpcServer {
    sock_path: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockIpcServer {
    fn start(board_path: &Path, sock_path: PathBuf) -> Self {
        let state = Arc::new(Mutex::new(MockLiveGuiState::open(board_path)));
        let listener = UnixListener::bind(&sock_path).expect("bind mock unix listener");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut reader = BufReader::new(&stream);
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) > 0 {
                            let wire: WireRequest =
                                serde_json::from_str(line.trim()).expect("valid WireRequest");
                            let resp = state.lock().unwrap().handle(wire);
                            let mut out = serde_json::to_string(&resp).expect("serialize resp");
                            out.push('\n');
                            let mut writer = BufWriter::new(&stream);
                            let _ = writer.write_all(out.as_bytes());
                            let _ = writer.flush();
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            sock_path,
            stop,
            handle: Some(handle),
        }
    }

    fn shutdown(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.sock_path);
    }
}

impl Drop for MockIpcServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.sock_path);
    }
}

fn run_cli_json(board_path: &Path, sock_path: &Path, extra_args: &[&str]) -> (bool, Response) {
    let out = netloom_bin()
        .env(IPC_SOCKET_ENV, sock_path)
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-preset",
            "agent",
            "--output-format",
            "json",
        ])
        .args(extra_args)
        .output()
        .expect("run netloom CLI");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let resp: Response = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "failed to parse CLI JSON ({e}):\nstdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (out.status.success(), resp)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn cli_dual_mode_routes_live_ipc_and_falls_back_to_headless() {
    let sock_dir = tempfile::Builder::new()
        .prefix("nl-cli-")
        .tempdir_in("/tmp")
        .expect("short tmp socket dir");
    let sock_path = sock_dir.path().join("ipc.sock");

    let board_dir = TempDir::new().expect("board dir");
    let board_path = copy_u1_fixture_to(board_dir.path());

    // 1. Before GUI starts, CLI transparently runs in headless mode.
    let (ok, desc_closed) = run_cli_json(&board_path, &sock_path, &["describe"]);
    assert!(ok);
    assert_eq!(desc_closed.meta.mode, ExecutionMode::Headless);
    assert!(!desc_closed.meta.dirty);

    // Headless `netloom save` is a clean no-op (`already_saved: true`).
    let (ok, save_closed) = run_cli_json(&board_path, &sock_path, &["save"]);
    assert!(ok);
    assert_eq!(save_closed.meta.mode, ExecutionMode::Headless);
    assert!(matches!(
        save_closed.data,
        Some(ResponseData::Save(SaveResult {
            saved: false,
            already_saved: true,
            ..
        }))
    ));

    // 2. Start live AF_UNIX IPC server; CLI automatically routes over IPC (`mode: "ipc"`).
    let server = MockIpcServer::start(&board_path, sock_path.clone());

    let (ok, desc_live) = run_cli_json(&board_path, &sock_path, &["describe"]);
    assert!(ok);
    assert_eq!(desc_live.meta.mode, ExecutionMode::Ipc);
    let base_rev = desc_live.meta.revision;

    // `--headless` forces headless mode even while GUI IPC is listening.
    let (ok, desc_forced) = run_cli_json(&board_path, &sock_path, &["--headless", "describe"]);
    assert!(ok);
    assert_eq!(desc_forced.meta.mode, ExecutionMode::Headless);

    // 3. Run `netloom batch --stdin` over live IPC -> `mode: "ipc"`, `dirty: true`.
    let batch_payload = r#"{ "ops": [ { "op": "add_net", "name": "CLI_LIVE_NET" } ] }"#;
    let mut child = netloom_bin()
        .env(IPC_SOCKET_ENV, &sock_path)
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-preset",
            "agent",
            "--output-format",
            "json",
            "batch",
            "--stdin",
            "--expected-revision",
            &base_rev.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn netloom batch");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(batch_payload.as_bytes())
        .expect("write batch stdin");
    let batch_out = child.wait_with_output().expect("wait netloom batch");
    assert!(batch_out.status.success());
    let batch_resp: Response =
        serde_json::from_slice(&batch_out.stdout).expect("parse batch response");
    assert!(batch_resp.ok);
    assert_eq!(batch_resp.meta.mode, ExecutionMode::Ipc);
    assert!(batch_resp.meta.dirty);
    assert_eq!(batch_resp.meta.revision, base_rev + 1);

    // Query over IPC sees the live unsaved net immediately.
    let (ok, q_live) = run_cli_json(
        &board_path,
        &sock_path,
        &["query", "SELECT name FROM nets WHERE name = 'CLI_LIVE_NET'"],
    );
    assert!(ok);
    assert_eq!(q_live.meta.mode, ExecutionMode::Ipc);
    assert!(q_live.meta.dirty);
    let Some(ResponseData::Query(q_data)) = q_live.data else {
        panic!("expected Query");
    };
    assert_eq!(
        q_data.rows,
        vec![vec![QueryValue::Text("CLI_LIVE_NET".to_owned())]]
    );

    // `netloom check` over IPC passes on the live state.
    let (ok, check_live) = run_cli_json(&board_path, &sock_path, &["check"]);
    assert!(ok);
    assert_eq!(check_live.meta.mode, ExecutionMode::Ipc);

    // Non-CircuitMismatch domain error (e.g. CONFLICT on stale revision) returns over IPC without headless fallback.
    let mut conflict_child = netloom_bin()
        .env(IPC_SOCKET_ENV, &sock_path)
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-preset",
            "agent",
            "--output-format",
            "json",
            "batch",
            "--stdin",
            "--expected-revision",
            "999",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn conflict batch");
    conflict_child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(r#"{ "ops": [ { "op": "add_net", "name": "STALE_NET" } ] }"#.as_bytes())
        .expect("write conflict batch");
    let conflict_out = conflict_child.wait_with_output().expect("wait conflict");
    assert!(!conflict_out.status.success());
    let conflict_resp: Response =
        serde_json::from_slice(&conflict_out.stdout).expect("parse conflict resp");
    assert!(!conflict_resp.ok);
    assert_eq!(conflict_resp.meta.mode, ExecutionMode::Ipc);
    assert_eq!(
        conflict_resp.error.as_ref().map(|e| e.code),
        Some(ErrorCode::Conflict)
    );

    // Non-fallback socket connect error (e.g. >104-byte socket path -> InvalidInput) returns ErrorCode::Ipc.
    let overlong_sock = PathBuf::from(format!("/tmp/{}/ipc.sock", "z".repeat(120)));
    let (ok, transport_err) = run_cli_json(&board_path, &overlong_sock, &["describe"]);
    assert!(!ok);
    assert_eq!(transport_err.meta.mode, ExecutionMode::Ipc);
    assert_eq!(
        transport_err.error.as_ref().map(|e| e.code),
        Some(ErrorCode::Ipc)
    );

    // `netloom save` over IPC persists and clears dirty flag.
    let (ok, save_live) = run_cli_json(&board_path, &sock_path, &["save"]);
    assert!(ok);
    assert_eq!(save_live.meta.mode, ExecutionMode::Ipc);
    assert!(!save_live.meta.dirty);
    assert!(matches!(
        save_live.data,
        Some(ResponseData::Save(SaveResult {
            saved: true,
            already_saved: false,
            ..
        }))
    ));

    // `netloom batch --stdin --save` applies AND persists in one CLI invocation (`dirty: false`).
    let batch_save_payload = r#"{ "ops": [ { "op": "add_net", "name": "CLI_SAVED_NET" } ] }"#;
    let mut child2 = netloom_bin()
        .env(IPC_SOCKET_ENV, &sock_path)
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-preset",
            "agent",
            "--output-format",
            "json",
            "batch",
            "--stdin",
            "--save",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn netloom batch --save");
    child2
        .stdin
        .as_mut()
        .unwrap()
        .write_all(batch_save_payload.as_bytes())
        .expect("write batch --save stdin");
    let batch_save_out = child2.wait_with_output().expect("wait batch --save");
    assert!(batch_save_out.status.success());
    let batch_save_resp: Response =
        serde_json::from_slice(&batch_save_out.stdout).expect("parse batch --save resp");
    assert!(batch_save_resp.ok);
    assert_eq!(batch_save_resp.meta.mode, ExecutionMode::Ipc);
    assert!(!batch_save_resp.meta.dirty, "batch --save must clear dirty");

    // 4. Targeting a different board while GUI is running transparently falls back to headless.
    let other_dir = TempDir::new().expect("other board dir");
    let other_board = copy_u1_fixture_to(other_dir.path());
    let (ok, other_desc) = run_cli_json(&other_board, &sock_path, &["describe"]);
    assert!(ok);
    assert_eq!(
        other_desc.meta.mode,
        ExecutionMode::Headless,
        "CircuitMismatch must transparently fall back to headless"
    );

    // 5. Shut down GUI IPC server -> CLI falls back to headless and sees persisted nets on disk.
    server.shutdown();

    let (ok, q_after_close) = run_cli_json(
        &board_path,
        &sock_path,
        &[
            "query",
            "SELECT name FROM nets WHERE name IN ('CLI_LIVE_NET', 'CLI_SAVED_NET') ORDER BY name",
        ],
    );
    assert!(ok);
    assert_eq!(q_after_close.meta.mode, ExecutionMode::Headless);
    let Some(ResponseData::Query(q_closed_data)) = q_after_close.data else {
        panic!("expected Query");
    };
    assert_eq!(
        q_closed_data.rows,
        vec![
            vec![QueryValue::Text("CLI_LIVE_NET".to_owned())],
            vec![QueryValue::Text("CLI_SAVED_NET".to_owned())],
        ]
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn batch_save_sends_single_ipc_request_and_fails_fast_on_socket_drop_or_dirty_gui() {
    let board_dir = TempDir::new().expect("board tempdir");
    let board_path = copy_u1_fixture_to(board_dir.path());
    let sock_dir = tempfile::Builder::new()
        .tempdir_in("/tmp")
        .expect("short /tmp sock dir");

    // 1. Mid-request socket drop (EOF after accept) returns ErrorCode::Ipc without headless fallback.
    let drop_sock = sock_dir.path().join("drop.sock");
    let listener = UnixListener::bind(&drop_sock).expect("bind drop listener");
    let drop_handle = thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            // Drop stream without replying.
        }
    });

    let mut child = netloom_bin()
        .env(IPC_SOCKET_ENV, &drop_sock)
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-preset",
            "agent",
            "--output-format",
            "json",
            "batch",
            "--stdin",
            "--save",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn netloom batch --save against dropping server");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{ "ops": [ { "op": "add_net", "name": "DROPPED_NET" } ] }"#)
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait child");
    drop_handle.join().expect("join drop handle");
    assert!(!out.status.success());
    let resp: Response = serde_json::from_slice(&out.stdout).expect("parse drop resp");
    assert!(!resp.ok);
    assert_eq!(resp.meta.mode, ExecutionMode::Ipc);
    assert_eq!(resp.error.as_ref().map(|e| e.code), Some(ErrorCode::Ipc));

    // 2. Older GUI returning ok=true, dirty=true for Request::Batch { save: true } fails fast.
    let old_sock = sock_dir.path().join("old_gui.sock");
    let old_listener = UnixListener::bind(&old_sock).expect("bind old_gui listener");
    let request_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count_bg = Arc::clone(&request_count);
    let old_handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = old_listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            count_bg.fetch_add(1, Ordering::SeqCst);
            let fake_resp = Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: 1,
                    dirty: true,
                },
                ResponseData::Batch(netloom_core::protocol::BatchResult {
                    revision: 1,
                    applied_ops: 1,
                }),
            );
            let mut raw = serde_json::to_string(&fake_resp).unwrap();
            raw.push('\n');
            stream.write_all(raw.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    });

    let mut child2 = netloom_bin()
        .env(IPC_SOCKET_ENV, &old_sock)
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-preset",
            "agent",
            "--output-format",
            "json",
            "batch",
            "--stdin",
            "--save",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn netloom batch --save against older mock gui");
    child2
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{ "ops": [ { "op": "add_net", "name": "OLD_GUI_NET" } ] }"#)
        .expect("write stdin");
    let out2 = child2.wait_with_output().expect("wait child2");
    old_handle.join().expect("join old_handle");
    assert_eq!(
        request_count.load(Ordering::SeqCst),
        1,
        "batch --save must send only one IPC request"
    );
    assert!(!out2.status.success());
    let resp2: Response = serde_json::from_slice(&out2.stdout).expect("parse old gui resp");
    assert!(!resp2.ok);
    assert_eq!(resp2.error.as_ref().map(|e| e.code), Some(ErrorCode::Ipc));
    assert!(resp2.meta.dirty);
    assert!(
        resp2
            .error
            .as_ref()
            .unwrap()
            .message
            .contains("version mismatch"),
        "unexpected error: {:?}",
        resp2.error
    );
}
