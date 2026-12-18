//! Pure, UI-independent GUI document session (`DocumentSession`) and unified
//! `Cmd+Z` / `Cmd+Shift+Z` [`UndoHistory`] bridging live `AF_UNIX` IPC mutations,
//! `:memory:` SQLite read projection, orthogonal wire re-routing, and atomic persistence.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context as _, Result};
use netloom_core::engine::execute_with_projection;
use netloom_core::error::{CoreError, ErrorCode};
use netloom_core::ipc::canonicalize_board_circuit_path;
use netloom_core::model::{Circuit, SheetLayout};
use netloom_core::persistence::BoardStore;
use netloom_core::projection::CircuitProjection;
use netloom_core::protocol::{
    ErrorPayload, ExecutionMode, IpcEnvelope, Request, Response, ResponseData, ResponseMeta,
    SaveResult, WireRequest,
};
use netloom_core::symbol::SymbolLibrary;

use crate::layout_state::LayoutState;
use crate::scene::SceneCache;

/// Snapshot captured before a single undoable document or layout mutation.
#[derive(Debug, Clone)]
struct UndoSnapshot {
    circuit: Circuit,
    layout: SheetLayout,
    label: String,
}

/// Unified document-level undo/redo history (`Cmd+Z` / `Cmd+Shift+Z`) covering both
/// live IPC / GUI Circuit mutations and interactive Sheet Layout edits.
#[derive(Debug, Clone)]
pub struct UndoHistory {
    undo_stack: Vec<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    /// Undo stack depth corresponding to the last persisted on-disk state (`None` if branched past it).
    saved_depth: Option<usize>,
}

impl Default for UndoHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoHistory {
    /// Creates an empty undo/redo history anchored at the current clean state.
    pub const fn new() -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            saved_depth: Some(0),
        }
    }

    /// Number of undoable steps currently on the stack.
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    /// Number of redoable steps currently on the stack.
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    /// Returns `true` when the current history position matches the last saved state.
    pub fn is_at_saved_state(&self) -> bool {
        self.saved_depth == Some(self.undo_stack.len())
    }

    /// Records the current stack depth as the clean on-disk save point.
    pub fn mark_saved(&mut self) {
        self.saved_depth = Some(self.undo_stack.len());
    }

    /// Pushes a pre-mutation snapshot as one atomic undoable step and clears the redo stack.
    pub fn push(
        &mut self,
        before_circuit: Circuit,
        before_layout: SheetLayout,
        label: impl Into<String>,
    ) {
        if self
            .saved_depth
            .is_some_and(|saved| saved > self.undo_stack.len())
        {
            self.saved_depth = None;
        }
        self.undo_stack.push(UndoSnapshot {
            circuit: before_circuit,
            layout: before_layout,
            label: label.into(),
        });
        self.redo_stack.clear();
    }

    /// Pops the most recent undo step, pushing `(current_circuit, current_layout)` onto the redo stack.
    pub fn undo(
        &mut self,
        current_circuit: Circuit,
        current_layout: SheetLayout,
    ) -> Option<(Circuit, SheetLayout, String)> {
        let prev = self.undo_stack.pop()?;
        let label = prev.label.clone();
        self.redo_stack.push(UndoSnapshot {
            circuit: current_circuit,
            layout: current_layout,
            label: label.clone(),
        });
        Some((prev.circuit, prev.layout, label))
    }

    /// Pops the most recently undone step, pushing `(current_circuit, current_layout)` onto the undo stack.
    pub fn redo(
        &mut self,
        current_circuit: Circuit,
        current_layout: SheetLayout,
    ) -> Option<(Circuit, SheetLayout, String)> {
        let next = self.redo_stack.pop()?;
        let label = next.label.clone();
        self.undo_stack.push(UndoSnapshot {
            circuit: current_circuit,
            layout: current_layout,
            label: label.clone(),
        });
        Some((next.circuit, next.layout, label))
    }
}

