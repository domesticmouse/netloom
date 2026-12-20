//! Bidirectional live viewport steering (`viewport_state`, `viewport_focus`, `viewport_highlight`)
//! for `netloom-gui`.
//!
//! Pure, UI-independent controller operating on `DocumentSession`, `Camera`, `SelectionState`,
//! and `DrawerState` so both the live GPUI `SchematicView` and headless `AF_UNIX` IPC integration
//! tests execute the exact same steering and state-reporting logic.

use netloom_core::error::CoreError;
use netloom_core::model::Circuit;
use netloom_core::protocol::{
    ActiveBlockInfo, ExecutionMode, OpenReviewPinInfo, Request, ResolvedViewportTarget, Response,
    ResponseData, ResponseMeta, SelectedComponentInfo, SelectedPinInfo, SelectedUnitInfo,
    ViewportCameraBounds, ViewportDrawer, ViewportFocusResult, ViewportHighlightResult,
    ViewportStateResult, ViewportStatus, ViewportTargetKind, WireRequest,
};
use netloom_core::viewport::{resolve_focus_target, resolve_highlight_targets};

use crate::camera::{Camera, CameraError};
use crate::drawers::{ActiveDrawer, DrawerState};
use crate::focus::{FocusTarget, focus_target_bounds, format_unit_display_refdes};
use crate::selection::SelectionState;
use crate::session::DocumentSession;

/// Fallback logical canvas width used when a GPUI window has not completed its first paint pass.
pub const DEFAULT_VIEWPORT_WIDTH_PX: f64 = 1440.0;
/// Fallback logical canvas height used when a GPUI window has not completed its first paint pass.
pub const DEFAULT_VIEWPORT_HEIGHT_PX: f64 = 900.0;

/// Computes [`ViewportCameraBounds`] for `camera` in a `(viewport_w, viewport_h)` pixel canvas.
pub fn camera_bounds(
    camera: Camera,
    viewport_w: f64,
    viewport_h: f64,
) -> Result<ViewportCameraBounds, CameraError> {
    let rect = camera.visible_world_rect(viewport_w, viewport_h)?;
    Ok(ViewportCameraBounds {
        min_x: rect.min_x,
        min_y: rect.min_y,
        max_x: rect.max_x,
        max_y: rect.max_y,
        zoom: camera.zoom(),
    })
}

/// Builds a live [`ViewportStateResult`] snapshot from the current GUI selection, illumination,
/// highlights, active Block/drawer, camera bounds, and open Review Pin.
///
/// Maps [`CameraError::ViewportTooSmall`] to `camera: None` so transient collapsed viewports still
/// return valid selection, drawer, and Net state. Propagates all other [`CameraError`] variants.
pub fn build_viewport_state(
    circuit: &Circuit,
    camera: Camera,
    selection: &SelectionState,
    drawers: &DrawerState,
    viewport_wh: (f64, f64),
) -> Result<ViewportStateResult, CameraError> {
    let selected_component = selection.selected_component().and_then(|comp_id| {
        circuit
            .components
            .iter()
            .find(|c| c.id == comp_id)
            .map(|c| SelectedComponentInfo {
                id: c.id.clone(),
                refdes: c.refdes.clone(),
                value: c.value.clone(),
            })
    });

    let mut selected_units: Vec<SelectedUnitInfo> = Vec::new();
    for comp in &circuit.components {
        for unit in &comp.units {
            if selection.is_unit_selected(&unit.id) {
                selected_units.push(SelectedUnitInfo {
                    id: unit.id.clone(),
                    component_id: comp.id.clone(),
                    refdes: comp.refdes.clone(),
                    unit_number: unit.unit_number,
                    display_refdes: format_unit_display_refdes(comp, unit),
                    block: unit.block.clone(),
                });
            }
        }
    }
    selected_units.sort_by(|a, b| {
        a.display_refdes
            .cmp(&b.display_refdes)
            .then_with(|| a.id.cmp(&b.id))
    });

    let selected_pin = selection.selected_pin.as_ref().map(|pin| SelectedPinInfo {
        unit_id: pin.unit_id.clone(),
        component_id: pin.component_id.clone(),
        refdes: pin.refdes.clone(),
        pin_number: pin.pin_number.clone(),
        pin_name: pin.pin_name.clone(),
        net: pin.net_name.clone(),
    });

    let active_block = resolve_active_block(circuit, &selected_units, selection);

    let active_drawer = drawers.active_drawer.map(|drawer| match drawer {
        ActiveDrawer::Erc => ViewportDrawer::Erc,
        ActiveDrawer::ReviewPins => ViewportDrawer::ReviewPins,
    });

    let open_review_pin = resolve_open_review_pin(circuit, drawers);

    let camera_info = match camera_bounds(camera, viewport_wh.0, viewport_wh.1) {
        Ok(bounds) => Some(bounds),
        Err(CameraError::ViewportTooSmall) => None,
        Err(err) => return Err(err),
    };

    Ok(ViewportStateResult {
        status: ViewportStatus::Ok,
        selected_component,
        selected_units,
        selected_pin,
        illuminated_net: selection.illuminated_net.clone(),
        highlighted_targets: selection.highlighted_targets.clone(),
        active_block,
        active_drawer,
        camera: camera_info,
        open_review_pin,
    })
}

