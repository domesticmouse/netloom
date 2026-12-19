# `netloom-gui` State-Consistency & Error-Handling Invariants

*   **Author:** Brett Morgan (`domesticmouse`)
*   **Status:** Proposed
*   **Date:** 2026-12-19

--------------------------------------------------------------------------------

## Overview

`netloom-gui` maintains an authoritative in-memory `Circuit` alongside several derived views: an in-memory SQLite read projection (`CircuitProjection`), a rendered geometry/wire-routing cache (`SceneCache`), interactive canvas selection (`SelectionState`), hover and drag state, cached ERC diagnostics, and slide-over drawer drafts. Today, each mutation path (undo/redo, external disk reload, GUI drawer edit, or live `AF_UNIX` IPC mutation) manually resynchronizes those derived views. When a handler omits a step or discards a sync error, the GUI HUD, canvas selection, and MCP IPC responses drift out of sync with the in-memory `Circuit`.

This design replaces manual call-site synchronization with structural invariants in `netloom-gui` and one read-only dispatch helper in `netloom-core`. Every committed `Circuit` mutation advances a compiler-enforced generation counter, derived UI and SQLite views reconcile against that generation automatically, single-component selection is derived rather than duplicated, and startup constructs `DocumentSession` before launching GPUI so load failures exit with `ExitCode::FAILURE` and a `stderr` diagnostic instead of panicking.

## The Problem