/// Authoritative in-memory GUI document session uniting:
/// - `Circuit` + `SymbolLibrary` + `:memory:` SQLite `CircuitProjection`
/// - `LayoutState` + incrementally re-routed `SceneCache` (canvas & corner minimap source)
/// - Unified `UndoHistory` (`Cmd+Z` / `Cmd+Shift+Z`)
/// - Dirty-state tracking and atomic persistence via `BoardStore`
pub struct DocumentSession {
    /// Persistence store bound to `<board>.circuit.yaml`, `.symbols.kicad_sym`, `.layout.yaml`.
    pub store: BoardStore,
    /// Canonicalized `<board>.circuit.yaml` path for single-instance IPC board matching.
    canonical_circuit_path: PathBuf,
    /// Authoritative in-memory layout-free Circuit.
    pub circuit: Circuit,
    /// Flattened KiCad 10 Symbol Definition lockfile.
    pub symbols: SymbolLibrary,
    /// Derived `:memory:` SQLite read projection kept synced on load, mutation, undo, and redo.
    projection: CircuitProjection,
    /// In-memory Sheet Layout state.
    pub layout_state: LayoutState,
    /// Cached vector scene + orthogonal A* wire routes shared by the canvas and corner minimap.
    pub scene: Rc<SceneCache>,
    /// Unified undo/redo stack for both Circuit and Sheet Layout edits.
    pub undo_history: UndoHistory,
    /// Whether `circuit` has unsaved in-memory edits.
    circuit_dirty: bool,
    /// Monotonic counter incremented every time `scene` is rebuilt (for refresh verification).
    scene_refresh_count: u64,
}

impl DocumentSession {
    /// Initializes a live `DocumentSession` from an already-loaded `BoardStore`, `Circuit`,
    /// `SymbolLibrary`, and `LayoutState`.
    pub fn new(
        store: BoardStore,
        circuit: Circuit,
        symbols: SymbolLibrary,
        layout_state: LayoutState,
    ) -> Result<Self> {
        let canonical_circuit_path = canonicalize_board_circuit_path(&store.paths().circuit_yaml);
        let projection = CircuitProjection::from_circuit(&circuit)
            .context("failed to initialize :memory: SQLite projection")?;
        let scene = Rc::new(SceneCache::build(
            &circuit,
            &symbols,
            layout_state.layout(),
            layout_state.version(),
        ));

        Ok(Self {
            store,
            canonical_circuit_path,
            circuit,
            symbols,
            projection,
            layout_state,
            scene,
            undo_history: UndoHistory::new(),
            circuit_dirty: false,
            scene_refresh_count: 1,
        })
    }

