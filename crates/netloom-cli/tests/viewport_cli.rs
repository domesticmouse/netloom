//! End-to-end CLI integration tests for `netloom viewport state | focus | highlight | clear`
//! in both headless mode (`{ status: "gui_not_running" }`) and live `AF_UNIX` IPC mode.

#![cfg(unix)]

use std::fs;
use std::io::{BufRead as _, BufReader, BufWriter, Write as _};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

use netloom_core::error::ErrorCode;
use netloom_core::ipc::{IPC_SOCKET_ENV, canonicalize_circuit_path};
use netloom_core::model::Circuit;
use netloom_core::persistence::CircuitStore;
use netloom_core::protocol::{
    ErrorPayload, ExecutionMode, Request, ResolvedViewportTarget, Response, ResponseData,
    ResponseMeta, SelectedComponentInfo, ViewportCameraBounds, ViewportFocusResult,
    ViewportHighlightResult, ViewportStateResult, ViewportStatus, WireRequest,
};
use netloom_core::viewport::{resolve_focus_target, resolve_highlight_targets};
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

struct MockViewportGui {
    canonical_circuit: PathBuf,
    circuit: Circuit,
    highlighted: Vec<ResolvedViewportTarget>,
    camera: ViewportCameraBounds,
}

impl MockViewportGui {
    fn open(board_path: &Path) -> Self {
        let store = CircuitStore::new(board_path);
        let circuit = store.load_circuit().expect("load circuit");
        Self {
            canonical_circuit: canonicalize_circuit_path(board_path).expect("canonicalize board"),
            circuit,
            highlighted: Vec::new(),
            camera: ViewportCameraBounds {
                min_x: -20.0,
                min_y: -20.0,
                max_x: 220.0,
                max_y: 130.0,
                zoom: 6.0,
            },
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn handle(&mut self, wire: WireRequest) -> Response {
        let env = wire.into_envelope();
        let meta = ResponseMeta {
            mode: ExecutionMode::Ipc,
            revision: self.circuit.revision,
            dirty: false,
        };
        if let Some(target) = &env.circuit
            && canonicalize_circuit_path(target).ok().as_ref() != Some(&self.canonical_circuit)
        {
            return Response::failure_payload(
                meta,
                ErrorPayload {
                    code: ErrorCode::CircuitMismatch,
                    message: "different board open".to_owned(),
                    expected_revision: None,
                    actual_revision: None,
                },
            );
        }

        match env.request {
            Request::ViewportState => {
                let selected_component =
                    self.circuit
                        .components
                        .first()
                        .map(|c| SelectedComponentInfo {
                            id: c.id.clone(),
                            refdes: c.refdes.clone(),
                            value: c.value.clone(),
                        });
                Response::success(
                    meta,
                    ResponseData::ViewportState(Box::new(ViewportStateResult {
                        status: ViewportStatus::Ok,
                        selected_component,
                        selected_units: Vec::new(),
                        selected_pin: None,
                        illuminated_net: None,
                        highlighted_targets: self.highlighted.clone(),
                        active_block: None,
                        active_drawer: None,
                        camera: Some(self.camera),
                        open_review_pin: None,
                    })),
                )
            }
            Request::ViewportFocus { target } => match resolve_focus_target(&self.circuit, &target)
            {
                Ok(resolved) => {
                    self.camera = ViewportCameraBounds {
                        min_x: 10.0,
                        min_y: 15.0,
                        max_x: 90.0,
                        max_y: 65.0,
                        zoom: 12.0,
                    };
                    Response::success(
                        meta,
                        ResponseData::ViewportFocus(ViewportFocusResult {
                            status: ViewportStatus::Ok,
                            target: Some(resolved),
                            camera: Some(self.camera),
                        }),
                    )
                }
                Err(err) => Response::failure(meta, &err),
            },
            Request::ViewportHighlight { targets, clear } => {
                if clear || targets.is_empty() {
                    self.highlighted.clear();
                    return Response::success(
                        meta,
                        ResponseData::ViewportHighlight(ViewportHighlightResult {
                            status: ViewportStatus::Ok,
                            cleared: true,
                            targets: Vec::new(),
                        }),
                    );
                }
                match resolve_highlight_targets(&self.circuit, &targets) {
                    Ok(resolved) => {
                        self.highlighted.clone_from(&resolved);
                        Response::success(
                            meta,
                            ResponseData::ViewportHighlight(ViewportHighlightResult {
                                status: ViewportStatus::Ok,
                                cleared: false,
                                targets: resolved,
                            }),
                        )
                    }
                    Err(err) => Response::failure(meta, &err),
                }
            }
            _ => Response::failure_payload(
                meta,
                ErrorPayload {
                    code: ErrorCode::Validation,
                    message: "unexpected non-viewport request".to_owned(),
                    expected_revision: None,
                    actual_revision: None,
                },
            ),
        }
    }
}

struct MockViewportServer {
    sock_path: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockViewportServer {
    fn start(board_path: &Path, sock_path: PathBuf) -> Self {
        let state = Arc::new(Mutex::new(MockViewportGui::open(board_path)));
        let listener = UnixListener::bind(&sock_path).expect("bind unix listener");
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
}

impl Drop for MockViewportServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.sock_path);
    }
}

fn run_cli(
    board_path: &Path,
    sock_path: &Path,
    preset: &str,
    format: &str,
    extra_args: &[&str],
) -> (bool, String) {
    let out = netloom_bin()
        .env(IPC_SOCKET_ENV, sock_path)
        .args([
            "--circuit",
            board_path.to_str().unwrap(),
            "--output-preset",
            preset,
            "--output-format",
            format,
        ])
        .args(extra_args)
        .output()
        .expect("run netloom CLI");

    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success(), stdout)
}