/// Dispatches any incoming `AF_UNIX` NDJSON `WireRequest` against a live GUI session + viewport,
/// validating board path matching first and routing `ViewportState` / `ViewportFocus` /
/// `ViewportHighlight` to live viewport steering.
pub fn handle_live_ipc_wire_request(
    session: &mut DocumentSession,
    camera: &mut Camera,
    selection: &mut SelectionState,
    drawers: &DrawerState,
    viewport_wh: (f64, f64),
    wire_request: WireRequest,
) -> Response {
    let envelope = wire_request.into_envelope();
    if let Some(mismatch) = session.validate_ipc_circuit(&envelope) {
        return mismatch;
    }

    match envelope.request {
        Request::ViewportState => {
            selection.prune_for_circuit(session.circuit());
            handle_viewport_request(
                session,
                camera,
                selection,
                drawers,
                viewport_wh,
                Request::ViewportState,
            )
        }
        Request::ViewportFocus { .. } | Request::ViewportHighlight { .. } => {
            handle_viewport_request(
                session,
                camera,
                selection,
                drawers,
                viewport_wh,
                envelope.request,
            )
        }
        other => {
            let before_generation = session.circuit_generation();
            let resp = session.handle_ipc_request(other);
            if session.circuit_generation() != before_generation {
                selection.prune_for_circuit(session.circuit());
            }
            resp
        }
    }
}

/// Executes a live `ViewportState`, `ViewportFocus`, or `ViewportHighlight` request against
/// `session`, `camera`, `selection`, and `drawers`.
pub fn handle_viewport_request(
    session: &DocumentSession,
    camera: &mut Camera,
    selection: &mut SelectionState,
    drawers: &DrawerState,
    viewport_wh: (f64, f64),
    request: Request,
) -> Response {
    let meta = ResponseMeta {
        mode: ExecutionMode::Ipc,
        revision: session.circuit().revision,
        dirty: session.is_dirty(),
    };

    match request {
        Request::ViewportState => {
            match build_viewport_state(session.circuit(), *camera, selection, drawers, viewport_wh)
            {
                Ok(state) => Response::success(meta, ResponseData::ViewportState(Box::new(state))),
                Err(err) => Response::failure(meta, &CoreError::Validation(err.to_string())),
            }
        }
        Request::ViewportFocus { target } => {
            let resolved = match resolve_focus_target(session.circuit(), &target) {
                Ok(t) => t,
                Err(err) => return Response::failure(meta, &err),
            };
            let focus_target = resolved_to_focus_target(&resolved);
            let Some(bounds) = focus_target_bounds(&session.scene, &focus_target) else {
                let err = CoreError::Validation(format!(
                    "target '{}' ({}) has no placed geometry on canvas",
                    resolved.label,
                    resolved.kind.as_str()
                ));
                return Response::failure(meta, &err);
            };
            let mut next_camera = *camera;
            if let Err(err) = next_camera.focus_rect(bounds, viewport_wh.0, viewport_wh.1) {
                return Response::failure(meta, &CoreError::Validation(err.to_string()));
            }
            let cam_bounds = match camera_bounds(next_camera, viewport_wh.0, viewport_wh.1) {
                Ok(b) => b,
                Err(err) => {
                    return Response::failure(meta, &CoreError::Validation(err.to_string()));
                }
            };
            *camera = next_camera;
            if resolved.kind == ViewportTargetKind::Block {
                selection.active_block = Some(resolved.label.clone());
            }
            Response::success(
                meta,
                ResponseData::ViewportFocus(ViewportFocusResult {
                    status: ViewportStatus::Ok,
                    target: Some(resolved),
                    camera: Some(cam_bounds),
                }),
            )
        }
        Request::ViewportHighlight { targets, clear } => {
            if clear || targets.is_empty() {
                selection.clear_highlights();
                return Response::success(
                    meta,
                    ResponseData::ViewportHighlight(ViewportHighlightResult {
                        status: ViewportStatus::Ok,
                        cleared: true,
                        targets: Vec::new(),
                    }),
                );
            }
            let resolved = match resolve_highlight_targets(session.circuit(), &targets) {
                Ok(list) => list,
                Err(err) => return Response::failure(meta, &err),
            };
            selection.set_highlights(session.circuit(), resolved.clone());
            Response::success(
                meta,
                ResponseData::ViewportHighlight(ViewportHighlightResult {
                    status: ViewportStatus::Ok,
                    cleared: false,
                    targets: resolved,
                }),
            )
        }
        _ => Response::failure(
            meta,
            &CoreError::Validation("expected a viewport request".to_owned()),
        ),
    }
}

