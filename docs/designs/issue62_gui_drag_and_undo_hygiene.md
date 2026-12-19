# Issue #62: `netloom-gui` Drag Hot-Path Allocations and Undo Memory Hygiene

*   **Author:** Brett Morgan (`domesticmouse`)
*   **Status:** Proposed
*   **Date:** 2026-12-20

--------------------------------------------------------------------------------

## Overview

`netloom-gui` is the interactive schematic editor for Netloom (see [GLOSSARY.md](../../GLOSSARY.md) for domain terms such as `Circuit`, `Component`, `Unit`, and `SheetLayout`, and [ADR-0005](../adr/0005-rts-interactive-schematic-architecture.md) for the single-threaded GUI session architecture). During interactive layout work (dragging and rotating Units) and collaborative MCP/IPC editing sessions, the GUI currently performs unnecessary per-event heap allocations on the UI thread and retains unbounded undo state in memory.

This design eliminates drag-dispatch allocations during mouse moves, removes an active memory leak caused by a write-only second undo stack inside `LayoutState`, and bounds `DocumentSession`'s unified undo history with `Rc<Circuit>` structural sharing and eviction-safe clean-state tracking.

## The Problem

Three UI-thread performance and memory-hygiene defects exist in `netloom-gui` today:

1. **Hot-path cloning and allocation during drag:** Every `mouse_move` event (up to 120 Hz) clones the active `DragMode` enum. When dragging Units, that clones the entire pre-drag `SheetLayout` map and the `initial_positions` vector, then allocates a second `Vec<(String, f64, f64)>` with cloned Unit IDs to pass positions to `LayoutState::set_unit_positions_snapped`—even on sub-grid mouse movements where no Unit changes position (within the existing `1e-6` mm snap epsilon).
2. **Active unbounded memory leak on Unit rotation:** `DocumentSession` owns the unified `UndoHistory`, and no production code ever pops or clears `LayoutState`'s internal `undo_stack`. However, `LayoutState::rotate_units` still clones the full `SheetLayout` and pushes it onto `LayoutState::undo_stack` on every 90-degree rotation (`R` key), causing unbounded memory growth over a session.
3. **Unbounded unified undo history with redundant `Circuit` clones:** `DocumentSession::undo_history` stores full `(Circuit, SheetLayout)` snapshots in an unbounded `Vec`, and layout-only edits (`commit_layout_drag`, `rotate_units`) deep-clone the entire unchanged `Circuit` on every step. Bounding history with an index-based `saved_depth` counter also risks a silent data-loss bug: `restore_snapshot` clears `DocumentSession`'s `circuit_dirty` and `layout_state.dirty` flags whenever `UndoHistory::is_at_saved_state()` is `true`, and `apply_disk_check` auto-reloads on external disk edits whenever `!is_dirty()`. If the clean save-point snapshot is evicted from the bottom of the stack and `saved_depth` is not updated accurately, undoing can falsely clear dirty flags and allow external disk auto-reload to overwrite unsaved edits.

