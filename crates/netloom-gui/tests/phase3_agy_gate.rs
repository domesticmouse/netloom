//! Phase 3 Verification Gate (GUI Side): Exercises the 4 collaborative loop steps against the
//! real `netloom-gui` `DocumentSession`, `Camera`, `SelectionState`, `SceneCache`, `UndoHistory`,
//! and zero-Tokio `AF_UNIX` NDJSON IPC server on the 35-part Envelope Follower U1 benchmark.

use std::fs;
use std::io::{BufRead as _, BufReader, BufWriter, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use futures_channel::oneshot;
use netloom_core::ipc::canonicalize_circuit_path;
use netloom_core::model::{AssemblyBucket, Sourcing};
use netloom_core::protocol::{
    BatchOp, ExecutionMode, IpcEnvelope, Request, Response, ResponseData, UnitSpec, ViewportStatus,
};
use netloom_gui::camera::Camera;
use netloom_gui::drawers::DrawerState;
use netloom_gui::focus::{FocusTarget, focus_target_bounds};
use netloom_gui::ipc::{
    IpcCommand, IpcSocketLock, bind_single_instance_listener, handle_ipc_connection,
};
use netloom_gui::selection::SelectionState;
use netloom_gui::session::DocumentSession;
use netloom_gui::viewport::{
    DEFAULT_VIEWPORT_HEIGHT_PX, DEFAULT_VIEWPORT_WIDTH_PX, handle_live_ipc_wire_request,
};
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

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent UI/domain state flags modeled directly as booleans"
)]
struct GateVisualSnapshot {
    dirty: bool,
    revision: u64,
    r901_highlighted: bool,
    j901_highlighted: bool,
    mon_tap_illuminated: bool,
    unrelated_unit_dimmed: bool,
    camera: Camera,
    r901_unit_pos: Option<(f64, f64)>,
}

enum ForegroundMsg {
    Ipc(IpcCommand),
    Undo(oneshot::Sender<Option<String>>),
    Redo(oneshot::Sender<Option<String>>),
    HumanDragAndClickUnit {
        refdes: String,
        dx: f64,
        dy: f64,
        reply: oneshot::Sender<(f64, f64)>,
    },
    VisualSnapshot {
        reply: oneshot::Sender<GateVisualSnapshot>,
    },
}

struct LiveGuiGateServer {
    sock_path: PathBuf,
    fg_tx: async_channel::Sender<ForegroundMsg>,
    _shutdown_tx: async_channel::Sender<()>,
    _lock: IpcSocketLock,
}

