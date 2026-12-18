//! Native macOS `netloom-gui` root view implementing the ADR-0005 full-bleed vector
//! schematic canvas with pan, trackpad pinch-to-zoom, single/grouped Unit drag-move,
//! `R` rotate, `Cmd+Z`/`Cmd+Shift+Z` undo/redo, and `Cmd+S` atomic `.layout.yaml` save.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Context as _, Result};
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, Theme, ThemeMode,
    button::{Button, ButtonVariants as _},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Bounds, Context, Div, FocusHandle, InteractiveElement as _, IntoElement,
    KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, PinchEvent, Pixels, Point, Render, ScrollDelta, ScrollEvent, Stateful,
    Styled as _, TitlebarOptions, Window, WindowBounds, WindowOptions, canvas, div, px, size,
};
use netloom_core::model::{Circuit, SheetLayout};
use netloom_core::persistence::BoardStore;
use netloom_core::symbol::SymbolLibrary;

use crate::camera::Camera;
use crate::canvas::{CanvasPaintState, paint_schematic_canvas};
use crate::geometry::{WorldPoint, WorldRect};
use crate::layout_state::LayoutState;
use crate::scene::SceneCache;

mod gui_actions {
    #![allow(missing_docs)]

    gpui_kit::actions!(
        netloom_gui,
        [
            Quit,
            SaveLayout,
            RotateSelected,
            UndoLayout,
            RedoLayout,
            FitView,
            ClearSelection,
            ToggleTheme,
            ZoomIn,
            ZoomOut,
        ]
    );
}

use gui_actions::{
    ClearSelection, FitView, Quit, RedoLayout, RotateSelected, SaveLayout, ToggleTheme, UndoLayout,
    ZoomIn, ZoomOut,
};

/// Loaded board workspace passed into the GPUI window on launch.
#[derive(Debug, Clone)]
pub struct LoadedBoard {
    /// Persistence store bound to `<board>.circuit.yaml` / `.symbols.kicad_sym` / `.layout.yaml`.
    pub store: BoardStore,
    /// Canonical layout-free Circuit (read-only in Phase 2 GUI Sheet Layout editing).
    pub circuit: Circuit,
    /// Flattened KiCad 10 Symbol Definition lockfile.
    pub symbols: SymbolLibrary,
    /// Initial in-memory Sheet Layout state.
    pub layout_state: LayoutState,
}

impl LoadedBoard {
    /// Loads a three-file board workspace from disk (`<board>.circuit.yaml`,
    /// `<board>.symbols.kicad_sym`, and optional `<board>.layout.yaml`).
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let store = BoardStore::new(&path);
        let circuit = store.load_circuit().with_context(|| {
            format!(
                "failed to load circuit from {}",
                store.paths().circuit_yaml.display()
            )
        })?;
        let symbols = store.load_symbol_library().with_context(|| {
            format!(
                "failed to load symbols from {}",
                store.paths().symbols_kicad_sym.display()
            )
        })?;
        let existing_layout = store.load_layout().with_context(|| {
            format!(
                "failed to load layout from {}",
                store.paths().layout_yaml.display()
            )
        })?;
        let layout_state = LayoutState::from_circuit(&circuit, existing_layout);

        Ok(Self {
            store,
            circuit,
            symbols,
            layout_state,
        })
    }
}