*(Note: GitHub Issue #62 originally listed a finding regarding a synchronous `Path::exists()` call on every render frame inside `render_part_details_hud`. Code inspection confirmed `Path::exists()` has already been removed from `hud.rs` and `overlays.rs`, where local datasheet opening is deferred to an asynchronous launcher on button click. Profiling whether remaining per-frame `PartDetailsProjection::from_selection` allocations affect frame time on high-pin-count Components is tracked separately as a backlog item.)*

## Goals

*   **Zero drag-dispatch allocations:** Eliminate `DragMode` cloning and per-`mouse_move` `Vec<String>` allocations during Unit drags (giving zero heap allocations on sub-grid mouse moves where `SceneCache` does not rebuild), and enforce the ban on `DragMode` cloning at compile time.
*   **Single undo owner with zero rotation leak:** Remove `LayoutState`'s unused internal undo/redo state and dead methods so `DocumentSession::undo_history` is the sole undo owner, and stop `LayoutState::rotate_units` from cloning `SheetLayout` internally.
*   **Deep, memory-efficient bounded undo history:** Cap `DocumentSession::undo_history` at `1000` steps by default (configurable via `UndoHistory::with_max_depth(usize)` for tests) while sharing unchanged `Circuit` snapshots via `Rc<Circuit>` so layout-only edits do not duplicate `Circuit` memory.
*   **Eviction-safe clean-state tracking:** Replace positional `saved_depth` tracking with monotonic `u64` state IDs so `is_at_saved_state()` remains exact under front-eviction, branching, undo, redo, external reload, and zero-depth configuration.
*   **No behavioral regressions:** Preserve existing `Cmd+Z` / `Cmd+Shift+Z` user behavior, dirty-flag semantics, [ADR-0001](../adr/0001-layout-free-circuit-model.md) layout-only persistence, and incremental `SceneCache` wire re-routing.

## Non-Goals

*   **Caching `PartDetailsProjection` across render frames:** Deferred to a separate backlog ticket gated on profiling data for high-pin-count Components.
*   **Changing mid-drag `Escape` or IPC cancellation rollback behavior:** Out of scope for issue #62 (`handle_escape` and `sync_for_circuit_generation` drag-cancel semantics remain unchanged).
*   **Eliminating non-drag hover `HitTarget` `String` allocations:** Outside the drag hot path and deferred.
*   **Changing on-disk file schemas or IPC protocol:** `.circuit.yaml`, `.layout.yaml`, `.symbols.kicad_sym`, and the `AF_UNIX` NDJSON IPC protocol remain unchanged.

## Open Questions

None. All scoping, depth-bound, structural-sharing, and clean-state tracking decisions were resolved during brainstorming.

## Critical User Journeys (CUJs)

### CUJ 1: High-Frequency Unit Dragging

*   **Given:** A Circuit is open in `netloom-gui` and one or more Units are selected.
*   **When:** The user drags the selected Units across the schematic canvas at 60–120 Hz and releases the mouse button.
*   **Then:** `on_mouse_move` updates snapped Unit positions without cloning `DragMode`, `before_layout`, or allocating a temporary `Vec<String>` per mouse event; `SceneCache` incrementally re-routes wires only when snapped coordinates change; and `on_mouse_up` commits one unified undo step in `DocumentSession::undo_history` sharing the unchanged `Circuit` via `Rc::clone`.

### CUJ 2: Repeated Unit Rotation and Unified Undo/Redo

*   **Given:** A Circuit is open in `netloom-gui` with one or more Units selected.
*   **When:** The user presses `R` repeatedly to rotate Units by 90 degrees, then presses `Cmd+Z` and `Cmd+Shift+Z`.
*   **Then:** `LayoutState::rotate_units` mutates placement rotations without cloning `SheetLayout` onto any internal stack; `DocumentSession::undo_history` records each rotation with an `O(1)` `Rc<Circuit>` share; and `Cmd+Z` / `Cmd+Shift+Z` restore prior rotations and incrementally re-route affected wires while keeping `<board>.circuit.yaml` byte-identical on save ([ADR-0001](../adr/0001-layout-free-circuit-model.md)).

### CUJ 3: Bounded Undo History Under Eviction and External Reload

*   **Given:** A `DocumentSession` has saved clean state on disk and exceeds its configured `UndoHistory` depth limit (e.g., `1000` edits in production, or a small depth like `2` or `3` in tests).
*   **When:** Additional edits evict the oldest undo snapshot (including the clean save point), the user undoes to the bottom of the stack, or an external disk change triggers `apply_reloaded_snapshot`.
*   **Then:** `UndoHistory` stays bounded at `max_depth` via `O(1)` front-eviction; undoing past an evicted save point keeps `is_dirty() == true` (never falsely marking the document clean); undoing to a still-retained save point clears dirty flags accurately; and external disk reloads clear history while preserving the configured `max_depth`.

## Technical Plan (Architecture)

The changes span three modules inside `crates/netloom-gui/src/`: `app.rs` (drag event loop), `layout_state.rs` (layout mutator), and `session.rs` (document session and unified undo history).

```text
  mouse_move (up to 120 Hz)
       │
       ▼
  SchematicView::on_mouse_move (&mut self)
   ├─ MinimapPan? ──▶ pan_camera_from_minimap(&mut self)
   └─ &mut self.drag_mode (DragMode is !Clone)
       ├─ Pan / Marquee ──▶ mutate fields in place (field-scoped world math)
       └─ MoveUnits ──▶ borrowed (&str, f64, f64) stream (0 dispatch allocs)
                             │
                             ▼
                        LayoutState::set_unit_positions_snapped
                             │ (only if snapped coords changed beyond 1e-6 mm)
                             ▼
                        self.session.rebuild_scene()

  mouse_up / rotate_units / edit_circuit / IPC Batch
       │
       ▼
  DocumentSession
   ├─ circuit: TrackedCircuit { inner: Rc<Circuit>, generation: u64 }
   ├─ layout_state: LayoutState (pure mutator, no internal undo stacks)
   └─ undo_history: UndoHistory
       ├─ undo_stack: VecDeque<UndoSnapshot>  (capped at max_depth = 1000)
       ├─ redo_stack: Vec<UndoSnapshot>
       ├─ current_state_id / saved_state_id / next_state_id: u64
       └─ UndoSnapshot { circuit: Rc<Circuit>, layout: SheetLayout, label, state_id }
```

### 1. Drag-Dispatch Allocation Removal (`app.rs` & `layout_state.rs`)

*   **Compile-time clone ban:** Remove `Clone` from `DragMode`. `on_mouse_move` is the sole `DragMode::clone()` call site (`on_mouse_up` already moves ownership via `.take()`), so dropping `Clone` prevents future hot-path cloning of `before_layout: SheetLayout` at compile time.
*   **Disjoint field borrows in `on_mouse_move`:** Separate the `MinimapPan` branch from the in-place `&mut self.drag_mode` match, move canvas-to-world coordinate conversion into a field-scoped helper that does not borrow `&self`, mutate `Pan` and `Marquee` fields in place, and invoke `self.session.rebuild_scene()` directly (removing the redundant private `SchematicView::rebuild_scene` wrapper).
*   **Borrowed update stream:** Change `LayoutState::set_unit_positions_snapped` to accept an iterator of borrowed `(&str, f64, f64)` tuples so `MoveUnits` streams updates directly from `initial_positions` with zero intermediate `Vec<String>` allocations.

### 2. Single Undo Owner (`layout_state.rs`)

*   Remove `undo_stack`, `redo_stack`, and the unused `move_units_by`, `commit_drag_snapshot`, `undo`, and `redo` methods from `LayoutState`.
*   Strip the internal `SheetLayout` snapshot clone and stack writes from `LayoutState::rotate_units`, leaving `LayoutState` as a pure placement mutator with `dirty` and `version` tracking while `DocumentSession::undo_history` is the sole undo/redo owner.

### 3. Structural Sharing via `Rc<Circuit>` (`session.rs`)

*   Wrap `TrackedCircuit`'s inner `Circuit` in `Rc<Circuit>` (matching `DocumentSession`'s existing `!Send` `Rc<SceneCache>` pattern from [ADR-0005](../adr/0005-rts-interactive-schematic-architecture.md)). `DocumentSession::circuit(&self) -> &Circuit` keeps its return type (dropping `const` since `Rc` dereference is non-`const`).
*   Store `Rc<Circuit>` in `UndoSnapshot` and pass `Rc<Circuit>` through `UndoHistory` so layout-only edits (`commit_layout_drag`, `rotate_units`) and undo/redo transitions share unchanged `Circuit` snapshots in `O(1)` without deep cloning.
*   In `DocumentSession::restore_snapshot`, compare pointers (`std::ptr::eq`) before falling back to structural equality so layout-only undo/redo skips deep `Circuit` comparisons.