[Issue #61](https://github.com/domesticmouse/netloom/issues/61) identified four bugs in `netloom-gui`, and codebase inspection revealed closely related gaps sharing the same root causes:

1. **Stale UI state after `Circuit` mutations (`Cmd+Z`, `Cmd+Shift+Z`, reload, or IPC):** `handle_undo` and `handle_redo` refresh ERC diagnostics but omit `SelectionState::prune_for_circuit`, leaving deleted Units, electrical Pins, and Nets selected in the HUD and reported by `viewport_state`. Even where `prune_for_circuit` is called, it does not verify that a selected pin's `pin_number` still exists or refresh cached `PinRef` metadata (`refdes`, `pin_name`, `net_name`), nor does a circuit change cancel an in-progress `DragMode::MoveUnits` drag, clear stale hover targets, or prune dangling Review Pin drafts (`reply_draft`, `active_review_pin_id`, where Review Pins are review/comment annotations anchored to circuit entities rather than electrical pins).
2. **Stale and arbitrary `selected_component` during multi-component selection:** `SelectionState` stores `selected_units` and `selected_component` as independent `pub` fields (with a direct field write in `SchematicView::on_mouse_down`). When units from multiple components are selected and the user additive-deselects the unit belonging to `selected_component`, `selected_component` continues pointing to the deselected component in the HUD, Review Pin defaults, and MCP `viewport_state`.
3. **Swallowed `:memory:` SQLite projection sync errors and partial in-memory mutations on failed batches:** Three mutation paths (`apply_reloaded_snapshot`, `record_circuit_edit`, `restore_snapshot`) discard sync failures with `let _ = self.projection.sync(&self.circuit);`, leaving `Request::Query` IPC calls serving stale SQLite rows. In addition, `execute_with_projection` mutates `circuit` in memory before calling `projection.sync`, so a sync failure on `Batch` or `ReviewPin` returns `resp.ok == false` and causes `DocumentSession` to skip layout sync, undo history, dirty tracking, and `SceneCache` rebuild even though `circuit` was already mutated.
4. **Reachable startup `.expect(...)` and duplicated board loading:** `main()` loads the three-file board workspace (`<board>.circuit.yaml`, `<board>.symbols.kicad_sym`, and optional `<board>.layout.yaml`) via `LoadedCircuit::open`, then launches GPUI where `SchematicView::new` calls `DocumentSession::new(...).expect(...)` inside a non-fallible callback. `LoadedCircuit::open` and `DocumentSession::open` duplicate the three-file load, and `DocumentSession::open` calls `CircuitStore::new` instead of `CircuitStore::try_new`, skipping invalid-path validation (`.` / `..` / directories) and risking sibling lockfile creation on invalid paths.

## Goals

*   Enforce at compile time (via a private `mod tracked_circuit` submodule inside `session.rs`) that no code inside or outside `DocumentSession` can mutate `Circuit` without advancing a monotonic in-memory generation counter (`TrackedCircuit::generation`), while ensuring read-only requests, failed mutations, and layout-only undo/redo never advance it.
*   Guarantee that `Request::Query` never serves stale SQLite rows: validate the initial SQLite projection once at startup, sync lazily on `Query` via `self.projection.sync(...)`, and return a typed `CoreError` on failure.
*   Eliminate partial in-memory mutations on failed `Batch` / `ReviewPin` IPC requests where an SQLite error leaves `DocumentSession`'s `Circuit` mutated without updating layout, undo history, dirty state, or `SceneCache`.
*   Guarantee via `SchematicView::sync_for_circuit_generation()` that any committed `Circuit` change (undo, redo, reload, drawer edit, or IPC mutation) prunes selection (including `PinRef` validation and metadata refresh), clears hover state, cancels active `MoveUnits` drags, refreshes ERC, and prunes dangling drawer drafts before painting or answering `viewport_state`.
*   Derive `selected_component` from `selected_units` (`Some(c)` if and only if all selected units belong to a single component; `None` when units from 2+ components are selected), and display a compact read-only multi-component summary in the HUD when 2+ components are selected.
*   Remove `LoadedCircuit`, construct `DocumentSession::open` (using `CircuitStore::try_new`) in `main.rs` before `app.run(...)`, remove the `.expect(...)` in `SchematicView::new`, and migrate the integration test suites to `DocumentSession::open`.

## Non-Goals

*   Adding interactive actions (such as click-to-narrow, scroll containers, or bulk edit controls) to the multi-component HUD summary; it remains read-only with a fixed row cap.
*   Changing the MCP/IPC wire protocol schema (`ViewportStateResult` retains `selected_component: Option<...>` and `selected_units: Vec<...>`).
*   Persisting `circuit_generation` to disk or replacing `circuit.revision` optimistic-concurrency checks in `.circuit.yaml`.
*   Redesigning `netloom-core`'s SQLite schema or `CircuitProjection::sync` internals beyond exposing a read-only dispatch helper in `engine.rs`.

## Open Questions

None. (Verified against `gpui-0.3.0` and `gpui-kit-1.0.0`: neither `gpui::Application::run` (`F: 'static + FnOnce(&mut App)`) nor `gpui_kit::open_window` (`impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static`) requires `+ Send`, so `DocumentSession` keeps `pub scene: Rc<SceneCache>` with no `Rc` to `Arc` migration.)

## Critical User Journeys (CUJs)

### CUJ 1: Undo/Redo and Live IPC Selection Consistency

*   **Given:** A user has `netloom-gui` open with a component, electrical pin, or net selected (or hovered, or mid-drag, or with a Review Pin reply draft open).
*   **When:** The user presses `Cmd+Z` / `Cmd+Shift+Z`, an external disk reload occurs, or an MCP agent mutates the circuit over IPC (deleting, renaming, or rewiring the selected item).
*   **Then:** Deleted Units, Pins, Nets, and Blocks disappear from `SelectionState`, HUD, and `viewport_state`; surviving `PinRef` display fields (`refdes`, `pin_name`, `net_name`) reflect the updated circuit; hover targets, in-progress `MoveUnits` drags, and dangling drawer drafts are cleared; and ERC diagnostics refresh before the next paint or IPC `viewport_state` response.

### CUJ 2: Multi-Component Additive Selection & Deselection

*   **Given:** A user selects a unit of `U1`, then Shift-clicks a unit of `R1` (or marquee-selects both `U1` and `R1`).
*   **When:** Both `U1` and `R1` are selected, and then the user Shift-clicks `R1` to deselect it.
*   **Then:** While both are selected, `selected_component()` is `None`, `viewport_state` reports `selected_component: None` with both units in `selected_units`, and the HUD displays a compact read-only list of the selected components (`R1`, `U1`). After Shift-deselecting `R1`, only `U1` remains selected, `selected_component()` resolves to `Some(U1)`, and the HUD switches back to `U1`'s full Part Details view.

### CUJ 3: Fail-Loud SQLite Projection Sync on `Query` IPC

*   **Given:** A live `DocumentSession` where a `Circuit` mutation (undo, redo, reload, drawer edit, or IPC batch) occurred after startup.
*   **When:** An MCP agent sends `Request::Query` over `AF_UNIX` IPC.
*   **Then:** `DocumentSession` detects `synced_generation != Some(circuit_generation)` and runs `self.projection.sync(self.circuit())`. On `Ok(())`, `Query` returns fresh rows matching the current `Circuit`; on `Err(err)`, `Query` returns a typed `CoreError` response and never serves stale pre-mutation rows, while editing, undo/redo, and saving remain functional.

### CUJ 4: Clean Startup Error Handling Without Panic

*   **Given:** A user launches `netloom-gui` against a missing path, an invalid path (`.` or `..`), malformed YAML, or a circuit that fails `:memory:` SQLite projection initialization (e.g., duplicate `refdes`).
*   **When:** `main()` calls `DocumentSession::open` before starting GPUI.
*   **Then:** `netloom-gui` prints an error diagnostic to `stderr` (with the shell-quoted `netloom init` hint only for `NotFound`) and exits with `ExitCode::FAILURE`, never opening a window or panicking inside `SchematicView::new`.

## Technical Plan (Architecture)

The architecture consolidates derived-state invalidation around a compiler-enforced monotonic counter (`TrackedCircuit::generation`), derives single-component selection instead of caching it independently, and collapses board startup onto `DocumentSession`.

```text
  GUI Drawer Edit ──▶ DocumentSession::edit_circuit(label, |working| ...)
  IPC Batch/Pin   ──▶ execute_with_symbols(&mut working, &mut symbols, ...)
  Undo / Redo     ──▶ restore_snapshot(target_circuit, target_layout) [if circuit_changed]
  Disk Reload     ──▶ apply_reloaded_snapshot(snapshot)
                              │
                              ▼ (only on Ok / committed Circuit change)
                   TrackedCircuit::replace(next_circuit) -> prev_circuit
                       ├── inner = next_circuit
                       └── generation += 1   (monotonic u64)
                              │
             ┌────────────────┴────────────────┐
             ▼                                 ▼
  IPC Request::Query                 SchematicView::sync_for_circuit_generation()
  (in DocumentSession)               (called at render() and handle_ipc_wire_request()
                                      boundaries)
  if synced_generation != Some(gen):   if last_observed_generation != gen:
    1. projection.sync(&circuit)         1. selection.prune_for_circuit(&circuit)
    2. on Ok: synced_generation =           (validates pin_number & refreshes PinRef)
       Some(gen); run query              2. reset hovered_{unit,pin,net} = None
    3. on Err: return CoreError          3. cancel DragMode::MoveUnits (drag_mode = None)
       (never serve stale rows)          4. drawers.refresh_erc(&circuit)
                                         5. drawers.prune_for_circuit(&circuit)
                                         6. last_observed_generation = gen
```

### 1. Compile-Time Mutation Tracking (`mod tracked_circuit`)

*   Inside `crates/netloom-gui/src/session.rs`, define a private child module `mod tracked_circuit` containing `pub(super) struct TrackedCircuit { inner: Circuit, generation: u64 }` (initialized at `generation = 0`). Because Rust privacy is module-scoped, placing `TrackedCircuit` in its own submodule prevents both external callers and `DocumentSession` methods inside `session.rs` from mutating `inner` directly.
    *   Read access: `TrackedCircuit::as_ref(&self) -> &Circuit` and `const fn generation(&self) -> u64`, exposed on `DocumentSession` as `pub fn circuit(&self) -> &Circuit` and `pub const fn circuit_generation(&self) -> u64`.
    *   Write access: `pub(super) fn replace(&mut self, next: Circuit) -> Circuit` swaps `inner` via `std::mem::replace`, increments `generation`, and returns the displaced `Circuit` so callers can push `before_circuit` onto `UndoHistory` with a single `Circuit::clone()` per committed edit.
*   Replace the two-step external mutation pattern (`before = session.circuit.clone(); mutate(&mut session.circuit); session.record_circuit_edit(before, label);`) with a single transactional method:
    *   `DocumentSession::edit_circuit<T, E>(&mut self, label: impl Into<String>, edit: impl FnOnce(&mut Circuit) -> Result<T, E>) -> Result<T, E>`
    *   Scope: `edit_circuit` is for non-geometric `Circuit` edits (ERC waivers and Review Pin mutations from GUI drawers) that do not alter `layout_state` or `SceneCache`; geometric `Batch` edits continue flowing through `apply_live_circuit_mutation` which syncs `layout_state` and calls `rebuild_scene()`.
    *   Clones `self.circuit.as_ref()` into `working`, captures `before_layout`, and invokes `edit(&mut working)`.
    *   Only on `Ok(value)`: calls `let before_circuit = self.circuit.replace(working);`, pushes `(before_circuit, before_layout, label)` onto `UndoHistory`, and sets `self.circuit_dirty = true`.
    *   On `Err(err)`: discards `working`, leaving `circuit`, `generation`, `UndoHistory`, and `circuit_dirty` untouched.
*   Remove `pub fn record_circuit_edit`.
*   In `restore_snapshot` (`undo` / `redo`), guard `self.circuit.replace(target_circuit)` behind `if circuit_changed` so layout-only undo/redo (`layout move`, `layout rotate`) does not advance `circuit_generation`.
*   Document in docstrings that `circuit.revision` is the persisted optimistic-concurrency counter in `.circuit.yaml` (which can repeat across undo/redo or reload), whereas `circuit_generation` is a monotonic in-memory epoch for a single `DocumentSession` instance.

### 2. Read-Only IPC Dispatch & Lazy SQLite Projection Sync

*   **Read-only `netloom-core` helper:** Expose `pub fn execute_read_only(circuit: &Circuit, symbols: &mut SymbolLibrary, request: Request, mode: ExecutionMode) -> Option<Response>` in `crates/netloom-core/src/engine.rs` (handling `Request::Describe`, `Request::Check`, and `Request::SymbolRefresh`, returning `None` for mutating or query requests, with `execute_with_symbols` delegating to it). This keeps `SymbolRefreshOptions` / `refresh_lockfile(&self.symbols, circuit, &options)` / `ResponseMeta` marshaling in `netloom-core` while letting `DocumentSession::handle_ipc_request` serve read-only-circuit IPC requests using `&Circuit` with zero `&mut Circuit` borrows and zero generation bumps.
*   **Eliminate partial in-memory mutations on failed batches:** Change `DocumentSession::apply_live_circuit_mutation` (`Request::Batch` and `Request::ReviewPin`) to run `netloom_core::engine::execute_with_symbols` against a cloned `working` circuit instead of `execute_with_projection`. (`Batch` and `ReviewPin` do not mutate `self.symbols`, so no `SymbolLibrary` clone is needed.) Only when `resp.ok` is `true` does it commit `let before_circuit = self.circuit.replace(working);`, sync `layout_state`, push `(before_circuit, before_layout, label)` to `UndoHistory`, set `circuit_dirty = true`, and call `rebuild_scene()`.
*   **Validate-at-boundary, sync-on-demand SQLite projection:**
    *   `DocumentSession::new` continues calling `CircuitProjection::from_circuit(&circuit)` once at startup, storing `synced_generation: Option<u64> = Some(0)`. This catches duplicate `refdes`, block names, net names, or pin numbers before opening the GPUI window.
    *   Remove all three swallowed `let _ = self.projection.sync(&self.circuit);` calls (`apply_reloaded_snapshot`, `record_circuit_edit`, `restore_snapshot`).
    *   Add `DocumentSession::ensure_projection_synced(&mut self) -> Result<(), CoreError>`:
        *   If `self.synced_generation == Some(self.circuit.generation())`, return `Ok(())`.
        *   Call `self.projection.sync(self.circuit.as_ref())?` directly (`CircuitProjection::sync` already runs a full transactional `DELETE FROM` + re-`INSERT` across all tables).
        *   On `Ok(())`: set `self.synced_generation = Some(self.circuit.generation())` and return `Ok(())`.
        *   On `Err(err)`: leave `self.synced_generation` unchanged (not equal to current `generation`) and return `Err(err)`.
    *   `Request::Query` calls `ensure_projection_synced()` first; on `Err(err)` it returns `Response::failure(meta, &err)` and never executes SQL against stale rows.

### 3. Generation-Driven UI Consistency Sweep (`SchematicView` & Headless IPC)

*   **IPC layering:** Incoming `AF_UNIX` requests in the GUI enter `SchematicView::handle_ipc_wire_request`, which delegates to `viewport::handle_live_ipc_wire_request` (handling `ViewportState`, `ViewportFocus`, `ViewportHighlight` against `Camera`/`SelectionState`/`DrawerState`, and forwarding all other requests to `DocumentSession::handle_ipc_wire_request` -> `DocumentSession::handle_ipc_request`). Headless IPC tests call `viewport::handle_live_ipc_wire_request` directly without `SchematicView`.
*   `SchematicView` stores `last_observed_generation: u64` (initialized from `session.circuit_generation()`).
*   Add `SchematicView::sync_for_circuit_generation(&mut self)`:
    *   O(1) fast path: if `self.last_observed_generation == self.session.circuit_generation()`, return immediately.
    *   Otherwise, update `self.last_observed_generation = self.session.circuit_generation()` and execute the consistency sweep:
        1. `self.selection.prune_for_circuit(self.session.circuit())`
        2. Unconditionally reset `self.hovered_unit = None`, `self.hovered_pin = None`, and `self.hovered_net = None` so the next mouse-move recomputes fresh hit-tests.
        3. If `matches!(self.drag_mode, Some(DragMode::MoveUnits { .. }))`, reset `self.drag_mode = None` without restoring `before_layout` (preventing `on_mouse_up` from pushing a stale snapshot onto `UndoHistory` while never overwriting a newer layout restored by undo/redo/reload/IPC).
        4. `self.drawers.refresh_erc(self.session.circuit())`
        5. `self.drawers.prune_for_circuit(self.session.circuit())`: drops `reply_draft` and `active_review_pin_id` if their `pin_id` no longer exists in `circuit.review_pins`, drops `waiver_draft` if its `(rule, target)` no longer appears as an unwaived diagnostic (`!d.waived`) in `erc_report`, and drops `new_review_pin_draft` if its anchored `ReviewTargetSpec` no longer exists in `circuit`.
*   Consolidate `self.sync_for_circuit_generation()` calls to the observation/render boundaries:
    *   At the top of `SchematicView::render()` (ensuring every render observes the latest generation), and
    *   Before and after dispatching in `SchematicView::handle_ipc_wire_request()` (so an IPC `viewport_state` arriving between frames never sees pre-render stale state, and any mutation applied during the IPC call is reconciled immediately).
    *   Remove redundant manual `drawers.refresh_erc`, `selection.prune_for_circuit`, and manual draft clears in `handle_undo`, `handle_redo`, `handle_disk_check_outcome`, `handle_conflict_reload`, and `handle_ipc_wire_request` (preserving `before_revision` in `handle_ipc_wire_request` only for the partial-save-failure status message).
*   Update headless `crates/netloom-gui/src/viewport.rs::handle_live_ipc_wire_request` to prune `selection` before answering `Request::ViewportState` and after any dispatched request where `session.circuit_generation() != before_generation` (so headless IPC also prunes selection when an earlier undo/redo/reload precedes a read-only `viewport_state`, while drawer-draft pruning remains a `SchematicView` responsibility).

### 4. Derived `SelectionState::selected_component`, `PinRef` Validation & Metadata Refresh, and Multi-Component HUD

*   **Derived `selected_component`:**
    *   Remove `pub selected_component: Option<String>` from `SelectionState`.
    *   Store `selected_units` as a private `BTreeMap<String, String>` (`unit_id -> component_id`, for deterministic ordering) behind `pub fn selected_component(&self) -> Option<&str>`:
        *   If `selected_units` is empty, return `None`.
        *   If all entries in `selected_units` share the same `component_id` `c`, return `Some(c)`.
        *   If entries span 2+ distinct `component_id`s, return `None`.
    *   Add `pub fn selected_component_ids(&self) -> BTreeSet<&str>`, `is_unit_selected(&self, unit_id: &str) -> bool`, `selected_unit_ids(&self) -> impl Iterator<Item = &str>`, `selected_unit_count(&self) -> usize`, and `has_selected_units(&self) -> bool`.
    *   `select_pin(pin)` clears `selected_units`, inserts `(pin.unit_id, pin.component_id)`, sets `illuminated_net` from `pin.net_name`, and sets `selected_pin = Some(pin)` so `selected_component()` resolves to `Some(pin.component_id)`.
    *   In `SchematicView::on_mouse_down` (the branch preserving an existing multi-unit selection when starting a group drag), delete the direct `self.selection.selected_component = Some(component_id)` assignment; keeping `self.selection.selected_pin = None` is sufficient.
*   **`SelectionState::prune_for_circuit(&mut self, circuit: &Circuit)` Validation:**
    *   Retain only `selected_units` entries whose `unit_id` still exists in `circuit`, and refresh each entry's `component_id` from `circuit`.
    *   For `selected_pin`: verify `(component_id, unit_id, pin_number)` still exists in `circuit`. If missing (e.g., deleted component/unit/pin from a `Batch`, undo/redo, or reload), set `selected_pin = None`; if present, refresh `refdes`, `display_refdes`, `pin_name`, and `net_name` from `circuit` in place.
*   **Read-only Multi-Component HUD Summary:**
    *   In `crates/netloom-gui/src/hud.rs`, add `MultiComponentSummary` (listing selected components sorted by `refdes` with `value` and `selected_unit_count`) with `MultiComponentSummary::from_selection(circuit, selection) -> Option<Self>` returning `Some` when 2+ distinct components are selected.
    *   In `crates/netloom-gui/src/overlays.rs`, `render_part_details_hud` renders `PartDetailsProjection` when a single component is selected, or `MultiComponentSummary` when 2+ components are selected (reusing the existing occluded floating card layout and close button, read-only, capped at 12 rows plus a `"+ M more"` summary line so large marquee selections cannot overflow the viewport).

### 5. Single `DocumentSession` Startup Path

*   Delete `LoadedCircuit` and `LoadedCircuit::open` from `crates/netloom-gui/src/app.rs`.
*   Update `DocumentSession::open(path: impl AsRef<Path>) -> Result<Self>` in `crates/netloom-gui/src/session.rs` to validate paths via `CircuitStore::try_new(path.as_ref())?` (without wrapping `.with_context(...)` around `try_new`, so `format!("{err:#}")` in `main.rs` preserves the `"validation error:"` prefix expected by CLI startup tests). `CircuitStore::try_new` rejects `.`, `..`, and directory paths before any sibling lockfile can be created, while `store.load_circuit()` keeps `CoreError::Io(NotFound)` in the `anyhow::Error` chain for `main.rs`'s `netloom init` hint.
*   Update `crates/netloom-gui/src/main.rs::load_circuit_for_cli` to derive `resolved_yaml` via `CircuitPaths::from_path(target).circuit_yaml`, call `DocumentSession::open(target)`, and return `Result<DocumentSession, String>` before calling `run_app_with_socket(session, cli.ipc_socket)`.
*   Update `run_app(session: DocumentSession)`, `run_app_with_socket(session: DocumentSession, ipc_socket: Option<PathBuf>)`, and `SchematicView::new(session: DocumentSession, window: &mut Window, cx: &mut Context<Self>) -> Self` to accept `DocumentSession` directly, eliminating the reachable `.expect(...)` inside `SchematicView::new`. `DocumentSession::scene` stays `Rc<SceneCache>` (verified: GPUI `Application::run` and `gpui_kit::open_window` do not require `Send`).

## Alternatives Considered

### Alternative A: Minimal Local Patches to the Four Issue #61 Call Sites

*   **Pros:** Smallest diff and zero changes to `DocumentSession` or `SelectionState` public signatures.
*   **Cons:** Leaves adjacent consistency holes intact—stale `PinRef` metadata and deleted `pin_number`, mid-drag `before_layout` undo corruption, direct `selected_component` field writes in `app.rs`, dangling drawer drafts, and future mutation paths forgetting to resynchronize.
*   **Reason for Rejection:** [Issue #61](https://github.com/domesticmouse/netloom/issues/61) should enforce broader state-consistency invariants across `netloom-gui` rather than patching four isolated call sites.

### Alternative B: Ordered Selection with "Most Recently Selected" `selected_component` Fallback

*   **Pros:** Keeps the Part Details HUD populated during additive multi-select and steps back to the prior component on additive deselect without going stale.
*   **Cons:** Marquee selection order remains arbitrary; the HUD, Review Pin target default, and MCP `viewport_state` present a single component as "selected" even when multiple components are selected.
*   **Reason for Rejection:** Unambiguous single-component derivation paired with a read-only multi-component HUD summary avoids misleading MCP agents and Review Pin defaults.

### Alternative C: Clear Explicit `selected_component` to `None` on Additive Deselect Without Deriving It

*   **Pros:** Minimal change to existing single-add behavior while preventing `selected_component` from pointing to a deselected component.
*   **Cons:** Asymmetric UX: selecting `U1`, Shift-selecting `R1`, and then Shift-deselecting `R1` leaves only `U1` selected yet sets `selected_component` to `None` and hides the Part Details HUD.
*   **Reason for Rejection:** Deriving `selected_component` from `selected_units` removes the asymmetry and makes stale component selection unrepresentable.

### Alternative D: Eager SQLite Sync with Rebuild Fallback and Degraded `projection_error` Field

*   **Pros:** Surfaces SQLite sync failures immediately in the GUI HUD without waiting for a `Query` IPC call, while keeping editing and saving functional.
*   **Cons:** Maintains an explicit degraded error state (`projection_error`) across `DocumentSession`, HUD rendering, and tests, and pays eager SQLite sync costs on every undo/redo/reload even when no MCP agent is querying.
*   **Reason for Rejection:** Lazy sync on `Request::Query` backed by compile-time `TrackedCircuit` generation tracking removes swallowed errors and redundant syncs without needing a separate degraded-state field.

### Alternative E: Make `undo`, `redo`, Reload, and `record_circuit_edit` Fallible and Roll Back on SQLite Failure

*   **Pros:** Guarantees `Circuit` and `:memory:` SQLite can never diverge even transiently.
*   **Cons:** Couples a derived read cache to canonical editing, undo/redo, and saving—an SQLite glitch could trap a user from undoing or reloading—and forces fallible error handling across GUI action callbacks.
*   **Reason for Rejection:** `:memory:` SQLite is a derived read projection and must never block canonical circuit editing or recovery.

### Alternative F: Private `circuit` Field Without a `TrackedCircuit` Submodule Wrapper

*   **Pros:** Avoids introducing a wrapper struct while still blocking external callers from mutating `session.circuit` directly.
*   **Cons:** Methods inside `session.rs` can still mutate `self.circuit` directly and forget to increment `circuit_generation`.
*   **Reason for Rejection:** Wrapping `Circuit` in a `TrackedCircuit` inside a private `mod tracked_circuit` submodule enforces generation bumping at compile time both inside and outside `session.rs`.

### Alternative G: Keep `pub circuit` and Detect Changes on `Query` via Snapshot Equality or Hashing

*   **Pros:** Zero API changes to `DocumentSession` and impossible to miss a mutation.
*   **Cons:** Pays full `Circuit` comparison or serialization/hashing cost on every `Query` IPC call, and provides no generation counter to drive selection/ERC invalidation in `SchematicView`.
*   **Reason for Rejection:** `TrackedCircuit` gives O(1) staleness detection for both SQLite `Query` sync and UI consistency sweeps.

### Alternative H: Internal `no_bump` `&mut Circuit` Escape Hatch on `TrackedCircuit` to Avoid Touching `netloom-core`

*   **Pros:** Confines all code changes to `crates/netloom-gui`.
*   **Cons:** Re-introduces an internal bypass inside `session.rs` that undermines the compile-time invariant `TrackedCircuit` exists to guarantee.
*   **Reason for Rejection:** Exposing `pub fn execute_read_only` in `crates/netloom-core/src/engine.rs` keeps `TrackedCircuit` enforced with zero escape hatches and avoids duplicating dispatch logic across crates.

### Alternative I: Fully Lazy Initial SQLite Population (`CircuitProjection::new()` at Startup)

*   **Pros:** Avoids startup SQLite population overhead during GUI launch and integration tests when no `Query` IPC calls occur.
*   **Cons:** Defers uniqueness/constraint errors in malformed `.circuit.yaml` files until an MCP agent later issues `Request::Query`.
*   **Reason for Rejection:** Populating `CircuitProjection::from_circuit` once in `DocumentSession::new` catches invalid circuits in `main.rs` before opening the window.

### Alternative J: Minimal `sync_for_circuit_generation()` Sweep (Only Existing `prune_for_circuit` + `refresh_erc`)

*   **Pros:** Smaller diff and fewer edge-case tests in this change.
*   **Cons:** Leaves known stale-state bugs (`PinRef` metadata/deleted `pin_number`, mid-drag `before_layout` corruption, stale hover targets, and dangling drawer drafts) open even though the generation hook is already in place.
*   **Reason for Rejection:** Performing the full consistency sweep closes the five enumerated stale-state paths in one place.

### Alternative K: Keep `LoadedCircuit` as a Shared Disk-Loader Underneath `DocumentSession::open`

*   **Pros:** Deduplicates disk loading and removes the `.expect(...)` in `SchematicView::new` without touching the four integration test files that import `LoadedCircuit`.
*   **Cons:** Keeps two public "loaded board" types (`LoadedCircuit` and `DocumentSession`) in `netloom_gui`'s API surface and leaves integration tests exercising a different startup type than `main.rs`.
*   **Reason for Rejection:** Removing `LoadedCircuit` leaves one canonical `DocumentSession` type across the binary, library, and integration tests.

## Risks & Limits

*   **Deferred External-Reload SQLite Errors:** Removing eager `projection.sync` from `apply_reloaded_snapshot` means an external disk edit introducing a duplicate `refdes` or pin number is not flagged on reload and surfaces on the next `Request::Query`. *Mitigation:* `Query` returns a typed `CoreError` without serving stale rows, and startup still validates via `CircuitProjection::from_circuit` before opening the window.
*   **Repeated Sync Attempts on Unchanged Failing Generation:** If `projection.sync` fails due to a deterministic constraint error, leaving `synced_generation` unchanged means subsequent `Request::Query` calls at the same generation re-attempt `sync` until the circuit is edited or undone. *Mitigation:* Accepted trade-off on a rare error path to avoid stringifying or `Arc`-wrapping non-`Clone` `CoreError` in a stateful error cache.
*   **Synchronous SQLite Sync on GUI/IPC Thread:** `ensure_projection_synced` runs synchronously on the main GPUI thread when `Request::Query` arrives. *Mitigation:* `:memory:` SQLite rebuilds on typical schematics take sub-millisecond time, and lazy sync reduces total sync frequency compared to eager syncing on every edit/undo.
*   **Large Marquee Selection in HUD:** Selecting dozens of components could overflow a floating HUD card. *Mitigation:* `MultiComponentSummary` caps rendered rows at 12 plus a `"+ M more"` summary line.
*   **Local Trust & Path Validation Boundaries:** The `AF_UNIX` IPC socket is a local single-user channel (unchanged); `DocumentSession::open` switches to `CircuitStore::try_new` so invalid paths (`.`, `..`, directories) fail before touching the filesystem or creating a sibling lockfile.

## Non-Functional Requirements

*   **Performance & Allocation Neutrality:**
    *   `SchematicView::sync_for_circuit_generation()` is an O(1) `u64` equality check on every render frame when no circuit mutation occurred.
    *   Transactional `edit_circuit` and `apply_live_circuit_mutation` perform one `Circuit::clone()` per committed mutation (`TrackedCircuit::replace` returns the displaced `Circuit` for `UndoHistory`), matching today's allocation count.
    *   Deferring SQLite `projection.sync` to `Request::Query` removes SQLite rebuild latency from rapid `Cmd+Z` / `Cmd+Shift+Z` bursts and interactive drawer edits when no MCP client is querying.
*   **Backward Compatibility & API Scope:**
    *   `LoadedCircuit`, `DocumentSession::circuit` (field), `DocumentSession::record_circuit_edit`, and `SelectionState::selected_component` (field) are internal to the `netloom-gui` crate and its integration tests; no other workspace crate imports them.
    *   The `AF_UNIX` NDJSON IPC protocol and `ViewportStateResult` JSON schema remain unchanged.
    *   Exposing `pub fn execute_read_only` in `crates/netloom-core/src/engine.rs` is additive.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

The work is partitioned into four incremental phases. Each phase leaves the workspace buildable and passes `cargo clippy --workspace --all-targets -- -D warnings` and `cargo nextest run --workspace`.

### Phase 1: `netloom-core` Read-Only Dispatch & `DocumentSession` `TrackedCircuit` / Lazy SQLite Sync

#### 1. `crates/netloom-core/src/engine.rs` (Modify)

*   **Type / Scope:** Core Rust engine module (`netloom-core`).
*   **Proposed Changes:**
    *   Extract and expose `pub fn execute_read_only(circuit: &Circuit, symbols: &mut SymbolLibrary, request: Request, mode: ExecutionMode) -> Option<Response>` handling `Request::Describe`, `Request::Check`, and `Request::SymbolRefresh` (mapping `SymbolRefreshOptions`, calling `refresh_lockfile(&*symbols, circuit, &options)`, updating `*symbols = new_lib` on `Ok`, and wrapping `Response::success`/`Response::failure`), with `execute_with_symbols` delegating to it.
    *   Rationale: Lets `DocumentSession` dispatch read-only-circuit IPC requests via `&Circuit` without duplicating `SymbolRefreshOptions` or `ResponseMeta` marshaling across crates.

#### 2. `crates/netloom-gui/src/session.rs` (Modify)

*   **Type / Scope:** Core GUI document session and undo/redo state machine (`netloom-gui`).
*   **Proposed Changes:**
    *   Add private `mod tracked_circuit` defining `pub(super) struct TrackedCircuit { inner: Circuit, generation: u64 }` with `new(Circuit)`, `as_ref(&self) -> &Circuit`, `const fn generation(&self) -> u64`, and `replace(&mut self, next: Circuit) -> Circuit` (swapping `inner` via `std::mem::replace` and incrementing `generation`).
    *   Replace `pub circuit: Circuit` on `DocumentSession` with private `circuit: tracked_circuit::TrackedCircuit`, exposing `pub fn circuit(&self) -> &Circuit` and `pub const fn circuit_generation(&self) -> u64`. Keep `pub scene: Rc<SceneCache>` unchanged.
    *   Add `synced_generation: Option<u64>` alongside `projection: CircuitProjection`, initialized to `Some(0)` after `CircuitProjection::from_circuit(&circuit)` succeeds in `DocumentSession::new`.
    *   Switch `DocumentSession::open` from `CircuitStore::new(path.as_ref())` to `CircuitStore::try_new(path.as_ref())?` (without `.with_context(...)` on `try_new` so `"validation error:"` formatting stays intact).
    *   Replace `pub fn record_circuit_edit` with transactional `pub fn edit_circuit<T, E>(&mut self, label: impl Into<String>, edit: impl FnOnce(&mut Circuit) -> Result<T, E>) -> Result<T, E>` (non-geometric drawer edits): clones `self.circuit.as_ref()`, invokes `edit(&mut working)`, and only on `Ok(val)` commits `let before_circuit = self.circuit.replace(working);`, pushes `(before_circuit, before_layout, label)` to `UndoHistory`, and sets `self.circuit_dirty = true`.
    *   Add `fn ensure_projection_synced(&mut self) -> Result<(), CoreError>`: returns `Ok(())` when `self.synced_generation == Some(self.circuit.generation())`; otherwise calls `self.projection.sync(self.circuit.as_ref())?`, updating `self.synced_generation = Some(self.circuit.generation())` only on `Ok(())`.
    *   Remove all three swallowed `let _ = self.projection.sync(&self.circuit);` calls (`apply_reloaded_snapshot`, `record_circuit_edit`, `restore_snapshot`). Update `apply_reloaded_snapshot` to call `self.circuit.replace(snapshot.circuit)`, and update `restore_snapshot` to call `self.circuit.replace(target_circuit)` only when `circuit_changed` is `true`.
    *   Update `handle_ipc_request`:
        *   `Request::Describe`, `Request::Check`, `Request::SymbolRefresh`: call `netloom_core::engine::execute_read_only(self.circuit(), &mut self.symbols, request, ExecutionMode::Ipc)` (keeping `save_symbol_library` / `record_saved_symbols_hash` / `rebuild_scene_full` on `SymbolRefresh` `Ok`).
        *   `Request::Query { sql }`: call `self.ensure_projection_synced()` first; on `Ok(())`, run `self.projection.query(&sql)`; on `Err(err)`, return `Response::failure(meta, &err)`.
        *   `Request::Batch` / `Request::ReviewPin` (in `apply_live_circuit_mutation`): clone `self.circuit()` into `working`, call `netloom_core::engine::execute_with_symbols(&mut working, &mut self.symbols, request, ExecutionMode::Ipc)`, and only when `resp.ok` commit `let before_circuit = self.circuit.replace(working);`, sync `layout_state`, push `UndoHistory`, set `circuit_dirty = true`, and call `rebuild_scene()`.
    *   Migrate existing unit test `session_drag_circuit_edit_restore_snapshot_save_and_symbols_hash` from `record_circuit_edit` to `edit_circuit`, and add unit tests verifying:
        *   Read-only IPC (`Describe`, `Check`, `Query`, `SymbolRefresh`), failed `edit_circuit`/`Batch`, and layout-only `undo`/`redo` do not increment `circuit_generation`.
        *   Committed `edit_circuit`, `Batch`, circuit-changing `undo`/`redo`, and `apply_reloaded_snapshot` increment `circuit_generation` monotonically.
        *   Injecting a SQLite constraint violation (duplicate `refdes` or duplicate `(component_id, pin.number)`) via `edit_circuit` causes subsequent `Request::Query` to return `resp.ok == false` with a typed error instead of stale pre-mutation rows, while editing/undo/save keep working and undoing restores `Query`.
    *   Rationale: Enforces compile-time mutation tracking, removes swallowed SQLite errors and partial in-memory mutations on failed batches, and unifies path validation.

#### 3. Mechanical `session.circuit()` Call-Site Updates for Phase 1

*   **Files:** `crates/netloom-gui/src/app.rs`, `crates/netloom-gui/src/overlays.rs`, `crates/netloom-gui/src/viewport.rs`, `crates/netloom-gui/tests/fsevents_watcher.rs`, `crates/netloom-gui/tests/phase3_agy_gate.rs`, `crates/netloom-gui/tests/phase4_envelope_follower_gui_gate.rs`, `crates/netloom-gui/tests/viewport_steering.rs`.
*   **Proposed Changes:**
    *   Update `session.circuit` field reads to `session.circuit()`.
    *   Migrate the four drawer submit handlers in `app.rs` (`submit_waiver_from_input`, `submit_new_review_pin_from_input`, `submit_reply_from_input`, `toggle_review_pin_resolved`) and the direct `&mut session.circuit` mutation in `crates/netloom-gui/tests/viewport_steering.rs` (`drawers.submit_new_review_pin`) to `session.edit_circuit(...)`.
    *   Rationale: Keeps the workspace compiling and green at the end of Phase 1.

*   **Phase 1 Checkpoint:** `cargo clippy --workspace --all-targets -- -D warnings && cargo nextest run --workspace`

---

### Phase 2: Derived `SelectionState::selected_component`, `PinRef` Validation/Refresh & Multi-Component HUD

#### 4. `crates/netloom-gui/src/selection.rs` (Modify)

*   **Type / Scope:** Canvas selection and Net-illumination state machine (`netloom-gui`).
*   **Proposed Changes:**
    *   Remove `pub selected_component: Option<String>` and replace `pub selected_units: HashSet<String>` with private `selected_units: BTreeMap<String, String>` (`unit_id -> component_id`).
    *   Expose `pub fn selected_component(&self) -> Option<&str>` (returns `Some(c)` if and only if `selected_units` is non-empty and all entries have `component_id == c`), `pub fn selected_component_ids(&self) -> BTreeSet<&str>`, `pub fn is_unit_selected(&self, unit_id: &str) -> bool`, `pub fn selected_unit_ids(&self) -> impl Iterator<Item = &str>`, `pub fn selected_unit_count(&self) -> usize`, and `pub fn has_selected_units(&self) -> bool`.
    *   Update `select_unit`, `select_units_marquee`, `select_pin` (sets `selected_pin = Some(pin)` and populates `selected_units` with `(pin.unit_id, pin.component_id)`), `illuminate_net`, `clear`, and `is_empty`.
    *   Extend `prune_for_circuit(&mut self, circuit: &Circuit)`: retain only `selected_units` whose `unit_id` exists in `circuit` (refreshing `component_id`); for `selected_pin`, look up `(component_id, unit_id, pin_number)` in `circuit`, clearing `selected_pin = None` if missing and refreshing `refdes`, `display_refdes`, `pin_name`, and `net_name` in place if present.
    *   Update existing unit tests and add tests covering multi-component additive select (`selected_component() == None`), additive deselect back to one component (`selected_component() == Some(remaining)`), multi-unit single-component select (`U1A` + `U1B` -> `Some(U1)`), `PinRef` removal on deleted `pin_number`, and `PinRef` metadata refresh on renamed `refdes` / rewired `net_name`.

#### 5. `crates/netloom-gui/src/hud.rs` & `crates/netloom-gui/src/overlays.rs` (Modify)

*   **Type / Scope:** Pure HUD projections and GPUI overlay renderer (`netloom-gui`).
*   **Proposed Changes:**
    *   In `hud.rs`, update `PartDetailsProjection::from_selection` to use `selection.selected_component()` and `selection.selected_unit_count()` / `selected_unit_ids()`. Add `ComponentSummaryRow` and `MultiComponentSummary` with `MultiComponentSummary::from_selection(circuit, selection) -> Option<Self>` returning `Some(...)` sorted by `refdes` when 2+ distinct components are selected, plus unit tests for single-component, multi-unit single-component, and multi-component cases.
    *   In `overlays.rs`, update `render_part_details_hud` to render `MultiComponentSummary` (read-only, capped at 12 rows plus a `"+ M more"` line) in the existing occluded HUD card slot when `PartDetailsProjection::from_selection` returns `None`.

#### 6. `crates/netloom-gui/src/canvas.rs`, `crates/netloom-gui/src/minimap.rs`, `crates/netloom-gui/src/focus.rs`, `crates/netloom-gui/src/drawers.rs`, `crates/netloom-gui/src/viewport.rs`, `crates/netloom-gui/src/app.rs`, and Integration Test `SelectionState` Call Sites (Modify)

*   **Type / Scope:** Selection consumers across `netloom-gui` and its integration tests (`crates/netloom-gui/tests/router_minimap_selection.rs`, `crates/netloom-gui/tests/viewport_steering.rs`, `crates/netloom-gui/tests/hud_palette_drawers.rs`, `crates/netloom-gui/tests/phase3_agy_gate.rs`, `crates/netloom-gui/tests/phase4_envelope_follower_gui_gate.rs`).
*   **Proposed Changes:**
    *   Update `selection.selected_units.contains(...)` in `canvas.rs`, `minimap.rs`, and `focus.rs` to `selection.is_unit_selected(...)`.
    *   Update `drawers.rs` (`default_review_target_for_selection`), `viewport.rs` (`build_viewport_state` and test `partial_failure_batch_save_still_prunes_deleted_selection`), and `app.rs` (including deleting the direct `self.selection.selected_component = Some(component_id)` assignment in `SchematicView::on_mouse_down`) to use the new `SelectionState` methods.
    *   Update all mechanical `SelectionState` field reads (`selected_units`, `selected_component`) in the integration tests (including `router_minimap_selection.rs` and `viewport_steering.rs`) to the new `SelectionState` methods so Phase 2's `--all-targets` checkpoint builds and passes.
    *   Update `viewport.rs` unit tests to verify `viewport_state` returns `selected_component: None` with all `selected_units` when 2+ components are selected.

*   **Phase 2 Checkpoint:** `cargo clippy --workspace --all-targets -- -D warnings && cargo nextest run --workspace`

---

### Phase 3: Generation-Driven UI Consistency Sweep & Headless IPC Parity

#### 7. `crates/netloom-gui/src/drawers.rs` (Modify)

*   **Type / Scope:** Slide-over ERC and Review Pins drawer state machine (`netloom-gui`).
*   **Proposed Changes:**
    *   Add `pub fn prune_for_circuit(&mut self, circuit: &Circuit)`:
        *   Clear `reply_draft` and `active_review_pin_id` if their `pin_id` no longer exists in `circuit.review_pins`.
        *   Clear `waiver_draft` if no unwaived diagnostic (`!d.waived && d.rule == draft.rule && d.target == draft.target`) exists in `self.erc_report`.
        *   Clear `new_review_pin_draft` if its anchored `ReviewTargetSpec` no longer exists in `circuit` (`ReviewTargetSpec::Circuit` is always retained; `ReviewTargetSpec::Pin { target }` splits `"<refdes>.<pin_number>"` and verifies the component and pin number exist).
    *   Add unit tests verifying each draft field and `active_review_pin_id` is pruned when its target disappears or is waived and retained when valid.

#### 8. `crates/netloom-gui/src/app.rs` & `crates/netloom-gui/src/viewport.rs` (Modify)

*   **Type / Scope:** Root `SchematicView` and headless IPC controller (`netloom-gui`).
*   **Proposed Changes:**
    *   In `app.rs`, add `last_observed_generation: u64` to `SchematicView` and implement `pub(crate) fn sync_for_circuit_generation(&mut self)` (O(1) fast path when unchanged; on delta: `selection.prune_for_circuit`, unconditional reset of `hovered_unit`/`hovered_pin`/`hovered_net` to `None`, cancel `DragMode::MoveUnits` by setting `drag_mode = None` without restoring `before_layout`, `drawers.refresh_erc`, `drawers.prune_for_circuit`).
    *   Invoke `self.sync_for_circuit_generation()` at the top of `render()` and before and after dispatching in `handle_ipc_wire_request()`. Remove redundant manual `drawers.refresh_erc`, `selection.prune_for_circuit`, and manual draft clears in `handle_undo`, `handle_redo`, `handle_disk_check_outcome`, `handle_conflict_reload`, and `handle_ipc_wire_request` (preserving `before_revision` only for the partial-save-failure status message).
    *   In `viewport.rs::handle_live_ipc_wire_request`, prune `selection` before answering `Request::ViewportState` and after any dispatched request where `session.circuit_generation() != before_generation`.

*   **Phase 3 Checkpoint:** `cargo clippy --workspace --all-targets -- -D warnings && cargo nextest run --workspace`

---

### Phase 4: Remove `LoadedCircuit`, Unify Startup & Migrate Integration Tests / Docs

#### 9. `crates/netloom-gui/src/app.rs` & `crates/netloom-gui/src/main.rs` (Modify)

*   **Type / Scope:** GUI startup entrypoint (`netloom-gui`).
*   **Proposed Changes:**
    *   In `app.rs`, delete `LoadedCircuit` and `LoadedCircuit::open`; update `run_app`, `run_app_with_socket`, and `SchematicView::new` to take `DocumentSession` directly, removing `DocumentSession::new(...).expect(...)`.
    *   In `main.rs`, replace `LoadedCircuit` with `DocumentSession`; update `load_circuit_for_cli(cli_circuit: Option<&Path>) -> Result<DocumentSession, String>` to compute `resolved_yaml` via `CircuitPaths::from_path(target).circuit_yaml`, call `DocumentSession::open(target)`, preserve `CoreError::Io(NotFound)` detection for the `netloom init` hint, and pass the `DocumentSession` into `run_app_with_socket`.
    *   Add a unit test in `main.rs` verifying that a `.circuit.yaml` with duplicate `refdes` returns `Err` from `load_circuit_for_cli` without panic or `netloom init` hint.

#### 10. Integration Test `LoadedCircuit` Migration & New Coverage (Modify — 4 Integration Test Files)

*   **Files:**
    *   `crates/netloom-gui/tests/cli_startup.rs` — Migrate from `LoadedCircuit::open` to `DocumentSession::open`; add startup test asserting duplicate-`refdes` YAML exits with `ExitCode::FAILURE` and no `netloom init` hint.
    *   `crates/netloom-gui/tests/router_minimap_selection.rs` — Migrate from `LoadedCircuit::open` to `DocumentSession::open` (reusing `session.scene` where tests previously built a separate `SceneCache`); add tests for multi-component additive deselect back to single component and undo/redo selection pruning.
    *   `crates/netloom-gui/tests/hud_palette_drawers.rs` — Migrate `load_u1_fixture()` from `LoadedCircuit::open` to `DocumentSession::open` (reusing `session.scene`); migrate the 3 tests that mutate `board.circuit` directly (`sourcing.datasheet_path`, `sourcing.lcsc`/`submit_waiver`, and review pin / `execute` mutations) to work on a local `let mut circuit = session.circuit().clone();` (or `session.edit_circuit(...)` where session undo/dirty is asserted); add integration test for `MultiComponentSummary::from_selection`.
    *   `crates/netloom-gui/tests/geometry_and_layout.rs` — Migrate from `LoadedCircuit::open` to `DocumentSession::open`.

#### 11. `crates/netloom-gui/src/README.md` (Modify)

*   **Type / Scope:** Module documentation (`netloom-gui`).
*   **Proposed Changes:**
    *   Remove `LoadedCircuit` / `LoadedCircuit::open` entries, document `mod tracked_circuit` + `edit_circuit` + lazy SQLite sync on `Query` in `session.rs`, document derived `SelectionState::selected_component()` + `MultiComponentSummary` in `hud.rs`, document `SchematicView::sync_for_circuit_generation()`, and update the `circuit.revision` pruning reference to `circuit_generation()`.

*   **Phase 4 Checkpoint:** `cargo clippy --workspace --all-targets -- -D warnings && cargo nextest run --workspace`

### Verification Plan

*   **Compilation & Lint:** `cargo clippy --workspace --all-targets -- -D warnings`
*   **Unit & Integration Tests:** `cargo nextest run --workspace`, covering all new `session.rs`, `selection.rs`, `drawers.rs`, `hud.rs`, `viewport.rs`, `main.rs`, and integration test cases.
*   **Targeted Mutation Testing:** `cargo mutants --package netloom-gui --file crates/netloom-gui/src/session.rs --file crates/netloom-gui/src/selection.rs` to verify tests kill mutants in `TrackedCircuit`, `ensure_projection_synced`, `selected_component()`, and `prune_for_circuit`.
*   **Manual / Live Smoke Check:** Launch `netloom-gui` on a sample board, verify (1) `Cmd+Z` after an IPC deletion clears the deleted component from HUD and `viewport_state`, (2) Shift-selecting two components shows the read-only multi-component HUD and Shift-deselecting restores the remaining component's Part Details HUD, and (3) launching against a duplicate-`refdes` YAML exits with `ExitCode::FAILURE` and no panic.

--------------------------------------------------------------------------------

<!-- Provenance: Indicates initial structural drafting via EGM. -->

*Drafted with EGM*