fn resolved_to_focus_target(resolved: &ResolvedViewportTarget) -> FocusTarget {
    match resolved.kind {
        ViewportTargetKind::Component => FocusTarget::Component(resolved.id.clone()),
        ViewportTargetKind::Unit => FocusTarget::Unit(resolved.id.clone()),
        ViewportTargetKind::Block => FocusTarget::Block(resolved.label.clone()),
        ViewportTargetKind::Net => FocusTarget::Net(resolved.label.clone()),
    }
}

fn resolve_active_block(
    circuit: &Circuit,
    selected_units: &[SelectedUnitInfo],
    selection: &SelectionState,
) -> Option<ActiveBlockInfo> {
    let block_name = if selected_units.is_empty() {
        selection.active_block.as_deref()
    } else {
        let first = selected_units[0].block.as_deref()?;
        if selected_units
            .iter()
            .all(|u| u.block.as_deref() == Some(first))
        {
            Some(first)
        } else {
            None
        }
    }?;

    circuit
        .blocks
        .iter()
        .find(|b| b.name == block_name || b.id == block_name)
        .map(|b| ActiveBlockInfo {
            id: b.id.clone(),
            name: b.name.clone(),
        })
}

fn resolve_open_review_pin(circuit: &Circuit, drawers: &DrawerState) -> Option<OpenReviewPinInfo> {
    let pin_id = drawers
        .reply_draft
        .as_ref()
        .map(|d| d.pin_id.as_str())
        .or(drawers.active_review_pin_id.as_deref())?;

    circuit
        .review_pins
        .iter()
        .find(|pin| pin.id == pin_id)
        .map(|pin| OpenReviewPinInfo {
            id: pin.id.clone(),
            target: pin.target.clone(),
            resolved: pin.resolved,
            orphaned: pin.orphaned,
        })
}

#[cfg(test)]
mod tests {
    use netloom_core::model::{
        AssemblyBucket, Block, Component, SheetLayout, Sourcing, Unit, UnitPlacement,
    };
    use netloom_core::persistence::CircuitStore;
    use tempfile::TempDir;

    use super::*;

    fn sample_session() -> (TempDir, DocumentSession) {
        let dir = TempDir::new().unwrap();
        let store = CircuitStore::new(dir.path().join("vp_test"));

        let mut circuit = Circuit::new("vp_test");
        let mut b1 = Block::new("B1", None, None);
        b1.id = "blk_1".into();
        let mut b2 = Block::new("B2", None, None);
        b2.id = "blk_2".into();
        circuit.blocks.push(b1);
        circuit.blocks.push(b2);

        let mut u1 = Unit::new(1, None, Some("B2"), vec![]);
        u1.id = "unt_1".into();
        circuit.components.push(Component {
            id: "cmp_1".into(),
            refdes: "U1".into(),
            symbol_id: "Lib:Op".into(),
            value: "TL072".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![u1],
        });

        let mut layout = SheetLayout::default();
        layout.units.insert(
            "unt_1".into(),
            UnitPlacement {
                x: 10.0,
                y: 20.0,
                rotation_deg: 0,
                mirror_x: false,
                mirror_y: false,
            },
        );

        store.save_circuit(&circuit).unwrap();
        store
            .save_symbols("(kicad_symbol_lib (version 20241209) (generator netloom))\n")
            .unwrap();
        store.save_layout(&layout).unwrap();

        let session = DocumentSession::open(&store.paths().circuit_yaml).unwrap();
        (dir, session)
    }

