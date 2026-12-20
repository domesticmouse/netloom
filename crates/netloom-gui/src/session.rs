//! Pure, UI-independent GUI document session (`DocumentSession`) and unified
//! `Cmd+Z` / `Cmd+Shift+Z` [`UndoHistory`] bridging live `AF_UNIX` IPC mutations,
//! `:memory:` SQLite read projection, orthogonal wire re-routing, and atomic persistence.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context as _, Result};
use netloom_core::engine::{execute_read_only, execute_with_symbols};
use netloom_core::error::{CoreError, ErrorCode};
use netloom_core::export::{ExportOptions, export_to_dir};
use netloom_core::ipc::canonicalize_circuit_path;
use netloom_core::model::{Circuit, SheetLayout};
use netloom_core::persistence::CircuitStore;
use netloom_core::projection::CircuitProjection;
use netloom_core::protocol::{
    ErrorPayload, ExecutionMode, ExportResult, IpcEnvelope, Request, Response, ResponseData,
    ResponseMeta, SaveResult, ViewportFocusResult, ViewportHighlightResult, ViewportStateResult,
    WireRequest,
};
use netloom_core::symbol::SymbolLibrary;

use crate::layout_state::LayoutState;
use crate::scene::SceneCache;
use crate::watcher::{
    CircuitFileHashes, DiskCheckOutcome, ExternalConflict, ExternalDiskSnapshot,
    inspect_disk_changes,
};

/// Outcome of reconciling an external disk-watcher check against a live [`DocumentSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalSyncAction {
    /// On-disk `BLAKE3` hashes match `last_synced_hashes` (self-write or metadata-only touch).
    Suppressed,
    /// Clean document was auto-reloaded from disk.
    Reloaded {
        /// Human-readable filenames of the sibling files that changed on disk.
        changed_files: Vec<String>,
    },
    /// Dirty document was preserved intact; a non-destructive conflict banner should be surfaced.
    ConflictDetected(ExternalConflict),
    /// Watched files could not be read or parsed cleanly (e.g., external editor mid-save).
    ReadError(String),
}

/// Default maximum number of undo steps retained by [`UndoHistory`].
pub const DEFAULT_MAX_UNDO_DEPTH: usize = 1000;

/// Snapshot captured before a single undoable document or layout mutation.
#[derive(Debug, Clone)]
struct UndoSnapshot {
    circuit: Rc<Circuit>,
    layout: SheetLayout,
    label: String,
    state_id: u64,
}

/// Unified document-level undo/redo history (`Cmd+Z` / `Cmd+Shift+Z`) covering both
/// live IPC / GUI Circuit mutations and interactive Sheet Layout edits.
#[derive(Debug, Clone)]
pub struct UndoHistory {
    undo_stack: VecDeque<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    max_depth: usize,
    current_state_id: u64,
    saved_state_id: u64,
    next_state_id: u64,
}

impl Default for UndoHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoHistory {
    /// Creates an empty undo/redo history anchored at the current clean state with
    /// [`DEFAULT_MAX_UNDO_DEPTH`].
    pub const fn new() -> Self {
        Self::with_max_depth(DEFAULT_MAX_UNDO_DEPTH)
    }

    /// Creates an empty undo/redo history with an explicit maximum undo depth.
    pub const fn with_max_depth(max_depth: usize) -> Self {
        Self {
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            max_depth,
            current_state_id: 0,
            saved_state_id: 0,
            next_state_id: 1,
        }
    }

    /// Returns the configured maximum number of undo steps retained by this history.
    pub const fn max_depth(&self) -> usize {
        self.max_depth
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
    pub const fn is_at_saved_state(&self) -> bool {
        self.current_state_id == self.saved_state_id
    }

    /// Records the current state as the clean on-disk save point.
    pub const fn mark_saved(&mut self) {
        self.saved_state_id = self.current_state_id;
    }

    /// Clears all undo and redo entries and anchors the current state as clean while preserving
    /// `max_depth`.
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.saved_state_id = self.current_state_id;
    }

    /// Pushes a pre-mutation snapshot as one atomic undoable step and clears the redo stack.
    pub fn push(
        &mut self,
        before_circuit: Rc<Circuit>,
        before_layout: SheetLayout,
        label: impl Into<String>,
    ) {
        let prev_state_id = self.current_state_id;
        self.current_state_id = self.next_state_id;
        self.next_state_id = self.next_state_id.wrapping_add(1);
        self.redo_stack.clear();
        if self.max_depth == 0 {
            return;
        }
        if self.undo_stack.len() == self.max_depth {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(UndoSnapshot {
            circuit: before_circuit,
            layout: before_layout,
            label: label.into(),
            state_id: prev_state_id,
        });
    }

    /// Pops the most recent undo step, pushing `(current_circuit, current_layout)` onto the redo stack.
    pub fn undo(
        &mut self,
        current_circuit: Rc<Circuit>,
        current_layout: SheetLayout,
    ) -> Option<(Rc<Circuit>, SheetLayout, String)> {
        let prev = self.undo_stack.pop_back()?;
        let label = prev.label.clone();
        let displaced_state_id = std::mem::replace(&mut self.current_state_id, prev.state_id);
        self.redo_stack.push(UndoSnapshot {
            circuit: current_circuit,
            layout: current_layout,
            label: label.clone(),
            state_id: displaced_state_id,
        });
        Some((prev.circuit, prev.layout, label))
    }

    /// Pops the most recently undone step, pushing `(current_circuit, current_layout)` onto the undo stack.
    pub fn redo(
        &mut self,
        current_circuit: Rc<Circuit>,
        current_layout: SheetLayout,
    ) -> Option<(Rc<Circuit>, SheetLayout, String)> {
        let next = self.redo_stack.pop()?;
        let label = next.label.clone();
        let displaced_state_id = std::mem::replace(&mut self.current_state_id, next.state_id);
        self.undo_stack.push_back(UndoSnapshot {
            circuit: current_circuit,
            layout: current_layout,
            label: label.clone(),
            state_id: displaced_state_id,
        });
        Some((next.circuit, next.layout, label))
    }
}

mod tracked_circuit {
    use std::rc::Rc;