### 4. Bounded `UndoHistory` with Monotonic `u64` State IDs (`session.rs`)

*   Bound `UndoHistory::undo_stack` to `DEFAULT_MAX_UNDO_DEPTH = 1000` using `VecDeque<UndoSnapshot>` for `O(1)` front-eviction, with `UndoHistory::with_max_depth(usize)` as the test seam (no extra `DocumentSession` constructor) and `UndoHistory::clear(&mut self)` so external disk reloads preserve a custom `max_depth`.
*   Replace positional `saved_depth: Option<usize>` with monotonic `u64` state IDs (`current_state_id`, `saved_state_id`, `next_state_id`, and `state_id` per snapshot). Every `push` mints a new `current_state_id` and stores the previous ID on the snapshot; `undo` and `redo` swap `current_state_id` with the popped snapshot's ID; `mark_saved` sets `saved_state_id = current_state_id`; and `is_at_saved_state()` is `current_state_id == saved_state_id`. Because `push` clears `redo_stack` and caps `undo_stack` at `max_depth`, `undo_stack.len() + redo_stack.len() <= max_depth` holds as an invariant.

## Risks & Limits

*   **Circuit-mutating burst ceiling (accepted limit):** `Rc<Circuit>` deduplicates layout-only edits, but every `Circuit`-mutating operation (`edit_circuit`, live MCP/IPC `Batch`, `ReviewPin`) clones `Circuit` and pushes a distinct `Rc<Circuit>`. An agent-heavy session issuing 1,000 distinct `Circuit` mutations on a large Circuit still retains up to 1,000 `Circuit` copies (`O(max_depth × circuit_size)`). A dual cap or weighted byte budget is intentionally omitted as YAGNI; `DEFAULT_MAX_UNDO_DEPTH = 1000` already eliminates unbounded growth, and a secondary cap can be added later if real MCP sessions hit memory pressure.
*   **Unshared `SheetLayout` on circuit-only edits (accepted limit):** `UndoSnapshot` stores an owned `SheetLayout` (`BTreeMap<String, UnitPlacement>`) rather than `Rc<SheetLayout>`. Circuit-only edits and `undo`/`redo` still clone `SheetLayout`. Because `SheetLayout` is substantially smaller than `Circuit` and is mutated in place on every drag tick, keeping owned `SheetLayout` avoids `Rc::make_mut` indirection in `LayoutState`.
*   **`!Send` constraint of `Rc<Circuit>`:** `DocumentSession` is already single-threaded `!Send` (due to `Rc<SceneCache>` and `rusqlite::Connection`). Choosing `Rc<Circuit>` avoids unnecessary atomic refcount overhead; if future background save, export, or ERC offloading requires `Send`, swapping `Rc<Circuit>` to `Arc<Circuit>` is mechanical and localized to `session.rs`.
*   **Undo boundary edge cases:** `max_depth == 0` disables undo storage while still advancing `current_state_id` away from `saved_state_id` and clearing `redo_stack` so dirty tracking remains accurate. Front-evicting the snapshot holding `saved_state_id` makes that ID unreachable via `undo()`, guaranteeing `is_dirty()` stays `true` and preventing `apply_disk_check` from auto-reloading over unsaved edits. External reloads call `undo_history.clear()` so custom `max_depth` values are preserved.