    #[test]
    fn handle_viewport_request_focus_block_flag_and_highlight_clear_guards() {
        let (_dir, session) = sample_session();
        let mut camera = Camera::default();
        let mut selection = SelectionState::default();
        let drawers = DrawerState::new(session.circuit());

        // Focusing a Component does NOT set active_block
        let focus_comp = handle_viewport_request(
            &session,
            &mut camera,
            &mut selection,
            &drawers,
            (800.0, 600.0),
            Request::ViewportFocus {
                target: "U1".into(),
            },
        );
        assert!(focus_comp.ok);
        assert!(selection.active_block.is_none());

        // Focusing a Block sets active_block
        let focus_blk = handle_viewport_request(
            &session,
            &mut camera,
            &mut selection,
            &drawers,
            (800.0, 600.0),
            Request::ViewportFocus {
                target: "B2".into(),
            },
        );
        assert!(focus_blk.ok);
        assert_eq!(selection.active_block.as_deref(), Some("B2"));

        // Highlighting with clear=true and non-empty targets still clears
        selection.highlighted_units.insert("unt_1".into());
        let hl_clear_flag = handle_viewport_request(
            &session,
            &mut camera,
            &mut selection,
            &drawers,
            (800.0, 600.0),
            Request::ViewportHighlight {
                targets: vec!["U1".into()],
                clear: true,
            },
        );
        assert!(hl_clear_flag.ok);
        assert!(selection.highlighted_units.is_empty());

        // Highlighting with clear=false and empty targets also clears
        selection.highlighted_units.insert("unt_1".into());
        let hl_empty = handle_viewport_request(
            &session,
            &mut camera,
            &mut selection,
            &drawers,
            (800.0, 600.0),
            Request::ViewportHighlight {
                targets: vec![],
                clear: false,
            },
        );
        assert!(hl_empty.ok);
        assert!(selection.highlighted_units.is_empty());
    }

    #[test]
    fn resolve_active_block_matches_by_name_or_id_and_rejects_unknown() {
        let (_dir, session) = sample_session();

        let mut sel_by_name = SelectionState::default();
        sel_by_name.active_block = Some("B2".into());
        assert_eq!(
            resolve_active_block(session.circuit(), &[], &sel_by_name),
            Some(ActiveBlockInfo {
                id: "blk_2".into(),
                name: "B2".into(),
            })
        );

        let mut sel_by_id = SelectionState::default();
        sel_by_id.active_block = Some("blk_2".into());
        assert_eq!(
            resolve_active_block(session.circuit(), &[], &sel_by_id),
            Some(ActiveBlockInfo {
                id: "blk_2".into(),
                name: "B2".into(),
            })
        );

        let mut sel_missing = SelectionState::default();
        sel_missing.active_block = Some("MISSING".into());
        assert_eq!(
            resolve_active_block(session.circuit(), &[], &sel_missing),
            None
        );
    }

    #[test]
    fn partial_failure_batch_save_still_prunes_deleted_selection() {
        use netloom_core::protocol::BatchOp;

        let (_dir, mut session) = sample_session();
        let mut camera = Camera::default();
        let mut selection = SelectionState::default();
        selection.select_unit("unt_1", "cmp_1", false);
        let drawers = DrawerState::new(session.circuit());

        // Force save_to_disk failure by replacing circuit_yaml with a directory.
        let circuit_path = session.store.paths().circuit_yaml.clone();
        std::fs::remove_file(&circuit_path).unwrap();
        std::fs::create_dir(&circuit_path).unwrap();

        let before_rev = session.circuit().revision;
        let resp = handle_live_ipc_wire_request(
            &mut session,
            &mut camera,
            &mut selection,
            &drawers,
            (800.0, 600.0),
            WireRequest::Bare(Request::Batch {
                expected_revision: Some(before_rev),
                ops: vec![BatchOp::RemoveComponent {
                    component: "U1".to_owned(),
                }],
                save: true,
            }),
        );
        assert!(!resp.ok);
        assert_eq!(session.circuit().revision, before_rev + 1);
        assert!(
            !selection.has_selected_units(),
            "selection must be pruned when batch committed in memory before save failed"
        );
    }