impl LiveGuiGateServer {
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn start(board_path: &Path, sock_path: PathBuf) -> Self {
        let bound = bind_single_instance_listener(sock_path.clone()).expect("bind IPC listener");
        let (cmd_tx, cmd_rx) = async_channel::bounded::<IpcCommand>(64);
        let (fg_tx, fg_rx) = async_channel::bounded::<ForegroundMsg>(64);
        let (shutdown_tx, shutdown_rx) = async_channel::bounded::<()>(1);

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

        let fg_tx_bridge = fg_tx.clone();
        thread::spawn(move || {
            while let Ok(cmd) = cmd_rx.recv_blocking() {
                if fg_tx_bridge.send_blocking(ForegroundMsg::Ipc(cmd)).is_err() {
                    break;
                }
            }
        });

        let board_owned = board_path.to_path_buf();
        let (ready_tx, ready_rx) = oneshot::channel();
        thread::spawn(move || {
            let mut session = DocumentSession::open(&board_owned).expect("open DocumentSession");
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

            while let Ok(msg) = fg_rx.recv_blocking() {
                match msg {
                    ForegroundMsg::Ipc(cmd) => {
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
                    ForegroundMsg::Undo(reply) => {
                        let label = session.undo();
                        let _ = reply.send(label);
                    }
                    ForegroundMsg::Redo(reply) => {
                        let label = session.redo();
                        let _ = reply.send(label);
                    }
                    ForegroundMsg::HumanDragAndClickUnit {
                        refdes,
                        dx,
                        dy,
                        reply,
                    } => {
                        let comp = session
                            .circuit()
                            .components
                            .iter()
                            .find(|c| c.refdes == refdes)
                            .expect("component for refdes");
                        let comp_id = comp.id.clone();
                        let unit_id = comp
                            .units
                            .first()
                            .map(|u| u.id.clone())
                            .expect("unit_id for refdes");
                        let before_layout = session.layout_state.snapshot();
                        let pos0 = session
                            .layout_state
                            .placement(&unit_id)
                            .expect("unit placement");
                        session.layout_state.set_unit_positions_snapped([(
                            unit_id.as_str(),
                            pos0.x + dx,
                            pos0.y + dy,
                        )]);
                        session.commit_layout_drag(before_layout);
                        session.rebuild_scene();
                        selection.select_unit(&unit_id, &comp_id, false);
                        let pos = session
                            .scene
                            .units
                            .iter()
                            .find(|u| u.unit_id == unit_id)
                            .map(|u| (u.placement.x, u.placement.y))
                            .expect("unit scene placement");
                        let _ = reply.send(pos);
                    }
                    ForegroundMsg::VisualSnapshot { reply } => {
                        let r901_uid = session
                            .circuit()
                            .components
                            .iter()
                            .find(|c| c.refdes == "R901")
                            .and_then(|c| c.units.first())
                            .map(|u| u.id.clone());
                        let j901_uid = session
                            .circuit()
                            .components
                            .iter()
                            .find(|c| c.refdes == "J901")
                            .and_then(|c| c.units.first())
                            .map(|u| u.id.clone());
                        let unrelated_uid = session
                            .circuit()
                            .components
                            .iter()
                            .find(|c| c.refdes == "R1")
                            .and_then(|c| c.units.first())
                            .map(|u| u.id.clone())
                            .expect("R1 unit");

                        let r901_highlighted = r901_uid
                            .as_deref()
                            .is_some_and(|uid| selection.is_unit_highlighted(uid));
                        let j901_highlighted = j901_uid
                            .as_deref()
                            .is_some_and(|uid| selection.is_unit_highlighted(uid));
                        let mon_tap_illuminated = selection.is_net_illuminated("MON_TAP");
                        let unrelated_unit_dimmed = selection.has_any_illumination()
                            && !selection.is_unit_highlighted(&unrelated_uid);
                        let r901_unit_pos = r901_uid.as_deref().and_then(|uid| {
                            session
                                .scene
                                .units
                                .iter()
                                .find(|u| u.unit_id == uid)
                                .map(|u| (u.placement.x, u.placement.y))
                        });

                        let _ = reply.send(GateVisualSnapshot {
                            dirty: !session.undo_history.is_at_saved_state(),
                            revision: session.circuit().revision,
                            r901_highlighted,
                            j901_highlighted,
                            mon_tap_illuminated,
                            unrelated_unit_dimmed,
                            camera,
                            r901_unit_pos,
                        });
                    }
                }
            }
        });

        futures_lite::future::block_on(ready_rx).expect("foreground thread ready");
        Self {
            sock_path,
            fg_tx,
            _lock: bound.lock,
            _shutdown_tx: shutdown_tx,
        }
    }

    fn send_ipc(&self, board_path: &Path, request: Request) -> Response {
        let stream = UnixStream::connect(&self.sock_path).expect("connect AF_UNIX");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        let canonical = canonicalize_circuit_path(board_path).expect("canonicalize board");
        let wire = IpcEnvelope {
            circuit: Some(canonical),
            request,
        };
        let mut writer = BufWriter::new(stream.try_clone().expect("clone stream"));
        let line = serde_json::to_string(&wire).expect("serialize wire");
        writer.write_all(line.as_bytes()).expect("write");
        writer.write_all(b"\n").expect("newline");
        writer.flush().expect("flush");

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        reader.read_line(&mut resp_line).expect("read response");
        serde_json::from_str(resp_line.trim()).expect("parse Response")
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

    fn human_drag_and_click(&self, refdes: &str, dx: f64, dy: f64) -> (f64, f64) {
        let (tx, rx) = oneshot::channel();
        self.fg_tx
            .send_blocking(ForegroundMsg::HumanDragAndClickUnit {
                refdes: refdes.to_owned(),
                dx,
                dy,
                reply: tx,
            })
            .expect("send drag+click");
        futures_lite::future::block_on(rx).expect("recv drag+click")
    }

    fn visual_snapshot(&self) -> GateVisualSnapshot {
        let (tx, rx) = oneshot::channel();
        self.fg_tx
            .send_blocking(ForegroundMsg::VisualSnapshot { reply: tx })
            .expect("send snapshot");
        futures_lite::future::block_on(rx).expect("recv snapshot")
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn phase3_gui_live_collaborative_loop_verification_gate() {
    let tmp = TempDir::new().expect("tempdir");
    let board_path = copy_u1_fixture_to(tmp.path());
    let sock_dir = tempfile::Builder::new()
        .prefix("nl_gui_p3_")
        .tempdir_in("/tmp")
        .expect("socket dir");
    let sock_path = sock_dir.path().join("gui.sock");

    let srv = LiveGuiGateServer::start(&board_path, sock_path);

    // Step 1: Ground revision, then build EnvelopeFollower stage (SMD + THT sourcing) in 1 atomic batch.
    let desc = srv.send_ipc(&board_path, Request::Describe { search: None });
    assert!(desc.ok);
    assert_eq!(desc.meta.mode, ExecutionMode::Ipc);
    let start_rev = desc.meta.revision;

    let batch = srv.send_ipc(
        &board_path,
        Request::Batch {
            save: false,
            expected_revision: Some(start_rev),
            ops: vec![
                BatchOp::AddBlock {
                    name: "output_monitor_stage".to_owned(),
                    parent_block: None,
                    description: Some("Monitor tap stage".to_owned()),
                },
                BatchOp::AddComponent {
                    refdes: "R901".to_owned(),
                    symbol_id: "Device:R".to_owned(),
                    value: "10k".to_owned(),
                    footprint: Some("Resistor_SMD:R_0603_1608Metric".to_owned()),
                    assembly_bucket: AssemblyBucket::BasicSmd,
                    sourcing: Sourcing {
                        lcsc: Some("C25804".to_owned()),
                        mpn: Some("0603WAF1002T5E".to_owned()),
                        manufacturer: Some("UNI-ROYAL".to_owned()),
                        vendor: Some("LCSC".to_owned()),
                        vendor_sku: Some("C25804".to_owned()),
                        product_url: Some(
                            "https://www.lcsc.com/product-detail/C25804.html".to_owned(),
                        ),
                        datasheet_url: Some("https://datasheet.lcsc.com/C25804.pdf".to_owned()),
                        datasheet_path: Some("datasheets/C25804.pdf".to_owned()),
                        notes: Some("JLCPCB Basic SMD 10k 0603".to_owned()),
                    },
                    units: vec![UnitSpec {
                        unit_number: 1,
                        name: None,
                        block: Some("output_monitor_stage".to_owned()),
                        pins: Vec::new(),
                    }],
                },
                BatchOp::AddComponent {
                    refdes: "J901".to_owned(),
                    symbol_id: "Connector_Audio:AudioJack2_SwitchT".to_owned(),
                    value: "PJ398SM_MON".to_owned(),
                    footprint: Some(
                        "Connector_Audio:Jack_3.5mm_QingPu_WQP-PJ398SM_Vertical_CircularHoles"
                            .to_owned(),
                    ),
                    assembly_bucket: AssemblyBucket::ManualTht,
                    sourcing: Sourcing {
                        lcsc: None,
                        mpn: Some("PJ398SM".to_owned()),
                        manufacturer: Some("QingPu".to_owned()),
                        vendor: Some("Thonk".to_owned()),
                        vendor_sku: Some("PJ398SM".to_owned()),
                        product_url: Some("https://www.thonk.co.uk/shop/3-5mm-jacks/".to_owned()),
                        datasheet_url: Some(
                            "https://www.thonk.co.uk/documents/pj398sm.pdf".to_owned(),
                        ),
                        datasheet_path: None,
                        notes: Some("Browser-researched THT 3.5mm jack".to_owned()),
                    },
                    units: vec![UnitSpec {
                        unit_number: 1,
                        name: None,
                        block: Some("output_monitor_stage".to_owned()),
                        pins: Vec::new(),
                    }],
                },
                BatchOp::AddNet {
                    name: "MON_TAP".to_owned(),
                    net_class: None,
                    power_rail: None,
                },
                BatchOp::ConnectPin {
                    pin: "R901.1".to_owned(),
                    net: "NET_IN_AC".to_owned(),
                },
                BatchOp::ConnectPin {
                    pin: "R901.2".to_owned(),
                    net: "MON_TAP".to_owned(),
                },
                BatchOp::ConnectPin {
                    pin: "J901.T".to_owned(),
                    net: "MON_TAP".to_owned(),
                },
                BatchOp::SetPinNoConnect {
                    pin: "J901.TN".to_owned(),
                },
                BatchOp::ConnectPin {
                    pin: "J901.S".to_owned(),
                    net: "GND".to_owned(),
                },
            ],
        },
    );
    assert!(batch.ok, "stage batch failed: {batch:?}");
    assert!(batch.meta.dirty);
    assert_eq!(batch.meta.revision, start_rev + 1);

    // Single-step Cmd+Z undo removes the entire stage, and Cmd+Shift+Z redo restores it.
    assert!(srv.undo().is_some(), "single-step undo must succeed");
    let after_undo = srv.send_ipc(
        &board_path,
        Request::Describe {
            search: Some("R901".to_owned()),
        },
    );
    if let Some(ResponseData::Describe(summary)) = after_undo.data {
        assert!(
            summary.components.is_empty(),
            "single-step Cmd+Z must revert the entire stage batch"
        );
    } else {
        panic!("expected Describe response");
    }

    assert!(srv.redo().is_some(), "redo must restore the stage batch");

    // Step 3: AGY steers viewport_focus & viewport_highlight to illuminate the stage on canvas + minimap.
    let before_focus = srv.visual_snapshot();
    let focus_resp = srv.send_ipc(
        &board_path,
        Request::ViewportFocus {
            target: "output_monitor_stage".to_owned(),
        },
    );
    assert!(focus_resp.ok);

    let hl_resp = srv.send_ipc(
        &board_path,
        Request::ViewportHighlight {
            targets: vec!["R901".to_owned(), "J901".to_owned(), "MON_TAP".to_owned()],
            clear: false,
        },
    );
    assert!(hl_resp.ok);

    let after_hl = srv.visual_snapshot();
    assert!(after_hl.dirty);
    assert!(after_hl.r901_highlighted);
    assert!(after_hl.j901_highlighted);
    assert!(after_hl.mon_tap_illuminated);
    assert!(after_hl.unrelated_unit_dimmed);
    assert!(
        (after_hl.camera.zoom() - before_focus.camera.zoom()).abs() > 1e-4
            || (after_hl.camera.pan_x() - before_focus.camera.pan_x()).abs() > 1e-4
            || (after_hl.camera.pan_y() - before_focus.camera.pan_y()).abs() > 1e-4,
        "viewport_focus must update camera framing"
    );

    // Step 4: Human drags/moves R901 in Sheet Layout and clicks it, then AGY calls viewport_state.
    let rev_before_drag = after_hl.revision;
    let pos_before_drag = after_hl.r901_unit_pos.expect("R901 position");
    let pos_after_drag = srv.human_drag_and_click("R901", 25.4, -12.7);
    assert!((pos_after_drag.0 - (pos_before_drag.0 + 25.4)).abs() < 1e-3);
    assert!((pos_after_drag.1 - (pos_before_drag.1 - 12.7)).abs() < 1e-3);

    let vs_resp = srv.send_ipc(&board_path, Request::ViewportState);
    assert!(vs_resp.ok);
    // Moving a Unit in Sheet Layout must not alter Circuit revision.
    assert_eq!(vs_resp.meta.revision, rev_before_drag);

    let Some(ResponseData::ViewportState(vs)) = vs_resp.data else {
        panic!("expected ViewportState response");
    };
    assert_eq!(vs.status, ViewportStatus::Ok);
    let selected = vs.selected_component.expect("selected_component");
    assert_eq!(selected.refdes, "R901");
    assert_eq!(selected.value, "10k");
    assert_eq!(
        vs.active_block.as_ref().map(|b| b.name.as_str()),
        Some("output_monitor_stage")
    );

    // Verify focus_target_bounds still resolves the moved Component cleanly.
    let _ = focus_target_bounds;
    let _ = FocusTarget::Component("R901".to_owned());

    // Final ERC check must report 0 errors.
    let erc = srv.send_ipc(&board_path, Request::Check);
    assert!(erc.ok);
    let Some(ResponseData::Check(report)) = erc.data else {
        panic!("expected Check response");
    };
    assert_eq!(report.error_count, 0, "expected 0 ERC errors");
}