## Alternatives Considered

### Alternative A: Cache `PartDetailsProjection` Across Render Frames in Issue #62

*   **Pros:** Eliminates per-frame `PartDetailsProjection::from_selection` linear scan and string allocations when a Component is selected during pan/zoom/hover.
*   **Cons:** The blocking `Path::exists()` (`stat(2)`) syscall originally reported in Issue #62 is already gone from `hud.rs` and `overlays.rs`. Caching `PartDetailsProjection` introduces cache-invalidation state on `SchematicView` for an unmeasured allocation cost, while `render_part_details_hud` still builds GPUI `Div` trees per frame.
*   **Reason for Rejection:** Validate whether per-frame `PartDetailsProjection::from_selection` causes measurable frame-time pressure in a separate backlog profiling ticket before adding caching complexity.

### Alternative B: Keep `LayoutState`'s Internal Undo Stack and Add a Non-Undo Rotation Helper

*   **Pros:** Avoids removing `pub` methods (`undo`, `redo`, `commit_drag_snapshot`, `move_units_by`) from `LayoutState` and avoids updating existing `layout_state.rs` unit tests.
*   **Cons:** Leaves an unused second undo implementation inside `LayoutState` that no production code reads, inviting future leaks if another caller invokes an undo-recording helper by mistake.
*   **Reason for Rejection:** `LayoutState` has no standalone consumer outside `DocumentSession`; deleting the unused internal undo/redo state eliminates the leak and duplicate ownership at the source.

### Alternative C: Cap `UndoHistory` at `20` Without `Rc<Circuit>` Structural Sharing

*   **Pros:** Avoids changing `TrackedCircuit` and `UndoSnapshot` to wrap `Circuit` in `Rc<Circuit>`.
*   **Cons:** Because `UndoHistory` is unified across layout drags, 90-degree rotations, and live MCP/IPC `Batch` edits, `20` steps is exhausted in under a minute of layout tidying. Raising the cap to `1000` without `Rc<Circuit>` scales as `O(max_depth × circuit_size)`—an unmeasured order-of-magnitude estimate of ~500 MB–1 GB on a 300–500 Component Circuit—solely from redundant `Circuit` clones on layout edits.
*   **Reason for Rejection:** Pairing `DEFAULT_MAX_UNDO_DEPTH = 1000` with `Rc<Circuit>` structural sharing delivers deep layout history while keeping layout-only undo entries cheap.

### Alternative D: Keep `saved_depth: Option<usize>` and Shift on Front-Eviction

*   **Pros:** Avoids adding an 8-byte `state_id: u64` field to `UndoSnapshot`.
*   **Cons:** Positional index tracking requires shifting `saved_depth` via `checked_sub(1)` on every `pop_front()`, plus separate branch-invalidation and `max_depth == 0` logic. Any off-by-one bug causes `restore_snapshot` to clear dirty flags prematurely and allows `apply_disk_check` to overwrite unsaved edits.
*   **Reason for Rejection:** Monotonic `u64` state IDs make `is_at_saved_state()` invariant under front-eviction, branching, undo, redo, reload, and `max_depth == 0` with zero index arithmetic.