    #[test]
    fn viewport_state_prunes_after_undo_and_reports_none_component_for_multi_component_selection() {
        use netloom_core::protocol::BatchOp;

        let (_dir, mut session) = sample_session();
        let mut camera = Camera::default();
        let mut selection = SelectionState::default();
        let drawers = DrawerState::new(session.circuit());

        // Add a second component via IPC Batch
        let before_rev = session.circuit().revision;
        let add_resp = handle_live_ipc_wire_request(
            &mut session,
            &mut camera,
            &mut selection,
            &drawers,
            (1200.0, 800.0),
            WireRequest::Bare(Request::Batch {
                expected_revision: Some(before_rev),
                ops: vec![BatchOp::AddComponent {
                    refdes: "R2".into(),
                    symbol_id: "Lib:R".into(),
                    value: "4.7k".into(),
                    footprint: None,
                    units: vec![netloom_core::protocol::UnitSpec {
                        unit_number: 1,
                        name: None,
                        block: Some("B1".into()),
                        pins: vec![],
                    }],
                    sourcing: Sourcing::default(),
                    assembly_bucket: AssemblyBucket::BasicSmd,
                }],
                save: false,
            }),
        );
        assert!(add_resp.ok);
        let r2 = session
            .circuit()
            .components
            .iter()
            .find(|c| c.refdes == "R2")
            .expect("R2 added");
        let r2_comp_id = r2.id.clone();
        let r2_unit_id = r2.units[0].id.clone();

        // Select both U1 (cmp_1) and R2 -> viewport_state reports selected_component: None + 2 units
        selection.select_unit("unt_1", "cmp_1", false);
        selection.select_unit(&r2_unit_id, &r2_comp_id, true);
        let vs_multi = handle_live_ipc_wire_request(
            &mut session,
            &mut camera,
            &mut selection,
            &drawers,
            (1200.0, 800.0),
            WireRequest::Bare(Request::ViewportState),
        );
        assert!(vs_multi.ok);
        let Some(ResponseData::ViewportState(state)) = vs_multi.data else {
            panic!("expected ViewportState");
        };
        assert!(state.selected_component.is_none());
        assert_eq!(state.selected_units.len(), 2);

        // Undo removes R2 -> subsequent ViewportState prunes R2 and resolves selected_component to U1
        assert!(session.undo().is_some());
        let vs_after_undo = handle_live_ipc_wire_request(
            &mut session,
            &mut camera,
            &mut selection,
            &drawers,
            (1200.0, 800.0),
            WireRequest::Bare(Request::ViewportState),
        );
        assert!(vs_after_undo.ok);
        let Some(ResponseData::ViewportState(state_after)) = vs_after_undo.data else {
            panic!("expected ViewportState");
        };
        assert_eq!(
            state_after
                .selected_component
                .as_ref()
                .map(|c| c.refdes.as_str()),
            Some("U1")
        );
        assert_eq!(state_after.selected_units.len(), 1);
    }

    #[test]
    fn viewport_requests_guard_collapsed_and_nan_viewports_without_mutating_state() {
        let (_dir, mut session) = sample_session();
        let initial_camera = Camera::default();
        let mut camera = initial_camera;
        let mut selection = SelectionState::default();
        let drawers = DrawerState::new(session.circuit());

        // Collapsed viewport on ViewportState returns ok with camera: None.
        let vs_small = handle_viewport_request(
            &session,
            &mut camera,
            &mut selection,
            &drawers,
            (1.0, 800.0),
            Request::ViewportState,
        );
        assert!(vs_small.ok);
        let Some(ResponseData::ViewportState(state)) = vs_small.data else {
            panic!("expected ViewportState");
        };
        assert!(state.camera.is_none());

        // Non-finite viewport on ViewportState returns ErrorCode::Validation.
        let vs_nan = handle_viewport_request(
            &session,
            &mut camera,
            &mut selection,
            &drawers,
            (f64::NAN, 800.0),
            Request::ViewportState,
        );
        assert!(!vs_nan.ok);
        assert_eq!(
            vs_nan.error.as_ref().map(|e| e.code),
            Some(netloom_core::error::ErrorCode::Validation)
        );

        // Collapsed viewport on ViewportFocus fails with Validation and leaves camera/selection untouched.
        let target_name = session
            .circuit()
            .blocks
            .first()
            .map_or_else(|| "U1".to_owned(), |b| b.name.clone());
        let focus_small = handle_live_ipc_wire_request(
            &mut session,
            &mut camera,
            &mut selection,
            &drawers,
            (1.0, 800.0),
            WireRequest::Bare(Request::ViewportFocus {
                target: target_name,
            }),
        );
        assert!(!focus_small.ok);
        assert_eq!(
            focus_small.error.as_ref().map(|e| e.code),
            Some(netloom_core::error::ErrorCode::Validation)
        );
        assert_eq!(camera, initial_camera);
        assert!(selection.active_block.is_none());
    }
}
