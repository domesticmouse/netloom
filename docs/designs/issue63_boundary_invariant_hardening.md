# Issue #63: Boundary Invariant Hardening (`Camera`, `router.rs`, `canonicalize_circuit_path`)

*   **Author:** Brett Morgan (`domesticmouse`)
*   **Status:** Proposed
*   **Date:** 2026-12-20

---

## Overview

This design hardens numerical and filesystem boundaries across `netloom-gui`, `netloom-core`, and `netloom-cli` in response to [domesticmouse/netloom#63](https://github.com/domesticmouse/netloom/issues/63). Domain terms (**Circuit**, **Sheet Layout**, **Block**, **Unit**, **Pin**, **Net**) follow [GLOSSARY.md](../../GLOSSARY.md). The design covers three related reliability gaps in one coordinated workspace PR:

1.  **Viewport camera projection (`netloom-gui`):** Prevent non-finite or out-of-range inputs and direct field writes from poisoning the viewport camera or leaking invalid numbers into IPC responses.
2.  **Orthogonal Net routing (`netloom-gui`):** Prevent unchecked float-to-grid casts, integer overflows, and unbounded loops from panicking or hanging the GUI when a **Sheet Layout** contains corrupt or extreme coordinates.
3.  **IPC Circuit path matching (`netloom-core`, `netloom-cli`, `netloom-gui`):** Resolve existing symlinked ancestors for multi-level non-existent paths (such as `/tmp` -> `/private/tmp` on macOS), reject ambiguous `..` traversals in non-existent suffixes, and surface filesystem and validation errors instead of silently falling back to uncanonicalized paths.

## The Problem

Three boundary defects allow invalid inputs or normal platform behavior to blank the viewport, panic or hang **Net** routing, or fail CLI-to-GUI IPC targeting:

1.  **Unchecked `Camera` state poisoning:**
    *   In `Camera::zoom_at`, multiplying `self.zoom` by `NaN` or a non-positive factor passes through `.clamp(MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM)` because `f64::NAN.clamp(...)` returns `NaN`. Once `zoom` becomes `NaN`, `pan_x` and `pan_y` become `NaN` and the viewport stays permanently blank.
    *   In `Camera::fit_world` and `Camera::focus_rect`, `if viewport_w <= 1.0 || viewport_h <= 1.0` evaluates to `false` for `NaN`, letting non-finite viewport dimensions or `WorldRect` edges poison the camera. Even finite inputs can overflow `pan_x`/`pan_y` to `±Inf`, and `visible_world_rect` leaks `+Inf` into `ViewportCameraBounds` JSON.
    *   `Camera`'s fields (`pan_x`, `pan_y`, `zoom`) are public, allowing callers such as `MinimapTransform::center_camera_at` to bypass method validation and mutate camera coordinates directly. Adjacent float divisions in `MinimapTransform` are also unguarded.
    *   Callers in `focus.rs`, `viewport.rs`, and `app.rs` currently mutate selection or `initial_fit_done` before knowing whether the camera update succeeded.
2.  **Integer overflow and unbounded allocation in `router.rs`:**
    *   `GridPoint::manhattan`, A* window span (`max_x - min_x + 1`), and the A* heuristic (`manhattan(goal) * STEP_COST`) use unchecked integer arithmetic that panics in debug builds or wraps in release builds on wide coordinate spans.
    *   `ObstacleMap::from_units` casts floating-point `body_bounds` with `as i32` and iterates `for gx in x_min..=x_max { for gy in y_min..=y_max }`, while `rasterize_orthogonal_or_line` and `fallback_l_path` expand cell-by-cell with unchecked `i32` subtraction/multiplication and no upper bound. A single corrupt or extreme coordinate in `.layout.yaml` can hang or exhaust memory before or during **Net** routing, and a single corrupt **Unit** also poisons `SceneCache::world_bounds` and `BlockRegion.bounds` for unrelated valid **Nets**, **Block** focus targets, and the minimap.
    *   When one **Net** has invalid coordinates, the router has no structured way to isolate that **Net** and report why its routed **Net** segments were skipped while continuing to route the rest of the **Sheet Layout**.
3.  **Incomplete ancestor canonicalization and silent fallback in `canonicalize_circuit_path`:**
    *   The doc comment for `canonicalize_circuit_path` states that it canonicalizes the nearest existing ancestor directory, but the implementation only checks `abs.parent()`. On macOS, targeting a path under a multi-level non-existent directory (such as `/tmp/new_subdir/circuit`) fails to resolve `/tmp` -> `/private/tmp`, triggering spurious `ErrorCode::CircuitMismatch` IPC errors between CLI/MCP and `netloom-gui`.
    *   The function returns `PathBuf` infallibly, silently falling back to an uncanonicalized path on `current_dir()` or permission errors, and leaves `.` and `..` segments unvalidated in non-existent suffixes. This can mask OS errors or cause path-matching mismatches.

## Goals

*   **Always-valid `Camera` invariant:** Encapsulate `pan_x`, `pan_y`, and `zoom` behind private fields, getters, and checked methods enforcing finite coordinates and `zoom` within `[MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM]` (`1.5..=64.0`), preserving prior valid state on error.
*   **Caller-appropriate `Camera` error handling:** Fail IPC `viewport_focus` with `ErrorCode::Validation` before mutating camera or selection state; degrade `Request::ViewportState` to `camera: None` on `ViewportTooSmall`; keep interactive GPUI gestures responsive with 5-second rate-limited `stderr` warnings for non-`ViewportTooSmall` errors.
*   **Guarded minimap projection:** Replace `MinimapTransform::new` with `MinimapTransform::try_new`, guard `local_to_world` and `viewport_rect_local` against non-finite values, and route minimap panning through `Camera::center_on`.
*   **Overflow-free, memory-bounded Net routing:** Enforce `|coord| <= 1_000_000` grid cells (±1.27 km) at `GridPoint::try_from_world`, `ObstacleMap::from_units`, and `SceneCache` (`world_bounds` and `block_bounds`), use overflow-safe integer math throughout `router.rs`, and use a tiered fallback (`<= 4_096` cells via `GridEdge` `fallback_l_path`; `> 4_096` cells via O(1) 2-segment `WireSegment` plus a non-fatal diagnostic).
*   **Partial-route resilience with diagnostics:** Skip any **Net** containing a non-finite or out-of-range **Pin** while routing all valid **Nets**, preserving deterministic per-**Net** diagnostics across full and incremental rebuilds and logging diagnostic transitions from `SchematicView` (`app.rs`).
*   **Accurate, fallible IPC path canonicalization:** Update `canonicalize_circuit_path` to return `Result<PathBuf, CoreError>`, share lexical pre-validation with `CircuitStore::try_new` before appending `.circuit.yaml`, walk existing ancestors only on `io::ErrorKind::NotFound`, collapse `.`, reject `..` in non-existent suffixes with `CoreError::Validation`, and propagate errors uniformly in `netloom-gui` and `netloom-cli`.
*   **Mutation-tested boundary coverage:** Add exact-boundary unit tests covering every guard (`<= 1.0`, `> 0.0`, `[1.5, 64.0]`, coordinate and fallback limits, `NotFound` vs. non-`NotFound`, `.` and `..` suffix handling).

## Non-Goals

*   Modifying `.circuit.yaml` or `.layout.yaml` on-disk schemas or adding data migrations.
*   Introducing a new logging crate (`tracing` or `log`) to `netloom-gui`.
*   Changing A* routing heuristics or routed **Net** geometry for valid in-bounds **Circuits**.
*   Building a new GUI toast or HUD banner system for interactive camera warnings or router diagnostics.

## Critical User Journeys (CUJs)

### CUJ 1: Interactive Pan/Zoom/Minimap Recovery vs. IPC `viewport_focus` / `viewport_state`

*   **Given:** A **Circuit** is open in `netloom-gui` with a valid `Camera` state (`pan_x`, `pan_y` finite; `zoom` in `[1.5, 64.0]`).
*   **When:**
    1.  An interactive gesture or window event supplies an invalid value (e.g., `NaN` scroll factor, non-finite pan delta, or a `0×0` viewport during startup/minimize),
    2.  An IPC `viewport_focus` request targets invalid/non-finite bounds or a collapsed (`<= 1.0`) viewport, or
    3.  An IPC `viewport_state` request runs while the viewport is collapsed (`<= 1.0`).
*   **Then:**
    1.  The `Camera` retains its previous valid state without partial mutation; interactive GPUI rendering continues normally, suppressing warnings for `ViewportTooSmall` and emitting rate-limited `stderr` warnings (at most once per 5 seconds) for non-`ViewportTooSmall` errors.
    2.  The IPC `viewport_focus` handler returns `Response::failure` with `ErrorCode::Validation` and leaves both `camera` and `selection.active_block` unchanged.
    3.  The IPC `viewport_state` handler succeeds with `camera: None` while returning valid selection, drawer, and **Net** state.

### CUJ 2: Corrupt or Extreme Coordinates in `.layout.yaml` During Net Routing

*   **Given:** A **Circuit** contains multiple **Nets**, where one **Unit** or **Pin** has a non-finite (`NaN`/`±Inf`) or out-of-range coordinate (beyond ±1.27 km), or an enclosed **Net** requires a fallback span exceeding `4_096` grid cells.
*   **When:** `RouteCache::build_all` or `RouteCache::update_incremental` runs during load or interactive **Unit** drag.
*   **Then:**
    *   The router does not panic, hang, or trigger unbounded per-**Unit** or per-**Net** allocation.
    *   The corrupt **Unit** is excluded from `SceneCache::world_bounds`, `BlockRegion.bounds`, and `ObstacleMap` rasterization so valid **Nets**, **Block** focus targets, and the minimap are unaffected.
    *   Any **Net** with an invalid/out-of-range **Pin** is skipped in full with a `RoutingDiagnostic`, and any previously routed **Net** that moves out of bounds during a drag is evicted from `RouteCache.nets`.
    *   Any valid enclosed **Net** exceeding `4_096` cells renders via an O(1) 2-segment fallback cached in `RouteCache.nets` with a non-fatal `FallbackDegraded` diagnostic preserved across incremental updates.

### CUJ 3: CLI/MCP Targeting a New Circuit Under Nested Non-Existent Directories on macOS

*   **Given:** `netloom-gui` has a **Circuit** open at `/private/tmp/new_subdir/circuit.circuit.yaml` (where `/tmp` symlinks to `/private/tmp` and `new_subdir` does not yet exist on disk when paths are compared).
*   **When:**
    1.  A CLI or MCP client targets `/tmp/new_subdir/circuit` (or `/tmp/./new_subdir/circuit`), or
    2.  A caller passes an invalid path containing `..` inside a non-existent suffix (`/tmp/new_subdir/../circuit` or `/tmp/new_subdir/..`), an empty path, a trailing slash, or a path behind an unreadable directory (`PermissionDenied`).
*   **Then:**
    1.  `canonicalize_circuit_path` walks upward on `NotFound` to `/tmp`, resolves `/tmp` -> `/private/tmp`, collapses `.`, re-appends `new_subdir/circuit.circuit.yaml`, and matches the open GUI **Circuit** without an `ErrorCode::CircuitMismatch` error.
    2.  Invalid `..` in the non-existent suffix, empty/NUL paths, and invalid stem/trailing-slash paths return `Err(CoreError::Validation)`, and non-`NotFound` OS errors return `Err(CoreError::Io)`, surfaced uniformly by CLI (`dispatch_dual_mode`) and GUI IPC handlers instead of falling back silently.

## Technical Plan (Architecture)

The three areas follow one shared architectural rule: **validate once at the domain boundary, compute and validate candidate state in local temporaries before mutating, and surface typed errors rather than masking failures or continuing with poisoned state.**

```mermaid
flowchart LR
  subgraph GUI["netloom-gui"]
    Input["GPUI Gestures / Minimap / IPC Viewport"] --> Cam["Camera (private fields, checked Result)"]
    Cam -->|IPC ViewportFocus Err| IpcErr["Response::failure (ErrorCode::Validation)"]
    Cam -->|IPC ViewportState ViewportTooSmall| CamNone["ViewportStateResult (camera: None)"]
    Cam -->|GPUI Err| Warn["Rate-limited stderr warn (5s, suppress ViewportTooSmall)"]
    Cam -->|Ok| Render["Canvas & Minimap Render (infallible reads)"]

    Layout["UnitScene / Valid WorldBounds"] --> Bounds["Coordinate Bounds Check (|coord| <= 1_000_000)"]
    Bounds -->|Invalid Pin| Diag["RoutingStats.diagnostics (whole-Net skip)"]
    Bounds -->|Valid| Router["ObstacleMap + Overflow-Safe A* + Tiered Fallback"]
    Router -->|Fallback > 4_096| Degraded["O(1) 2-Segment RoutedNet + FallbackDegraded Diag"]
    Router -->|Routed| Nets["RouteCache.nets"]
  end

  subgraph Core["netloom-core + netloom-cli"]
    PathIn["Raw Path (dispatch_dual_mode / GUI)"] --> Lex["Shared Lexical Pre-Validation (path_safety.rs)"]
    Lex --> Canon["canonicalize_circuit_path -> Result&lt;PathBuf, CoreError&gt;"]
    Canon -->|Empty / NUL / '..' in suffix| ValErr["CoreError::Validation"]
    Canon -->|Non-NotFound OS / cwd Err| IoErr["CoreError::Io"]
    Canon -->|Ok| Match["IPC Circuit Match (no spurious CircuitMismatch)"]
  end
```

### 1. `Camera`, `Geometry`, & `MinimapTransform` (`netloom-gui`)

#### Shared Geometry Predicates

Add `WorldPoint::is_finite(self) -> bool` and `WorldRect::is_valid(self) -> bool` in `crates/netloom-gui/src/geometry.rs`. `WorldRect::is_valid` requires all four edges to be finite with `min_x <= max_x && min_y <= max_y` (degenerate zero-width/zero-height rects such as `WorldRect::from_point` for single-**Pin** focus are valid; inverted rects with `min > max` are invalid). `camera.rs`, `minimap.rs`, `router.rs`, and `scene.rs` share these predicates.

#### `Camera` Data Model & Error Type

*   Make `Camera`'s fields (`pan_x`, `pan_y`, `zoom`) private and expose getters (`pan_x(self) -> f64`, `pan_y(self) -> f64`, `zoom(self) -> f64`).
*   Define `CameraError` deriving `thiserror::Error` (already in `netloom-gui`), `Debug`, `Clone`, `Copy`, `PartialEq`, and `Eq` with six payload-free / `&'static str` variants (no `f64` fields, avoiding `NaN != NaN` `PartialEq` hazards):
    *   `NonFiniteInput(&'static str)`
    *   `InvalidZoom` (outside `[MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM]`, i.e., `1.5..=64.0`)
    *   `InvalidZoomFactor` (non-finite or `<= 0.0`)
    *   `ViewportTooSmall` (finite viewport with `width <= 1.0 || height <= 1.0`)
    *   `InvalidBounds` (`!rect.is_valid()`)
    *   `NonFiniteOutput` (arithmetic overflow producing non-finite candidate `pan_x`, `pan_y`, or `zoom`)
*   Provide `Camera::try_new(pan_x: f64, pan_y: f64, zoom: f64) -> Result<Self, CameraError>`, enforcing finite `pan_x`/`pan_y` and `zoom` inside `1.5..=64.0`. `Camera::default()` remains infallible using validated constants.

#### Checked Mutators & Projections

*   Every mutator validates inputs first, computes candidate `(next_pan_x, next_pan_y, next_zoom)` in local temporaries, checks output finiteness and zoom range, and commits to `*self` only on success:
    *   `pan_by_pixels(&mut self, delta_px_x: f64, delta_px_y: f64) -> Result<(), CameraError>`
    *   `zoom_at(&mut self, anchor_px_x: f64, anchor_px_y: f64, factor: f64) -> Result<(), CameraError>` (clamping finite `self.zoom * factor` to `[1.5, 64.0]` returns `Ok(())`; non-finite or `<= 0.0` `factor`, non-finite anchor, or non-finite resulting pan returns `Err`)
    *   `fit_world(&mut self, world_bounds: WorldRect, viewport_w: f64, viewport_h: f64) -> Result<(), CameraError>` (rejects non-finite viewport with `NonFiniteInput`, finite `<= 1.0` with `ViewportTooSmall`, and `!world_bounds.is_valid()` with `InvalidBounds`)
    *   `focus_rect(&mut self, rect: WorldRect, viewport_w: f64, viewport_h: f64) -> Result<(), CameraError>` (same viewport and bounds rules as `fit_world`)
    *   `center_on(&mut self, target_world: WorldPoint, viewport_w: f64, viewport_h: f64) -> Result<(), CameraError>` (replaces direct `camera.pan_x`/`pan_y` writes in `minimap.rs`; rejects non-finite `target_world` or viewport with `NonFiniteInput`, and finite viewport `<= 1.0` with `ViewportTooSmall`)
*   `visible_world_rect(self, viewport_w: f64, viewport_h: f64) -> Result<WorldRect, CameraError>` enforces the same viewport contract (rejecting non-finite with `NonFiniteInput`, finite `<= 1.0` with `ViewportTooSmall`, and non-finite output with `NonFiniteOutput`), preventing `+Inf`/`NaN` from reaching IPC JSON. `world_to_local` and `local_to_world` remain infallible for finite render-loop inputs because `Camera` is guaranteed finite with `zoom >= 1.5`.

#### `MinimapTransform` Finiteness Guards

*   Replace `MinimapTransform::new` with `MinimapTransform::try_new(world_bounds: WorldRect, width_px: f64, height_px: f64) -> Option<Self>`, rejecting `!world_bounds.is_valid()`, non-finite or `<= 0.0` dimensions, non-finite or `<= 0.0` `scale`, or non-finite `offset_x`/`offset_y`. Degenerate `min == max` rects remain valid because `MinimapTransform` floors the world span at `20.0` mm. Existing `pub` fields on `MinimapTransform` remain `pub`.
*   Change `MinimapTransform::local_to_world(self, mx: f64, my: f64) -> Option<WorldPoint>` to return `None` when inputs or projected coordinates are non-finite.
*   Change `MinimapTransform::viewport_rect_local` to return `Option<(f64, f64, f64, f64)>`, using `camera.visible_world_rect(canvas_width, canvas_height).ok()?` so non-finite or collapsed canvas dimensions skip viewport-box painting instead of propagating `NaN`/`Inf`.
*   Change `MinimapTransform::center_camera_at` to return `Result<(), CameraError>`, mapping `local_to_world` returning `None` to `Err(CameraError::NonFiniteInput("minimap_point"))` and delegating to `camera.center_on(target_world, canvas_width, canvas_height)`.

#### Caller Error-Handling Split

*   **IPC (`viewport.rs`):**
    *   `camera_bounds` returns `Result<ViewportCameraBounds, CameraError>`.
    *   `build_viewport_state` returns `Result<ViewportStateResult, CameraError>`: on `Err(CameraError::ViewportTooSmall)`, it populates `camera: None` and returns `Ok(...)`; on any other `CameraError`, it propagates `Err`. `Request::ViewportState` maps `Err(err)` to `Response::failure(meta, &CoreError::Validation(err.to_string()))`.
    *   `Request::ViewportFocus` validates `focus_rect` and `camera_bounds` on a candidate copy of `Camera` before committing the updated camera and `selection.active_block`, mapping any `CameraError` to `Response::failure(meta, &CoreError::Validation(err.to_string()))`.
*   **Interactive GPUI (`app.rs` `SchematicView`, `focus.rs`):**
    *   `SchematicView` keeps an `Instant`-based warning throttle with a `Duration::from_secs(5)` window (matching `ACCEPT_LOG_INTERVAL` in `crates/netloom-gui/src/ipc.rs`), suppressing `CameraError::ViewportTooSmall` and writing non-`ViewportTooSmall` errors to `stderr` via `eprintln!("netloom-gui: ...")`.
    *   `SchematicView::fit_view` returns `bool` and only sets `self.initial_fit_done = true` when `fit_world` returns `Ok(())`.
    *   `SchematicView::pan_camera_from_minimap` passes actual canvas dimensions (removing `.max(1.0)`) so uninitialized `0×0` bounds hit `ViewportTooSmall` and are suppressed without poisoning `Camera`.
    *   `focus.rs` (`apply_focus_target`) returns `Result<bool, CameraError>`: `Ok(false)` when the target has no placed geometry, `Ok(true)` when `Camera` framed the target and `selection` was updated, and `Err(CameraError)` when `Camera` framing failed (leaving `selection` unchanged). `SchematicView::focus_target` sets the status bar message only on `Ok(false)` and routes `Err` through the throttled logger.

### 2. Orthogonal Net Router Hardening (`netloom-gui`: `router.rs`, `scene.rs`, `app.rs`)

#### Domain Bounds & Obstacle Safety

*   Define three explicit constants in `router.rs`:
    *   `pub const MAX_GRID_COORD: i32 = 1_000_000;` (±1.27 km world space at `ROUTE_GRID_MM = 1.27`). Because existing router constants are `STEP_COST: u32 = 10`, `TIGHT_WINDOW_MARGIN_CELLS: i32 = 22`, and `WIDE_WINDOW_MARGIN_CELLS: i32 = 16`, bounding coordinates to `±1_000_000` leaves >2,000× headroom below `i32::MAX` and guarantees `4 * MAX_GRID_COORD * STEP_COST` (`40_000_000`) stays far below `u32::MAX`.
    *   `pub const MAX_FALLBACK_MANHATTAN_CELLS: u64 = 4_096;` (~5.2 m threshold for cell-by-cell `GridEdge` fallback expansion).
    *   `const MAX_OBSTACLE_BODY_CELLS: u64 = 250_000;` (~635 mm × 635 mm per-**Unit** body rasterization cap; cells exceeding `> MAX_OBSTACLE_BODY_CELLS` are skipped).
*   Replace `GridPoint::from_world` with `GridPoint::try_from_world(pt: WorldPoint) -> Result<GridPoint, GridCoordError>`, rejecting non-finite points and rounded coordinates outside `-MAX_GRID_COORD..=MAX_GRID_COORD`.
*   In `SceneCache::build_internal`, exclude **Units** whose `bounds` fail `WorldRect::is_valid()` or whose min/max corners fail `GridPoint::try_from_world` from both `SceneCache::world_bounds` and `block_bounds` (`BlockRegion.bounds`), falling back to the existing default valid `world_bounds` if all **Units** are excluded.
*   In `ObstacleMap::from_units`:
    *   Convert **Unit** `body_bounds` with bounded `floor`/`ceil` helpers, silently skipping **Units** with invalid bounds or cell area `> MAX_OBSTACLE_BODY_CELLS`.
    *   Convert `pin_tips` and **Pin**-stem endpoints (the short segment from a **Unit** body edge to its **Pin** tip) via `GridPoint::try_from_world`, silently skipping invalid **Pins** or **Pin** stems exceeding `MAX_FALLBACK_MANHATTAN_CELLS` in `rasterize_orthogonal_or_line` (using widened `i64` arithmetic).
    *   Derive `global_min`/`global_max` from `world_bounds` when `world_bounds.is_valid()` and both corners pass `GridPoint::try_from_world`; otherwise derive them from the bounding box of valid in-bounds **Units**/**Pins**, falling back to `GridPoint::new(-WIDE_WINDOW_MARGIN_CELLS, -WIDE_WINDOW_MARGIN_CELLS)..=GridPoint::new(WIDE_WINDOW_MARGIN_CELLS, WIDE_WINDOW_MARGIN_CELLS)` if none exist, using saturating margin arithmetic.

#### Overflow-Safe Arithmetic & Tiered Fallback

*   Guard all internal grid and A* arithmetic against overflow for direct callers (`GridPoint::manhattan` saturating sum, `GridPoint::checked_step` before window bounds check, `i64` window span for `width`/`height`, unsigned `abs_diff` in `encode`, saturating `STEP_COST` heuristic multiplication, and saturating window margins).
*   **Tiered hybrid fallback in `route_single_net`:**
    *   When A* fails to find a path for an MST pair and its Manhattan distance is `<= MAX_FALLBACK_MANHATTAN_CELLS`, use cell-by-cell `fallback_l_path` (advancing by ordering comparison without signed subtraction), preserving `GridEdge` T-junction detection and `ObstacleMap` registration for normal enclosed **Pins**.
    *   When A* fails and an MST pair's Manhattan distance exceeds `MAX_FALLBACK_MANHATTAN_CELLS`, retain any A*-routed `net_edges` from other pairs on the same **Net**, append O(1) orthogonal `WireSegment`s for the degraded pair (1 segment if collinear, horizontal-then-vertical `(goal.x, start.y)` L-corner otherwise), and attach a single deduplicated `RoutingDiagnostic { reason: FallbackDegraded }` to `RoutedNet::fallback_diagnostic`. Because the degraded `RoutedNet` lives in `RouteCache.nets` with its own `fallback_diagnostic`, `RouteCache::update_incremental` reuses it on unrelated **Unit** drags without re-running A* and preserves its diagnostic deterministically.

#### Whole-Net Skip & Diagnostics Placement

*   Keep `RoutingDiagnostic` scoped strictly to **Nets** (invalid/oversized **Unit** bodies and **Pin** stems are skipped silently in `ObstacleMap::from_units`; any **Net** attached to a corrupt **Unit** already emits a per-**Net** diagnostic):
    *   `RoutingSkipReason { NonFiniteCoordinate, CoordinateOutOfRange, FallbackDegraded }` (`#[derive(Debug, Clone, Copy, PartialEq, Eq)]`)
    *   `RoutingDiagnostic { pub net_name: String, pub reason: RoutingSkipReason, pub detail: String }` (`#[derive(Debug, Clone, PartialEq, Eq)]`)
    *   `pub fallback_diagnostic: Option<RoutingDiagnostic>` on `RoutedNet`
    *   `pub diagnostics: Vec<RoutingDiagnostic>` on `RoutingStats` (sorted by `net_name`; when a **Net** has multiple invalid **Pins**, record the first invalid **Pin** in `units` iteration order; `cache_misses` counts routed/re-routed **Nets** and excludes skipped **Nets**).
*   In `collect_signal_net_endpoints`, if any **Pin** on a **Net** fails `GridPoint::try_from_world`, skip the entire **Net** and emit a `RoutingDiagnostic`. In `RouteCache::update_incremental`, evict any previously routed **Net** that becomes invalid from `prev.nets`, collect `fallback_diagnostic` from preserved `RoutedNet` cache hits, and re-validate unchanged coordinate-invalid **Nets** without running A*.
*   Keep `SceneCache` (`scene.rs`) pure with zero `eprintln!` calls. Log router diagnostic summaries from `SchematicView` (`app.rs`, checked in `new` and `render`) only when `routes.stats.diagnostics` transitions to non-empty or changes compared to the previous diagnostic list.

### 3. IPC Path Canonicalization (`netloom-core`: `path_safety.rs`, `persistence.rs`, `ipc.rs`; `netloom-gui`: `session.rs`; `netloom-cli`: `dispatch.rs`)

#### Algorithm & Error Contract

Extract a shared `pub(crate) fn validate_circuit_path_lexical(path: &Path) -> Result<(), CoreError>` in `crates/netloom-core/src/path_safety.rs` (reused by both `canonicalize_circuit_path` and `CircuitStore::try_new`), then change `pub fn canonicalize_circuit_path(path: &Path) -> Result<PathBuf, CoreError>`:

1.  **Shared lexical pre-validation (before `CircuitPaths::from_path`):** Call `validate_circuit_path_lexical(path)`, rejecting empty paths, interior NUL bytes anywhere in `path.as_os_str().as_encoded_bytes()`, trailing `/` or `\`, trailing `.` or `..` components, and invalid **Circuit** stems via `validate_path_segment` with `CoreError::Validation`. This prevents `CircuitPaths::from_path` from turning `/tmp/new_subdir/..` into `/tmp/new_subdir/...circuit.yaml`.
2.  **Resolve Circuit YAML target and make absolute:** Compute `CircuitPaths::from_path(path).circuit_yaml` and resolve relative paths against `env::current_dir()` (propagating `io::Error` as `CoreError::Io`).
3.  **Walk `abs.ancestors()` on `NotFound` only:** Canonicalize each ancestor from deepest to shallowest; stop on `Ok(canon_prefix)` and record the remaining suffix; continue upward **only** on `io::ErrorKind::NotFound`; immediately return `Err(CoreError::Io(err))` on any other `io::Error` (e.g., `PermissionDenied`, `NotADirectory`); return `Err(CoreError::Validation)` if no ancestor canonicalizes.
4.  **Validate and normalize the non-existent suffix:** Collapse `Component::CurDir` (`.`), reject `Component::ParentDir` (`..`) and any `RootDir`/`Prefix` with `CoreError::Validation`, and append `Component::Normal` segments onto `canon_prefix`.

#### Caller Propagation

*   `crates/netloom-cli/src/dispatch.rs`: Run `canonicalize_circuit_path(circuit_path)` once at the top of `dispatch_dual_mode` (before `try_dispatch_ipc` and before `dispatch_headless`). On `Err(err)`, return `Response::failure(ResponseMeta { mode: ExecutionMode::Headless, revision: 0, dirty: false }, &err)` immediately so invalid paths fail identically whether or not `netloom-gui` is running. Pass the canonicalized `PathBuf` into `try_dispatch_ipc` (annotating `#[cfg_attr(not(unix), allow(unused_variables))]` so non-Unix builds remain warning-free).
*   `crates/netloom-gui/src/session.rs`: Propagate `canonicalize_circuit_path(&store.paths().circuit_yaml)?` in `DocumentSession::new`. In `DocumentSession::validate_ipc_circuit`, return `Some(Response::failure(meta, &err))` on `Err(err)` instead of `ErrorCode::CircuitMismatch`.

---

## Alternatives Considered

### Alternative A: Narrow 3-Site Patch Matching Issue #63's Bullet List Verbatim

*   **Pros:** Minimal diff; touches only `Camera::zoom_at`/`fit_world`/`focus_rect`, the three listed lines in `router.rs`, and the `ancestors()` loop in `ipc.rs`.
*   **Cons:** Leaves adjacent boundary defects open in the same modules (`NaN` bypassing `<= 1.0` viewport guards, `pan_by_pixels` and `MinimapTransform` float divisions, `ObstacleMap::from_units` and `fallback_l_path` OOM/overflow loops, and `..`/permission error masking in `canonicalize_circuit_path`).
*   **Reason for Rejection:** Closes the adjacent boundary defects in these modules rather than patching only the three listed call sites.

### Alternative B: Keep `Camera` Fields `pub` with Method-Only Guards

*   **Pros:** Zero source-compatibility churn for callers and unit tests that read or write `camera.pan_x`, `camera.pan_y`, and `camera.zoom` directly.
*   **Cons:** Any caller (such as `MinimapTransform::center_camera_at`) can bypass method guards and assign `NaN`, `±Inf`, or non-positive zoom directly, defeating the invariant.
*   **Reason for Rejection:** Making `Camera`'s fields private enforces encapsulation at compile time so external callers must use runtime-checked constructors and mutators.

### Alternative C: Permissive `Camera::try_new` Accepting Any `zoom > 0.0`

*   **Pros:** Leaves the two `minimap.rs` tests that construct `Camera` with `zoom: 1.0` untouched while letting mutators clamp zoom to `[MIN_ZOOM_PX_PER_MM, MAX_ZOOM_PX_PER_MM]`.
*   **Cons:** Splits the invariant—a `Camera` can exist outside `[1.5, 64.0]` until the next `zoom_at`/`fit_world` call snaps it into range.
*   **Reason for Rejection:** Enforcing `[1.5, 64.0]` uniformly in `Camera::try_new` and updating the two `minimap.rs` test literals keeps one consistent camera invariant.

### Alternative D: Keep Finite `viewport <= 1.0` as an `Ok(())` No-Op in `fit_world` / `focus_rect`

*   **Pros:** Preserves existing no-op test expectations and avoids returning errors during transient `0×0` GPUI startup or minimize frames.
*   **Cons:** `Ok(())` becomes ambiguous—callers such as `app.rs` (`initial_fit_done`) and IPC `viewport_focus` cannot tell whether the camera actually framed the target without duplicating viewport checks.
*   **Reason for Rejection:** Returning `Err(CameraError::ViewportTooSmall)` makes `Ok(())` unambiguous while allowing interactive GPUI callers to suppress startup warning logs and `Request::ViewportState` to return `camera: None`.

### Alternative E: Silent No-Op / Best-Effort Fallback Across `Camera`, `router.rs`, and `canonicalize_circuit_path`

*   **Pros:** Keeps all three APIs infallible with minimal call-site plumbing.
*   **Cons:** Masks upstream layout bugs, permission errors, and invalid IPC targets, making production and agent failures harder to diagnose.
*   **Reason for Rejection:** Surfacing typed errors at all three boundaries ensures invalid inputs and OS failures are visible rather than silently ignored.

### Alternative F: Fail-Fast Whole-Layout Abort on a Single Bad Net in `router.rs`

*   **Pros:** Simpler `Result<RouteCache, RouterError>` return type with no per-**Net** diagnostic collection.
*   **Cons:** One corrupt **Pin** or extreme coordinate in `.layout.yaml` hides routed **Net** segments for the entire **Sheet Layout**, making the remaining valid **Circuit** harder to inspect and fix in the GUI.
*   **Reason for Rejection:** Whole-**Net** skip with per-**Net** diagnostics keeps valid **Nets** visible while isolating and reporting the failing **Net**.

### Alternative G: Unconditional O(1) 2-Segment Fallback or Whole-Net Skip Above `4_096` Cells

*   **Pros:** Using only O(1) 2-segment fallback removes cell-by-cell `fallback_l_path`; using whole-**Net** skip above `4_096` avoids a second fallback representation.
*   **Cons:** Unconditional O(1) fallback drops `GridEdge` T-junction and `ObstacleMap` tracking even for short enclosed **Pins**; whole-**Net** skip above `4_096` hides valid connected **Nets** and causes repeated A* exhaustion on unrelated drags.
*   **Reason for Rejection:** The tiered hybrid fallback keeps `GridEdge` T-junction and obstacle tracking for spans `<= MAX_FALLBACK_MANHATTAN_CELLS` while degrading to an O(1) 2-segment `RoutedNet` cached in `RouteCache.nets` above `MAX_FALLBACK_MANHATTAN_CELLS`.

### Alternative H: Fixed-Point Re-Canonicalization for `..` Inside Non-Existent Suffixes in `ipc.rs`

*   **Pros:** Accepts CLI paths like `/tmp/new_dir/../circuit` and still canonicalizes existing symlinks reached after collapsing `..`.
*   **Cons:** Diverges from strict POSIX semantics (traversing `..` through a non-existent directory is `ENOENT`), introduces extra `fs::canonicalize` syscalls and loop complexity, and risks symlink-traversal mismatches.
*   **Reason for Rejection:** Rejecting `..` inside non-existent suffixes with `CoreError::Validation` matches strict POSIX semantics and prevents path-matching ambiguity.

### Alternative I: Split Delivery into Three Independent PRs

*   **Pros:** Isolates blast radius, review scope, and rollback across `netloom-core`, `Camera`, and `router.rs`.
*   **Cons:** Requires three separate PR reviews and merges to close a single tracking issue (#63).
*   **Reason for Rejection:** Landing all three areas in one coordinated workspace PR (executed in three buildable phases) keeps issue #63 atomic and keeps `netloom-core`, `netloom-gui`, and `netloom-cli` signature-compatible.

### Alternative J: Leave `MinimapTransform` Float Guards Out of Scope

*   **Pros:** Keeps `minimap.rs` changes strictly limited to calling `Camera::center_on` and updating two unit tests.
*   **Cons:** Leaves unguarded float division by `self.scale` inside the existing `MinimapTransform::new` and `local_to_world` feeding into `Camera`.
*   **Reason for Rejection:** `minimap.rs` is already modified in this PR, so guarding `MinimapTransform` closes the adjacent seam at minimal extra cost.

---

## Risks & Mitigations

*   **TOCTOU symlink race in `canonicalize_circuit_path`:** A directory along the path could be swapped for a symlink between canonicalization and subsequent file/IPC operations. *Mitigation / Residual Risk:* Accepted residual risk; `canonicalize_circuit_path` performs point-in-time CLI-to-GUI target matching rather than OS security sandboxing.
*   **Dangling symlinks during ancestor walk:** `fs::canonicalize` returns `io::ErrorKind::NotFound` on a dangling symlink, causing the `abs.ancestors()` loop to step past it and preserve the symlink name in the virtual suffix. *Mitigation:* Documented as expected `NotFound` behavior so pending symlinked targets still resolve their existing parent directory.
*   **Degraded `> MAX_FALLBACK_MANHATTAN_CELLS` fallback segments bypass `ObstacleMap`:** Rare valid enclosed **Nets** spanning `> 4_096` cells (~5.2 m) emit O(1) `WireSegment` fallbacks for degraded pairs, so later **Nets** can cross them without penalty. *Mitigation:* Emit a `FallbackDegraded` diagnostic on `RoutingStats` (and `RoutedNet::fallback_diagnostic`) while keeping the **Net** visually connected and cached in `RouteCache.nets`.
*   **Throttled `stderr` logging masking distinct interactive `CameraError`s:** A 5-second `Instant` throttle suppresses repeated interactive gesture warnings within the window. *Mitigation:* `ViewportTooSmall` never consumes the throttle window, and programmatic IPC calls always return full unthrottled `ErrorCode::Validation` responses.
*   **Cross-crate breaking API signatures:** Changing `canonicalize_circuit_path`, `Camera`, `MinimapTransform`, and `GridPoint` touches `netloom-core`, `netloom-gui`, `netloom-cli`, and 13 integration test files. *Mitigation:* Execute in three incremental buildable phases and land all crates in one workspace PR.

---

## Non-Functional Requirements

*   **Safety & Input Isolation:** No corrupt `.layout.yaml` coordinate, non-finite viewport/gesture value, or unreadable/malformed filesystem path may panic, hang, trigger unbounded per-**Unit** or per-**Net** allocation, or permanently poison GUI state.
*   **Performance & Latency:**
    *   `Camera` and its getter/projection return values remain `Copy` and execute without per-frame heap allocation.
    *   `router.rs` enforces O(1) coordinate-bound checks at entry, caps `ObstacleMap::from_units` body rasterization at `250_000` cells per **Unit**, caps cell-by-cell `fallback_l_path` at `4_096` cells (degrading to O(1) 2-segment fallback above `MAX_FALLBACK_MANHATTAN_CELLS`), and reuses unaffected **Nets** from `RouteCache` without re-routing during **Unit** drags.
    *   Interactive GPUI gesture warnings are rate-limited to at most once per 5 seconds so 60–120 Hz input loops cannot flood `stderr`.
*   **Rollout & Rollback:** No persisted `.circuit.yaml` or `.layout.yaml` schema changes are introduced. Because `canonicalize_circuit_path` changes its Rust signature and IPC error behavior across `netloom-core`, `netloom-gui`, and `netloom-cli`, all three crates ship together in one workspace PR. Rollback is a single commit revert with zero data migration.

---

## Detailed Implementation Plan

The implementation is partitioned into **three incremental phases**, each leaving the entire workspace buildable and passing tests before advancing.

### Phase 1: IPC Path Canonicalization (`netloom-core`, `netloom-cli`, `netloom-gui/src/session.rs`)

#### 1. `crates/netloom-core/src/path_safety.rs` & `crates/netloom-core/src/persistence.rs` (Modify)
*   **Type / Scope:** Shared **Circuit** path lexical validation helper.
*   **Proposed Changes:**
    *   Extract `pub(crate) fn validate_circuit_path_lexical(path: &Path) -> Result<(), CoreError>` in `path_safety.rs` combining the full-path interior NUL check (`path.as_os_str().as_encoded_bytes().contains(&0)`) with `CircuitStore::try_new`'s existing lexical checks (empty path, trailing `/` or `\`, trailing `.` or `..`, and `validate_path_segment` on the stem).
    *   Update `CircuitStore::try_new` (`persistence.rs:142–165`) to call `validate_circuit_path_lexical(path)?`.

#### 2. `crates/netloom-core/src/ipc.rs` (Modify)
*   **Type / Scope:** Core IPC path utility and unit tests.
*   **Proposed Changes:**
    *   Change signature to `pub fn canonicalize_circuit_path(path: &Path) -> Result<PathBuf, CoreError>`.
    *   Call `validate_circuit_path_lexical(path)?` before calling `CircuitPaths::from_path(path)`.
    *   Compute `CircuitPaths::from_path(path).circuit_yaml` and resolve relative paths against `env::current_dir()` (propagating `io::Error` as `CoreError::Io`).
    *   Walk `abs.ancestors()`: on `Ok(canon)`, capture remaining suffix via `abs.strip_prefix(ancestor)`; on `Err(err)` with `err.kind() == io::ErrorKind::NotFound`, continue upward; on any other `io::Error` (e.g., `PermissionDenied`, `NotADirectory`), return `Err(CoreError::Io(err))` immediately.
    *   Validate suffix components: ignore `Component::CurDir` (`.`), reject `Component::ParentDir` (`..`) and any `RootDir`/`Prefix` with `CoreError::Validation`, and push `Component::Normal` onto the canonicalized ancestor.
    *   Add unit tests covering multi-level non-existent directories under `/tmp` (symlinked on macOS), `.` collapsing in non-existent suffixes, `..` rejection in non-existent suffixes (including trailing `/tmp/new_subdir/..`) vs. `..` resolution in existing prefixes, empty/NUL/trailing-slash/invalid-stem rejection, and non-`NotFound` error propagation (`NotADirectory` via a regular file used as parent directory).

#### 3. `crates/netloom-core/src/README.md` (Modify)
*   **Type / Scope:** Module documentation.
*   **Proposed Changes:** Update the summary of `canonicalize_circuit_path` to reflect its `Result<PathBuf, CoreError>` contract and shared lexical/ancestor-walk validation semantics.

#### 4. `crates/netloom-cli/src/dispatch.rs` (Modify)
*   **Type / Scope:** CLI dual-mode and IPC dispatch client.
*   **Proposed Changes:**
    *   Call `canonicalize_circuit_path(circuit_path)` once at the top of `dispatch_dual_mode`. On `Err(err)`, return `Response::failure(ResponseMeta { mode: ExecutionMode::Headless, revision: 0, dirty: false }, &err)` before attempting IPC or headless dispatch.
    *   Pass the canonicalized `PathBuf` into `try_dispatch_ipc` (annotating `#[cfg_attr(not(unix), allow(unused_variables))]` on the binding so non-Unix builds stay warning-free) so `IpcEnvelope.circuit` reuses it directly.
    *   Add unit/dispatch test verifying invalid **Circuit** paths return `ErrorCode::Validation` or `ErrorCode::Io` rather than falling back to headless mode.

#### 5. `crates/netloom-cli/src/README.md` (Modify)
*   **Type / Scope:** Module documentation.
*   **Proposed Changes:** Update line 72 (`dispatch.rs` error handling) to document that `dispatch_dual_mode` validates the **Circuit** path via `canonicalize_circuit_path` upfront and returns `ErrorCode::Validation` or `ErrorCode::Io` on invalid paths.

#### 6. `crates/netloom-gui/src/session.rs` (Modify)
*   **Type / Scope:** GUI `DocumentSession` and IPC **Circuit** validation.
*   **Proposed Changes:**
    *   Propagate `canonicalize_circuit_path(&store.paths().circuit_yaml)?` in `DocumentSession::new`.
    *   In `DocumentSession::validate_ipc_circuit`, handle `canonicalize_circuit_path(target_board)` errors by returning `Some(Response::failure(meta, &err))` instead of `ErrorCode::CircuitMismatch`.
    *   Add unit test confirming invalid/unreadable IPC target paths return `ErrorCode::Validation` / `ErrorCode::Io` rather than `ErrorCode::CircuitMismatch`.

#### 7. Phase 1 Integration Tests (Modify)
*   **Type / Scope:** Existing integration tests calling `canonicalize_circuit_path`.
*   **Proposed Changes:** Update `canonicalize_circuit_path(...)` callers to unwrap/propagate `Result` in:
    *   `crates/netloom-cli/tests/plugin_bundle.rs`
    *   `crates/netloom-cli/tests/viewport_cli.rs`
    *   `crates/netloom-cli/tests/dual_mode_ipc_cli.rs`
    *   `crates/netloom-cli/tests/mcp_stdio.rs`
    *   `crates/netloom-gui/tests/phase3_agy_gate.rs`
    *   `crates/netloom-gui/tests/phase4_envelope_follower_gui_gate.rs`
    *   `crates/netloom-gui/tests/viewport_steering.rs`
    *   `crates/netloom-gui/tests/live_ipc_roundtrip.rs`

**Phase 1 Checkpoint:** `cargo clippy --workspace --all-targets -- -D warnings && cargo nextest run --workspace`

---

### Phase 2: `Camera`, `Geometry`, & `MinimapTransform` Hardening (`netloom-gui`)

#### 8. `crates/netloom-gui/src/geometry.rs` (Modify)
*   **Type / Scope:** Shared 2D world geometry helpers.
*   **Proposed Changes:** Add `pub fn is_finite(self) -> bool` on `WorldPoint` and `pub fn is_valid(self) -> bool` on `WorldRect` (all four edges finite and `min_x <= max_x && min_y <= max_y`), plus unit tests for finite, `NaN`, `±Inf`, degenerate (`min == max`), and inverted rects.

#### 9. `crates/netloom-gui/src/camera.rs` (Modify)
*   **Type / Scope:** Core 2D camera math and unit tests.
*   **Proposed Changes:**
    *   Make `pan_x`, `pan_y`, and `zoom` private fields on `Camera`; add getters (`pan_x(self) -> f64`, `pan_y(self) -> f64`, `zoom(self) -> f64`).
    *   Define `pub enum CameraError` deriving `thiserror::Error`, `Debug`, `Clone`, `Copy`, `PartialEq`, `Eq` with variants `NonFiniteInput(&'static str)`, `InvalidZoom`, `InvalidZoomFactor`, `ViewportTooSmall`, `InvalidBounds`, and `NonFiniteOutput`.
    *   Add `Camera::try_new(pan_x: f64, pan_y: f64, zoom: f64) -> Result<Self, CameraError>` enforcing finite pan and `zoom` within `MIN_ZOOM_PX_PER_MM..=MAX_ZOOM_PX_PER_MM`.
    *   Convert `pan_by_pixels`, `zoom_at`, `fit_world`, and `focus_rect` to atomic (no-op on error) `Result<(), CameraError>` methods.
    *   Add `Camera::center_on(&mut self, target_world: WorldPoint, viewport_w: f64, viewport_h: f64) -> Result<(), CameraError>` rejecting non-finite inputs (`NonFiniteInput`) and finite viewports `<= 1.0` (`ViewportTooSmall`).
    *   Convert `visible_world_rect(self, viewport_w: f64, viewport_h: f64) -> Result<WorldRect, CameraError>` rejecting non-finite inputs (`NonFiniteInput`), finite viewports `<= 1.0` (`ViewportTooSmall`), and non-finite outputs (`NonFiniteOutput`).
    *   Add exact-boundary unit tests covering `NaN`/`±Inf` in every parameter, `factor <= 0.0`, `zoom` at `1.5 - eps` / `1.5` / `64.0` / `64.0 + eps`, `viewport` at `1.0` / `1.0 + eps` / `NaN`, degenerate vs. inverted/non-finite `WorldRect`, output overflow preserving prior state atomically, `visible_world_rect`, and `center_on`.

#### 10. `crates/netloom-gui/src/minimap.rs` (Modify)
*   **Type / Scope:** Corner minimap transform, painting, and unit tests.
*   **Proposed Changes:**
    *   Replace `MinimapTransform::new` with `MinimapTransform::try_new(world_bounds: WorldRect, width_px: f64, height_px: f64) -> Option<Self>` validating `world_bounds.is_valid()`, finite positive dimensions, finite positive `scale`, and finite `offset_x`/`offset_y` (keeping existing `pub` fields).
    *   Change `MinimapTransform::local_to_world(self, mx: f64, my: f64) -> Option<WorldPoint>` to return `None` when inputs or projected world coordinates are non-finite.
    *   Change `MinimapTransform::viewport_rect_local` to return `Option<(f64, f64, f64, f64)>` using `camera.visible_world_rect(canvas_width, canvas_height).ok()?`.
    *   Update `center_camera_at` to return `Result<(), CameraError>`, delegating to `camera.center_on(target_world, canvas_width, canvas_height)` and removing direct `camera.pan_x`/`pan_y` writes.
    *   Update `paint_minimap` to call `MinimapTransform::try_new` (returning early without painting when `None`) and skip drawing the viewport box when `viewport_rect_local` returns `None`.
    *   Update the two unit tests at lines 404–421 from `Camera { ..., zoom: 1.0 }` to `Camera::try_new(..., MIN_ZOOM_PX_PER_MM)` and add tests for invalid `MinimapTransform::try_new`, `local_to_world`, and `center_camera_at` error propagation.

#### 11. `crates/netloom-gui/src/viewport.rs` (Modify)
*   **Type / Scope:** IPC viewport request handler and unit tests.
*   **Proposed Changes:**
    *   Update `camera_bounds` to read `camera.zoom()` and return `Result<ViewportCameraBounds, CameraError>` via `camera.visible_world_rect(...)`.
    *   Update `build_viewport_state` to return `Result<ViewportStateResult, CameraError>`, mapping `Err(CameraError::ViewportTooSmall)` to `camera: None` and propagating non-`ViewportTooSmall` errors.
    *   In `handle_viewport_request` for `Request::ViewportState`, map `build_viewport_state` `Err(err)` to `Response::failure(meta, &CoreError::Validation(err.to_string()))`.
    *   In `handle_viewport_request` for `Request::ViewportFocus`, compute `focus_rect` and `camera_bounds` on a local `let mut next_camera = *camera;` copy and commit `*camera = next_camera` and `selection.active_block` only after both succeed; map any `CameraError` to `Response::failure(meta, &CoreError::Validation(err.to_string()))`.
    *   Add unit tests verifying `ViewportFocus` with collapsed (`<= 1.0`) or `NaN` viewport returns `ErrorCode::Validation` leaving `camera` and `selection.active_block` unchanged, and `ViewportState` with collapsed (`<= 1.0`) viewport succeeds with `camera: None` while `NaN` viewport returns `ErrorCode::Validation`.

#### 12. `crates/netloom-gui/src/focus.rs` (Modify)
*   **Type / Scope:** Focus-target resolution and camera framing helper.
*   **Proposed Changes:**
    *   Update `apply_focus_target` to run `camera.fit_world(...)` / `camera.focus_rect(...)` *before* mutating `selection`, returning `Result<bool, CameraError>` (`Ok(false)` when target has no geometry, `Ok(true)` when framed and selected, `Err(CameraError)` when framing fails with `selection` unchanged).
    *   Update unit tests in `focus.rs` and verify failed camera focus leaves `selection` untouched.

#### 13. `crates/netloom-gui/src/canvas.rs` (Modify)
*   **Type / Scope:** Main **Sheet Layout** canvas painter.
*   **Proposed Changes:** Replace all direct reads of `camera.pan_x`, `camera.pan_y`, and `camera.zoom` with `camera.pan_x()`, `camera.pan_y()`, and `camera.zoom()`. In `paint_schematic_canvas`, keep the inline `20.0` mm padded visible-world bounds using the getters and return early after painting the background quad if `view_w` or `view_h` is non-finite or `<= 0.0`.

#### 14. `crates/netloom-gui/src/app.rs` (Modify)
*   **Type / Scope:** GPUI `SchematicView` shell and interactive event handlers.
*   **Proposed Changes:**
    *   Add an `Instant`-based warning throttle helper (`Duration::from_secs(5)`, matching `ACCEPT_LOG_INTERVAL` in `crates/netloom-gui/src/ipc.rs`) on `SchematicView` for interactive `CameraError` logging via `eprintln!("netloom-gui: ...")`, suppressing `CameraError::ViewportTooSmall`.
    *   Update `SchematicView::fit_view` to return `bool` and only set `self.initial_fit_done = true` when `fit_world` succeeds.
    *   Update `SchematicView::pan_camera_from_minimap` (`app.rs:423`) to call `MinimapTransform::try_new(...)` (returning early on `None`), pass actual canvas dimensions (removing `.max(1.0)`) into `MinimapTransform::center_camera_at`, and route errors through the throttled logger.
    *   Update `SchematicView::focus_target` to set the status message to `"Target has no placed geometry on canvas"` on `Ok(false)` and route `Err(CameraError)` through the throttled logger without altering status.
    *   Update mouse drag pan, scroll/pinch zoom, keyboard zoom, and direct `camera.zoom` reads to use checked `Camera` methods/getters.

#### 15. Phase 2 Integration Tests (Modify)
*   **Type / Scope:** Existing `netloom-gui` integration tests calling `Camera`, `MinimapTransform`, or `apply_focus_target`.
*   **Proposed Changes:** Update callers to match the new checked/Result/Option signatures in:
    *   `crates/netloom-gui/tests/cli_startup.rs`
    *   `crates/netloom-gui/tests/geometry_and_layout.rs`
    *   `crates/netloom-gui/tests/hud_palette_drawers.rs`
    *   `crates/netloom-gui/tests/fsevents_watcher.rs`
    *   `crates/netloom-gui/tests/router_minimap_selection.rs`
    *   `crates/netloom-gui/tests/phase3_agy_gate.rs` (`Camera` call sites)
    *   `crates/netloom-gui/tests/phase4_envelope_follower_gui_gate.rs` (`Camera` call sites)
    *   `crates/netloom-gui/tests/viewport_steering.rs` (`Camera` call sites)
    *   `crates/netloom-gui/tests/live_ipc_roundtrip.rs` (`MinimapTransform` call sites)

**Phase 2 Checkpoint:** `cargo clippy --workspace --all-targets -- -D warnings && cargo nextest run --workspace`

---

### Phase 3: Orthogonal Net Router & `SceneCache` Hardening (`netloom-gui`)

#### 16. `crates/netloom-gui/src/router.rs` (Modify)
*   **Type / Scope:** Orthogonal A* **Net** router, obstacle map, and unit tests.
*   **Proposed Changes:**
    *   Define `pub const MAX_GRID_COORD: i32 = 1_000_000`, `pub const MAX_FALLBACK_MANHATTAN_CELLS: u64 = 4_096`, and `const MAX_OBSTACLE_BODY_CELLS: u64 = 250_000`.
    *   Add `pub enum GridCoordError { NonFinite, OutOfRange }` (`#[derive(thiserror::Error, Debug, Clone, Copy, PartialEq, Eq)]`) and replace `GridPoint::from_world` with `GridPoint::try_from_world(pt: WorldPoint) -> Result<Self, GridCoordError>`.
    *   Guard `GridPoint::manhattan` with `saturating_add` and replace `GridPoint::step` with `checked_step(self, dir: Dir) -> Option<Self>`.
    *   Harden `ObstacleMap::from_units`: convert `body_bounds` via bounded `floor`/`ceil` grid conversion helpers (preserving exact boundaries tested in `router.rs:1410–1463`, skipping invalid/out-of-range **Units** or bodies with cell area `> MAX_OBSTACLE_BODY_CELLS`), convert `pin_tips` and **Pin**-stem endpoints via `GridPoint::try_from_world` (skipping invalid **Pins**), use `i64` math + `MAX_FALLBACK_MANHATTAN_CELLS` cap in `rasterize_orthogonal_or_line`, derive `global_min`/`global_max` from `world_bounds` when `world_bounds.is_valid()` and both corners pass `GridPoint::try_from_world` (otherwise from valid **Units**/**Pins**, falling back to `GridPoint::new(-WIDE_WINDOW_MARGIN_CELLS, -WIDE_WINDOW_MARGIN_CELLS)..=GridPoint::new(WIDE_WINDOW_MARGIN_CELLS, WIDE_WINDOW_MARGIN_CELLS)`), and use `saturating_sub`/`saturating_add` for `WIDE_WINDOW_MARGIN_CELLS` (`16`).
    *   Harden `astar_orthogonal`: compute `width`/`height` via `i64::from(max) - i64::from(min) + 1`, use `pt.x.abs_diff(min_x)` in `encode`, use `checked_step` before bounds check, and use `saturating_mul(STEP_COST)` (`10`) for heuristics.
    *   Harden `route_single_net` and `fallback_l_path`: use `saturating_sub`/`saturating_add` for `TIGHT_WINDOW_MARGIN_CELLS` (`22`), replace `(goal.x - x).signum()` with `x.cmp(&goal.x)`, keep cell-by-cell `GridEdge` `fallback_l_path` for MST pair spans `<= MAX_FALLBACK_MANHATTAN_CELLS`, and for MST pair spans `> MAX_FALLBACK_MANHATTAN_CELLS`, retain any A*-routed `net_edges` from other pairs on the same **Net**, append O(1) orthogonal `WireSegment`s for the degraded pair (1 segment if collinear, horizontal-then-vertical `(goal.x, start.y)` L-corner otherwise), and attach one deduplicated `FallbackDegraded` diagnostic on `RoutedNet::fallback_diagnostic`.
    *   Add `pub enum RoutingSkipReason { NonFiniteCoordinate, CoordinateOutOfRange, FallbackDegraded }`, `pub struct RoutingDiagnostic { pub net_name: String, pub reason: RoutingSkipReason, pub detail: String }`, `pub fallback_diagnostic: Option<RoutingDiagnostic>` on `RoutedNet`, and `pub diagnostics: Vec<RoutingDiagnostic>` on `RoutingStats` (all deriving `Debug, Clone, PartialEq, Eq`; sorted by `net_name`; first-invalid-**Pin** tie-breaking; `cache_misses` excludes skipped **Nets**).
    *   Enforce whole-**Net** skip in `collect_signal_net_endpoints` and ensure `RouteCache::update_incremental` evicts newly invalid **Nets** from `prev.nets`, collects `routed.fallback_diagnostic` from preserved `RoutedNet` cache hits (`can_reuse == true`), and preserves diagnostics for unchanged skipped/degraded **Nets**.
    *   Add unit tests for exact boundaries (`MAX_GRID_COORD`, `MAX_GRID_COORD + 1`, `NaN`/`±Inf`, `i32::MIN`/`i32::MAX` `manhattan` & A* span, `MAX_OBSTACLE_BODY_CELLS` vs. `+1`, `MAX_FALLBACK_MANHATTAN_CELLS` vs. `+1` tiered fallback including collinear and multi-**Pin** mixed **Nets**, poisoned `world_bounds`, whole-**Net** skip on partial invalid **Pin**, and incremental eviction/degraded carry-forward/recovery).