    use netloom_core::model::Circuit;

    /// Encapsulates `Circuit` inside a private submodule so neither external callers nor
    /// `DocumentSession` methods can mutate `inner` without advancing `generation`.
    #[derive(Debug, Clone)]
    pub(super) struct TrackedCircuit {
        inner: Rc<Circuit>,
        generation: u64,
    }

    impl TrackedCircuit {
        pub(super) fn new(inner: Circuit) -> Self {
            Self {
                inner: Rc::new(inner),
                generation: 0,
            }
        }

        pub(super) fn as_ref(&self) -> &Circuit {
            &self.inner
        }

        pub(super) fn rc(&self) -> Rc<Circuit> {
            Rc::clone(&self.inner)
        }

        pub(super) const fn generation(&self) -> u64 {
            self.generation
        }

        pub(super) fn replace(&mut self, next: impl Into<Rc<Circuit>>) -> Rc<Circuit> {
            self.generation = self.generation.wrapping_add(1);
            std::mem::replace(&mut self.inner, next.into())
        }
    }
}

use tracked_circuit::TrackedCircuit;

/// Authoritative in-memory GUI document session uniting:
/// - `Circuit` (guarded by `TrackedCircuit`) + `SymbolLibrary` + lazy `:memory:` SQLite `CircuitProjection`
/// - `LayoutState` + incrementally re-routed `SceneCache` (canvas & corner minimap source)
/// - Unified `UndoHistory` (`Cmd+Z` / `Cmd+Shift+Z`)
/// - Dirty-state tracking and atomic persistence via `CircuitStore`
pub struct DocumentSession {
    /// Persistence store bound to `<board>.circuit.yaml`, `.symbols.kicad_sym`, `.layout.yaml`.
    pub store: CircuitStore,
    /// Canonicalized `<board>.circuit.yaml` path for single-instance IPC board matching.
    canonical_circuit_path: PathBuf,
    /// Authoritative in-memory layout-free Circuit wrapped with a monotonic generation counter.
    circuit: TrackedCircuit,
    /// Flattened KiCad 10 Symbol Definition lockfile.
    pub symbols: SymbolLibrary,
    /// Derived `:memory:` SQLite read projection validated at startup and synced lazily on `Query`.
    projection: CircuitProjection,
    /// `TrackedCircuit::generation` last successfully synced into `projection`.
    synced_generation: Option<u64>,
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
    /// `BLAKE3` content digests of the three sibling files last loaded from or written to disk.
    last_synced_hashes: CircuitFileHashes,
    /// Active non-destructive conflict when external disk edits arrive on a dirty document.
    external_conflict: Option<ExternalConflict>,
    /// Monotonic counter incremented every time the session reloads from external disk edits.
    external_reload_count: u64,
}

impl DocumentSession {
    /// Initializes a live `DocumentSession` from an already-loaded `CircuitStore`, `Circuit`,
    /// `SymbolLibrary`, and `LayoutState`.
    pub fn new(
        store: CircuitStore,
        circuit: Circuit,
        symbols: SymbolLibrary,
        layout_state: LayoutState,
    ) -> Result<Self> {
        let canonical_circuit_path = canonicalize_circuit_path(&store.paths().circuit_yaml)
            .context("failed to canonicalize circuit path")?;
        let projection = CircuitProjection::from_circuit(&circuit)
            .context("failed to initialize :memory: SQLite projection")?;
        let scene = Rc::new(SceneCache::build(
            &circuit,
            &symbols,
            layout_state.layout(),
            layout_state.version(),
        ));
        let last_synced_hashes =
            CircuitFileHashes::read_from_disk(store.paths()).unwrap_or_default();
        let tracked = TrackedCircuit::new(circuit);
        let initial_gen = tracked.generation();

        Ok(Self {
            store,
            canonical_circuit_path,
            circuit: tracked,
            symbols,
            projection,
            synced_generation: Some(initial_gen),
            layout_state,
            scene,
            undo_history: UndoHistory::new(),
            circuit_dirty: false,
            scene_refresh_count: 1,
            last_synced_hashes,
            external_conflict: None,
            external_reload_count: 0,
        })
    }

    /// Loads a three-file board from disk and constructs a live `DocumentSession`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let store = CircuitStore::try_new(path.as_ref())?;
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

    /// Returns a read-only reference to the authoritative in-memory `Circuit`.
    pub fn circuit(&self) -> &Circuit {
        self.circuit.as_ref()
    }

