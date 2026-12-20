//! Phase 3 Verification Gate: Live `AF_UNIX` NDJSON IPC bidirectional viewport steering tests
//! (`viewport_state`, `viewport_focus`, `viewport_highlight`, `clear`) on the 35-part Envelope
//! Follower U1 benchmark (`fixtures/envelope-follower-u1/`).

use std::fs;
use std::io::{BufRead as _, BufReader, BufWriter, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use futures_channel::oneshot;
use netloom_core::error::ErrorCode;
use netloom_core::ipc::canonicalize_circuit_path;
use netloom_core::protocol::{
    ExecutionMode, IpcEnvelope, Request, Response, ResponseData, ReviewTargetSpec, ViewportDrawer,
    ViewportStatus, ViewportTargetKind,
};
use netloom_gui::camera::Camera;
use netloom_gui::drawers::{ActiveDrawer, DrawerState};
use netloom_gui::focus::{FocusTarget, focus_target_bounds};
use netloom_gui::ipc::{
    IpcCommand, IpcSocketLock, bind_single_instance_listener, handle_ipc_connection,
};
use netloom_gui::selection::{PinRef, SelectionState};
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
struct HighlightVisualSnapshot {
    has_any_illumination: bool,
    u1_unit1_highlighted: bool,
    u1_unit2_highlighted: bool,
    unrelated_unit_dimmed: bool,
    pre_net_illuminated: bool,
    unrelated_net_dimmed: bool,
    selected_unit_count: usize,
    camera: Camera,
}

enum ForegroundMsg {
    Ipc(IpcCommand),
    SelectUnit {
        refdes: String,
        unit_number: u32,
        reply: oneshot::Sender<()>,
    },
    SelectPin {
        refdes: String,
        pin_number: String,
        reply: oneshot::Sender<()>,
    },
    OpenDrawer {
        drawer: ActiveDrawer,
        reply: oneshot::Sender<()>,
    },
    CreateAndOpenReviewPin {
        refdes: String,
        body: String,
        reply: oneshot::Sender<String>,
    },
    VisualSnapshot {
        u1_unit1_id: String,
        u1_unit2_id: String,
        unrelated_unit_id: String,
        unrelated_net: String,
        reply: oneshot::Sender<HighlightVisualSnapshot>,
    },
}

struct LiveViewportTestServer {
    sock_path: PathBuf,
    fg_tx: async_channel::Sender<ForegroundMsg>,
    _shutdown_tx: async_channel::Sender<()>,
    _lock: IpcSocketLock,
}

impl LiveViewportTestServer {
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
            let mut drawers = DrawerState::new(session.circuit());
            let viewport_wh = (DEFAULT_VIEWPORT_WIDTH_PX, DEFAULT_VIEWPORT_HEIGHT_PX);
            let _ = ready_tx.send(());

            while let Ok(msg) = fg_rx.recv_blocking() {
                match msg {
                    ForegroundMsg::Ipc(cmd) => {
                        let resp = handle_live_ipc_wire_request(
                            &mut session,
                            &mut camera,
                            &mut selection,
                            &drawers,
                            viewport_wh,
                            cmd.request,
                        );
                        let _ = cmd.reply.send(resp);
                    }
                    ForegroundMsg::SelectUnit {
                        refdes,
                        unit_number,
                        reply,
                    } => {
                        let comp = session
                            .circuit()
                            .components
                            .iter()
                            .find(|c| c.refdes == refdes)
                            .expect("component exists");
                        let unit = comp
                            .units
                            .iter()
                            .find(|u| u.unit_number == unit_number)
                            .expect("unit exists");
                        selection.select_unit(&unit.id, &comp.id, false);
                        let _ = reply.send(());
                    }
                    ForegroundMsg::SelectPin {
                        refdes,
                        pin_number,
                        reply,
                    } => {
                        let unit_scene = session
                            .scene
                            .units
                            .iter()
                            .find(|u| {
                                u.refdes == refdes && u.pins.iter().any(|p| p.number == pin_number)
                            })
                            .expect("unit with pin exists");
                        let pin = unit_scene
                            .pins
                            .iter()
                            .find(|p| p.number == pin_number)
                            .expect("pin exists");
                        let net_name = match &pin.state {
                            netloom_core::model::PinState::Connected { net } => Some(net.clone()),
                            _ => None,
                        };
                        selection.select_pin(PinRef {
                            unit_id: unit_scene.unit_id.clone(),
                            component_id: unit_scene.component_id.clone(),
                            refdes: unit_scene.refdes.clone(),
                            display_refdes: unit_scene.display_refdes.clone(),
                            pin_number: pin.number.clone(),
                            pin_name: pin.name.clone(),
                            net_name,
                        });
                        let _ = reply.send(());
                    }
                    ForegroundMsg::OpenDrawer { drawer, reply } => {
                        drawers.open_drawer(drawer, session.circuit());
                        let _ = reply.send(());
                    }
                    ForegroundMsg::CreateAndOpenReviewPin {
                        refdes,
                        body,
                        reply,
                    } => {
                        drawers.open_drawer(ActiveDrawer::ReviewPins, session.circuit());
                        let pin = session
                            .edit_circuit("new review pin", |circuit| {
                                drawers.submit_new_review_pin(
                                    circuit,
                                    ReviewTargetSpec::Component { target: refdes },
                                    "human",
                                    &body,
                                    None,
                                )
                            })
                            .expect("create review pin");
                        let _ = reply.send(pin.id);
                    }
                    ForegroundMsg::VisualSnapshot {
                        u1_unit1_id,
                        u1_unit2_id,
                        unrelated_unit_id,
                        unrelated_net,
                        reply,
                    } => {
                        let unrelated_unit = session
                            .scene
                            .units
                            .iter()
                            .find(|u| u.unit_id == unrelated_unit_id)
                            .expect("unrelated unit");
                        let _ = reply.send(HighlightVisualSnapshot {
                            has_any_illumination: selection.has_any_illumination(),
                            u1_unit1_highlighted: selection.is_unit_highlighted(&u1_unit1_id),
                            u1_unit2_highlighted: selection.is_unit_highlighted(&u1_unit2_id),
                            unrelated_unit_dimmed: selection.should_dim_unit(unrelated_unit),
                            pre_net_illuminated: selection.is_net_illuminated("NET_U1A_POS"),
                            unrelated_net_dimmed: selection.should_dim_net(&unrelated_net),
                            selected_unit_count: selection.selected_unit_count(),
                            camera,
                        });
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

    fn select_unit(&self, refdes: &str, unit_number: u32) {
        let (tx, rx) = oneshot::channel();
        self.fg_tx
            .send_blocking(ForegroundMsg::SelectUnit {
                refdes: refdes.to_owned(),
                unit_number,
                reply: tx,
            })
            .expect("send select_unit");
        futures_lite::future::block_on(rx).expect("recv select_unit");
    }

    fn select_pin(&self, refdes: &str, pin_number: &str) {
        let (tx, rx) = oneshot::channel();
        self.fg_tx
            .send_blocking(ForegroundMsg::SelectPin {
                refdes: refdes.to_owned(),
                pin_number: pin_number.to_owned(),
                reply: tx,
            })
            .expect("send select_pin");
        futures_lite::future::block_on(rx).expect("recv select_pin");
    }

    fn open_drawer(&self, drawer: ActiveDrawer) {
        let (tx, rx) = oneshot::channel();
        self.fg_tx
            .send_blocking(ForegroundMsg::OpenDrawer { drawer, reply: tx })
            .expect("send open_drawer");
        futures_lite::future::block_on(rx).expect("recv open_drawer");
    }

    fn create_and_open_review_pin(&self, refdes: &str, body: &str) -> String {
        let (tx, rx) = oneshot::channel();
        self.fg_tx
            .send_blocking(ForegroundMsg::CreateAndOpenReviewPin {
                refdes: refdes.to_owned(),
                body: body.to_owned(),
                reply: tx,
            })
            .expect("send create_review_pin");
        futures_lite::future::block_on(rx).expect("recv review_pin id")
    }

    fn visual_snapshot(
        &self,
        u1_unit1_id: &str,
        u1_unit2_id: &str,
        unrelated_unit_id: &str,
        unrelated_net: &str,
    ) -> HighlightVisualSnapshot {
        let (tx, rx) = oneshot::channel();
        self.fg_tx
            .send_blocking(ForegroundMsg::VisualSnapshot {
                u1_unit1_id: u1_unit1_id.to_owned(),
                u1_unit2_id: u1_unit2_id.to_owned(),
                unrelated_unit_id: unrelated_unit_id.to_owned(),
                unrelated_net: unrelated_net.to_owned(),
                reply: tx,
            })
            .expect("send visual_snapshot");
        futures_lite::future::block_on(rx).expect("recv visual_snapshot")
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "cohesive multi-step routine kept together for readability"
)]
fn live_ipc_viewport_state_focus_highlight_and_clear_gate() {
    let sock_dir = tempfile::Builder::new()
        .prefix("nl-vp-")
        .tempdir_in("/tmp")
        .expect("short tmp socket dir");
    let sock_path = sock_dir.path().join("ipc.sock");

    let board_dir = TempDir::new().expect("board temp dir");
    let board_path = copy_u1_fixture_to(board_dir.path());

    // Open a read-only copy to look up UUIDs and expected scene bounds.
    let reference = DocumentSession::open(&board_path).expect("open reference session");
    let u1 = reference
        .circuit()
        .components
        .iter()
        .find(|c| c.refdes == "U1")
        .expect("U1 exists");
    let u1_id = u1.id.clone();
    let u1_unit1_id = u1.units[0].id.clone();
    let u1_unit2_id = u1.units[1].id.clone();
    let pre_net = reference
        .circuit()
        .nets
        .iter()
        .find(|n| n.name == "NET_U1A_POS")
        .expect("NET_U1A_POS net exists");
    let pre_net_id = pre_net.id.clone();
    let block = reference
        .circuit()
        .blocks
        .iter()
        .find(|b| b.name == "input_preamp")
        .expect("input_preamp block exists");
    let block_id = block.id.clone();

    // Find a unit NOT belonging to U1 and NOT touching net PRE, plus a non-PRE routed net.
    let unrelated_unit_id = reference
        .scene
        .units
        .iter()
        .find(|u| {
            u.component_id != u1_id
                && !u.pins.iter().any(|p| {
                    matches!(&p.state, netloom_core::model::PinState::Connected { net } if net == "NET_U1A_POS")
                })
        })
        .expect("unrelated unit")
        .unit_id
        .clone();
    let unrelated_net = reference
        .scene
        .routes
        .nets
        .keys()
        .find(|name| name.as_str() != "NET_U1A_POS")
        .expect("unrelated routed net")
        .clone();

    let server = LiveViewportTestServer::start(&board_path, sock_path);

    // 1. Initial viewport_state reports live camera bounds and empty selection.
    let init_resp = server.send(Some(&board_path), Request::ViewportState);
    assert!(init_resp.ok);
    assert_eq!(init_resp.meta.mode, ExecutionMode::Ipc);
    let Some(ResponseData::ViewportState(init_state)) = init_resp.data else {
        panic!("expected ViewportState");
    };
    assert_eq!(init_state.status, ViewportStatus::Ok);
    assert!(init_state.selected_component.is_none());
    assert_eq!(init_state.selected_units.len(), 0);
    assert!(init_state.selected_pin.is_none());
    assert!(init_state.illuminated_net.is_none());
    assert_eq!(init_state.highlighted_targets.len(), 0);
    assert!(init_state.active_drawer.is_none());
    assert!(init_state.open_review_pin.is_none());
    let init_cam = init_state.camera.expect("live camera bounds");
    assert!(init_cam.max_x > init_cam.min_x);
    assert!(init_cam.max_y > init_cam.min_y);
    assert!(init_cam.zoom > 0.0);

    // 2. Select U1 unit 1 in GUI -> viewport_state reports Component, Unit, and active Block.
    server.select_unit("U1", 1);
    let sel_resp = server.send(Some(&board_path), Request::ViewportState);
    let Some(ResponseData::ViewportState(sel_state)) = sel_resp.data else {
        panic!("expected ViewportState");
    };
    assert_eq!(
        sel_state
            .selected_component
            .as_ref()
            .map(|c| c.refdes.as_str()),
        Some("U1")
    );
    assert_eq!(sel_state.selected_units.len(), 1);
    assert_eq!(sel_state.selected_units[0].id, u1_unit1_id);
    assert!(sel_state.active_block.is_some());

    // 3. Select a connected Pin on U1 -> viewport_state reports Pin + illuminated Net.
    let u1_pin_num = u1
        .units
        .iter()
        .flat_map(|u| u.pins.iter())
        .find(|p| matches!(&p.state, netloom_core::model::PinState::Connected { .. }))
        .expect("connected pin on U1")
        .number
        .clone();
    server.select_pin("U1", &u1_pin_num);
    let pin_resp = server.send(Some(&board_path), Request::ViewportState);
    let Some(ResponseData::ViewportState(pin_state)) = pin_resp.data else {
        panic!("expected ViewportState");
    };
    let sel_pin = pin_state.selected_pin.expect("selected_pin");
    assert_eq!(sel_pin.refdes, "U1");
    assert_eq!(sel_pin.pin_number, u1_pin_num);
    assert_eq!(pin_state.illuminated_net, sel_pin.net);

    // 4. Open ERC drawer, then create & open a Review Pin -> viewport_state reflects both.
    server.open_drawer(ActiveDrawer::Erc);
    let erc_resp = server.send(Some(&board_path), Request::ViewportState);
    let Some(ResponseData::ViewportState(erc_state)) = erc_resp.data else {
        panic!("expected ViewportState");
    };
    assert_eq!(erc_state.active_drawer, Some(ViewportDrawer::Erc));
    assert!(erc_state.open_review_pin.is_none());

    let rpin_id = server.create_and_open_review_pin("U1", "Check gain stage bias");
    let rpin_resp = server.send(Some(&board_path), Request::ViewportState);
    let Some(ResponseData::ViewportState(rpin_state)) = rpin_resp.data else {
        panic!("expected ViewportState");
    };
    assert_eq!(rpin_state.active_drawer, Some(ViewportDrawer::ReviewPins));
    let open_pin = rpin_state.open_review_pin.expect("open_review_pin");
    assert_eq!(open_pin.id, rpin_id);
    assert!(!open_pin.resolved);
    assert!(!open_pin.orphaned);

    // 5. viewport_focus across Component (name + UUID), Unit, Block, and Net updates camera bounds.
    let u1_bounds = focus_target_bounds(&reference.scene, &FocusTarget::Component(u1_id.clone()))
        .expect("U1 bounds");
    let focus_comp = server.send(
        Some(&board_path),
        Request::ViewportFocus {
            target: u1_id.clone(),
        },
    );
    assert!(focus_comp.ok);
    let Some(ResponseData::ViewportFocus(fc)) = focus_comp.data else {
        panic!("expected ViewportFocus");
    };
    assert_eq!(fc.status, ViewportStatus::Ok);
    let fc_target = fc.target.expect("resolved focus target");
    assert_eq!(fc_target.kind, ViewportTargetKind::Component);
    assert_eq!(fc_target.id, u1_id);
    assert_eq!(fc_target.label, "U1");
    let fc_cam = fc.camera.expect("focused camera");
    assert!(fc_cam.min_x <= u1_bounds.min_x && fc_cam.max_x >= u1_bounds.max_x);
    assert!(fc_cam.min_y <= u1_bounds.min_y && fc_cam.max_y >= u1_bounds.max_y);

    // Subsequent viewport_state matches the focused camera exactly.
    let after_focus = server.send(Some(&board_path), Request::ViewportState);
    let Some(ResponseData::ViewportState(after_focus_state)) = after_focus.data else {
        panic!("expected ViewportState");
    };
    assert_eq!(after_focus_state.camera, Some(fc_cam));

    // Focus by Unit address, Block UUID, and Net UUID.
    let focus_unit = server.send(
        Some(&board_path),
        Request::ViewportFocus {
            target: "U1.1".to_owned(),
        },
    );
    assert!(focus_unit.ok);
    let Some(ResponseData::ViewportFocus(fu)) = focus_unit.data else {
        panic!("expected ViewportFocus");
    };
    assert_eq!(
        fu.target.as_ref().map(|t| t.kind),
        Some(ViewportTargetKind::Unit)
    );
    assert_eq!(
        fu.target.as_ref().map(|t| t.id.as_str()),
        Some(u1_unit1_id.as_str())
    );

    let focus_block = server.send(
        Some(&board_path),
        Request::ViewportFocus {
            target: block_id.clone(),
        },
    );
    assert!(focus_block.ok);
    let Some(ResponseData::ViewportFocus(fb)) = focus_block.data else {
        panic!("expected ViewportFocus");
    };
    assert_eq!(
        fb.target.as_ref().map(|t| t.kind),
        Some(ViewportTargetKind::Block)
    );
    assert_eq!(
        fb.target.as_ref().map(|t| t.label.as_str()),
        Some("input_preamp")
    );

    let focus_net = server.send(
        Some(&board_path),
        Request::ViewportFocus {
            target: pre_net_id.clone(),
        },
    );
    assert!(focus_net.ok);
    let Some(ResponseData::ViewportFocus(fn_res)) = focus_net.data else {
        panic!("expected ViewportFocus");
    };
    assert_eq!(
        fn_res.target.as_ref().map(|t| t.kind),
        Some(ViewportTargetKind::Net)
    );
    assert_eq!(
        fn_res.target.as_ref().map(|t| t.label.as_str()),
        Some("NET_U1A_POS")
    );

    // Unknown focus target returns structured NotFound error.
    let bad_focus = server.send(
        Some(&board_path),
        Request::ViewportFocus {
            target: "DOES_NOT_EXIST".to_owned(),
        },
    );
    assert!(!bad_focus.ok);
    assert_eq!(
        bad_focus.error.as_ref().map(|e| e.code),
        Some(ErrorCode::NotFound)
    );

    // 6. viewport_highlight illuminates multiple targets across canvas & minimap, then clears cleanly.
    let hl_resp = server.send(
        Some(&board_path),
        Request::ViewportHighlight {
            targets: vec![u1_unit1_id.clone(), "U1.2".to_owned(), pre_net_id],
            clear: false,
        },
    );
    assert!(hl_resp.ok);
    let Some(ResponseData::ViewportHighlight(hl)) = hl_resp.data else {
        panic!("expected ViewportHighlight");
    };
    assert_eq!(hl.status, ViewportStatus::Ok);
    assert!(!hl.cleared);
    assert_eq!(hl.targets.len(), 3);

    let snap_hl = server.visual_snapshot(
        &u1_unit1_id,
        &u1_unit2_id,
        &unrelated_unit_id,
        &unrelated_net,
    );
    assert!(snap_hl.has_any_illumination);
    assert!(snap_hl.u1_unit1_highlighted);
    assert!(snap_hl.u1_unit2_highlighted);
    assert!(snap_hl.pre_net_illuminated);
    assert!(snap_hl.unrelated_unit_dimmed);
    assert!(snap_hl.unrelated_net_dimmed);
    assert!(snap_hl.camera.zoom() > 0.0);

    // viewport_state reports the 3 highlighted_targets.
    let state_hl = server.send(Some(&board_path), Request::ViewportState);
    let Some(ResponseData::ViewportState(vs_hl)) = state_hl.data else {
        panic!("expected ViewportState");
    };
    assert_eq!(vs_hl.highlighted_targets.len(), 3);

    // Highlighting a Block returns Validation error.
    let bad_hl = server.send(
        Some(&board_path),
        Request::ViewportHighlight {
            targets: vec!["input_preamp".to_owned()],
            clear: false,
        },
    );
    assert!(!bad_hl.ok);
    assert_eq!(
        bad_hl.error.as_ref().map(|e| e.code),
        Some(ErrorCode::Validation)
    );

    // Clear highlights -> removes all illumination while preserving existing selection.
    let clear_resp = server.send(
        Some(&board_path),
        Request::ViewportHighlight {
            targets: Vec::new(),
            clear: true,
        },
    );
    assert!(clear_resp.ok);
    let Some(ResponseData::ViewportHighlight(cleared)) = clear_resp.data else {
        panic!("expected ViewportHighlight");
    };
    assert_eq!(cleared.status, ViewportStatus::Ok);
    assert!(cleared.cleared);
    assert_eq!(cleared.targets.len(), 0);

    let snap_clear = server.visual_snapshot(
        &u1_unit1_id,
        &u1_unit2_id,
        &unrelated_unit_id,
        &unrelated_net,
    );
    assert!(!snap_clear.has_any_illumination);
    assert!(!snap_clear.u1_unit1_highlighted);
    assert!(!snap_clear.u1_unit2_highlighted);
    assert!(!snap_clear.pre_net_illuminated);
    assert!(!snap_clear.unrelated_unit_dimmed);
    assert!(!snap_clear.unrelated_net_dimmed);
    assert_eq!(snap_clear.selected_unit_count, 1);

    // 7. Board mismatch guard applies to viewport requests as well.
    let other_board = board_dir.path().join("other.circuit.yaml");
    let mismatch = server.send(Some(&other_board), Request::ViewportState);
    assert!(!mismatch.ok);
    assert_eq!(
        mismatch.error.as_ref().map(|e| e.code),
        Some(ErrorCode::CircuitMismatch)
    );
}