### Alternative E: Refactor `on_mouse_move` via `self.drag_mode.take()` and Re-Insert

*   **Pros:** Avoids extracting `canvas_event_to_world` or separating the `MinimapPan` check before matching `&mut self.drag_mode`.
*   **Cons:** Any future early `return` or panic inside a drag match arm silently drops `self.drag_mode` (and its `before_layout` undo snapshot) instead of keeping it in place.
*   **Reason for Rejection:** Disjoint field borrows keep `self.drag_mode` in place with compile-time borrow checking and zero risk of accidental state loss.

### Alternative F: Const-Generic `UndoHistory<const N: usize>` or Cargo Feature Flag

*   **Pros:** Encodes the undo bound in the type system or build flags.
*   **Cons:** Leaks a const generic parameter into `DocumentSession` or adds build-matrix surface area with no caller requirement.
*   **Reason for Rejection:** `pub const DEFAULT_MAX_UNDO_DEPTH: usize = 1000` paired with `UndoHistory::with_max_depth(usize)` provides a compile-time production default and concise deterministic unit tests.

## Non-Functional Requirements

*   **Performance & Latency:** `on_mouse_move` during `DragMode::MoveUnits` performs zero `DragMode`/`SheetLayout`/`Vec<String>` dispatch allocations on every mouse event (up to 120 Hz) and zero heap allocations on sub-grid mouse moves when snapped Unit coordinates do not change. Layout-only undo/redo steps avoid deep `Circuit` cloning and deep `Circuit` equality comparisons via `Rc<Circuit>` and `std::ptr::eq`.
*   **Memory Hygiene:** `LayoutState` retains zero historical `SheetLayout` copies. `DocumentSession::undo_history` is bounded at `1000` entries via `O(1)` `VecDeque::pop_front` eviction, and layout-only entries share the unchanged `Circuit` via `Rc::clone`.
*   **Rollout & Rollback:** Changes are internal to `crates/netloom-gui` (`LayoutState` and `UndoHistory` are `pub` within the internal GUI crate; all workspace callers and integration tests are updated together). On-disk schemas (`.circuit.yaml`, `.layout.yaml`, `.symbols.kicad_sym`) and the `AF_UNIX` NDJSON IPC protocol are untouched. Rollback is a `git revert`.

## Future Improvements

*   **Render-frame HUD profiling (backlog ticket):** Profile `render_part_details_hud` (`PartDetailsProjection::from_selection`) and per-frame `self.selection.clone()` in `app.rs` on a 100+ pin MCU Circuit; if profiling shows measurable frame-time pressure, memoize keyed on `(session.circuit_generation(), selection_version)`.
*   **Mid-drag `Escape` revert semantics:** Currently `handle_escape` (`crates/netloom-gui/src/app.rs:669`) clears `self.drag_mode = None` without restoring `before_layout`; evaluate whether `Escape` mid-drag should revert live Unit positions in a separate UX issue.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

Work is partitioned into two buildable phases, each ending with a compile-and-test checkpoint.

### Phase 1: Drag Hot Path and Single Undo Owner

#### 1. `crates/netloom-gui/src/layout_state.rs` (Modify)

*   **Type / Scope:** Layout State Mutator & Unit Tests (`LayoutState`).
*   **Proposed Changes:**
    *   **Why:** Stop the unbounded `LayoutState::undo_stack` memory leak on Unit rotation, remove dead duplicate undo/redo state so `DocumentSession::undo_history` is the sole undo owner, and enable zero-allocation position updates during drag.
    *   Delete `undo_stack: Vec<SheetLayout>` and `redo_stack: Vec<SheetLayout>` fields from `LayoutState` and their initializers in `LayoutState::from_circuit`.
    *   Delete unused methods: `move_units_by`, `commit_drag_snapshot`, `undo`, and `redo`.
    *   Change `LayoutState::set_unit_positions_snapped` signature to:
        `pub fn set_unit_positions_snapped<'a>(&mut self, updates: impl IntoIterator<Item = (&'a str, f64, f64)>) -> bool`
        and iterate directly over `(unit_id, raw_x, raw_y)` calling `self.layout.units.get_mut(unit_id)` (preserving the `1e-6` mm delta threshold).
    *   In `LayoutState::rotate_units`, remove `let before = self.layout.clone()`, `self.undo_stack.push(before)`, and `self.redo_stack.clear()`. Keep the rotation loop, `self.dirty = true`, and `self.version += 1` when `changed` is true.
    *   Update doc comments at module level (`layout_state.rs:1-2`), struct level (`layout_state.rs:23`), and `rotate_units` (`layout_state.rs:132`) to state that `DocumentSession::undo_history` owns undo/redo.
    *   Update unit tests (`layout_state.rs:339-392, 503, 519`): convert `set_unit_positions_snapped` calls to pass borrowed `[("unt_1", ...)]` arrays, remove assertions on deleted `commit_drag_snapshot`/`undo`/`redo` methods, and retain all grid-snapping, epsilon-delta (`1e-6`), `rotate_units`, `sync_with_circuit`, `replace_layout`, and `dirty`/`version` assertions.