#[test]
fn headless_viewport_commands_return_non_fatal_gui_not_running() {
    let sock_dir = tempfile::Builder::new()
        .prefix("nl-vp-hl-")
        .tempdir_in("/tmp")
        .expect("short tmp socket dir");
    // Unbound socket path simulates GUI closed.
    let missing_sock = sock_dir.path().join("closed.sock");

    let board_dir = TempDir::new().expect("board temp dir");
    let board_path = copy_u1_fixture_to(board_dir.path());
    let expected_rev = CircuitStore::new(&board_path)
        .load_circuit()
        .expect("load circuit")
        .revision;

    for args in [
        &["viewport", "state"][..],
        &["viewport", "focus", "U1"][..],
        &["viewport", "highlight", "U1", "NET_U1A_POS"][..],
        &["viewport", "clear"][..],
    ] {
        // JSON format
        let (ok, stdout) = run_cli(&board_path, &missing_sock, "agent", "json", args);
        assert!(ok, "headless {args:?} must exit 0, stdout={stdout}");
        let resp: Response = serde_json::from_str(&stdout).expect("valid Response JSON");
        assert!(resp.ok);
        assert_eq!(resp.meta.mode, ExecutionMode::Headless);
        assert_eq!(resp.meta.revision, expected_rev);
        assert!(!resp.meta.dirty);
        let val = serde_json::to_value(&resp).expect("to_value");
        assert_eq!(val["data"]["status"], "gui_not_running");

        // Agent & Human text formats
        let (ok_agent, agent_txt) = run_cli(&board_path, &missing_sock, "agent", "text", args);
        assert!(ok_agent);
        assert_eq!(agent_txt, "status=gui_not_running");

        let (ok_human, human_txt) = run_cli(&board_path, &missing_sock, "human", "text", args);
        assert!(ok_human);
        assert_eq!(human_txt, "Viewport unavailable (gui_not_running).");
    }
}