#### 17. `crates/netloom-gui/src/scene.rs` & `crates/netloom-gui/src/app.rs` (Modify)
*   **Type / Scope:** Scene cache builder (pure) and `SchematicView` diagnostic logging.
*   **Proposed Changes:**
    *   In `scene.rs` (`SceneCache::build_internal`), exclude **Units** whose `bounds` fail `WorldRect::is_valid()` or whose min/max corners fail `GridPoint::try_from_world` from both `world_bounds` and `block_bounds` (`scene.rs:287–295`), keeping existing default valid `world_bounds` if all **Units** are excluded. Keep `scene.rs` free of `eprintln!` side effects.
    *   In `app.rs` (`SchematicView`), track the last logged router diagnostics snapshot and call a transition-logging helper in `SchematicView::new` and `SchematicView::render` to emit an `eprintln!("netloom-gui: ...")` summary only when `routes.stats.diagnostics` transitions to non-empty or changes.

#### 18. `crates/netloom-gui/src/README.md` (Modify)
*   **Type / Scope:** Module documentation.
*   **Proposed Changes:** Update documented APIs and invariants for `geometry.rs` (`WorldPoint::is_finite`, `WorldRect::is_valid`), `camera.rs` (`CameraError`, `try_new`, `center_on`, getters, `ViewportTooSmall` invariant at line 55), `minimap.rs` (`MinimapTransform::try_new`, `Option` returns), `focus.rs` (`apply_focus_target` at line 30), `viewport.rs` (`camera_bounds`, `build_viewport_state` at line 39), `session.rs` (`validate_ipc_circuit` invariant at line 65), and `router.rs` (`GridPoint::try_from_world`, `RoutedNet::fallback_diagnostic`, `RoutingDiagnostic`, `RoutingSkipReason`).