#[derive(Debug, Clone)]
enum DragMode {
    Pan {
        last_pos: Point<Pixels>,
    },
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

/// Full-bleed interactive schematic view (ADR-0005: zero `DockArea` split panes).
pub struct SchematicView {
    store: BoardStore,
    circuit: Circuit,
    symbols: SymbolLibrary,
    layout_state: LayoutState,
    scene: Rc<SceneCache>,
    camera: Camera,
    initial_fit_done: bool,
    canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    selected_units: HashSet<String>,
    hovered_unit: Option<String>,
    drag_mode: Option<DragMode>,
    status_message: Option<String>,
    focus_handle: FocusHandle,
}

impl SchematicView {
    /// Constructs the root schematic view from a loaded board workspace.
    pub fn new(board: LoadedBoard, cx: &mut Context<Self>) -> Self {
        let scene = Rc::new(SceneCache::build(
            &board.circuit,
            &board.symbols,
            board.layout_state.layout(),
            board.layout_state.version(),
        ));
        Self {
            store: board.store,
            circuit: board.circuit,
            symbols: board.symbols,
            layout_state: board.layout_state,
            scene,
            camera: Camera::default(),
            initial_fit_done: false,
            canvas_bounds: Rc::new(Cell::new(Bounds::default())),
            selected_units: HashSet::new(),
            hovered_unit: None,
            drag_mode: None,
            status_message: None,
            focus_handle: cx.focus_handle(),
        }
    }

    fn rebuild_scene(&mut self) {
        self.scene = Rc::new(SceneCache::build(
            &self.circuit,
            &self.symbols,
            self.layout_state.layout(),
            self.layout_state.version(),
        ));
    }

    fn event_local_xy(&self, position: Point<Pixels>) -> (f64, f64) {
        let bounds = self.canvas_bounds.get();
        let lx = f64::from(f32::from(position.x - bounds.origin.x));
        let ly = f64::from(f32::from(position.y - bounds.origin.y));
        (lx, ly)
    }

    fn event_to_world(&self, position: Point<Pixels>) -> WorldPoint {
        let (lx, ly) = self.event_local_xy(position);
        self.camera.local_to_world(lx, ly)
    }

    fn fit_view(&mut self, window: &Window) {
        let bounds = self.canvas_bounds.get();
        let (w, h) = if f32::from(bounds.size.width) > 1.0 && f32::from(bounds.size.height) > 1.0 {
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
        };
        self.camera.fit_world(self.scene.world_bounds, w, h);
    }

    fn handle_save(&mut self, cx: &mut Context<Self>) {
        match self.layout_state.save(&self.store) {
            Ok(()) => {
                let file_name = self.store.paths().layout_yaml.file_name().map_or_else(
                    || "layout.yaml".to_owned(),
                    |n| n.to_string_lossy().into_owned(),
                );
                self.status_message = Some(format!("Saved {file_name}"));
            }
            Err(err) => {
                self.status_message = Some(format!("Save failed: {err}"));
            }
        }
        cx.notify();
    }

    fn handle_rotate_selected(&mut self, cx: &mut Context<Self>) {
        if self.selected_units.is_empty() {
            return;
        }
        let ids: Vec<String> = self.selected_units.iter().cloned().collect();
        if self.layout_state.rotate_units(&ids) {
            self.rebuild_scene();
            self.status_message = Some(format!(
                "Rotated {} unit{}",
                ids.len(),
                if ids.len() == 1 { "" } else { "s" }
            ));
            cx.notify();
        }
    }

    fn handle_undo(&mut self, cx: &mut Context<Self>) {
        if self.layout_state.undo() {
            self.rebuild_scene();
            self.status_message = Some("Undid layout edit".to_owned());
            cx.notify();
        }
    }

