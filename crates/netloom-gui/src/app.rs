//! Native macOS `netloom-gui` root view implementing the ADR-0005 full-bleed vector
//! schematic canvas with cached orthogonal A* wire routing, live corner minimap,
//! click-to-select / Net illumination, pan, trackpad pinch-to-zoom, single/grouped Unit
//! drag-move, `R` rotate, `Cmd+Z`/`Cmd+Shift+Z` undo/redo, and `Cmd+S` atomic `.layout.yaml` save.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::{Selectable as _, StyledExt};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, Theme, ThemeMode,
    button::{Button, ButtonVariants as _},
    input::{InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Bounds, Context, Div, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, PinchEvent, Pixels, Point, Render, ScrollDelta, ScrollEvent,
    Stateful, Styled as _, Subscription, TitlebarOptions, Window, WindowBounds, WindowOptions,
    canvas, div, px, size,
};
use netloom_core::erc::ErcDiagnostic;
use netloom_core::ipc::resolve_ipc_socket_path;
use netloom_core::model::SheetLayout;
use netloom_core::protocol::{Response, ResponseData, WireRequest};

use crate::camera::{Camera, CameraError};
use crate::canvas::{CanvasPaintState, paint_schematic_canvas};
use crate::drawers::{ActiveDrawer, DrawerState};
use crate::focus::{FocusTarget, apply_focus_target};
use crate::geometry::{WorldPoint, WorldRect};
use crate::ipc::start_gpui_ipc_server;
use crate::minimap::{
    MINIMAP_HEIGHT_PX, MINIMAP_WIDTH_PX, MinimapPaintState, MinimapTransform, paint_minimap,
};
use crate::palette::{PaletteAction, ThemeChoice};
use crate::router::RoutingDiagnostic;
use crate::selection::{HitTarget, SelectionState};
use crate::session::{DocumentSession, ExternalSyncAction};
use crate::viewport::{
    DEFAULT_VIEWPORT_HEIGHT_PX, DEFAULT_VIEWPORT_WIDTH_PX, handle_live_ipc_wire_request,
};
use crate::watcher::{DiskCheckOutcome, start_gpui_file_watcher};

mod gui_actions {
    #![allow(missing_docs)]

    gpui_kit::actions!(
        netloom_gui,
        [
            Quit,
            SaveLayout,
            ExportHandoff,
            RotateSelected,
            UndoLayout,
            RedoLayout,
            FitView,
            ClearSelection,
            DismissOverlay,
            OpenCommandPalette,
            ToggleErcDrawer,
            ToggleReviewPinsDrawer,
            ToggleTheme,
            ZoomIn,
            ZoomOut,
        ]
    );
}

pub(crate) use gui_actions::DismissOverlay;
use gui_actions::{
    ClearSelection, ExportHandoff, FitView, OpenCommandPalette, Quit, RedoLayout, RotateSelected,
    SaveLayout, ToggleErcDrawer, ToggleReviewPinsDrawer, ToggleTheme, UndoLayout, ZoomIn, ZoomOut,
};

fn canvas_event_to_world(
    canvas_bounds: Bounds<Pixels>,
    camera: &Camera,
    position: Point<Pixels>,
) -> WorldPoint {
    let lx = f64::from(f32::from(position.x - canvas_bounds.origin.x));
    let ly = f64::from(f32::from(position.y - canvas_bounds.origin.y));
    camera.local_to_world(lx, ly)
}

#[derive(Debug)]
enum DragMode {
    Pan {
        last_pos: Point<Pixels>,
        moved: bool,
        clear_on_click: bool,
    },
    MinimapPan,
    MoveUnits {
        start_world: WorldPoint,
        before_layout: SheetLayout,
        initial_positions: Vec<(String, f64, f64)>,
    },
    Marquee {
        start_world: WorldPoint,
        current_world: WorldPoint,
        additive: bool,
    },
}

/// Generation-guarded HUD status message state.
///
/// Each write increments `generation` so stale asynchronous completions (such as off-thread
/// datasheet or URL launches) cannot overwrite newer status updates.
#[derive(Debug, Default)]
pub(crate) struct StatusMessageState {
    message: Option<String>,
    generation: u64,
}

impl StatusMessageState {
    pub(crate) fn set(&mut self, msg: Option<String>) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.message = msg;
        self.generation
    }

    pub(crate) fn update_if_current(&mut self, token: u64, msg: String) -> bool {
        if self.generation != token {
            return false;
        }
        self.message = Some(msg);
        true
    }

    pub(crate) fn as_deref(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

const CAMERA_WARN_INTERVAL: Duration = Duration::from_secs(5);

/// Full-bleed interactive schematic view (ADR-0005: zero `DockArea` split panes).
pub struct SchematicView {
    pub(crate) session: DocumentSession,
    last_observed_generation: u64,
    camera: Camera,
    last_camera_warn: Option<Instant>,
    last_routing_diagnostics: Vec<RoutingDiagnostic>,
    initial_fit_done: bool,
    canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    minimap_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) selection: SelectionState,
    hovered_unit: Option<String>,
    hovered_pin: Option<(String, String)>,
    hovered_net: Option<String>,
    drag_mode: Option<DragMode>,
    pub(crate) drawers: DrawerState,
    pub(crate) waiver_rationale_input: Entity<InputState>,
    pub(crate) review_body_input: Entity<InputState>,
    pub(crate) reply_body_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
    status: StatusMessageState,
    pub(crate) focus_handle: FocusHandle,
}