    /// Returns the strictly monotonic in-memory `Circuit` mutation epoch for this session.
    ///
    /// Unlike `circuit.revision` (the persisted optimistic-concurrency counter in `.circuit.yaml`,
    /// which can repeat across undo/redo or reload), `circuit_generation` advances on every
    /// committed `Circuit` mutation and never repeats for the lifetime of this `DocumentSession`.
    pub const fn circuit_generation(&self) -> u64 {
        self.circuit.generation()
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

    /// Last-synced `BLAKE3` digests for `<board>.circuit.yaml`, `.symbols.kicad_sym`, and `.layout.yaml`.
    pub const fn last_synced_hashes(&self) -> CircuitFileHashes {
        self.last_synced_hashes
    }

    /// Active non-destructive external-edit conflict, if any.
    pub const fn external_conflict(&self) -> Option<&ExternalConflict> {
        self.external_conflict.as_ref()
    }

    /// Number of times this session has reloaded from external disk changes.
    pub const fn external_reload_count(&self) -> u64 {
        self.external_reload_count
    }

    /// Synchronously inspects disk files against `last_synced_hashes` and applies clean
    /// auto-reload or dirty-state conflict detection.
    pub fn check_external_disk_changes(&mut self) -> ExternalSyncAction {
        let outcome = inspect_disk_changes(self.store.paths(), &self.last_synced_hashes);
        self.apply_disk_check(outcome)
    }

    /// Reconciles a background [`DiskCheckOutcome`] against the live in-memory session:
    /// - Matching `BLAKE3` hashes are suppressed (self-write / metadata touch).
    /// - Clean sessions auto-reload `Circuit`, `SymbolLibrary`, `SheetLayout`, A* wire routes,
    ///   minimap bounds, and `:memory:` SQLite projection.
    /// - Dirty sessions preserve in-memory state intact and record an [`ExternalConflict`].
    pub fn apply_disk_check(&mut self, outcome: DiskCheckOutcome) -> ExternalSyncAction {
        match outcome {
            DiskCheckOutcome::Unchanged => ExternalSyncAction::Suppressed,
            DiskCheckOutcome::ReadError(err) => ExternalSyncAction::ReadError(err),
            DiskCheckOutcome::ExternalChange(snapshot) => {
                // Re-check against current `last_synced_hashes` in case a save completed while
                // the background hash check was in flight.
                if !self.last_synced_hashes.is_changed(&snapshot.hashes) {
                    return ExternalSyncAction::Suppressed;
                }

                let changed_kinds = self.last_synced_hashes.diff(&snapshot.hashes);
                let changed_names: Vec<String> = changed_kinds
                    .iter()
                    .map(|kind| kind.file_name(self.store.paths()))
                    .collect();

                if self.is_dirty() {
                    let conflict =
                        ExternalConflict::new(changed_kinds, snapshot.hashes, self.store.paths());
                    self.external_conflict = Some(conflict.clone());
                    ExternalSyncAction::ConflictDetected(conflict)
                } else {
                    self.apply_reloaded_snapshot(*snapshot);
                    ExternalSyncAction::Reloaded {
                        changed_files: changed_names,
                    }
                }
            }
        }
    }

    /// Resolves an active external-edit conflict by discarding local unsaved edits and reloading
    /// the latest three-file state from disk.
    pub fn resolve_conflict_reload(&mut self) -> Result<()> {
        match inspect_disk_changes(self.store.paths(), &CircuitFileHashes::default()) {
            DiskCheckOutcome::ExternalChange(snapshot) => {
                self.apply_reloaded_snapshot(*snapshot);
                Ok(())
            }
            DiskCheckOutcome::ReadError(err) => anyhow::bail!("{err}"),
            DiskCheckOutcome::Unchanged => {
                self.external_conflict = None;
                Ok(())
            }
        }
    }

    /// Resolves an active external-edit conflict by keeping all unsaved in-memory edits intact
    /// and acknowledging the observed disk `BLAKE3` digests so the banner dismisses until a newer
    /// external edit arrives.
    pub fn resolve_conflict_keep_local(&mut self) -> bool {
        let Some(conflict) = self.external_conflict.take() else {
            return false;
        };
        self.last_synced_hashes = conflict.disk_hashes;
        true
    }

    fn apply_reloaded_snapshot(&mut self, snapshot: ExternalDiskSnapshot) {
        self.circuit.replace(snapshot.circuit);
        self.symbols = snapshot.symbols;
        self.layout_state = LayoutState::from_circuit(self.circuit.as_ref(), snapshot.layout);
        self.undo_history.clear();
        self.circuit_dirty = false;
        self.last_synced_hashes = snapshot.hashes;
        self.external_conflict = None;
        self.rebuild_scene_full();
        self.external_reload_count += 1;
    }

    /// Incrementally rebuilds `SceneCache`, re-routing affected orthogonal wires and updating
    /// world bounds for both the main schematic canvas and the corner minimap.
    pub fn rebuild_scene(&mut self) {
        self.scene = Rc::new(SceneCache::rebuild_incremental(
            &self.scene,
            self.circuit.as_ref(),
            &self.symbols,
            self.layout_state.layout(),
            self.layout_state.version(),
        ));
        self.scene_refresh_count += 1;
    }

    /// Full scene rebuild (used after `symbol_refresh` updates symbol body/pin geometry).
    pub fn rebuild_scene_full(&mut self) {
        self.scene = Rc::new(SceneCache::build(
            self.circuit.as_ref(),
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
                .push(self.circuit.rc(), before_layout, "layout move");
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
                .push(self.circuit.rc(), before_layout, "layout rotate");
            self.rebuild_scene();
            true
        } else {
            false
        }
    }

    /// Transactionally applies a non-geometric GUI-originated `Circuit` edit (such as an ERC
    /// waiver or Review Pin change) on a cloned working copy.
    ///
    /// On `Ok`, commits the working copy (advancing `circuit_generation`), pushes the displaced
    /// pre-edit `Circuit` and `SheetLayout` onto `UndoHistory`, and marks `circuit_dirty = true`.
    /// On `Err`, discards the working copy with zero state or generation changes.
    pub fn edit_circuit<T, E>(
        &mut self,
        label: impl Into<String>,
        edit: impl FnOnce(&mut Circuit) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let mut working = self.circuit.as_ref().clone();
        let before_layout = self.layout_state.snapshot();
        let value = edit(&mut working)?;
        let before_circuit = self.circuit.replace(working);
        self.undo_history.push(before_circuit, before_layout, label);
        self.circuit_dirty = true;
        Ok(value)
    }

    fn ensure_projection_synced(&mut self) -> Result<(), CoreError> {
        let current_gen = self.circuit.generation();
        if self.synced_generation == Some(current_gen) {
            return Ok(());
        }
        self.projection.sync(self.circuit.as_ref())?;
        self.synced_generation = Some(current_gen);
        Ok(())
    }

    /// Handles a raw `WireRequest` received over the `AF_UNIX` NDJSON IPC socket.
    pub fn handle_ipc_wire_request(&mut self, wire_request: WireRequest) -> Response {
        self.handle_ipc_envelope(wire_request.into_envelope())
    }

    /// Validates `envelope.circuit` against this session's canonical circuit path, returning
    /// `Some(Response)` if the target path fails canonicalization or targets a different circuit.
    pub fn validate_ipc_circuit(&self, envelope: &IpcEnvelope) -> Option<Response> {
        let target_board = envelope.circuit.as_ref()?;
        let meta = ResponseMeta {
            mode: ExecutionMode::Ipc,
            revision: self.circuit.as_ref().revision,
            dirty: self.is_dirty(),
        };
        let requested_canon = match canonicalize_circuit_path(target_board) {
            Ok(path) => path,
            Err(err) => return Some(Response::failure(meta, &err)),
        };
        if requested_canon != self.canonical_circuit_path {
            return Some(Response::failure_payload(
                meta,
                ErrorPayload {
                    code: ErrorCode::CircuitMismatch,
                    message: format!(
                        "GUI has '{}' open, which does not match requested board '{}'",
                        self.canonical_circuit_path.display(),
                        requested_canon.display()
                    ),
                    expected_revision: None,
                    actual_revision: None,
                },
            ));
        }
        None
    }

    /// Handles an `IpcEnvelope`, validating optional `board` target path matching before
    /// executing the inner `Request` against live in-memory state.
    pub fn handle_ipc_envelope(&mut self, envelope: IpcEnvelope) -> Response {
        if let Some(mismatch) = self.validate_ipc_circuit(&envelope) {
            return mismatch;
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
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    pub fn handle_ipc_request(&mut self, request: Request) -> Response {
        match request {
            request @ Request::Batch { save, .. } => {
                let mut resp = self.apply_live_circuit_mutation(request, "batch edit");
                if resp.ok && save {
                    match self.save_to_disk() {
                        Ok(_) => {
                            resp.meta.dirty = self.is_dirty();
                        }
                        Err(err) => {
                            let rev = self.circuit.as_ref().revision;
                            return Response::failure_payload(
                                ResponseMeta {
                                    mode: ExecutionMode::Ipc,
                                    revision: rev,
                                    dirty: self.is_dirty(),
                                },
                                ErrorPayload {
                                    code: err.code(),
                                    message: format!(
                                        "batch applied in memory (rev {rev}), but saving to disk failed: {err}"
                                    ),
                                    expected_revision: None,
                                    actual_revision: None,
                                },
                            );
                        }
                    }
                }
                resp
            }
            Request::ReviewPin { .. } => {
                self.apply_live_circuit_mutation(request, "review pin edit")
            }
            request @ (Request::Describe { .. } | Request::Check) => {
                let mut resp = execute_read_only(
                    self.circuit.as_ref(),
                    &mut self.symbols,
                    request,
                    ExecutionMode::Ipc,
                )
                .expect("execute_read_only handles Describe and Check");
                resp.meta.dirty = self.is_dirty();
                resp
            }
            Request::Query { sql } => {
                let meta = ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: self.circuit.as_ref().revision,
                    dirty: self.is_dirty(),
                };
                match self
                    .ensure_projection_synced()
                    .and_then(|()| self.projection.query(&sql))
                {
                    Ok(result) => Response::success(meta, ResponseData::Query(result)),
                    Err(err) => Response::failure(meta, &err),
                }
            }
            request @ Request::SymbolRefresh { .. } => {
                let mut resp = execute_read_only(
                    self.circuit.as_ref(),
                    &mut self.symbols,
                    request,
                    ExecutionMode::Ipc,
                )
                .expect("execute_read_only handles SymbolRefresh");
                if resp.ok {
                    if let Err(err) = self.store.save_symbol_library(&self.symbols) {
                        return Response::failure(
                            ResponseMeta {
                                mode: ExecutionMode::Ipc,
                                revision: self.circuit.as_ref().revision,
                                dirty: self.is_dirty(),
                            },
                            &err,
                        );
                    }
                    self.record_saved_symbols_hash();
                    self.rebuild_scene_full();
                }
                resp.meta.dirty = self.is_dirty();
                resp
            }
            Request::Save => match self.save_to_disk() {
                Ok(save_result) => Response::success(
                    ResponseMeta {
                        mode: ExecutionMode::Ipc,
                        revision: self.circuit.as_ref().revision,
                        dirty: self.is_dirty(),
                    },
                    ResponseData::Save(save_result),
                ),
                Err(err) => Response::failure(
                    ResponseMeta {
                        mode: ExecutionMode::Ipc,
                        revision: self.circuit.as_ref().revision,
                        dirty: self.is_dirty(),
                    },
                    &err,
                ),
            },
            Request::Export {
                net,
                sch,
                bom,
                out_dir,
            } => {
                let target_dir = out_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                let meta = ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: self.circuit.as_ref().revision,
                    dirty: self.is_dirty(),
                };
                match self.export_handoff(net, sch, bom, target_dir.as_deref()) {
                    Ok(export_result) => {
                        Response::success(meta, ResponseData::Export(export_result))
                    }
                    Err(err) => Response::failure(meta, &err),
                }
            }
            Request::ViewportState => Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: self.circuit.as_ref().revision,
                    dirty: self.is_dirty(),
                },
                ResponseData::ViewportState(Box::new(ViewportStateResult::gui_not_running())),
            ),
            Request::ViewportFocus { .. } => Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: self.circuit.as_ref().revision,
                    dirty: self.is_dirty(),
                },
                ResponseData::ViewportFocus(ViewportFocusResult::gui_not_running()),
            ),
            Request::ViewportHighlight { .. } => Response::success(
                ResponseMeta {
                    mode: ExecutionMode::Ipc,
                    revision: self.circuit.as_ref().revision,
                    dirty: self.is_dirty(),
                },
                ResponseData::ViewportHighlight(ViewportHighlightResult::gui_not_running()),
            ),
        }
    }

    fn apply_live_circuit_mutation(&mut self, request: Request, label: &str) -> Response {
        let mut working = self.circuit.as_ref().clone();
        let before_layout = self.layout_state.snapshot();

        let mut resp =
            execute_with_symbols(&mut working, &mut self.symbols, request, ExecutionMode::Ipc);

        if resp.ok {
            let before_circuit = self.circuit.replace(working);
            self.layout_state.sync_with_circuit(self.circuit.as_ref());
            self.undo_history.push(before_circuit, before_layout, label);
            self.circuit_dirty = true;
            self.rebuild_scene();
        }

        resp.meta.dirty = self.is_dirty();
        resp
    }

    /// Undoes the most recent Circuit or Sheet Layout edit in one step (`Cmd+Z`),
    /// incrementally re-routing wires and invalidating the lazy `:memory:` SQLite projection
    /// when `Circuit` changed.
    pub fn undo(&mut self) -> Option<String> {
        let current_circuit = self.circuit.rc();
        let current_layout = self.layout_state.snapshot();
        let (prev_circuit, prev_layout, label) =
            self.undo_history.undo(current_circuit, current_layout)?;
        self.restore_snapshot(prev_circuit, prev_layout);
        Some(label)
    }

    /// Redoes the most recently undone Circuit or Sheet Layout edit (`Cmd+Shift+Z`),
    /// incrementally re-routing wires and invalidating the lazy `:memory:` SQLite projection
    /// when `Circuit` changed.
    pub fn redo(&mut self) -> Option<String> {
        let current_circuit = self.circuit.rc();
        let current_layout = self.layout_state.snapshot();
        let (next_circuit, next_layout, label) =
            self.undo_history.redo(current_circuit, current_layout)?;
        self.restore_snapshot(next_circuit, next_layout);
        Some(label)
    }

    fn restore_snapshot(&mut self, target_circuit: Rc<Circuit>, target_layout: SheetLayout) {
        let circuit_changed = !std::ptr::eq(self.circuit.as_ref(), target_circuit.as_ref())
            && *self.circuit.as_ref() != *target_circuit;
        let layout_changed = *self.layout_state.layout() != target_layout;

        if circuit_changed {
            self.circuit.replace(target_circuit);
        }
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

        self.rebuild_scene();
    }

    /// Atomically persists any dirty files (`<board>.circuit.yaml` and/or `<board>.layout.yaml`)
    /// to disk under the sibling advisory lockfile and clears dirty flags.
    pub fn save_to_disk(&mut self) -> Result<SaveResult, CoreError> {
        let mut saved_files = Vec::new();

        if self.circuit_dirty {
            self.store.save_circuit(self.circuit.as_ref())?;
            self.circuit_dirty = false;
            self.record_saved_circuit_hash();
            let file_name = self.store.paths().circuit_yaml.file_name().map_or_else(
                || "circuit.yaml".to_owned(),
                |n| n.to_string_lossy().into_owned(),
            );
            saved_files.push(file_name);
        }

        if self.layout_state.is_dirty() {
            self.layout_state.save(&self.store)?;
            self.record_saved_layout_hash();
            let file_name = self.store.paths().layout_yaml.file_name().map_or_else(
                || "layout.yaml".to_owned(),
                |n| n.to_string_lossy().into_owned(),
            );
            saved_files.push(file_name);
        }

        self.undo_history.mark_saved();
        if !self.is_dirty() {
            self.external_conflict = None;
        }

        let saved = !saved_files.is_empty();
        Ok(SaveResult {
            saved,
            already_saved: !saved,
            saved_files,
        })
    }

    /// Exports KiCad 10 handoff artifacts directly from the live in-memory `Circuit`,
    /// `SymbolLibrary`, and `SheetLayout` (defaulting `out_dir` to the board's parent directory).
    pub fn export_handoff(
        &self,
        net: bool,
        sch: bool,
        bom: bool,
        out_dir: Option<&Path>,
    ) -> Result<ExportResult, CoreError> {
        let default_dir = self
            .store
            .paths()
            .circuit_yaml
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let target_dir = out_dir.unwrap_or(default_dir);
        export_to_dir(
            self.circuit.as_ref(),
            &self.symbols,
            Some(self.layout_state.layout()),
            &self.store.paths().circuit_name(),
            target_dir,
            ExportOptions { net, sch, bom },
        )
    }

    fn record_saved_circuit_hash(&mut self) {
        if let Ok(bytes) = std::fs::read(&self.store.paths().circuit_yaml) {
            self.last_synced_hashes.circuit = Some(CircuitFileHashes::hash_bytes(&bytes));
        }
    }

    fn record_saved_layout_hash(&mut self) {
        if let Ok(bytes) = std::fs::read(&self.store.paths().layout_yaml) {
            self.last_synced_hashes.layout = Some(CircuitFileHashes::hash_bytes(&bytes));
        }
    }

    fn record_saved_symbols_hash(&mut self) {
        if let Ok(bytes) = std::fs::read(&self.store.paths().symbols_kicad_sym) {
            self.last_synced_hashes.symbols = Some(CircuitFileHashes::hash_bytes(&bytes));
        }
    }
}

