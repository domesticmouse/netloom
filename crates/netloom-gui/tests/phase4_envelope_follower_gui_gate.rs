//! Phase 4 Verification Gate (GUI Side): Loads the full 80-Component / 88-Unit / 48-Net
//! `EnvelopeFollower` board into `netloom-gui`'s live `DocumentSession`, `SceneCache`,
//! `Camera`, `SelectionState`, and zero-Tokio `AF_UNIX` NDJSON IPC server, verifying live
//! ERC, bidirectional viewport steering, and KiCad 10 / JLCPCB BOM export parity.

#![cfg(unix)]

use std::fs;
use std::io::{BufRead as _, BufReader, BufWriter, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use futures_channel::oneshot;
use netloom_core::ipc::canonicalize_circuit_path;
use netloom_core::protocol::{
    ExecutionMode, IpcEnvelope, Request, Response, ResponseData, ViewportStatus,
};
use netloom_gui::camera::Camera;
use netloom_gui::drawers::DrawerState;
use netloom_gui::ipc::{
    IpcCommand, IpcSocketLock, bind_single_instance_listener, handle_ipc_connection,
};
use netloom_gui::selection::SelectionState;
use netloom_gui::session::DocumentSession;
use netloom_gui::viewport::{
    DEFAULT_VIEWPORT_HEIGHT_PX, DEFAULT_VIEWPORT_WIDTH_PX, handle_live_ipc_wire_request,
};
use tempfile::TempDir;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/envelope-follower")
        .canonicalize()
        .expect("fixtures/envelope-follower dir")
}

fn copy_fixture_to(dir: &Path) -> PathBuf {
    let src = fixture_dir();
    let circuit = dir.join("envelope_follower.circuit.yaml");
    fs::copy(src.join("envelope_follower.circuit.yaml"), &circuit).expect("copy circuit");
    fs::copy(
        src.join("envelope_follower.symbols.kicad_sym"),
        dir.join("envelope_follower.symbols.kicad_sym"),
    )
    .expect("copy symbols");
    circuit
}

fn send_ipc(sock_path: &Path, board_path: &Path, request: Request) -> Response {
    let mut stream = UnixStream::connect(sock_path).expect("connect AF_UNIX socket");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    let envelope = IpcEnvelope {
        circuit: Some(canonicalize_circuit_path(board_path).expect("canonicalize board")),
        request,
    };
    {
        let mut writer = BufWriter::new(&mut stream);
        serde_json::to_writer(&mut writer, &envelope).expect("write envelope");
        writer.write_all(b"\n").expect("write newline");
        writer.flush().expect("flush");
    }
    let mut line = String::new();
    let mut reader = BufReader::new(&mut stream);
    reader.read_line(&mut line).expect("read IPC response");
    serde_json::from_str(line.trim()).expect("parse Response JSON")
}

struct LiveGuiServer {
    sock_path: PathBuf,
    _shutdown_tx: async_channel::Sender<()>,
    _lock: IpcSocketLock,
}

impl LiveGuiServer {
    fn start(board_path: &Path, sock_path: PathBuf) -> Self {
        let bound = bind_single_instance_listener(sock_path.clone()).expect("bind IPC listener");
        let (cmd_tx, cmd_rx) = async_channel::bounded::<IpcCommand>(32);
        let (shutdown_tx, shutdown_rx) = async_channel::bounded::<()>(1);

        let listener = bound.listener;
        let cmd_tx_accept = cmd_tx;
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

        let board_owned = board_path.to_path_buf();
        let (ready_tx, ready_rx) = oneshot::channel();
        thread::spawn(move || {
            let mut session = DocumentSession::open(&board_owned).expect("open DocumentSession");
            assert_eq!(session.circuit().components.len(), 80);
            assert_eq!(session.circuit().nets.len(), 48);
            assert_eq!(session.scene.units.len(), 88);

            let mut camera = Camera::default();
            camera
                .fit_world(
                    session.scene.world_bounds,
                    DEFAULT_VIEWPORT_WIDTH_PX,
                    DEFAULT_VIEWPORT_HEIGHT_PX,
                )
                .expect("fit_world");
            let mut selection = SelectionState::default();
            let drawers = DrawerState::new(session.circuit());
            let _ = ready_tx.send(());

            while let Ok(cmd) = cmd_rx.recv_blocking() {
                let resp = handle_live_ipc_wire_request(
                    &mut session,
                    &mut camera,
                    &mut selection,
                    &drawers,
                    (DEFAULT_VIEWPORT_WIDTH_PX, DEFAULT_VIEWPORT_HEIGHT_PX),
                    cmd.request,
                );
                let _ = cmd.reply.send(resp);
            }
        });

        futures_lite::future::block_on(ready_rx).expect("GUI thread ready");
        Self {
            sock_path,
            _lock: bound.lock,
            _shutdown_tx: shutdown_tx,
        }
    }
}