    fn handle_redo(&mut self, cx: &mut Context<Self>) {
        if self.layout_state.redo() {
            self.rebuild_scene();
            self.status_message = Some("Redid layout edit".to_owned());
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
        self.status_message = None;

        if event.button == MouseButton::Middle {
            self.drag_mode = Some(DragMode::Pan {
                last_pos: event.position,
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

        if let Some(hit_id) = self.scene.hit_test_unit(world_pt).map(str::to_owned) {
            if shift || cmd {
                // Toggle unit membership in grouped multi-selection.
                if self.selected_units.contains(&hit_id) {
                    self.selected_units.remove(&hit_id);
                } else {
                    self.selected_units.insert(hit_id);
                }
                cx.notify();
                return;
            }

            if !self.selected_units.contains(&hit_id) {
                self.selected_units.clear();
                self.selected_units.insert(hit_id);
            }

            let initial_positions: Vec<(String, f64, f64)> = self
                .selected_units
                .iter()
                .filter_map(|id| {
                    self.layout_state
                        .placement(id)
                        .map(|p| (id.clone(), p.x, p.y))
                })
                .collect();

            self.drag_mode = Some(DragMode::MoveUnits {
                start_world: world_pt,
                before_layout: self.layout_state.snapshot(),
                initial_positions,
            });
        } else if shift {
            // Shift+Drag on empty canvas starts a marquee box selection for grouped moves.
            self.drag_mode = Some(DragMode::Marquee {
                start_world: world_pt,
                current_world: world_pt,
                additive: cmd,
            });
        } else {
            // Left-drag on empty canvas pans smoothly and clears selection on click.
            self.selected_units.clear();
            self.drag_mode = Some(DragMode::Pan {
                last_pos: event.position,
            });
        }

        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(drag) = self.drag_mode.clone() {
            match drag {
                DragMode::Pan { last_pos } => {
                    let dx = f64::from(f32::from(event.position.x - last_pos.x));
                    let dy = f64::from(f32::from(event.position.y - last_pos.y));
                    self.camera.pan_by_pixels(dx, dy);
                    self.drag_mode = Some(DragMode::Pan {
                        last_pos: event.position,
                    });
                    cx.notify();
                }
                DragMode::MoveUnits {
                    start_world,
                    initial_positions,
                    ..
                } => {
                    let current_world = self.event_to_world(event.position);
                    let dx = current_world.x - start_world.x;
                    let dy = current_world.y - start_world.y;
                    let updates: Vec<(String, f64, f64)> = initial_positions
                        .iter()
                        .map(|(id, x0, y0)| (id.clone(), x0 + dx, y0 + dy))
                        .collect();
                    if self.layout_state.set_unit_positions_snapped(&updates) {
                        self.rebuild_scene();
                        cx.notify();
                    }
                }
                DragMode::Marquee {
                    start_world,
                    additive,
                    ..
                } => {
                    let current_world = self.event_to_world(event.position);
                    self.drag_mode = Some(DragMode::Marquee {
                        start_world,
                        current_world,
                        additive,
                    });
                    cx.notify();
                }
            }
            return;
        }

        let world_pt = self.event_to_world(event.position);
        let hovered = self.scene.hit_test_unit(world_pt).map(str::to_owned);
        if hovered != self.hovered_unit {
            self.hovered_unit = hovered;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag_mode.take() else {
            return;
        };

        match drag {
            DragMode::Pan { .. } => {}
            DragMode::MoveUnits { before_layout, .. } => {
                self.layout_state.commit_drag_snapshot(before_layout);
            }
            DragMode::Marquee {
                start_world,
                current_world,
                additive,
            } => {
                let rect = WorldRect::from_corners(start_world, current_world);
                let hits = self.scene.units_in_rect(rect);
                if !additive {
                    self.selected_units.clear();
                }
                for id in hits {
                    self.selected_units.insert(id);
                }
            }
        }
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let (lx, ly) = self.event_local_xy(event.position);
        match event.delta {
            ScrollDelta::Lines(lines) => {
                let factor = (1.0 + f64::from(lines.y) * 0.12).clamp(0.70, 1.40);
                self.camera.zoom_at(lx, ly, factor);
            }
            ScrollDelta::Pixels(delta_px) => {
                if event.modifiers.platform || event.modifiers.control || event.modifiers.alt {
                    let factor = (1.0 + f64::from(f32::from(delta_px.y)) * 0.008).clamp(0.70, 1.40);
                    self.camera.zoom_at(lx, ly, factor);
                } else {
                    self.camera.pan_by_pixels(
                        f64::from(f32::from(delta_px.x)),
                        f64::from(f32::from(delta_px.y)),
                    );
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_pinch(&mut self, event: &PinchEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let (lx, ly) = self.event_local_xy(event.position);
        let factor = (1.0 + f64::from(event.delta)).clamp(0.70, 1.40);
        self.camera.zoom_at(lx, ly, factor);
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
                    self.camera.zoom_at(center_x, center_y, 1.2);
                    cx.notify();
                }
                "-" => {
                    let bounds = self.canvas_bounds.get();
                    let center_x = f64::from(f32::from(bounds.size.width)) * 0.5;
                    let center_y = f64::from(f32::from(bounds.size.height)) * 0.5;
                    self.camera.zoom_at(center_x, center_y, 1.0 / 1.2);
                    cx.notify();
                }
                "escape" => {
                    self.selected_units.clear();
                    self.drag_mode = None;
                    self.status_message = None;
                    cx.notify();
                }
                _ => {}
            }
        }
    }

    fn render_top_hud(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let bg = cx.theme().popover;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let dirty = self.layout_state.is_dirty();
        let zoom_pct = (self.camera.zoom / 6.0 * 100.0).round();

        let board_label = format!("{}{}", self.circuit.name, if dirty { " ●" } else { "" });
        let stats_label = format!(
            "{} components · {} units · {}% zoom",
            self.circuit.components.len(),
            self.scene.units.len(),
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
            .when_some(self.status_message.clone(), |el, msg| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().primary)
                        .child(format!("· {msg}")),
                )
            })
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

        let selection_summary = match self.selected_units.len() {
            0 => "No unit selected".to_owned(),
            1 => {
                let id = self.selected_units.iter().next().expect("len == 1");
                self.scene
                    .unit_index
                    .get(id)
                    .map(|&idx| &self.scene.units[idx])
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
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Drag: Move · Shift+Click/Drag: Group · R: Rotate · Pinch: Zoom · Cmd+S: Save · F: Fit"),
            )
    }
}

impl Render for SchematicView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.initial_fit_done {
            self.initial_fit_done = true;
            self.fit_view(window);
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
            selected_units: self.selected_units.clone(),
            hovered_unit: self.hovered_unit.clone(),
            marquee_rect,
            dark_mode: cx.theme().mode.is_dark(),
        };

        let scene_for_paint = Rc::clone(&self.scene);
        let bounds_cell = Rc::clone(&self.canvas_bounds);

        let top_hud = self.render_top_hud(cx);
        let bottom_hud = self.render_bottom_hud(cx);

        div()
            .id("schematic-root")
            .key_context("SchematicCanvas")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .on_action(cx.listener(|this, _: &SaveLayout, _, cx| {
                this.handle_save(cx);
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
            .on_action(cx.listener(|this, _: &ClearSelection, _, cx| {
                this.selected_units.clear();
                this.drag_mode = None;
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
                this.camera.zoom_at(
                    f64::from(f32::from(bounds.size.width)) * 0.5,
                    f64::from(f32::from(bounds.size.height)) * 0.5,
                    1.2,
                );
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| {
                let bounds = this.canvas_bounds.get();
                this.camera.zoom_at(
                    f64::from(f32::from(bounds.size.width)) * 0.5,
                    f64::from(f32::from(bounds.size.height)) * 0.5,
                    1.0 / 1.2,
                );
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
            .child(bottom_hud)
    }
}

/// Launches the native macOS `netloom-gui` application window for `board`.
pub fn run_app(board: LoadedBoard) {
    let window_title = format!("Netloom — {}", board.circuit.name);
    let app = gpui_kit::platform::application().with_assets(gpui_kit::assets::Assets);
    app.run(move |cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);

        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-s", SaveLayout, Some("SchematicCanvas")),
            KeyBinding::new("cmd-z", UndoLayout, Some("SchematicCanvas")),
            KeyBinding::new("cmd-shift-z", RedoLayout, Some("SchematicCanvas")),
            KeyBinding::new("cmd-0", FitView, Some("SchematicCanvas")),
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

        gpui_kit::open_window(options, cx, |window, cx| {
            let view = cx.new(|cx| SchematicView::new(board, cx));
            view.update(cx, |v, cx| v.focus_handle.focus(window, cx));
            view
        })
        .detach();
    });
}