#### 2. `crates/netloom-gui/src/app.rs` (Modify)

*   **Type / Scope:** GUI Event Loop (`DragMode`, `SchematicView::on_mouse_move`, coordinate conversion helper).
*   **Proposed Changes:**
    *   **Why:** Eliminate 120 Hz hot-path cloning of `DragMode::MoveUnits` (including full `SheetLayout` and `initial_positions`) and per-`mouse_move` `Vec<(String, f64, f64)>` allocations, prevent future `DragMode` cloning at compile time, and remove the dead `rebuild_scene` wrapper.
    *   Remove `Clone` from `#[derive(Debug)]` on `enum DragMode` (`app.rs:78`).
    *   Delete `SchematicView::rebuild_scene(&mut self)` (`app.rs:391-393`), whose sole caller is `app.rs:890` (avoids `dead_code` under `-D warnings`).
    *   Extract a private free helper `fn canvas_event_to_world(canvas_bounds: Bounds<Pixels>, camera: &Camera, position: Point<Pixels>) -> WorldPoint` and have `SchematicView::event_to_world(&self, position)` delegate to it.
    *   Refactor `SchematicView::on_mouse_move` (`app.rs:845-909`):
        *   Handle `DragMode::MinimapPan` first (`if matches!(self.drag_mode, Some(DragMode::MinimapPan))`) by calling `self.pan_camera_from_minimap(event.position)`, `cx.notify()`, and returning early.
        *   Replace `if let Some(drag) = self.drag_mode.clone()` with `if let Some(drag) = self.drag_mode.as_mut()`.
        *   In `DragMode::Pan { last_pos, moved, .. }`, update `*last_pos` and `*moved` in place and call `self.camera.pan_by_pixels(dx, dy)`.
        *   In `DragMode::MoveUnits { start_world, initial_positions, .. }`, compute `current_world` via `canvas_event_to_world(self.canvas_bounds.get(), &self.camera, event.position)`, stream borrowed updates via `initial_positions.iter().map(|(id, x0, y0)| (id.as_str(), x0 + dx, y0 + dy))` into `self.session.layout_state.set_unit_positions_snapped(...)`, and when it returns `true`, call `self.session.rebuild_scene()` directly followed by `cx.notify()`.
        *   In `DragMode::Marquee { current_world, .. }`, update `*current_world` in place via `canvas_event_to_world(...)` and call `cx.notify()`.
        *   In `DragMode::MinimapPan`, use an explicit empty arm `DragMode::MinimapPan => {}`.

#### 3. `crates/netloom-gui/tests/geometry_and_layout.rs` (Modify)

*   **Type / Scope:** Integration Test (`DocumentSession` grouped move, rotate, undo/redo, and ADR-0001 save parity).
*   **Proposed Changes:**
    *   **Why:** `LayoutState::{move_units_by, undo, redo}` are removed; migrating lines `429-498` to drive `DocumentSession` (`layout_state.snapshot()` + `set_unit_positions_snapped` + `commit_layout_drag`, `loaded.rotate_units`, `loaded.undo().is_some()`, `loaded.redo().is_some()`) tests the production undo/redo path while keeping the [ADR-0001](../adr/0001-layout-free-circuit-model.md) byte-identical `<board>.circuit.yaml` assertion intact.

#### 4. `crates/netloom-gui/src/session.rs` — Phase 1 Test Call-Site Update (Modify)

*   **Type / Scope:** Unit test call sites (`session.rs:961, 1043`).
*   **Proposed Changes:**
    *   Update the two `set_unit_positions_snapped` test calls (`session.rs:961, 1043`) to pass borrowed `[("unt_1", ...)]` arrays so Phase 1 compiles and passes tests cleanly.