#[test]
fn live_ipc_viewport_cli_state_focus_highlight_clear_end_to_end() {
    let sock_dir = tempfile::Builder::new()
        .prefix("nl-vp-cli-")
        .tempdir_in("/tmp")
        .expect("short tmp socket dir");
    let sock_path = sock_dir.path().join("ipc.sock");

    let board_dir = TempDir::new().expect("board temp dir");
    let board_path = copy_u1_fixture_to(board_dir.path());

    let _server = MockViewportServer::start(&board_path, sock_path.clone());

    // 1. `netloom viewport state` (JSON + agent text + human text)
    let (ok, stdout) = run_cli(
        &board_path,
        &sock_path,
        "agent",
        "json",
        &["viewport", "state"],
    );
    assert!(ok, "viewport state failed: {stdout}");
    let resp: Response = serde_json::from_str(&stdout).expect("parse Response");
    assert!(resp.ok);
    assert_eq!(resp.meta.mode, ExecutionMode::Ipc);
    assert!(matches!(
        resp.data.as_ref(),
        Some(ResponseData::ViewportState(vs)) if vs.status == ViewportStatus::Ok
    ));

    let (ok_txt, agent_txt) = run_cli(
        &board_path,
        &sock_path,
        "agent",
        "text",
        &["viewport", "state"],
    );
    assert!(ok_txt);
    assert!(agent_txt.contains("status=ok"));
    assert!(agent_txt.contains("camera="));

    // 2. `netloom viewport focus U1`
    let (ok, stdout) = run_cli(
        &board_path,
        &sock_path,
        "agent",
        "json",
        &["viewport", "focus", "U1"],
    );
    assert!(ok, "viewport focus failed: {stdout}");
    let resp: Response = serde_json::from_str(&stdout).expect("parse Response");
    assert!(resp.ok);
    assert_eq!(resp.meta.mode, ExecutionMode::Ipc);
    let Some(ResponseData::ViewportFocus(vf)) = resp.data else {
        panic!("expected ViewportFocus");
    };
    assert_eq!(vf.status, ViewportStatus::Ok);
    assert_eq!(vf.target.as_ref().map(|t| t.label.as_str()), Some("U1"));
    assert_eq!(vf.camera.map(|c| c.zoom), Some(12.0));

    // 3. `netloom viewport highlight U1 NET_U1A_POS` (JSON + JSONL)
    let (ok, stdout) = run_cli(
        &board_path,
        &sock_path,
        "agent",
        "json",
        &["viewport", "highlight", "U1", "NET_U1A_POS"],
    );
    assert!(ok, "viewport highlight failed: {stdout}");
    let resp: Response = serde_json::from_str(&stdout).expect("parse Response");
    assert!(resp.ok);
    let Some(ResponseData::ViewportHighlight(vh)) = resp.data else {
        panic!("expected ViewportHighlight");
    };
    assert_eq!(vh.status, ViewportStatus::Ok);
    assert!(!vh.cleared);
    assert_eq!(vh.targets.len(), 2);

    let (ok_jsonl, jsonl_out) = run_cli(
        &board_path,
        &sock_path,
        "agent",
        "jsonl",
        &["viewport", "state"],
    );
    assert!(ok_jsonl);
    assert!(jsonl_out.contains(r#""kind":"viewport_state""#));
    assert!(jsonl_out.contains(r#""label":"NET_U1A_POS""#));

    // 4. `netloom viewport clear`
    let (ok, stdout) = run_cli(
        &board_path,
        &sock_path,
        "human",
        "text",
        &["viewport", "clear"],
    );
    assert!(ok, "viewport clear failed: {stdout}");
    assert_eq!(stdout, "Cleared viewport highlights.");

    // 5. `--headless` forces headless gui_not_running even while live GUI server is up.
    let (ok, stdout) = run_cli(
        &board_path,
        &sock_path,
        "agent",
        "json",
        &["--headless", "viewport", "state"],
    );
    assert!(ok);
    let resp: Response = serde_json::from_str(&stdout).expect("parse Response");
    assert_eq!(resp.meta.mode, ExecutionMode::Headless);
    let val = serde_json::to_value(&resp).expect("to_value");
    assert_eq!(val["data"]["status"], "gui_not_running");
}