#[cfg(test)]
mod tests {
    use netloom_core::model::{
        AssemblyBucket, Block, Component, SheetLayout, Sourcing, Unit, UnitPlacement,
    };
    use tempfile::TempDir;

    use super::*;
    use crate::watcher::WatchedFileKind;

    fn sample_session() -> (TempDir, DocumentSession) {
        let dir = TempDir::new().unwrap();
        let store = CircuitStore::new(dir.path().join("sess_test"));

        let mut circuit = Circuit::new("sess_test");
        circuit.blocks.push(Block::new("B1", None, None));
        let mut u1 = Unit::new(1, None, Some("B1"), vec![]);
        u1.id = "unt_1".into();
        circuit.components.push(Component {
            id: "cmp_1".into(),
            refdes: "R1".into(),
            symbol_id: "Lib:R".into(),
            value: "10k".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![u1],
        });

        let mut layout = SheetLayout::default();
        layout.units.insert(
            "unt_1".into(),
            UnitPlacement {
                x: 12.7,
                y: 25.4,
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
    fn undo_history_tracks_lengths_mark_saved_and_push_above_saved_state() {
        let mut h = UndoHistory::new();
        assert_eq!(h.max_depth(), DEFAULT_MAX_UNDO_DEPTH);
        assert_eq!(h.undo_len(), 0);
        assert_eq!(h.redo_len(), 0);
        assert!(h.is_at_saved_state());

        let c = Rc::new(Circuit::new("h"));
        let l = SheetLayout::default();

        // Push 1, mark_saved at state 1
        h.push(Rc::clone(&c), l.clone(), "s1");
        assert_eq!(h.undo_len(), 1);
        assert!(!h.is_at_saved_state());
        h.mark_saved();
        assert!(h.is_at_saved_state());

        // Push 2 and 3 (stack grows past saved state 1; state 1 remains reachable)
        h.push(Rc::clone(&c), l.clone(), "s2");
        h.push(Rc::clone(&c), l.clone(), "s3");
        assert_eq!(h.undo_len(), 3);
        assert_eq!(h.redo_len(), 0);

        // Undo twice back to state 1 -> back at saved state; redo_len == 2
        assert!(h.undo(Rc::clone(&c), l.clone()).is_some());
        assert!(!h.is_at_saved_state());
        assert!(h.undo(Rc::clone(&c), l.clone()).is_some());
        assert_eq!(h.undo_len(), 1);
        assert_eq!(h.redo_len(), 2);
        assert!(h.is_at_saved_state());
    }

    #[test]
    fn session_drag_circuit_edit_restore_snapshot_save_and_symbols_hash() {
        let (_dir, mut session) = sample_session();
        assert!(!session.is_circuit_dirty());

        // commit_layout_drag with unchanged snapshot pushes nothing
        let snap = session.layout_state.snapshot();
        session.commit_layout_drag(snap);
        assert_eq!(session.undo_history.undo_len(), 0);

        // commit_layout_drag with changed layout pushes 1 step
        let before_drag = session.layout_state.snapshot();
        assert!(
            session
                .layout_state
                .set_unit_positions_snapped([("unt_1", 25.4, 25.4)])
        );
        session.commit_layout_drag(before_drag);
        assert_eq!(session.undo_history.undo_len(), 1);

        // edit_circuit marks circuit dirty, bumps generation, and pushes undo step
        let gen_before_edit = session.circuit_generation();
        session
            .edit_circuit("rename", |c| -> Result<(), ()> {
                c.name = "edited".into();
                Ok(())
            })
            .unwrap();
        assert_eq!(session.circuit_generation(), gen_before_edit + 1);
        assert!(session.is_circuit_dirty());
        assert_eq!(session.undo_history.undo_len(), 2);

        // Push a layout-only edit (rotate) then save_to_disk at depth 3
        let gen_before_rotate = session.circuit_generation();
        assert!(session.rotate_units(&["unt_1".into()]));
        assert_eq!(session.circuit_generation(), gen_before_rotate);
        assert_eq!(session.undo_history.undo_len(), 3);
        session.external_conflict = Some(ExternalConflict::new(
            vec![WatchedFileKind::Circuit],
            CircuitFileHashes::default(),
            session.store.paths(),
        ));
        session.save_to_disk().unwrap();
        assert!(!session.is_dirty());
        assert!(!session.is_circuit_dirty());
        assert!(session.external_conflict().is_none());

        // Undo 1 (depth 3 -> 2): layout changed, circuit unchanged -> generation unchanged
        assert!(session.undo().is_some());
        assert_eq!(session.circuit_generation(), gen_before_rotate);
        assert!(!session.is_circuit_dirty());
        assert!(session.layout_state.is_dirty());

        // Undo 2 (depth 2 -> 1): circuit changed, layout unchanged -> generation advances
        assert!(session.undo().is_some());
        assert_eq!(session.circuit_generation(), gen_before_rotate + 1);
        assert!(session.is_circuit_dirty());
        assert!(session.layout_state.is_dirty());

        // record_saved_symbols_hash updates last_synced_hashes.symbols from disk
        let new_sym = b"(kicad_symbol_lib (version 20241209) (generator netloom-updated))\n";
        std::fs::write(&session.store.paths().symbols_kicad_sym, new_sym).unwrap();
        session.record_saved_symbols_hash();
        assert_eq!(
            session.last_synced_hashes().symbols,
            Some(CircuitFileHashes::hash_bytes(new_sym))
        );
    }

    #[test]
    fn batch_save_persists_skips_on_error_and_reports_partial_failure() {
        use netloom_core::protocol::BatchOp;

        let (_dir, mut session) = sample_session();
        let initial_rev = session.circuit().revision;

        // 1. Batch with save: true succeeds and clears dirty flag on disk.
        let ok_resp = session.handle_ipc_request(Request::Batch {
            expected_revision: Some(initial_rev),
            ops: vec![BatchOp::AddBlock {
                name: "SavedBlock".to_owned(),
                parent_block: None,
                description: None,
            }],
            save: true,
        });
        assert!(ok_resp.ok, "batch --save should succeed: {ok_resp:?}");
        assert!(!ok_resp.meta.dirty);
        assert!(!session.is_dirty());
        let reloaded = session.store.load_circuit().unwrap();
        assert!(reloaded.blocks.iter().any(|b| b.name == "SavedBlock"));

        // 2. Batch with save: true failing validation does not save pre-existing dirty edits.
        let before_drag = session.layout_state.snapshot();
        assert!(
            session
                .layout_state
                .set_unit_positions_snapped([("unt_1", 50.8, 50.8)])
        );
        session.commit_layout_drag(before_drag);
        assert!(session.is_dirty());
        let err_resp = session.handle_ipc_request(Request::Batch {
            expected_revision: Some(999),
            ops: vec![],
            save: true,
        });
        assert!(!err_resp.ok);
        assert!(
            session.is_dirty(),
            "failed batch must not call save_to_disk"
        );

        // 3. Batch succeeds in memory while save_to_disk fails -> keeps commit & reports partial failure.
        let circuit_path = session.store.paths().circuit_yaml.clone();
        std::fs::remove_file(&circuit_path).unwrap();
        std::fs::create_dir(&circuit_path).unwrap();
        let rev_before_partial = session.circuit().revision;
        let partial_resp = session.handle_ipc_request(Request::Batch {
            expected_revision: Some(rev_before_partial),
            ops: vec![BatchOp::AddBlock {
                name: "PartialBlock".to_owned(),
                parent_block: None,
                description: None,
            }],
            save: true,
        });
        assert!(!partial_resp.ok);
        assert_eq!(partial_resp.meta.revision, rev_before_partial + 1);
        assert!(partial_resp.meta.dirty);
        assert!(
            session
                .circuit()
                .blocks
                .iter()
                .any(|b| b.name == "PartialBlock")
        );
        let err_msg = &partial_resp.error.as_ref().unwrap().message;
        assert!(
            err_msg.contains("batch applied in memory")
                && err_msg.contains("saving to disk failed"),
            "unexpected partial failure message: {err_msg}"
        );
    }

    #[test]
    fn generation_ignores_reads_and_failed_edits_and_query_never_serves_stale_rows() {
        use netloom_core::model::Block;
        use netloom_core::protocol::BatchOp;

        let (_dir, mut session) = sample_session();
        let g0 = session.circuit_generation();

        // Read-only IPC requests do not bump generation.
        assert!(
            session
                .handle_ipc_request(Request::Describe { search: None })
                .ok
        );
        assert!(session.handle_ipc_request(Request::Check).ok);
        assert!(
            session
                .handle_ipc_request(Request::Query {
                    sql: "SELECT name FROM blocks".into(),
                })
                .ok
        );
        let _ = session.handle_ipc_request(Request::SymbolRefresh {
            kicad_lib_dirs: vec![],
            local_sym_files: vec![],
            custom_symbols: vec![],
            requested_symbols: vec![],
            skip_malformed: false,
        });
        assert_eq!(session.circuit_generation(), g0);

        // Failed edit_circuit and failed Batch do not bump generation.
        let err: Result<(), &str> = session.edit_circuit("failing", |c| {
            c.name = "discarded".into();
            Err("nope")
        });
        assert!(err.is_err());
        assert_ne!(session.circuit().name, "discarded");
        assert_eq!(session.circuit_generation(), g0);

        let failed_batch = session.handle_ipc_request(Request::Batch {
            expected_revision: Some(999),
            ops: vec![],
            save: false,
        });
        assert!(!failed_batch.ok);
        assert_eq!(session.circuit_generation(), g0);

        // Committed Batch bumps generation and Query lazily syncs fresh rows.
        let ok_batch = session.handle_ipc_request(Request::Batch {
            expected_revision: Some(session.circuit().revision),
            ops: vec![BatchOp::AddBlock {
                name: "B_NEW".into(),
                parent_block: None,
                description: None,
            }],
            save: false,
        });
        assert!(ok_batch.ok);
        let g1 = session.circuit_generation();
        assert_eq!(g1, g0 + 1);
        let q_fresh = session.handle_ipc_request(Request::Query {
            sql: "SELECT name FROM blocks WHERE name = 'B_NEW'".into(),
        });
        assert!(q_fresh.ok);

        // Injecting a SQLite UNIQUE constraint violation causes Query to fail loudly
        // instead of serving stale pre-mutation rows, while undo restores working Query.
        session
            .edit_circuit("dup block", |c| -> Result<(), ()> {
                c.blocks.push(Block::new("B_NEW", None, None));
                Ok(())
            })
            .unwrap();
        let g2 = session.circuit_generation();
        assert_eq!(g2, g1 + 1);

        let q_fail = session.handle_ipc_request(Request::Query {
            sql: "SELECT name FROM blocks".into(),
        });
        assert!(
            !q_fail.ok,
            "Query must fail loudly on SQLite sync error instead of serving stale rows"
        );

        // Undoing the invalid edit advances generation and restores working Query.
        assert!(session.undo().is_some());
        assert_eq!(session.circuit_generation(), g2 + 1);
        let q_recovered = session.handle_ipc_request(Request::Query {
            sql: "SELECT name FROM blocks WHERE name = 'B_NEW'".into(),
        });
        assert!(q_recovered.ok);
    }

    #[test]
    fn undo_history_evicts_oldest_on_overflow_and_preserves_exact_capacity() {
        let mut h = UndoHistory::with_max_depth(2);
        assert_eq!(h.max_depth(), 2);
        let l = SheetLayout::default();

        // Push exactly max_depth (2) items: initial saved state (c0) remains reachable.
        h.push(Rc::new(Circuit::new("c0")), l.clone(), "step1");
        h.push(Rc::new(Circuit::new("c1")), l.clone(), "step2");
        assert_eq!(h.undo_len(), 2);

        let (p2, _, lbl2) = h.undo(Rc::new(Circuit::new("c2")), l.clone()).unwrap();
        assert_eq!(p2.name, "c1");
        assert_eq!(lbl2, "step2");
        assert!(!h.is_at_saved_state());

        let (p1, _, lbl1) = h.undo(p2, l.clone()).unwrap();
        assert_eq!(p1.name, "c0");
        assert_eq!(lbl1, "step1");
        assert!(h.is_at_saved_state());

        // Redo back to c2, then push a 3rd item (overflowing max_depth = 2 and evicting c0).
        let (r1, _, _) = h.redo(p1, l.clone()).unwrap();
        let (r2, _, _) = h.redo(r1, l.clone()).unwrap();
        h.push(r2, l.clone(), "step3");
        assert_eq!(h.undo_len(), 2);

        // Undoing twice pops step3 (c2) then step2 (c1); c0 was evicted so clean state is unreachable.
        let (u1, _, ul1) = h.undo(Rc::new(Circuit::new("c3")), l.clone()).unwrap();
        assert_eq!(u1.name, "c2");
        assert_eq!(ul1, "step3");
        assert!(!h.is_at_saved_state());

        let (u2, _, ul2) = h.undo(u1, l.clone()).unwrap();
        assert_eq!(u2.name, "c1");
        assert_eq!(ul2, "step2");
        assert!(!h.is_at_saved_state());
        assert!(h.undo(u2, l).is_none());
    }

    #[test]
    fn undo_history_retains_later_saved_state_across_partial_eviction() {
        let mut h = UndoHistory::with_max_depth(2);
        let c = Rc::new(Circuit::new("c"));
        let l = SheetLayout::default();

        // Push once -> state 1; mark saved at state 1.
        h.push(Rc::clone(&c), l.clone(), "s1");
        h.mark_saved();
        assert!(h.is_at_saved_state());

        // Push twice more -> evicts state 0, leaves undo_stack = [state 1, state 2], current = state 3.
        h.push(Rc::clone(&c), l.clone(), "s2");
        h.push(Rc::clone(&c), l.clone(), "s3");
        assert_eq!(h.undo_len(), 2);

        // 1 undo -> state 2 (not saved); 2nd undo -> state 1 (saved).
        assert!(h.undo(Rc::clone(&c), l.clone()).is_some());
        assert!(!h.is_at_saved_state());
        assert!(h.undo(Rc::clone(&c), l.clone()).is_some());
        assert!(h.is_at_saved_state());

        // Push 3 times from state 1 -> evicts state 1; draining undo_stack never returns to saved state.
        h.push(Rc::clone(&c), l.clone(), "b1");
        h.push(Rc::clone(&c), l.clone(), "b2");
        h.push(Rc::clone(&c), l.clone(), "b3");
        assert_eq!(h.undo_len(), 2);
        assert!(h.undo(Rc::clone(&c), l.clone()).is_some());
        assert!(!h.is_at_saved_state());
        assert!(h.undo(Rc::clone(&c), l.clone()).is_some());
        assert!(!h.is_at_saved_state());
        assert!(h.undo(c, l).is_none());
    }

    #[test]
    fn undo_history_zero_max_depth_disables_storage_and_marks_dirty() {
        let mut h = UndoHistory::with_max_depth(0);
        assert_eq!(h.max_depth(), 0);
        assert!(h.is_at_saved_state());

        let c = Rc::new(Circuit::new("zero"));
        let l = SheetLayout::default();
        h.push(Rc::clone(&c), l.clone(), "edit");
        assert_eq!(h.undo_len(), 0);
        assert_eq!(h.redo_len(), 0);
        assert!(!h.is_at_saved_state());
        assert!(h.undo(c, l).is_none());
    }

    #[test]
    fn undo_history_clear_preserves_max_depth_and_marks_clean() {
        let (_dir, mut session) = sample_session();
        session.undo_history = UndoHistory::with_max_depth(5);
        assert_eq!(session.undo_history.max_depth(), 5);

        let before = session.layout_state.snapshot();
        assert!(
            session
                .layout_state
                .set_unit_positions_snapped([("unt_1", 25.4, 25.4)])
        );
        session.commit_layout_drag(before);
        assert_eq!(session.undo_history.undo_len(), 1);
        assert!(!session.undo_history.is_at_saved_state());

        session.undo_history.clear();
        assert_eq!(session.undo_history.undo_len(), 0);
        assert_eq!(session.undo_history.redo_len(), 0);
        assert!(session.undo_history.is_at_saved_state());
        assert_eq!(session.undo_history.max_depth(), 5);

        // External disk reload preserves configured max_depth via undo_history.clear().
        session.layout_state.set_dirty(false);
        let mut reloaded_circuit = session.circuit().clone();
        reloaded_circuit.name = "reloaded".into();
        session.store.save_circuit(&reloaded_circuit).unwrap();
        let action = session.check_external_disk_changes();
        assert!(matches!(action, ExternalSyncAction::Reloaded { .. }));
        assert_eq!(session.undo_history.max_depth(), 5);
        assert!(session.undo_history.is_at_saved_state());
    }

    #[test]
    fn layout_drag_and_rotate_share_circuit_rc_without_cloning() {
        let (_dir, mut session) = sample_session();
        let initial_ptr: *const Circuit = session.circuit();
        let gen0 = session.circuit_generation();

        // Layout drag pushes an undo snapshot sharing the same Rc<Circuit>.
        let before_drag = session.layout_state.snapshot();
        assert!(
            session
                .layout_state
                .set_unit_positions_snapped([("unt_1", 25.4, 25.4)])
        );
        session.commit_layout_drag(before_drag);

        // Layout rotate also shares the same Rc<Circuit>.
        assert!(session.rotate_units(&["unt_1".into()]));
        assert_eq!(session.circuit_generation(), gen0);
        assert!(std::ptr::eq(session.circuit(), initial_ptr));

        // Undo & redo of layout-only steps keep the same Circuit pointer and generation.
        assert_eq!(session.undo().as_deref(), Some("layout rotate"));
        assert_eq!(session.circuit_generation(), gen0);
        assert!(std::ptr::eq(session.circuit(), initial_ptr));

        assert_eq!(session.undo().as_deref(), Some("layout move"));
        assert_eq!(session.circuit_generation(), gen0);
        assert!(std::ptr::eq(session.circuit(), initial_ptr));
        assert!(!session.is_dirty());

        assert_eq!(session.redo().as_deref(), Some("layout move"));
        assert_eq!(session.circuit_generation(), gen0);
        assert!(std::ptr::eq(session.circuit(), initial_ptr));

        // Distinct Rc allocation with structurally equal Circuit still skips generation bump.
        let cloned_rc = Rc::new(session.circuit().clone());
        let before_layout = session.layout_state.snapshot();
        session
            .undo_history
            .push(cloned_rc, before_layout, "noop circuit clone");
        assert_eq!(session.undo().as_deref(), Some("noop circuit clone"));
        assert_eq!(session.circuit_generation(), gen0);
    }

    #[test]
    fn validate_ipc_circuit_surfaces_validation_and_io_errors_instead_of_mismatch() {
        let (dir, session) = sample_session();

        let bad_env = IpcEnvelope {
            circuit: Some(dir.path().join("missing_sub").join("..").join("demo")),
            request: Request::Describe { search: None },
        };
        let resp = session
            .validate_ipc_circuit(&bad_env)
            .expect("expected validation error response");
        assert!(!resp.ok);
        assert_eq!(
            resp.error.as_ref().map(|e| e.code),
            Some(ErrorCode::Validation)
        );

        let file_as_dir = dir.path().join("not_a_dir");
        std::fs::write(&file_as_dir, "x").expect("write regular file");
        let io_env = IpcEnvelope {
            circuit: Some(file_as_dir.join("sub").join("demo")),
            request: Request::Describe { search: None },
        };
        let io_resp = session
            .validate_ipc_circuit(&io_env)
            .expect("expected io error response");
        assert!(!io_resp.ok);
        assert_eq!(io_resp.error.as_ref().map(|e| e.code), Some(ErrorCode::Io));
    }
}