impl SchematicView {
    /// Constructs the root schematic view from an already-initialized [`DocumentSession`].
    pub fn new(session: DocumentSession, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let drawers = DrawerState::new(session.circuit());

        let waiver_rationale_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Rationale for waiving this ERC diagnostic...")
        });
        let review_body_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Describe the review note or question...")
        });
        let reply_body_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Write a reply..."));

        let sub_waiver = cx.subscribe_in(
            &waiver_rationale_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_waiver_from_input(window, cx);
                }
            },
        );
        let sub_review = cx.subscribe_in(
            &review_body_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_new_review_pin_from_input(window, cx);
                }
            },
        );
        let sub_reply = cx.subscribe_in(
            &reply_body_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. })
                    && let Some(pin_id) =
                        this.drawers.reply_draft.as_ref().map(|d| d.pin_id.clone())
                {
                    this.submit_reply_from_input(&pin_id, window, cx);
                }
            },
        );

        let last_observed_generation = session.circuit_generation();
        let mut view = Self {
            session,
            last_observed_generation,
            camera: Camera::default(),
            last_camera_warn: None,
            last_routing_diagnostics: Vec::new(),
            initial_fit_done: false,
            canvas_bounds: Rc::new(Cell::new(Bounds::default())),
            minimap_bounds: Rc::new(Cell::new(Bounds::default())),
            selection: SelectionState::default(),
            hovered_unit: None,
            hovered_pin: None,
            hovered_net: None,
            drag_mode: None,
            drawers,
            waiver_rationale_input,
            review_body_input,
            reply_body_input,
            _subscriptions: vec![sub_waiver, sub_review, sub_reply],
            status: StatusMessageState::default(),
            focus_handle: cx.focus_handle(),
        };
        view.log_routing_diagnostics_if_changed();
        view
    }

    fn log_routing_diagnostics_if_changed(&mut self) {
        let current = &self.session.scene.routes.stats.diagnostics;
        if *current == self.last_routing_diagnostics {
            return;
        }
        self.last_routing_diagnostics.clone_from(current);
        if !current.is_empty() {
            let names: Vec<&str> = current.iter().map(|d| d.net_name.as_str()).collect();
            eprintln!(
                "netloom-gui: routing diagnostics for {} net(s) ({})",
                current.len(),
                names.join(", ")
            );
        }
    }

    pub(crate) fn set_status_message(&mut self, msg: Option<String>) -> u64 {
        self.status.set(msg)
    }

    pub(crate) fn update_status_if_current(&mut self, token: u64, msg: String) -> bool {
        self.status.update_if_current(token, msg)
    }

    fn current_viewport_wh(&self) -> (f64, f64) {
        let bounds = self.canvas_bounds.get();
        let w = f64::from(f32::from(bounds.size.width));
        let h = f64::from(f32::from(bounds.size.height));
        if w > 1.0 && h > 1.0 {
            (w, h)
        } else {
            (DEFAULT_VIEWPORT_WIDTH_PX, DEFAULT_VIEWPORT_HEIGHT_PX)
        }
    }

    /// Reconciles derived UI state (selection, hover, active drag, ERC report, and drawer drafts)
    /// whenever `session.circuit_generation()` advances.
    ///
    /// O(1) no-op when `self.last_observed_generation == self.session.circuit_generation()`.
    pub(crate) fn sync_for_circuit_generation(&mut self) {
        let current_gen = self.session.circuit_generation();
        if self.last_observed_generation == current_gen {
            return;
        }
        self.last_observed_generation = current_gen;
        self.selection.prune_for_circuit(self.session.circuit());
        self.hovered_unit = None;
        self.hovered_pin = None;
        self.hovered_net = None;
        if matches!(self.drag_mode, Some(DragMode::MoveUnits { .. })) {
            self.drag_mode = None;
        }
        self.drawers.refresh_erc(self.session.circuit());
        self.drawers.prune_for_circuit(self.session.circuit());
    }

    /// Dispatches an incoming `AF_UNIX` NDJSON IPC wire request on the GPUI main thread,
    /// handling live viewport steering (`viewport_state`, `viewport_focus`, `viewport_highlight`)
    /// and reconciling derived UI state when `circuit_generation` advances.
    pub fn handle_ipc_wire_request(&mut self, wire_request: WireRequest) -> Response {
        self.sync_for_circuit_generation();
        self.log_routing_diagnostics_if_changed();
        let viewport_wh = self.current_viewport_wh();
        let before_revision = self.session.circuit().revision;
        let resp = handle_live_ipc_wire_request(
            &mut self.session,
            &mut self.camera,
            &mut self.selection,
            &self.drawers,
            viewport_wh,
            wire_request,
        );
        self.sync_for_circuit_generation();
        self.log_routing_diagnostics_if_changed();
        if resp.ok {
            match &resp.data {
                Some(ResponseData::Batch(batch)) => {
                    let saved_suffix = if resp.meta.dirty { "" } else { ", saved" };
                    self.set_status_message(Some(format!(
                        "Live IPC batch ({} op{}, rev {}{saved_suffix}) — Cmd+Z to undo",
                        batch.applied_ops,
                        if batch.applied_ops == 1 { "" } else { "s" },
                        batch.revision
                    )));
                }
                Some(ResponseData::ReviewPin(pin)) => {
                    self.set_status_message(Some(format!(
                        "Live IPC updated Review Pin {}",
                        pin.id
                    )));
                }
                Some(ResponseData::SymbolRefresh(report)) => {
                    self.set_status_message(Some(format!(
                        "Live IPC refreshed {} symbol(s)",
                        report.total_locked
                    )));
                }
                Some(ResponseData::Save(save)) => {
                    self.set_status_message(Some(if save.saved {
                        format!("Saved {} via IPC", save.saved_files.join(" & "))
                    } else {
                        "Already saved".to_owned()
                    }));
                }
                Some(ResponseData::Export(export)) => {
                    self.set_status_message(Some(format!(
                        "Exported {} artifact(s) to {} via IPC",
                        export.artifacts.len(),
                        export.out_dir
                    )));
                }
                Some(ResponseData::ViewportFocus(focus)) => {
                    if let Some(target) = &focus.target {
                        self.initial_fit_done = true;
                        self.set_status_message(Some(format!(
                            "Focused {} {} via IPC",
                            target.kind.as_str(),
                            target.label
                        )));
                    }
                }
                Some(ResponseData::ViewportHighlight(hl)) => {
                    self.set_status_message(Some(if hl.cleared {
                        "Cleared viewport highlights via IPC".to_owned()
                    } else {
                        let labels: Vec<&str> =
                            hl.targets.iter().map(|t| t.label.as_str()).collect();
                        format!("Highlighted {} via IPC", labels.join(", "))
                    }));
                }
                _ => {}
            }
        } else if self.session.circuit().revision != before_revision {
            self.set_status_message(Some(format!(
                "Live IPC batch applied in memory (rev {}), save failed",
                self.session.circuit().revision
            )));
        }
        resp
    }

    /// Reconciles an `FSEvents` background disk check on the GPUI main thread, auto-reloading
    /// clean documents or surfacing the non-destructive conflict banner on dirty documents.
    pub(crate) fn handle_disk_check_outcome(
        &mut self,
        outcome: DiskCheckOutcome,
        cx: &mut Context<Self>,
    ) {
        match self.session.apply_disk_check(outcome) {
            ExternalSyncAction::Suppressed => {}
            ExternalSyncAction::Reloaded { changed_files } => {
                self.set_status_message(Some(format!(
                    "Reloaded {} from disk",
                    changed_files.join(", ")
                )));
                cx.notify();
            }
            ExternalSyncAction::ConflictDetected(conflict) => {
                self.set_status_message(Some(format!("External conflict: {}", conflict.summary())));
                cx.notify();
            }
            ExternalSyncAction::ReadError(err) => {
                self.set_status_message(Some(format!("External reload skipped: {err}")));
                cx.notify();
            }
        }
    }

    /// Discards local unsaved edits and reloads the latest board state from disk.
    pub(crate) fn handle_conflict_reload(&mut self, cx: &mut Context<Self>) {
        match self.session.resolve_conflict_reload() {
            Ok(()) => {
                self.set_status_message(Some("Reloaded from disk".to_owned()));
            }
            Err(err) => {
                self.set_status_message(Some(format!("Reload failed: {err}")));
            }
        }
        cx.notify();
    }

    /// Dismisses the conflict banner while preserving all unsaved local edits intact.
    pub(crate) fn handle_conflict_keep_local(&mut self, cx: &mut Context<Self>) {
        if self.session.resolve_conflict_keep_local() {
            self.set_status_message(Some(
                "Kept local changes — press Cmd+S to overwrite disk".to_owned(),
            ));
            cx.notify();
        }
    }

    fn log_camera_error(&mut self, op: &str, err: CameraError) {
        if err == CameraError::ViewportTooSmall {
            return;
        }
        let now = Instant::now();
        let should_log = self
            .last_camera_warn
            .is_none_or(|prev| now.duration_since(prev) >= CAMERA_WARN_INTERVAL);
        if should_log {
            self.last_camera_warn = Some(now);
            eprintln!("netloom-gui: ignored invalid camera {op}: {err}");
        }
    }

    fn pin_hit_tolerance_mm(&self) -> f64 {
        (8.0 / self.camera.zoom()).clamp(1.2, 3.2)
    }

    fn wire_hit_tolerance_mm(&self) -> f64 {
        (7.0 / self.camera.zoom()).clamp(1.0, 3.0)
    }

    fn pan_camera_from_minimap(&mut self, position: Point<Pixels>) {
        let mm_bounds = self.minimap_bounds.get();
        let mm_w = f64::from(f32::from(mm_bounds.size.width));
        let mm_h = f64::from(f32::from(mm_bounds.size.height));
        if mm_w <= 2.0 || mm_h <= 2.0 {
            return;
        }
        let canvas_bounds = self.canvas_bounds.get();
        let canvas_w = f64::from(f32::from(canvas_bounds.size.width));
        let canvas_h = f64::from(f32::from(canvas_bounds.size.height));

        let mx = f64::from(f32::from(position.x - mm_bounds.origin.x)).clamp(0.0, mm_w);
        let my = f64::from(f32::from(position.y - mm_bounds.origin.y)).clamp(0.0, mm_h);

        let Some(xform) = MinimapTransform::try_new(self.session.scene.world_bounds, mm_w, mm_h)
        else {
            return;
        };
        if let Err(err) = xform.center_camera_at(mx, my, &mut self.camera, canvas_w, canvas_h) {
            self.log_camera_error("minimap pan", err);
        }
    }

    fn event_local_xy(&self, position: Point<Pixels>) -> (f64, f64) {
        let bounds = self.canvas_bounds.get();
        let lx = f64::from(f32::from(position.x - bounds.origin.x));
        let ly = f64::from(f32::from(position.y - bounds.origin.y));
        (lx, ly)
    }

    fn event_to_world(&self, position: Point<Pixels>) -> WorldPoint {
        canvas_event_to_world(self.canvas_bounds.get(), &self.camera, position)
    }

    fn viewport_wh(&self, window: &Window) -> (f64, f64) {
        let bounds = self.canvas_bounds.get();
        if f32::from(bounds.size.width) > 1.0 && f32::from(bounds.size.height) > 1.0 {
            (
                f64::from(f32::from(bounds.size.width)),
                f64::from(f32::from(bounds.size.height)),
            )
        } else {
            let vp = window.viewport_size();
            (
                f64::from(f32::from(vp.width)),
                f64::from(f32::from(vp.height)),
            )
        }
    }

    fn fit_view(&mut self, window: &Window) -> bool {
        let (w, h) = self.viewport_wh(window);
        match self.camera.fit_world(self.session.scene.world_bounds, w, h) {
            Ok(()) => true,
            Err(err) => {
                self.log_camera_error("fit_world", err);
                false
            }
        }
    }

    pub(crate) fn focus_target(
        &mut self,
        target: &FocusTarget,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (w, h) = self.viewport_wh(window);
        match apply_focus_target(
            self.session.circuit(),
            &self.session.scene,
            &mut self.selection,
            &mut self.camera,
            w,
            h,
            target,
        ) {
            Ok(true) => {
                self.set_status_message(None);
            }
            Ok(false) => {
                self.set_status_message(Some("Target has no placed geometry on canvas".to_owned()));
            }
            Err(err) => self.log_camera_error("focus_target", err),
        }
        cx.notify();
    }

    pub(crate) fn dispatch_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PaletteAction::Jump(target) => {
                self.focus_target(&target, window, cx);
            }
            PaletteAction::ToggleErcDrawer => {
                self.drawers
                    .toggle_drawer(ActiveDrawer::Erc, self.session.circuit());
                cx.notify();
            }
            PaletteAction::ToggleReviewPinsDrawer => {
                self.drawers
                    .toggle_drawer(ActiveDrawer::ReviewPins, self.session.circuit());
                cx.notify();
            }
            PaletteAction::SetTheme(choice) => match choice {
                ThemeChoice::Toggle => {
                    let next = if cx.theme().mode.is_dark() {
                        ThemeMode::Light
                    } else {
                        ThemeMode::Dark
                    };
                    Theme::change(next, Some(window), cx);
                }
                ThemeChoice::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
                ThemeChoice::Light => Theme::change(ThemeMode::Light, Some(window), cx),
                ThemeChoice::System => Theme::sync_system_appearance(Some(window), cx),
            },
            PaletteAction::FitView => {
                self.fit_view(window);
                cx.notify();
            }
            PaletteAction::SaveAll => {
                self.handle_save(cx);
            }
            PaletteAction::ExportHandoff => {
                self.handle_export(cx);
            }
        }
        self.focus_handle.focus(window, cx);
    }

    pub(crate) fn start_waiver_draft(
        &mut self,
        diag: &ErcDiagnostic,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drawers.begin_waiver(diag);
        self.waiver_rationale_input.update(cx, |inp, cx| {
            inp.set_value("", window, cx);
            inp.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn submit_waiver_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rationale = self.waiver_rationale_input.read(cx).value().to_string();
        match self.session.edit_circuit("ERC waiver", |circuit| {
            self.drawers.submit_waiver(circuit, &rationale, None)
        }) {
            Ok(msg) => {
                self.set_status_message(Some(msg));
                self.waiver_rationale_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.focus_handle.focus(window, cx);
            }
            Err(err) => {
                self.set_status_message(Some(err));
            }
        }
        cx.notify();
    }

    pub(crate) fn open_new_review_pin_for_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drawers
            .open_drawer(ActiveDrawer::ReviewPins, self.session.circuit());
        self.drawers
            .begin_new_review_pin(self.session.circuit(), &self.selection);
        self.review_body_input.update(cx, |inp, cx| {
            inp.set_value("", window, cx);
            inp.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn submit_new_review_pin_from_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.drawers.new_review_pin_draft.clone() else {
            return;
        };
        let body = self.review_body_input.read(cx).value().to_string();
        match self.session.edit_circuit("new review pin", |circuit| {
            self.drawers
                .submit_new_review_pin(circuit, draft.target, &draft.author, &body, None)
        }) {
            Ok(pin) => {
                self.set_status_message(Some(format!("Created Review Pin {}", pin.id)));
                self.review_body_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.focus_handle.focus(window, cx);
            }
            Err(err) => {
                self.set_status_message(Some(err));
            }
        }
        cx.notify();
    }

    pub(crate) fn start_reply_draft(
        &mut self,
        pin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drawers.begin_reply(pin_id);
        self.reply_body_input.update(cx, |inp, cx| {
            inp.set_value("", window, cx);
            inp.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn submit_reply_from_input(
        &mut self,
        pin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = self.reply_body_input.read(cx).value().to_string();
        let author = self
            .drawers
            .reply_draft
            .as_ref()
            .map_or("human", |d| d.author.as_str())
            .to_owned();
        match self.session.edit_circuit("review pin reply", |circuit| {
            self.drawers.submit_reply(circuit, pin_id, &author, &body)
        }) {
            Ok(pin) => {
                self.set_status_message(Some(format!("Replied to {}", pin.id)));
                self.reply_body_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
                self.focus_handle.focus(window, cx);
            }
            Err(err) => {
                self.set_status_message(Some(err));
            }
        }
        cx.notify();
    }

    pub(crate) fn toggle_review_pin_resolved(
        &mut self,
        pin_id: &str,
        resolved: bool,
        cx: &mut Context<Self>,
    ) {
        match self.session.edit_circuit("review pin resolve", |circuit| {
            self.drawers
                .set_review_pin_resolved(circuit, pin_id, resolved, None, None)
        }) {
            Ok(pin) => {
                let verb = if pin.resolved { "Resolved" } else { "Reopened" };
                self.set_status_message(Some(format!("{verb} {}", pin.id)));
            }
            Err(err) => {
                self.set_status_message(Some(err));
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drawers.dismiss_escape() {
            self.focus_handle.focus(window, cx);
            cx.notify();
            return;
        }
        self.selection.clear();
        self.drag_mode = None;
        self.set_status_message(None);
        cx.notify();
    }

    fn handle_save(&mut self, cx: &mut Context<Self>) {
        match self.session.save_to_disk() {
            Ok(result) => {
                self.set_status_message(Some(if result.saved {
                    format!("Saved {}", result.saved_files.join(" & "))
                } else {
                    "Already saved".to_owned()
                }));
            }
            Err(err) => {
                self.set_status_message(Some(format!("Save failed: {err}")));
            }
        }
        cx.notify();
    }

    fn handle_export(&mut self, cx: &mut Context<Self>) {
        match self.session.export_handoff(true, true, true, None) {
            Ok(result) => {
                let files: Vec<String> = result
                    .artifacts
                    .iter()
                    .map(|a| {
                        std::path::Path::new(&a.path)
                            .file_name()
                            .map_or_else(|| a.path.clone(), |n| n.to_string_lossy().into_owned())
                    })
                    .collect();
                self.set_status_message(Some(format!("Exported {}", files.join(" & "))));
            }
            Err(err) => {
                self.set_status_message(Some(format!("Export failed: {err}")));
            }
        }
        cx.notify();
    }

    fn handle_rotate_selected(&mut self, cx: &mut Context<Self>) {
        if !self.selection.has_selected_units() {
            return;
        }
        let ids: Vec<String> = self
            .selection
            .selected_unit_ids()
            .map(str::to_owned)
            .collect();
        if self.session.rotate_units(&ids) {
            self.set_status_message(Some(format!(
                "Rotated {} unit{}",
                ids.len(),
                if ids.len() == 1 { "" } else { "s" }
            )));
            cx.notify();
        }
    }

    fn handle_undo(&mut self, cx: &mut Context<Self>) {
        if let Some(label) = self.session.undo() {
            self.set_status_message(Some(format!("Undid {label}")));
            cx.notify();
        }
    }

    fn handle_redo(&mut self, cx: &mut Context<Self>) {
        if let Some(label) = self.session.redo() {
            self.set_status_message(Some(format!("Redid {label}")));
            cx.notify();
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        self.set_status_message(None);

        if event.button == MouseButton::Middle {
            self.drag_mode = Some(DragMode::Pan {
                last_pos: event.position,
                moved: false,
                clear_on_click: false,
            });
            cx.notify();
            return;
        }

        if event.button != MouseButton::Left {
            return;
        }

        let world_pt = self.event_to_world(event.position);
        let shift = event.modifiers.shift;
        let cmd = event.modifiers.platform;
        let additive = shift || cmd;

        match self.session.scene.hit_test(
            world_pt,
            self.pin_hit_tolerance_mm(),
            self.wire_hit_tolerance_mm(),
        ) {
            Some(HitTarget::Pin(pin)) if !additive => {
                self.selection.select_pin(pin);
            }
            Some(HitTarget::Net { net_name }) if !additive => {
                self.selection.illuminate_net(net_name);
            }
            Some(HitTarget::Unit {
                unit_id,
                component_id,
            }) => {
                if additive {
                    self.selection.select_unit(&unit_id, &component_id, true);
                    cx.notify();
                    return;
                }

                if self.selection.is_unit_selected(&unit_id) {
                    self.selection.selected_pin = None;
                } else {
                    self.selection.select_unit(&unit_id, &component_id, false);
                }

                let initial_positions: Vec<(String, f64, f64)> = self
                    .selection
                    .selected_unit_ids()
                    .filter_map(|id| {
                        self.session
                            .layout_state
                            .placement(id)
                            .map(|p| (id.to_owned(), p.x, p.y))
                    })
                    .collect();

                self.drag_mode = Some(DragMode::MoveUnits {
                    start_world: world_pt,
                    before_layout: self.session.layout_state.snapshot(),
                    initial_positions,
                });
            }
            Some(HitTarget::Pin(pin)) => {
                // Shift/Cmd-clicking a pin toggles its owning unit for grouped move/rotate.
                self.selection
                    .select_unit(&pin.unit_id, &pin.component_id, true);
            }
            Some(HitTarget::Net { net_name }) => {
                self.selection.illuminate_net(net_name);
            }
            None if shift => {
                // Shift+Drag on empty canvas starts a marquee box selection for grouped moves.
                self.drag_mode = Some(DragMode::Marquee {
                    start_world: world_pt,
                    current_world: world_pt,
                    additive: cmd,
                });
            }
            None => {
                // Left-drag on empty canvas pans smoothly; a stationary click clears selection.
                self.drag_mode = Some(DragMode::Pan {
                    last_pos: event.position,
                    moved: false,
                    clear_on_click: true,
                });
            }
        }

        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.drag_mode, Some(DragMode::MinimapPan)) {
            self.pan_camera_from_minimap(event.position);
            cx.notify();
            return;
        }

        if let Some(drag) = self.drag_mode.as_mut() {
            match drag {
                DragMode::Pan {
                    last_pos, moved, ..
                } => {
                    let dx = f64::from(f32::from(event.position.x - last_pos.x));
                    let dy = f64::from(f32::from(event.position.y - last_pos.y));
                    *moved = *moved || dx.hypot(dy) > 2.0;
                    *last_pos = event.position;
                    if let Err(err) = self.camera.pan_by_pixels(dx, dy) {
                        self.log_camera_error("pan", err);
                    }
                    cx.notify();
                }
                DragMode::MinimapPan => {}
                DragMode::MoveUnits {
                    start_world,
                    initial_positions,
                    ..
                } => {
                    let current_world = canvas_event_to_world(
                        self.canvas_bounds.get(),
                        &self.camera,
                        event.position,
                    );
                    let dx = current_world.x - start_world.x;
                    let dy = current_world.y - start_world.y;
                    let updates = initial_positions
                        .iter()
                        .map(|(id, x0, y0)| (id.as_str(), x0 + dx, y0 + dy));
                    if self
                        .session
                        .layout_state
                        .set_unit_positions_snapped(updates)
                    {
                        self.session.rebuild_scene();
                        cx.notify();
                    }
                }
                DragMode::Marquee { current_world, .. } => {
                    *current_world = canvas_event_to_world(
                        self.canvas_bounds.get(),
                        &self.camera,
                        event.position,
                    );
                    cx.notify();
                }
            }
            return;
        }

        let world_pt = self.event_to_world(event.position);
        let (hovered_pin, hovered_net, hovered_unit) = match self.session.scene.hit_test(
            world_pt,
            self.pin_hit_tolerance_mm(),
            self.wire_hit_tolerance_mm(),
        ) {
            Some(HitTarget::Pin(pin)) => (Some((pin.unit_id, pin.pin_number)), None, None),
            Some(HitTarget::Net { net_name }) => (None, Some(net_name), None),
            Some(HitTarget::Unit { unit_id, .. }) => (None, None, Some(unit_id)),
            None => (None, None, None),
        };
        if hovered_pin != self.hovered_pin
            || hovered_net != self.hovered_net
            || hovered_unit != self.hovered_unit
        {
            self.hovered_pin = hovered_pin;
            self.hovered_net = hovered_net;
            self.hovered_unit = hovered_unit;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag_mode.take() else {
            return;
        };

        match drag {
            DragMode::Pan {
                moved,
                clear_on_click,
                ..
            } => {
                if !moved && clear_on_click {
                    self.selection.clear();
                }
            }
            DragMode::MinimapPan => {}
            DragMode::MoveUnits { before_layout, .. } => {
                self.session.commit_layout_drag(before_layout);
            }
            DragMode::Marquee {
                start_world,
                current_world,
                additive,
            } => {
                let rect = WorldRect::from_corners(start_world, current_world);
                let hits = self.session.scene.units_with_components_in_rect(rect);
                self.selection.select_units_marquee(&hits, additive);
            }
        }
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let (lx, ly) = self.event_local_xy(event.position);
        match event.delta {
            ScrollDelta::Lines(lines) => {
                let factor = (1.0 + f64::from(lines.y) * 0.12).clamp(0.70, 1.40);
                if let Err(err) = self.camera.zoom_at(lx, ly, factor) {
                    self.log_camera_error("scroll zoom", err);
                }
            }
            ScrollDelta::Pixels(delta_px) => {
                if event.modifiers.platform || event.modifiers.control || event.modifiers.alt {
                    let factor = (1.0 + f64::from(f32::from(delta_px.y)) * 0.008).clamp(0.70, 1.40);
                    if let Err(err) = self.camera.zoom_at(lx, ly, factor) {
                        self.log_camera_error("scroll zoom", err);
                    }
                } else if let Err(err) = self.camera.pan_by_pixels(
                    f64::from(f32::from(delta_px.x)),
                    f64::from(f32::from(delta_px.y)),
                ) {
                    self.log_camera_error("scroll pan", err);
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_pinch(&mut self, event: &PinchEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let (lx, ly) = self.event_local_xy(event.position);
        let factor = (1.0 + f64::from(event.delta)).clamp(0.70, 1.40);
        if let Err(err) = self.camera.zoom_at(lx, ly, factor) {
            self.log_camera_error("pinch zoom", err);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        if !mods.platform && !mods.control && !mods.alt {
            match key {
                "r" => {
                    self.handle_rotate_selected(cx);
                }
                "f" => {
                    self.fit_view(window);
                    cx.notify();
                }
                "=" | "+" => {
                    let bounds = self.canvas_bounds.get();
                    let center_x = f64::from(f32::from(bounds.size.width)) * 0.5;
                    let center_y = f64::from(f32::from(bounds.size.height)) * 0.5;
                    if let Err(err) = self.camera.zoom_at(center_x, center_y, 1.2) {
                        self.log_camera_error("key zoom in", err);
                    }
                    cx.notify();
                }
                "-" => {
                    let bounds = self.canvas_bounds.get();
                    let center_x = f64::from(f32::from(bounds.size.width)) * 0.5;
                    let center_y = f64::from(f32::from(bounds.size.height)) * 0.5;
                    if let Err(err) = self.camera.zoom_at(center_x, center_y, 1.0 / 1.2) {
                        self.log_camera_error("key zoom out", err);
                    }
                    cx.notify();
                }
                "escape" => {
                    self.handle_escape(window, cx);
                }
                _ => {}
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn render_top_hud(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let bg = cx.theme().popover;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let dirty = self.session.is_dirty();
        let zoom_pct = (self.camera.zoom() / 6.0 * 100.0).round();
        let erc_issues =
            self.drawers.erc_report.error_count + self.drawers.erc_report.warning_count;
        let erc_label = if erc_issues == 0 {
            "ERC".to_owned()
        } else {
            format!("ERC ({erc_issues})")
        };
        let pin_counts = DrawerState::review_pin_counts(self.session.circuit());
        let pins_label = if pin_counts.active == 0 {
            "Pins".to_owned()
        } else {
            format!("Pins ({})", pin_counts.active)
        };
        let erc_open = self.drawers.active_drawer == Some(ActiveDrawer::Erc);
        let pins_open = self.drawers.active_drawer == Some(ActiveDrawer::ReviewPins);

        let board_label = format!(
            "{}{}",
            self.session.circuit().name,
            if dirty { " ●" } else { "" }
        );
        let stats_label = format!(
            "{} components · {} units · {} routed nets · {}% zoom",
            self.session.circuit().components.len(),
            self.session.scene.units.len(),
            self.session.scene.routes.nets.len(),
            zoom_pct
        );

        div()
            .id("top-hud")
            .occlude()
            .absolute()
            .top(px(12.0))
            .left(px(12.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .px(px(12.0))
            .py(px(7.0))
            .rounded(px(8.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(fg)
                    .child(board_label),
            )
            .child(div().text_xs().text_color(muted).child(stats_label))
            .when_some(self.status.as_deref().map(str::to_owned), |el, msg| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().primary)
                        .child(format!("· {msg}")),
                )
            })
            .child(
                Button::new("btn-palette")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::Search))
                    .label("⌘K")
                    .tooltip("Command Palette (Cmd+K)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_command_palette(window, cx);
                    })),
            )
            .child(
                Button::new("btn-erc-drawer")
                    .xsmall()
                    .ghost()
                    .selected(erc_open)
                    .icon(Icon::new(IconName::TriangleAlert))
                    .label(erc_label)
                    .tooltip("Toggle ERC Diagnostics Drawer (Cmd+Shift+E)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.drawers
                            .toggle_drawer(ActiveDrawer::Erc, this.session.circuit());
                        cx.notify();
                    })),
            )
            .child(
                Button::new("btn-pins-drawer")
                    .xsmall()
                    .ghost()
                    .selected(pins_open)
                    .icon(Icon::new(IconName::MessageSquare))
                    .label(pins_label)
                    .tooltip("Toggle Review Pins Drawer (Cmd+Shift+R)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.drawers
                            .toggle_drawer(ActiveDrawer::ReviewPins, this.session.circuit());
                        cx.notify();
                    })),
            )
            .child(
                Button::new("btn-fit")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::Maximize2))
                    .tooltip("Fit to view (F)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.fit_view(window);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("btn-theme")
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::SunMoon))
                    .tooltip("Toggle theme (Cmd+Shift+T)")
                    .on_click(|_, window, cx| {
                        let next = if cx.theme().mode.is_dark() {
                            ThemeMode::Light
                        } else {
                            ThemeMode::Dark
                        };
                        Theme::change(next, Some(window), cx);
                    }),
            )
            .child(
                Button::new("btn-save")
                    .xsmall()
                    .when(dirty, Button::primary)
                    .when(!dirty, Button::ghost)
                    .icon(Icon::new(IconName::Save))
                    .label("Save")
                    .tooltip("Save Sheet Layout to .layout.yaml (Cmd+S)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.handle_save(cx);
                    })),
            )
    }

    fn render_bottom_hud(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let bg = cx.theme().popover;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;

        let selection_summary = if let Some(ref pin) = self.selection.selected_pin {
            let pin_label = if pin.pin_name.is_empty() {
                format!("{}.{}", pin.display_refdes, pin.pin_number)
            } else {
                format!(
                    "{}.{} ({})",
                    pin.display_refdes, pin.pin_number, pin.pin_name
                )
            };
            match &pin.net_name {
                Some(net) => format!("Pin {pin_label} · Net {net}"),
                None => format!("Pin {pin_label} · Unconnected"),
            }
        } else if let Some(ref net_name) = self.selection.illuminated_net {
            if let Some(routed) = self.session.scene.routes.nets.get(net_name) {
                format!(
                    "Net {net_name} · {} pins · {} segments",
                    routed.endpoints.len(),
                    routed.segments.len()
                )
            } else {
                format!("Net {net_name} (Power Rail)")
            }
        } else {
            match self.selection.selected_unit_count() {
                0 => "Click Component, Unit, Pin, or Net".to_owned(),
                1 => {
                    let id = self.selection.selected_unit_ids().next().expect("len == 1");
                    self.session
                        .scene
                        .unit_index
                        .get(id)
                        .map(|&idx| &self.session.scene.units[idx])
                        .map_or_else(
                            || "1 unit selected".to_owned(),
                            |u| {
                                format!(
                                    "{} · {} · {}° ({:.2}, {:.2} mm)",
                                    u.display_refdes,
                                    u.value,
                                    u.placement.rotation_deg,
                                    u.placement.x,
                                    u.placement.y
                                )
                            },
                        )
                }
                n => format!("{n} units selected (grouped drag / R rotate)"),
            }
        };

        div()
            .id("bottom-hud")
            .occlude()
            .absolute()
            .bottom(px(12.0))
            .left(px(12.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(8.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(fg)
                    .child(selection_summary),
            )
            .child(div().text_xs().text_color(muted).child(
                "Click: Select / Illuminate Net · Drag: Move · R: Rotate · Esc: Clear · F: Fit",
            ))
    }

    fn render_minimap(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let border = cx.theme().border;
        let bg = cx.theme().popover;
        let canvas_bounds = self.canvas_bounds.get();
        let (canvas_width, canvas_height) = if f32::from(canvas_bounds.size.width) > 1.0
            && f32::from(canvas_bounds.size.height) > 1.0
        {
            (
                f64::from(f32::from(canvas_bounds.size.width)),
                f64::from(f32::from(canvas_bounds.size.height)),
            )
        } else {
            let vp = window.viewport_size();
            (
                f64::from(f32::from(vp.width)),
                f64::from(f32::from(vp.height)),
            )
        };

        let minimap_state = MinimapPaintState {
            camera: self.camera,
            canvas_width,
            canvas_height,
            selection: self.selection.clone(),
            dark_mode: cx.theme().mode.is_dark(),
        };
        let scene_for_minimap = Rc::clone(&self.session.scene);
        let minimap_bounds_cell = Rc::clone(&self.minimap_bounds);

        div()
            .id("corner-minimap")
            .occlude()
            .absolute()
            .bottom(px(12.0))
            .right(px(12.0))
            .w(px(MINIMAP_WIDTH_PX))
            .h(px(MINIMAP_HEIGHT_PX))
            .rounded(px(8.0))
            .overflow_hidden()
            .bg(bg)
            .border_1()
            .border_color(border)
            .shadow_lg()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus_handle.focus(window, cx);
                    this.drag_mode = Some(DragMode::MinimapPan);
                    this.pan_camera_from_minimap(event.position);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if matches!(this.drag_mode, Some(DragMode::MinimapPan)) {
                    this.pan_camera_from_minimap(event.position);
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if matches!(this.drag_mode, Some(DragMode::MinimapPan)) {
                        this.drag_mode = None;
                        cx.notify();
                    }
                    cx.stop_propagation();
                }),
            )
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                canvas(
                    move |bounds, _window, _cx| {
                        minimap_bounds_cell.set(bounds);
                    },
                    move |bounds, (), window, _cx| {
                        paint_minimap(bounds, &scene_for_minimap, &minimap_state, window);
                    },
                )
                .size_full(),
            )
    }
}

impl Render for SchematicView {
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_for_circuit_generation();
        self.log_routing_diagnostics_if_changed();
        if !self.initial_fit_done && self.fit_view(window) {
            self.initial_fit_done = true;
        }

        let marquee_rect = match &self.drag_mode {
            Some(DragMode::Marquee {
                start_world,
                current_world,
                ..
            }) => Some(WorldRect::from_corners(*start_world, *current_world)),
            _ => None,
        };

        let paint_state = CanvasPaintState {
            camera: self.camera,
            selection: self.selection.clone(),
            hovered_unit: self.hovered_unit.clone(),
            hovered_pin: self.hovered_pin.clone(),
            hovered_net: self.hovered_net.clone(),
            marquee_rect,
            dark_mode: cx.theme().mode.is_dark(),
        };

        let scene_for_paint = Rc::clone(&self.session.scene);
        let bounds_cell = Rc::clone(&self.canvas_bounds);

        let top_hud = self.render_top_hud(cx);
        let conflict_banner = self.render_conflict_banner(cx);
        let bottom_hud = self.render_bottom_hud(cx);
        let minimap = self.render_minimap(window, cx);
        let part_details_hud = self.render_part_details_hud(cx);
        let active_drawer = self.render_active_drawer(cx);

        div()
            .id("schematic-root")
            .key_context("SchematicCanvas")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .on_action(cx.listener(|this, _: &SaveLayout, _, cx| {
                this.handle_save(cx);
            }))
            .on_action(cx.listener(|this, _: &ExportHandoff, _, cx| {
                this.handle_export(cx);
            }))
            .on_action(cx.listener(|this, _: &RotateSelected, _, cx| {
                this.handle_rotate_selected(cx);
            }))
            .on_action(cx.listener(|this, _: &UndoLayout, _, cx| {
                this.handle_undo(cx);
            }))
            .on_action(cx.listener(|this, _: &RedoLayout, _, cx| {
                this.handle_redo(cx);
            }))
            .on_action(cx.listener(|this, _: &FitView, window, cx| {
                this.fit_view(window);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ClearSelection, window, cx| {
                this.handle_escape(window, cx);
            }))
            .on_action(cx.listener(|this, _: &DismissOverlay, window, cx| {
                this.handle_escape(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCommandPalette, window, cx| {
                this.open_command_palette(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleErcDrawer, _, cx| {
                this.drawers
                    .toggle_drawer(ActiveDrawer::Erc, this.session.circuit());
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleReviewPinsDrawer, _, cx| {
                this.drawers
                    .toggle_drawer(ActiveDrawer::ReviewPins, this.session.circuit());
                cx.notify();
            }))
            .on_action(|_: &ToggleTheme, window, cx| {
                let next = if cx.theme().mode.is_dark() {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                };
                Theme::change(next, Some(window), cx);
            })
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| {
                let bounds = this.canvas_bounds.get();
                if let Err(err) = this.camera.zoom_at(
                    f64::from(f32::from(bounds.size.width)) * 0.5,
                    f64::from(f32::from(bounds.size.height)) * 0.5,
                    1.2,
                ) {
                    this.log_camera_error("action zoom in", err);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| {
                let bounds = this.canvas_bounds.get();
                if let Err(err) = this.camera.zoom_at(
                    f64::from(f32::from(bounds.size.width)) * 0.5,
                    f64::from(f32::from(bounds.size.height)) * 0.5,
                    1.0 / 1.2,
                ) {
                    this.log_camera_error("action zoom out", err);
                }
                cx.notify();
            }))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_pinch(cx.listener(Self::on_pinch))
            .child(
                canvas(
                    move |bounds, _window, _cx| {
                        bounds_cell.set(bounds);
                    },
                    move |bounds, (), window, cx| {
                        paint_schematic_canvas(bounds, &scene_for_paint, &paint_state, window, cx);
                    },
                )
                .size_full(),
            )
            .child(top_hud)
            .when_some(conflict_banner, gpui_kit::ParentElement::child)
            .when_some(part_details_hud, gpui_kit::ParentElement::child)
            .when_some(active_drawer, gpui_kit::ParentElement::child)
            .child(bottom_hud)
            .child(minimap)
    }
}

/// Launches the native macOS `netloom-gui` application window for `session` using the default
/// single-instance `AF_UNIX` IPC socket path.
pub fn run_app(session: DocumentSession) {
    run_app_with_socket(session, None);
}

/// Launches the native macOS `netloom-gui` application window for `session`, optionally binding
/// the single-instance `AF_UNIX` NDJSON IPC server at `ipc_socket`.
pub fn run_app_with_socket(session: DocumentSession, ipc_socket: Option<PathBuf>) {
    let window_title = format!("Netloom — {}", session.circuit().name);
    let sock_path = ipc_socket.unwrap_or_else(resolve_ipc_socket_path);
    let app = gpui_kit::platform::application().with_assets(gpui_kit::assets::Assets);
    app.run(move |cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);

        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-k", OpenCommandPalette, None),
            KeyBinding::new("escape", DismissOverlay, Some("DrawerOverlay")),
            KeyBinding::new("cmd-s", SaveLayout, Some("SchematicCanvas")),
            KeyBinding::new("cmd-e", ExportHandoff, Some("SchematicCanvas")),
            KeyBinding::new("cmd-z", UndoLayout, Some("SchematicCanvas")),
            KeyBinding::new("cmd-shift-z", RedoLayout, Some("SchematicCanvas")),
            KeyBinding::new("cmd-0", FitView, Some("SchematicCanvas")),
            KeyBinding::new("cmd-shift-e", ToggleErcDrawer, Some("SchematicCanvas")),
            KeyBinding::new(
                "cmd-shift-r",
                ToggleReviewPinsDrawer,
                Some("SchematicCanvas"),
            ),
            KeyBinding::new("cmd-shift-t", ToggleTheme, Some("SchematicCanvas")),
            KeyBinding::new("cmd-=", ZoomIn, Some("SchematicCanvas")),
            KeyBinding::new("cmd--", ZoomOut, Some("SchematicCanvas")),
        ]);

        cx.on_window_closed(|cx, _window_id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1440.0), px(900.0)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some(window_title.into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let sock_for_window = sock_path.clone();
        gpui_kit::open_window(options, cx, move |window, cx| {
            let view = cx.new(|cx| SchematicView::new(session, window, cx));
            let weak_view = view.downgrade();
            match start_gpui_ipc_server(sock_for_window, weak_view, cx) {
                Ok(runtime) => {
                    cx.set_global(runtime);
                }
                Err(err) => {
                    eprintln!("netloom-gui: IPC server unavailable: {err}");
                    view.update(cx, |v, _| {
                        v.set_status_message(Some(format!("IPC disabled: {err}")));
                    });
                }
            }
            let board_paths = view.read(cx).session.store.paths().clone();
            let weak_view_watcher = view.downgrade();
            match start_gpui_file_watcher(board_paths, weak_view_watcher, cx) {
                Ok(watcher_runtime) => {
                    cx.set_global(watcher_runtime);
                }
                Err(err) => {
                    eprintln!("netloom-gui: file watcher unavailable: {err}");
                }
            }
            view.update(cx, |v, cx| v.focus_handle.focus(window, cx));
            view
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::StatusMessageState;

    #[test]
    fn status_message_state_guards_stale_tokens() {
        let mut state = StatusMessageState::default();
        assert_eq!(state.as_deref(), None);

        let t1 = state.set(Some("Opening datasheet...".to_owned()));
        assert_eq!(state.as_deref(), Some("Opening datasheet..."));
        assert!(state.update_if_current(t1, "Opened datasheet".to_owned()));
        assert_eq!(state.as_deref(), Some("Opened datasheet"));

        let t2 = state.set(Some("Saved circuit.yaml".to_owned()));
        assert_ne!(t1, t2);
        assert!(!state.update_if_current(t1, "Stale error".to_owned()));
        assert_eq!(state.as_deref(), Some("Saved circuit.yaml"));

        let t3 = state.set(None);
        assert_ne!(t2, t3);
        assert_eq!(state.as_deref(), None);
        assert!(!state.update_if_current(t2, "Stale after clear".to_owned()));
        assert_eq!(state.as_deref(), None);
    }
}