    /// Loads a three-file board from disk and constructs a live `DocumentSession`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let store = BoardStore::new(path.as_ref());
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
        Self::new(store, circuit, symbols, layout_state)
    }

    /// Canonicalized `<board>.circuit.yaml` path currently open in this session.
    pub fn canonical_circuit_path(&self) -> &Path {
        &self.canonical_circuit_path
    }

    /// Returns `true` if either the `Circuit` or the `SheetLayout` has unsaved in-memory edits.
    pub const fn is_dirty(&self) -> bool {
        self.circuit_dirty || self.layout_state.is_dirty()
    }

    /// Returns `true` if the `Circuit` specifically has unsaved in-memory edits.
    pub const fn is_circuit_dirty(&self) -> bool {
        self.circuit_dirty
    }

    /// Number of times `SceneCache` has been built or incrementally refreshed.
    pub const fn scene_refresh_count(&self) -> u64 {
        self.scene_refresh_count
    }

    /// Incrementally rebuilds `SceneCache`, re-routing affected orthogonal wires and updating
    /// world bounds for both the main schematic canvas and the corner minimap.
    pub fn rebuild_scene(&mut self) {
        self.scene = Rc::new(SceneCache::rebuild_incremental(
            &self.scene,
            &self.circuit,
            &self.symbols,
            self.layout_state.layout(),
            self.layout_state.version(),
        ));
        self.scene_refresh_count += 1;
    }

    /// Full scene rebuild (used after `symbol_refresh` updates symbol body/pin geometry).
    pub fn rebuild_scene_full(&mut self) {
        self.scene = Rc::new(SceneCache::build(
            &self.circuit,
            &self.symbols,
            self.layout_state.layout(),
            self.layout_state.version(),
        ));
        self.scene_refresh_count += 1;
    }

    /// Records a pre-drag `SheetLayout` snapshot as a single unified `Cmd+Z` undo step if the
    /// layout changed during the drag.
    pub fn commit_layout_drag(&mut self, before_layout: SheetLayout) {
        if before_layout != *self.layout_state.layout() {
            self.undo_history
                .push(self.circuit.clone(), before_layout, "layout move");
        }
    }

    /// Rotates `unit_ids` by 90 degrees as a single unified `Cmd+Z` undo step and refreshes
    /// affected orthogonal wire routes.
    pub fn rotate_units(&mut self, unit_ids: &[String]) -> bool {
        if unit_ids.is_empty() {
            return false;
        }
        let before_layout = self.layout_state.snapshot();
        if self.layout_state.rotate_units(unit_ids) {
            self.undo_history
                .push(self.circuit.clone(), before_layout, "layout rotate");
            self.rebuild_scene();
            true
        } else {
            false
        }
    }

    /// Records a GUI-originated `Circuit` edit (e.g., ERC waiver or Review Pin from a slide-over
    /// drawer) on the unified `UndoHistory`, syncs the `:memory:` SQLite projection, and marks
    /// the document dirty.
    pub fn record_circuit_edit(&mut self, before_circuit: Circuit, label: impl Into<String>) {
        let before_layout = self.layout_state.snapshot();
        self.undo_history.push(before_circuit, before_layout, label);
        self.circuit_dirty = true;
        let _ = self.projection.sync(&self.circuit);
    }

    /// Handles a raw `WireRequest` received over the `AF_UNIX` NDJSON IPC socket.
    pub fn handle_ipc_wire_request(&mut self, wire_request: WireRequest) -> Response {
        self.handle_ipc_envelope(wire_request.into_envelope())
    }

    /// Handles an `IpcEnvelope`, validating optional `board` target path matching before
    /// executing the inner `Request` against live in-memory state.
    pub fn handle_ipc_envelope(&mut self, envelope: IpcEnvelope) -> Response {
        if let Some(target_board) = &envelope.board {
            let requested_canon = canonicalize_board_circuit_path(target_board);
            if requested_canon != self.canonical_circuit_path {
                return Response::failure_payload(
                    ResponseMeta {
                        mode: ExecutionMode::Ipc,
                        revision: self.circuit.revision,
                        dirty: self.is_dirty(),
                    },
                    ErrorPayload {
                        code: ErrorCode::BoardMismatch,
                        message: format!(
                            "GUI has '{}' open, which does not match requested board '{}'",
                            self.canonical_circuit_path.display(),
                            requested_canon.display()
                        ),
                        expected_revision: None,
                        actual_revision: None,
                    },
                );
            }
        }
        self.handle_ipc_request(envelope.request)
    }

    /// Executes a typed `Request` against the live in-memory session (`ExecutionMode::Ipc`).
    ///
    /// - `Batch` / `ReviewPin`: applied atomically as one `UndoHistory` step (`Cmd+Z`), syncs
    ///   `:memory:` SQLite projection, updates unit placements, re-routes affected orthogonal
    ///   wires, refreshes scene/minimap, and marks `dirty: true` without auto-saving.
    /// - `Describe` / `Query` / `Check`: served directly from live in-memory state and `:memory:`
    ///   SQLite projection.
    /// - `SymbolRefresh`: refreshes `<board>.symbols.kicad_sym` and rebuilds the scene.
    /// - `Save`: atomically persists dirty files to disk and clears dirty flags.
    pub fn handle_ipc_request(&mut self, request: Request) -> Response {
        match request {
            Request::Batch { .. } => self.apply_live_circuit_mutation(request, "batch edit"),
            Request::ReviewPin { .. } => {
                self.apply_live_circuit_mutation(request, "review pin edit")
            }
            Request::Describe { .. } | Request::Query { .. } | Request::Check => {
                let mut resp = execute_with_projection(
                    &mut self.circuit,
                    &mut self.symbols,
                    &mut self.projection,
                    request,
                    ExecutionMode::Ipc,
                );
                resp.meta.dirty = self.is_dirty();
                resp
            }
            Request::SymbolRefresh { .. } => {
                let mut resp = execute_with_projection(
                    &mut self.circuit,
                    &mut self.symbols,
                    &mut self.projection,
                    request,
                    ExecutionMode::Ipc,
                );
                if resp.ok {
                    if let Err(err) = self.store.save_symbol_library(&self.symbols) {
                        return Response::failure(
                            ResponseMeta {
                                mode: ExecutionMode::Ipc,
                                revision: self.circuit.revision,
                                dirty: self.is_dirty(),
                            },
                            &err,
                        );
                    }
                    self.rebuild_scene_full();
                }
                resp.meta.dirty = self.is_dirty();
                resp
            }
            Request::Save => match self.save_to_disk() {
                Ok(save_result) => Response::success(
                    ResponseMeta {
                        mode: ExecutionMode::Ipc,
                        revision: self.circuit.revision,
                        dirty: self.is_dirty(),
                    },
                    ResponseData::Save(save_result),
                ),
                Err(err) => Response::failure(
                    ResponseMeta {
                        mode: ExecutionMode::Ipc,
                        revision: self.circuit.revision,
                        dirty: self.is_dirty(),
                    },
                    &err,
                ),
            },
        }
    }

    fn apply_live_circuit_mutation(&mut self, request: Request, label: &str) -> Response {
        let before_circuit = self.circuit.clone();
        let before_layout = self.layout_state.snapshot();

        let mut resp = execute_with_projection(
            &mut self.circuit,
            &mut self.symbols,
            &mut self.projection,
            request,
            ExecutionMode::Ipc,
        );

        if resp.ok {
            self.layout_state.sync_with_circuit(&self.circuit);
            self.undo_history.push(before_circuit, before_layout, label);
            self.circuit_dirty = true;
            self.rebuild_scene();
        }

        resp.meta.dirty = self.is_dirty();
        resp
    }

    /// Undoes the most recent Circuit or Sheet Layout edit in one step (`Cmd+Z`),
    /// resynchronizing the `:memory:` SQLite projection and incrementally re-routing wires.
    pub fn undo(&mut self) -> Option<String> {
        let current_circuit = self.circuit.clone();
        let current_layout = self.layout_state.snapshot();
        let (prev_circuit, prev_layout, label) =
            self.undo_history.undo(current_circuit, current_layout)?;
        self.restore_snapshot(prev_circuit, prev_layout);
        Some(label)
    }

    /// Redoes the most recently undone Circuit or Sheet Layout edit (`Cmd+Shift+Z`),
    /// resynchronizing the `:memory:` SQLite projection and incrementally re-routing wires.
    pub fn redo(&mut self) -> Option<String> {
        let current_circuit = self.circuit.clone();
        let current_layout = self.layout_state.snapshot();
        let (next_circuit, next_layout, label) =
            self.undo_history.redo(current_circuit, current_layout)?;
        self.restore_snapshot(next_circuit, next_layout);
        Some(label)
    }

    fn restore_snapshot(&mut self, target_circuit: Circuit, target_layout: SheetLayout) {
        let circuit_changed = self.circuit != target_circuit;
        let layout_changed = *self.layout_state.layout() != target_layout;

        self.circuit = target_circuit;
        let at_saved = self.undo_history.is_at_saved_state();

        let next_layout_dirty = if at_saved {
            false
        } else {
            self.layout_state.is_dirty() || layout_changed
        };
        self.layout_state
            .replace_layout(target_layout, next_layout_dirty);

        if at_saved {
            self.circuit_dirty = false;
        } else if circuit_changed {
            self.circuit_dirty = true;
        }

        let _ = self.projection.sync(&self.circuit);
        self.rebuild_scene();
    }

    /// Atomically persists any dirty files (`<board>.circuit.yaml` and/or `<board>.layout.yaml`)
    /// to disk under the sibling advisory lockfile and clears dirty flags.
    pub fn save_to_disk(&mut self) -> Result<SaveResult, CoreError> {
        let mut saved_files = Vec::new();

        if self.circuit_dirty {
            self.store.save_circuit(&self.circuit)?;
            self.circuit_dirty = false;
            let file_name = self.store.paths().circuit_yaml.file_name().map_or_else(
                || "circuit.yaml".to_owned(),
                |n| n.to_string_lossy().into_owned(),
            );
            saved_files.push(file_name);
        }

        if self.layout_state.is_dirty() {
            self.layout_state.save(&self.store)?;
            let file_name = self.store.paths().layout_yaml.file_name().map_or_else(
                || "layout.yaml".to_owned(),
                |n| n.to_string_lossy().into_owned(),
            );
            saved_files.push(file_name);
        }

        self.undo_history.mark_saved();

        let saved = !saved_files.is_empty();
        Ok(SaveResult {
            saved,
            already_saved: !saved,
            saved_files,
        })
    }
}