*   **Phase 1 Checkpoint:** Run `cargo clippy --workspace --all-targets -- -D warnings` and `cargo nextest run --workspace`.

### Phase 2: `Rc<Circuit>` Structural Sharing and Bounded `UndoHistory`

#### 5. `crates/netloom-gui/src/session.rs` (Modify)

*   **Type / Scope:** Document Session, Structural Sharing (`TrackedCircuit`), Bounded `UndoHistory`, and Unit Tests.
*   **Proposed Changes:**
    *   **Why:** Share unchanged `Circuit` snapshots across layout-only undo entries (`Rc<Circuit>`), bound `UndoHistory` at `1000` entries with `O(1)` front-eviction (`VecDeque`), replace positional `saved_depth` indexing with monotonic `u64` state IDs, and preserve `max_depth` across external disk reloads.
    *   Add `pub const DEFAULT_MAX_UNDO_DEPTH: usize = 1000;` (with doc comment for workspace `missing_docs = "warn"` in `Cargo.toml:17`) and import `std::collections::VecDeque`.
    *   Update `tracked_circuit::TrackedCircuit` (`session.rs:154-186`):
        *   Add `use std::rc::Rc;` inside `mod tracked_circuit` (`session.rs:155`).
        *   Change `inner: Circuit` to `inner: Rc<Circuit>`.
        *   Remove `const` from `TrackedCircuit::new(inner: Circuit) -> Self` (`session.rs:166`, wrapping `Rc::new(inner)`) and from `TrackedCircuit::as_ref(&self) -> &Circuit` (`session.rs:173`, returning `&self.inner`).
        *   Remove `const` from `DocumentSession::circuit(&self) -> &Circuit` (`session.rs:293`: `pub const fn circuit` → `pub fn circuit`).
        *   Add `rc(&self) -> Rc<Circuit>` returning `Rc::clone(&self.inner)`.
        *   Update `replace(&mut self, next: impl Into<Rc<Circuit>>) -> Rc<Circuit>` to accept both `Circuit` and `Rc<Circuit>`, advance `generation` via `wrapping_add(1)`, and return the displaced `Rc<Circuit>`.
    *   Update `UndoSnapshot`: store `circuit: Rc<Circuit>`, `layout: SheetLayout`, `label: String`, `state_id: u64`.
    *   Update `UndoHistory` (documenting all new `pub` items to satisfy `missing_docs = "warn"`):
        *   Replace `undo_stack: Vec<UndoSnapshot>` with `undo_stack: VecDeque<UndoSnapshot>`.
        *   Replace `saved_depth: Option<usize>` with `max_depth: usize`, `current_state_id: u64`, `saved_state_id: u64`, `next_state_id: u64`.
        *   Keep `pub const fn new() -> Self` delegating to `Self::with_max_depth(DEFAULT_MAX_UNDO_DEPTH)`.
        *   Add `pub const fn with_max_depth(max_depth: usize) -> Self` (initializing `current_state_id = 0`, `saved_state_id = 0`, `next_state_id = 1`, empty `VecDeque::new()` and `Vec::new()`).
        *   Add `pub const fn max_depth(&self) -> usize` and `pub fn clear(&mut self)` (clearing both stacks and setting `self.saved_state_id = self.current_state_id` while preserving `self.max_depth`).
        *   Update `is_at_saved_state(&self) -> bool` to `self.current_state_id == self.saved_state_id` and `mark_saved(&mut self)` to `self.saved_state_id = self.current_state_id`.
        *   Update `push`, `undo`, and `redo` to accept/return `Rc<Circuit>`, advance/swap `current_state_id` with snapshot `state_id`, use `pop_back()` in `undo` (`session.rs:127`) and `push_back()` in `push`/`redo`, handle `max_depth == 0` in `push` (advance `current_state_id`, clear `redo_stack`, return without pushing), and evict via `pop_front()` when `undo_stack.len() == max_depth` before `push_back()`.
    *   Update `DocumentSession` call sites:
        *   `apply_reloaded_snapshot` (`session.rs:416`): call `self.undo_history.clear()` instead of `UndoHistory::new()`.
        *   `commit_layout_drag` (`session.rs:453`), `rotate_units` (`session.rs:466`), `undo` (`session.rs:733`), and `redo` (`session.rs:745`): pass `self.circuit.rc()` instead of `self.circuit.as_ref().clone()`.
        *   `restore_snapshot` (`session.rs:753`): accept `target_circuit: Rc<Circuit>`, compute `let circuit_changed = !std::ptr::eq(self.circuit.as_ref(), target_circuit.as_ref()) && *self.circuit.as_ref() != *target_circuit;` (zero refcount churn), and call `self.circuit.replace(target_circuit)` when `circuit_changed` is true.
    *   Update existing unit test `undo_history_tracks_lengths_mark_saved_and_push_above_saved_depth` (`session.rs:916-944`) to pass `Rc<Circuit>` into `UndoHistory`.
    *   Add unit tests in `session.rs` covering eviction boundaries, `max_depth == 0`, reload preservation, and `Rc` sharing:
        *   `undo_history_evicts_oldest_on_overflow_and_preserves_exact_capacity`: verify pushing `max_depth` items retains all entries and `is_at_saved_state()` stays reachable; pushing `max_depth + 1` evicts the oldest entry (verified via popped `label` and `Circuit::name`) and makes the evicted initial saved state unreachable (`is_at_saved_state() == false` after undoing to empty).
        *   `undo_history_retains_later_saved_state_across_partial_eviction`: with `max_depth = 2`, push once (state `1`), call `mark_saved()` (`saved_state_id = 1`), push 2 more times (evicting state `0`, leaving `undo_stack = [state 1, state 2]` and `current_state_id = 3`); verify 1 undo reaches state `2` (`is_at_saved_state() == false`) and a 2nd undo reaches state `1` (`is_at_saved_state() == true`); then push 3 times from state `1` (evicting state `1`) and verify draining `undo_stack` keeps `is_at_saved_state() == false`.
        *   `undo_history_zero_max_depth_disables_storage_and_marks_dirty`: `with_max_depth(0)` keeps `undo_len() == 0`, clears `redo_stack`, and flips `is_at_saved_state()` to `false` on `push`.
        *   `undo_history_clear_preserves_max_depth_and_marks_clean`: verify `clear()` resets stacks and `is_at_saved_state() == true` while preserving custom `max_depth`, and verify `apply_reloaded_snapshot` preserves custom `max_depth`.
        *   `layout_drag_and_rotate_share_circuit_rc_without_cloning`: verify `std::ptr::eq` / `Rc::ptr_eq` holds between current `Circuit` and undo snapshots across `commit_layout_drag` and `rotate_units`, and that `restore_snapshot` does not bump `circuit_generation()` on layout-only undo/redo.

