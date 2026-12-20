//! Phase 2 Verification Gate: Live `AF_UNIX` NDJSON IPC round-trip test on the 35-part
//! Envelope Follower U1 benchmark (`fixtures/envelope-follower-u1/`).
//!
//! Verifies:
//! - Single-instance `ipc.lock` (`File::try_lock()`) + `0o600` socket permissions
//! - Zero-Tokio `async-net` + `async_channel` + `oneshot` server bridged to a dedicated `!Send`
//!   foreground `DocumentSession` thread
//! - Live `batch` mutation over `AF_UNIX` with non-destructive dirty-state tracking
//! - `describe` / `query` (`:memory:` SQLite) / `check` parity against live in-memory state
//! - Incremental orthogonal wire re-routing and corner minimap / scene refresh
//! - `expected_revision` optimistic concurrency `CONFLICT` over live IPC
//! - Single-step `Cmd+Z` undo and `Cmd+Shift+Z` redo across live `batch` edits
//! - Live `review-pin` and `save` persistence to disk, plus `CircuitMismatch` routing guard.

use std::fs;
use std::io::{BufRead as _, BufReader, BufWriter, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use futures_channel::oneshot;
use netloom_core::error::ErrorCode;
use netloom_core::ipc::canonicalize_circuit_path;
use netloom_core::model::{AssemblyBucket, Sourcing};
use netloom_core::persistence::CircuitStore;
use netloom_core::protocol::{
    BatchOp, ExecutionMode, IpcEnvelope, PinSpec, QueryValue, Request, Response, ResponseData,
    ReviewPinAction, ReviewTargetSpec, UnitSpec,
};
use netloom_gui::ipc::{
    IpcBindError, IpcCommand, IpcSocketLock, MAX_IPC_LINE_BYTES, bind_single_instance_listener,
    handle_ipc_connection,
};
use netloom_gui::minimap::{MINIMAP_HEIGHT_PX, MINIMAP_WIDTH_PX, MinimapTransform};
use netloom_gui::session::DocumentSession;
use tempfile::TempDir;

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

/// Snapshot of UI-observable scene/minimap state returned from the foreground dispatcher thread.
struct SceneSnapshot {
    refresh_count: u64,
    unit_count: usize,
    dirty: bool,
    has_ipc_test_net: bool,
    ipc_test_net_all_orthogonal: bool,
    minimap_scale: f64,
}

enum ForegroundMsg {
    Ipc(IpcCommand),
    Snapshot(oneshot::Sender<SceneSnapshot>),
    Undo(oneshot::Sender<Option<String>>),
    Redo(oneshot::Sender<Option<String>>),
}

/// Starts a real zero-Tokio `async-net` + `ipc.lock` + `async_channel` + `oneshot` IPC server
/// bridged to a dedicated `!Send` foreground `DocumentSession` thread, mirroring
/// `start_gpui_ipc_server` without requiring a macOS `WindowServer` display in headless CI.
struct LiveTestGuiServer {
    sock_path: PathBuf,
    fg_tx: async_channel::Sender<ForegroundMsg>,
    _shutdown_tx: async_channel::Sender<()>,
    _lock: IpcSocketLock,
}

impl LiveTestGuiServer {
    fn start(board_path: &Path, sock_path: PathBuf) -> Self {
        let bound = bind_single_instance_listener(sock_path.clone()).expect("bind IPC listener");
        let (cmd_tx, cmd_rx) = async_channel::bounded::<IpcCommand>(64);
        let (fg_tx, fg_rx) = async_channel::bounded::<ForegroundMsg>(64);
        let (shutdown_tx, shutdown_rx) = async_channel::bounded::<()>(1);

        // Background accept loop (same `async-net` + `handle_ipc_connection` as GPUI BackgroundExecutor).
        let listener = bound.listener;
        let cmd_tx_accept = cmd_tx.clone();
        thread::spawn(move || {
            futures_lite::future::block_on(async move {
                loop {
                    let stop_fut = async {
                        let _ = shutdown_rx.recv().await;
                        None
                    };
                    let accept_fut = async { listener.accept().await.ok() };
                    let Some((stream, _addr)) =
                        futures_lite::future::or(stop_fut, accept_fut).await
                    else {
                        break;
                    };
                    let tx = cmd_tx_accept.clone();
                    let shutdown = shutdown_rx.clone();
                    thread::spawn(move || {
                        futures_lite::future::block_on(handle_ipc_connection(stream, tx, shutdown));
                    });
                }
            });
        });

        // Bridge `IpcCommand` channel into the foreground message loop.
        let fg_tx_bridge = fg_tx.clone();
        thread::spawn(move || {
            while let Ok(cmd) = cmd_rx.recv_blocking() {
                if fg_tx_bridge.send_blocking(ForegroundMsg::Ipc(cmd)).is_err() {
                    break;
                }
            }
        });

        // Dedicated foreground thread owning the `!Send` `DocumentSession`.
        let board_owned = board_path.to_path_buf();
        let (ready_tx, ready_rx) = oneshot::channel();
        thread::spawn(move || {
            let mut session = DocumentSession::open(&board_owned).expect("open DocumentSession");
            let _ = ready_tx.send(());
            while let Ok(msg) = fg_rx.recv_blocking() {
                match msg {
                    ForegroundMsg::Ipc(cmd) => {
                        let resp = session.handle_ipc_wire_request(cmd.request);
                        let _ = cmd.reply.send(resp);
                    }
                    ForegroundMsg::Snapshot(reply) => {
                        let routed = session.scene.routes.nets.get("IPC_TEST_NET");
                        let mm = MinimapTransform::try_new(
                            session.scene.world_bounds,
                            f64::from(MINIMAP_WIDTH_PX),
                            f64::from(MINIMAP_HEIGHT_PX),
                        )
                        .expect("valid minimap");
                        let _ = reply.send(SceneSnapshot {
                            refresh_count: session.scene_refresh_count(),
                            unit_count: session.scene.units.len(),
                            dirty: session.is_dirty(),
                            has_ipc_test_net: routed.is_some(),
                            ipc_test_net_all_orthogonal: routed.is_some_and(|r| {
                                !r.segments.is_empty()
                                    && r.segments.iter().all(|s| s.is_orthogonal())
                            }),
                            minimap_scale: mm.scale,
                        });
                    }
                    ForegroundMsg::Undo(reply) => {
                        let _ = reply.send(session.undo());
                    }
                    ForegroundMsg::Redo(reply) => {
                        let _ = reply.send(session.redo());
                    }
                }
            }
        });
        futures_lite::future::block_on(ready_rx).expect("foreground session initialized");

        Self {
            sock_path,
            fg_tx,
            _lock: bound.lock,
            _shutdown_tx: shutdown_tx,
        }
    }

    fn snapshot(&self) -> SceneSnapshot {
        let (tx, rx) = oneshot::channel();
        self.fg_tx
            .send_blocking(ForegroundMsg::Snapshot(tx))
            .expect("send snapshot");
        futures_lite::future::block_on(rx).expect("recv snapshot")
    }

    fn undo(&self) -> Option<String> {
        let (tx, rx) = oneshot::channel();
        self.fg_tx
            .send_blocking(ForegroundMsg::Undo(tx))
            .expect("send undo");
        futures_lite::future::block_on(rx).expect("recv undo")
    }

    fn redo(&self) -> Option<String> {
        let (tx, rx) = oneshot::channel();
        self.fg_tx
            .send_blocking(ForegroundMsg::Redo(tx))
            .expect("send redo");
        futures_lite::future::block_on(rx).expect("recv redo")
    }

    fn send(&self, board_path: Option<&Path>, request: Request) -> Response {
        let stream = UnixStream::connect(&self.sock_path).expect("connect to live IPC socket");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("set read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .expect("set write timeout");

        let envelope = IpcEnvelope {
            circuit: board_path.map(|p| canonicalize_circuit_path(p).expect("canonicalize board")),
            request,
        };
        let mut line = serde_json::to_string(&envelope).expect("serialize envelope");
        line.push('\n');
        {
            let mut writer = BufWriter::new(&stream);
            writer.write_all(line.as_bytes()).expect("write request");
            writer.flush().expect("flush request");
        }

        let mut reader = BufReader::new(&stream);
        let mut reply = String::new();
        let n = reader.read_line(&mut reply).expect("read response line");
        assert!(n > 0, "expected non-empty NDJSON reply");
        serde_json::from_str(reply.trim()).expect("parse Response JSON")
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn phase2_envelope_follower_u1_live_ipc_roundtrip_gate() {
    // Use a short `/tmp` directory for the socket so macOS `sun_path[104]` is always satisfied.
    let sock_dir = tempfile::Builder::new()
        .prefix("nl-ipc-")
        .tempdir_in("/tmp")
        .expect("short tmp socket dir");
    let sock_path = sock_dir.path().join("ipc.sock");

    let board_dir = TempDir::new().expect("board temp dir");
    let board_path = copy_u1_fixture_to(board_dir.path());
    let initial_disk_yaml = fs::read_to_string(&board_path).expect("read initial disk yaml");

    // 1. Start single-instance live AF_UNIX NDJSON IPC server on the 35-part U1 benchmark.
    let server = LiveTestGuiServer::start(&board_path, sock_path.clone());

    // Verify 0o600 permissions on ipc.sock and single-instance `ipc.lock` enforcement.
    let mode = fs::metadata(&sock_path)
        .expect("sock metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "ipc.sock must have 0o600 permissions");
    assert!(
        matches!(
            bind_single_instance_listener(sock_path.clone()),
            Err(IpcBindError::AlreadyRunning { .. })
        ),
        "second GUI instance must fail fast with AlreadyRunning on ipc.lock"
    );

    // 2. Verify baseline `describe`, `query`, and `check` parity over live IPC (`mode: "ipc"`, `dirty: false`).
    let desc_before = server.send(Some(&board_path), Request::Describe { search: None });
    assert!(desc_before.ok);
    assert_eq!(desc_before.meta.mode, ExecutionMode::Ipc);
    assert!(!desc_before.meta.dirty);
    let initial_rev = desc_before.meta.revision;
    let Some(ResponseData::Describe(desc_data)) = desc_before.data else {
        panic!("expected Describe data");
    };
    assert_eq!(desc_data.summary.components, 35);

    let query_before = server.send(
        Some(&board_path),
        Request::Query {
            sql: "SELECT COUNT(*) FROM components".to_owned(),
        },
    );
    assert!(query_before.ok);
    assert_eq!(query_before.meta.mode, ExecutionMode::Ipc);
    let Some(ResponseData::Query(q_data)) = query_before.data else {
        panic!("expected Query data");
    };
    assert_eq!(q_data.rows, vec![vec![QueryValue::Integer(35)]]);

    let check_before = server.send(Some(&board_path), Request::Check);
    assert!(check_before.ok);
    assert_eq!(check_before.meta.mode, ExecutionMode::Ipc);
    let Some(ResponseData::Check(erc_before)) = check_before.data else {
        panic!("expected Check data");
    };
    assert!(erc_before.passed, "U1 baseline must pass ERC with 0 errors");

    let snap_before = server.snapshot();

    // 3. Apply a live multi-op atomic `batch` over AF_UNIX adding two resistors + a new routed net.
    let batch_req = Request::Batch {
        save: false,
        expected_revision: Some(initial_rev),
        ops: vec![
            BatchOp::AddComponent {
                refdes: "R_IPC1".to_owned(),
                symbol_id: "Device:R".to_owned(),
                value: "10k".to_owned(),
                footprint: Some("Resistor_SMD:R_0603_1608Metric".to_owned()),
                assembly_bucket: AssemblyBucket::BasicSmd,
                sourcing: Sourcing {
                    lcsc: Some("C25804".to_owned()),
                    ..Sourcing::default()
                },
                units: vec![UnitSpec {
                    unit_number: 1,
                    name: None,
                    block: Some("input_preamp".to_owned()),
                    pins: vec![
                        PinSpec {
                            number: "1".to_owned(),
                            name: "~".to_owned(),
                            electrical_type: netloom_core::model::PinElectricalType::Passive,
                        },
                        PinSpec {
                            number: "2".to_owned(),
                            name: "~".to_owned(),
                            electrical_type: netloom_core::model::PinElectricalType::Passive,
                        },
                    ],
                }],
            },
            BatchOp::AddComponent {
                refdes: "R_IPC2".to_owned(),
                symbol_id: "Device:R".to_owned(),
                value: "10k".to_owned(),
                footprint: Some("Resistor_SMD:R_0603_1608Metric".to_owned()),
                assembly_bucket: AssemblyBucket::BasicSmd,
                sourcing: Sourcing {
                    lcsc: Some("C25804".to_owned()),
                    ..Sourcing::default()
                },
                units: vec![UnitSpec {
                    unit_number: 1,
                    name: None,
                    block: Some("input_preamp".to_owned()),
                    pins: vec![
                        PinSpec {
                            number: "1".to_owned(),
                            name: "~".to_owned(),
                            electrical_type: netloom_core::model::PinElectricalType::Passive,
                        },
                        PinSpec {
                            number: "2".to_owned(),
                            name: "~".to_owned(),
                            electrical_type: netloom_core::model::PinElectricalType::Passive,
                        },
                    ],
                }],
            },
            BatchOp::AddNet {
                name: "IPC_TEST_NET".to_owned(),
                net_class: None,
                power_rail: None,
            },
            BatchOp::ConnectPin {
                pin: "R_IPC1.1".to_owned(),
                net: "IPC_TEST_NET".to_owned(),
            },
            BatchOp::ConnectPin {
                pin: "R_IPC2.1".to_owned(),
                net: "IPC_TEST_NET".to_owned(),
            },
            BatchOp::ConnectPin {
                pin: "R_IPC1.2".to_owned(),
                net: "GND".to_owned(),
            },
            BatchOp::ConnectPin {
                pin: "R_IPC2.2".to_owned(),
                net: "GND".to_owned(),
            },
        ],
    };

    let batch_resp = server.send(Some(&board_path), batch_req);
    assert!(batch_resp.ok, "live batch failed: {:?}", batch_resp.error);
    assert_eq!(batch_resp.meta.mode, ExecutionMode::Ipc);
    assert!(
        batch_resp.meta.dirty,
        "live IPC batch must mark document dirty without auto-saving"
    );
    assert_eq!(batch_resp.meta.revision, initial_rev + 1);

    // Disk file must remain untouched until explicit save!
    assert_eq!(
        fs::read_to_string(&board_path).expect("read disk after live batch"),
        initial_disk_yaml,
        "live IPC batch must NOT auto-save to disk"
    );

    // 4. Verify `describe`, `query`, and `check` parity against live in-memory state.
    let desc_live = server.send(
        Some(&board_path),
        Request::Describe {
            search: Some("R_IPC".to_owned()),
        },
    );
    assert!(desc_live.ok);
    assert!(desc_live.meta.dirty);
    let Some(ResponseData::Describe(d_live)) = desc_live.data else {
        panic!("expected Describe");
    };
    assert_eq!(d_live.summary.components, 37);
    assert_eq!(d_live.components.len(), 2);

    let query_live = server.send(
        Some(&board_path),
        Request::Query {
            sql: "SELECT refdes FROM components WHERE refdes LIKE 'R_IPC%' ORDER BY refdes"
                .to_owned(),
        },
    );
    assert!(query_live.ok);
    let Some(ResponseData::Query(q_live)) = query_live.data else {
        panic!("expected Query");
    };
    assert_eq!(
        q_live.rows,
        vec![
            vec![QueryValue::Text("R_IPC1".to_owned())],
            vec![QueryValue::Text("R_IPC2".to_owned())],
        ]
    );

    let check_live = server.send(Some(&board_path), Request::Check);
    assert!(check_live.ok);
    let Some(ResponseData::Check(erc_live)) = check_live.data else {
        panic!("expected Check");
    };
    assert!(erc_live.passed, "mutated U1 circuit should still pass ERC");

    // 5. Verify canvas scene, orthogonal wire router, and corner minimap refreshed live.
    let snap_after = server.snapshot();
    assert!(
        snap_after.refresh_count > snap_before.refresh_count,
        "SceneCache must refresh after live IPC batch"
    );
    assert_eq!(snap_after.unit_count, snap_before.unit_count + 2);
    assert!(snap_after.dirty);
    assert!(
        snap_after.has_ipc_test_net,
        "new signal net IPC_TEST_NET must be orthogonally routed"
    );
    assert!(snap_after.ipc_test_net_all_orthogonal);
    assert!(snap_after.minimap_scale > 0.0);

    // 6. Verify optimistic concurrency rejects stale `expected_revision` cleanly with `CONFLICT`.
    let conflict_resp = server.send(
        Some(&board_path),
        Request::Batch {
            save: false,
            expected_revision: Some(initial_rev), // stale!
            ops: vec![BatchOp::AddNet {
                name: "SHOULD_NOT_EXIST".to_owned(),
                net_class: None,
                power_rail: None,
            }],
        },
    );
    assert!(!conflict_resp.ok);
    assert_eq!(conflict_resp.meta.mode, ExecutionMode::Ipc);
    let err = conflict_resp.error.expect("CONFLICT payload");
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(err.expected_revision, Some(initial_rev));
    assert_eq!(err.actual_revision, Some(initial_rev + 1));

    // 7. Single-step `Cmd+Z` undo reverts the entire 7-op live batch in ONE step.
    let label = server.undo().expect("undo live batch");
    assert!(label.contains("batch"));
    let snap_undone = server.snapshot();
    assert!(
        !snap_undone.dirty,
        "undoing back to clean state clears dirty"
    );
    assert_eq!(snap_undone.unit_count, snap_before.unit_count);
    assert!(
        !snap_undone.has_ipc_test_net,
        "undo must remove routed wires for undone net"
    );

    // Verify `:memory:` SQLite projection & `describe` reflect the single-step undo immediately.
    let query_after_undo = server.send(
        Some(&board_path),
        Request::Query {
            sql: "SELECT COUNT(*) FROM components".to_owned(),
        },
    );
    assert!(query_after_undo.ok);
    assert!(!query_after_undo.meta.dirty);
    assert_eq!(query_after_undo.meta.revision, initial_rev);
    let Some(ResponseData::Query(q_undo)) = query_after_undo.data else {
        panic!("expected Query");
    };
    assert_eq!(q_undo.rows, vec![vec![QueryValue::Integer(35)]]);

    // 8. `Cmd+Shift+Z` redo restores the batch cleanly and marks dirty again.
    assert!(server.redo().is_some());
    let snap_redone = server.snapshot();
    assert!(snap_redone.dirty);
    assert!(snap_redone.has_ipc_test_net);

    // 9. Verify `review-pin` works live over IPC as well.
    let rp_resp = server.send(
        Some(&board_path),
        Request::ReviewPin {
            action: ReviewPinAction::Add {
                target: ReviewTargetSpec::Component {
                    target: "R_IPC1".to_owned(),
                },
                author: "agy".to_owned(),
                body: "Verify 10k feedback resistor value".to_owned(),
                owner: Some("human".to_owned()),
            },
        },
    );
    assert!(rp_resp.ok);
    assert_eq!(rp_resp.meta.mode, ExecutionMode::Ipc);
    assert!(rp_resp.meta.dirty);

    // 10. Verify CircuitMismatch when targeting a different board path.
    let other_board = board_dir.path().join("other_board.circuit.yaml");
    let mismatch_resp = server.send(Some(&other_board), Request::Describe { search: None });
    assert!(!mismatch_resp.ok);
    assert_eq!(
        mismatch_resp.error.as_ref().map(|e| e.code),
        Some(ErrorCode::CircuitMismatch)
    );

    // 11. Persist via live `Request::Save` and confirm disk parity.
    let save_resp = server.send(Some(&board_path), Request::Save);
    assert!(save_resp.ok, "save failed: {:?}", save_resp.error);
    assert_eq!(save_resp.meta.mode, ExecutionMode::Ipc);
    assert!(!save_resp.meta.dirty, "save must clear dirty flag");
    let Some(ResponseData::Save(save_data)) = save_resp.data else {
        panic!("expected SaveResult");
    };
    assert!(save_data.saved);
    assert!(!save_data.already_saved);
    assert!(
        save_data
            .saved_files
            .iter()
            .any(|f| f.ends_with(".circuit.yaml"))
    );

    let reloaded = CircuitStore::new(&board_path)
        .load_circuit()
        .expect("reload saved circuit from disk");
    assert_eq!(reloaded.components.len(), 37);
    assert!(reloaded.components.iter().any(|c| c.refdes == "R_IPC1"));
    assert_eq!(reloaded.review_pins.len(), 1);
}

#[test]
fn live_ipc_rejects_oversized_line_and_serves_subsequent_clients() {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let board_dir = TempDir::new().expect("board tempdir");
    let board_path = copy_u1_fixture_to(board_dir.path());
    let sock_dir = tempfile::Builder::new()
        .tempdir_in("/tmp")
        .expect("short /tmp sock dir");
    let sock_path = sock_dir.path().join("ipc.sock");
    let server = LiveTestGuiServer::start(&board_path, sock_path.clone());

    // Send MAX_IPC_LINE_BYTES + 1 bytes (1 byte over cap, no newline).
    let mut stream = UnixStream::connect(&sock_path).expect("connect unix socket");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    let mut oversized = vec![b'a'; MAX_IPC_LINE_BYTES + 1];
    stream
        .write_all(&oversized)
        .expect("write oversized payload");
    stream.flush().expect("flush oversized payload");
    oversized.clear();

    let mut reader = BufReader::new(stream);
    let mut reply_line = String::new();
    let n = reader
        .read_line(&mut reply_line)
        .expect("read validation error response");
    assert!(n > 0, "expected ErrorCode::Validation reply");
    let resp: Response = serde_json::from_str(reply_line.trim()).expect("parse Response JSON");
    assert!(!resp.ok);
    assert_eq!(
        resp.error.as_ref().map(|e| e.code),
        Some(ErrorCode::Validation)
    );

    // Server must close the connection immediately after writing the overflow error.
    let mut eof_buf = [0u8; 1];
    assert_eq!(
        reader.read(&mut eof_buf).expect("read EOF after overflow"),
        0
    );

    // Subsequent valid client requests continue to succeed.
    let ok_resp = server.send(Some(&board_path), Request::Describe { search: None });
    assert!(ok_resp.ok, "subsequent client failed: {:?}", ok_resp.error);
}

#[test]
fn live_ipc_rejects_invalid_utf8_line_and_closes_connection() {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let board_dir = TempDir::new().expect("board tempdir");
    let board_path = copy_u1_fixture_to(board_dir.path());
    let sock_dir = tempfile::Builder::new()
        .tempdir_in("/tmp")
        .expect("short /tmp sock dir");
    let sock_path = sock_dir.path().join("ipc.sock");
    let _server = LiveTestGuiServer::start(&board_path, sock_path.clone());

    let mut stream = UnixStream::connect(&sock_path).expect("connect unix socket");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    stream
        .write_all(&[0xff, 0xfe, b'\n'])
        .expect("write invalid UTF-8");
    stream.flush().expect("flush invalid UTF-8");

    let mut reader = BufReader::new(stream);
    let mut reply_line = String::new();
    let n = reader
        .read_line(&mut reply_line)
        .expect("read invalid UTF-8 response");
    assert!(n > 0, "expected ErrorCode::Validation reply");
    let resp: Response = serde_json::from_str(reply_line.trim()).expect("parse Response JSON");
    assert!(!resp.ok);
    assert_eq!(
        resp.error.as_ref().map(|e| e.code),
        Some(ErrorCode::Validation)
    );

    let mut eof_buf = [0u8; 1];
    assert_eq!(
        reader
            .read(&mut eof_buf)
            .expect("read EOF after invalid UTF-8"),
        0
    );
}

#[test]
fn live_ipc_shutdown_closes_idle_client_connection() {
    use std::io::Read as _;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let board_dir = TempDir::new().expect("board tempdir");
    let board_path = copy_u1_fixture_to(board_dir.path());
    let sock_dir = tempfile::Builder::new()
        .tempdir_in("/tmp")
        .expect("short /tmp sock dir");
    let sock_path = sock_dir.path().join("ipc.sock");
    let server = LiveTestGuiServer::start(&board_path, sock_path.clone());

    // Open an idle connection and send zero bytes.
    let mut idle_stream = UnixStream::connect(&sock_path).expect("connect idle unix socket");
    idle_stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");

    // Dropping the server closes `_shutdown_tx` (then unlinks `ipc.sock` / releases `ipc.lock`).
    drop(server);

    let mut buf = [0u8; 1];
    let n = idle_stream
        .read(&mut buf)
        .expect("idle client should observe EOF on server shutdown");
    assert_eq!(n, 0, "expected EOF on idle client after server shutdown");
    assert!(!sock_path.exists(), "ipc.sock should be removed on drop");
}

#[test]
fn live_ipc_batch_with_save_persists_in_single_roundtrip() {
    let board_dir = TempDir::new().expect("board tempdir");
    let board_path = copy_u1_fixture_to(board_dir.path());
    let sock_dir = tempfile::Builder::new()
        .tempdir_in("/tmp")
        .expect("short /tmp sock dir");
    let sock_path = sock_dir.path().join("ipc.sock");
    let server = LiveTestGuiServer::start(&board_path, sock_path);

    let resp = server.send(
        Some(&board_path),
        Request::Batch {
            expected_revision: None,
            ops: vec![BatchOp::AddNet {
                name: "SINGLE_RTT_SAVED".to_owned(),
                net_class: None,
                power_rail: None,
            }],
            save: true,
        },
    );
    assert!(resp.ok, "single-RTT batch --save should succeed: {resp:?}");
    assert_eq!(resp.meta.mode, ExecutionMode::Ipc);
    assert!(!resp.meta.dirty, "single-RTT batch --save must clear dirty");

    let store = CircuitStore::new(&board_path);
    let reloaded = store.load_circuit().expect("reload circuit from disk");
    assert!(
        reloaded.nets.iter().any(|n| n.name == "SINGLE_RTT_SAVED"),
        "single-RTT batch --save must persist net to disk"
    );
}