#[test]
fn phase4_full_envelope_follower_loads_steers_and_exports_live_over_ipc() {
    let dir = TempDir::new().expect("tempdir");
    let board = copy_fixture_to(dir.path());
    let sock = dir.path().join("netloom-gui-p4.sock");
    let out_dir = dir.path().join("live_export");

    let server = LiveGuiServer::start(&board, sock);

    // 1. Live ERC check over IPC -> 0 errors, 0 warnings.
    let check = send_ipc(&server.sock_path, &board, Request::Check);
    assert!(check.ok);
    assert_eq!(check.meta.mode, ExecutionMode::Ipc);
    match check.data {
        Some(ResponseData::Check(report)) => {
            assert!(report.passed);
            assert_eq!(report.error_count, 0);
            assert_eq!(report.warning_count, 0);
        }
        other => panic!("expected Check response, got {other:?}"),
    }

    // 2. Live viewport focus & highlight on the 80-part schematic.
    let focus = send_ipc(
        &server.sock_path,
        &board,
        Request::ViewportFocus {
            target: "slew_input_and_limiter".to_owned(),
        },
    );
    assert!(focus.ok);
    match focus.data {
        Some(ResponseData::ViewportFocus(res)) => assert_eq!(res.status, ViewportStatus::Ok),
        other => panic!("expected ViewportFocus response, got {other:?}"),
    }

    let hl = send_ipc(
        &server.sock_path,
        &board,
        Request::ViewportHighlight {
            targets: vec!["U1".to_owned(), "U2".to_owned(), "NET_ENV_CAP".to_owned()],
            clear: false,
        },
    );
    assert!(hl.ok);

    let state = send_ipc(&server.sock_path, &board, Request::ViewportState);
    assert!(state.ok);
    match state.data {
        Some(ResponseData::ViewportState(vs)) => {
            assert_eq!(vs.status, ViewportStatus::Ok);
            let names: Vec<&str> = vs
                .highlighted_targets
                .iter()
                .map(|t| t.label.as_str())
                .collect();
            assert!(
                names.contains(&"U1") && names.contains(&"U2") && names.contains(&"NET_ENV_CAP"),
                "expected U1, U2, NET_ENV_CAP in highlighted_targets, got {names:?}"
            );
        }
        other => panic!("expected ViewportState response, got {other:?}"),
    }

    // 3. Live KiCad 10 + JLCPCB BOM export over IPC matches committed golden outputs byte-for-byte.
    let exp = send_ipc(
        &server.sock_path,
        &board,
        Request::Export {
            net: true,
            sch: true,
            bom: true,
            out_dir: Some(out_dir.to_string_lossy().into_owned()),
        },
    );
    assert!(exp.ok);
    assert_eq!(exp.meta.mode, ExecutionMode::Ipc);
    match exp.data {
        Some(ResponseData::Export(res)) => {
            assert_eq!(res.netlist_components, Some(80));
            assert_eq!(res.netlist_nets, Some(48));
            assert_eq!(res.schematic_units, Some(88));
            assert_eq!(res.schematic_pwr_flags, Some(3));
            assert_eq!(res.schematic_no_connects, Some(4));
            assert_eq!(res.bom_rows, Some(17));
            assert_eq!(res.bom_placements, Some(50));
        }
        other => panic!("expected Export response, got {other:?}"),
    }

    let src = fixture_dir();
    assert_eq!(
        fs::read(out_dir.join("envelope_follower.net")).expect("live .net"),
        fs::read(src.join("golden/envelope_follower.net")).expect("golden .net"),
    );
    assert_eq!(
        fs::read(out_dir.join("envelope_follower_jlcpcb_bom.csv")).expect("live bom"),
        fs::read(src.join("golden/envelope_follower_jlcpcb_bom.csv")).expect("golden bom"),
    );
    assert!(out_dir.join("envelope_follower.kicad_sch").exists());
}