#### 6. `crates/netloom-gui/src/README.md` (Modify)

*   **Type / Scope:** Module Documentation.
*   **Proposed Changes:**
    *   **Why:** Keep module documentation accurate after removing `LayoutState`'s internal undo/redo methods, exporting `DEFAULT_MAX_UNDO_DEPTH`, and switching `UndoHistory` from `saved_depth` to monotonic state IDs.
    *   Update line `37` (`LayoutState` method list: remove `move_units_by`, `commit_drag_snapshot`, `undo`, `redo`).
    *   Update line `38` (`session.rs` public items: add `[session.rs:DEFAULT_MAX_UNDO_DEPTH]`).
    *   Update line `63` (`UndoHistory` description: document bounded `VecDeque` eviction and monotonic `u64` state-ID clean-state tracking instead of `saved_depth`).

*   **Phase 2 Checkpoint:** Run `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`, and targeted `cargo mutants`.

### Verification Plan

*   **Compilation & Linting:** `cargo clippy --workspace --all-targets -- -D warnings` (verifies zero warnings including `dead_code`, `missing_docs`, and the compile-time ban on `DragMode::clone()`).
*   **Unit & Integration Tests:** `cargo nextest run --workspace` (falling back to `cargo test --workspace` if `nextest` is unavailable), verifying all updated `layout_state.rs`, `session.rs`, and `tests/geometry_and_layout.rs` tests pass.
*   **Mutation Testing:** `cargo mutants -p netloom-gui --file crates/netloom-gui/src/layout_state.rs --file crates/netloom-gui/src/session.rs` (targeting `UndoHistory` and `LayoutState` mutations to verify eviction boundaries, `max_depth == 0`, state-ID equality, and epsilon-delta checks kill mutants).
*   **Manual Smoke Check:** Launch `netloom-gui` on a sample Circuit, drag multi-Unit selections across the canvas, press `R` repeatedly, verify `Cmd+Z` / `Cmd+Shift+Z` and `Cmd+S` dirty-indicator behavior, and verify `<board>.circuit.yaml` stays unchanged after layout-only edits.

--------------------------------------------------------------------------------

*Drafted with EGM*