**Phase 3 Checkpoint:** `cargo clippy --workspace --all-targets -- -D warnings && cargo nextest run --workspace`

---

### Verification Plan

*   **Compilation & Linting:** `cargo clippy --workspace --all-targets -- -D warnings`
*   **Unit & Integration Tests:** `cargo nextest run --workspace` (or `cargo test --workspace`), verifying all existing tests plus new boundary tests across `netloom-core`, `netloom-gui`, and `netloom-cli`.
*   **Mutation Testing (`cargo-mutants`):** Run targeted `cargo mutants` passes on `crates/netloom-core/src/path_safety.rs`, `crates/netloom-core/src/ipc.rs`, `crates/netloom-gui/src/camera.rs`, `crates/netloom-gui/src/minimap.rs`, and `crates/netloom-gui/src/router.rs` to verify unit tests kill mutants on the exact-boundary guards (`<= 1.0`, `> 0.0`, `1.5..=64.0`, `MAX_GRID_COORD`, `MAX_OBSTACLE_BODY_CELLS`, `MAX_FALLBACK_MANHATTAN_CELLS`, `NotFound` check).
*   **Manual / macOS Symlink Check:** Verify `canonicalize_circuit_path` unit test resolves `/tmp/<nonexistent_dir>/<circuit>` (with `CircuitPaths::from_path` appending `.circuit.yaml`) to `/private/tmp/<nonexistent_dir>/<circuit>.circuit.yaml` on macOS and rejects `/tmp/<nonexistent_dir>/../<circuit>` and `/tmp/<nonexistent_dir>/..` with `CoreError::Validation`.

---

*Drafted with EGM*
