# netloom-gui/src

## Overview

Core implementation of the native macOS `netloom-gui` desktop application and library (`gpui-kit` + `netloom-core`). It provides KiCad 10 `.kicad_sym` vector geometry transformation and tessellation, snapped `SheetLayout` editing and deterministic auto-placement, incremental cached orthogonal A\* wire routing, hit-testing and Net-illumination selection state, camera projection, GPUI schematic canvas and corner minimap painting, slide-over ERC and Review Pins drawers, Part Details HUD, command palette, unified undo/redo `DocumentSession`, debounced BLAKE3 external file watching, and a single-instance `AF_UNIX` NDJSON IPC server.

## Interface

### Crate Root & CLI Entrypoint
- `[lib.rs:pub mod ...]` Exports `pub mod`s `app`, `camera`, `canvas`, `drawers`, `focus`, `geometry`, `hud`, `ipc`, `launcher`, `layout_state`, `minimap`, `palette`, `router`, `scene`, `selection`, `session`, `viewport`, and `watcher`; `mod overlays;` is crate-private.
- `[main.rs:main]` Binary entrypoint `fn main() -> Result<()>`; accepts optional positional `[main.rs:Cli::circuit]` (defaults to `[main.rs:DEFAULT_FIXTURE_CIRCUIT]`) and optional `[main.rs:Cli::ipc_socket]` (`--ipc-socket`) flag overriding `NETLOOM_IPC_SOCKET`.

### Application View & Window Lifecycle (`app.rs`, private `overlays.rs`)
- `[app.rs:LoadedCircuit]` `pub struct { store: CircuitStore, circuit: Circuit, symbols: SymbolLibrary, layout_state: LayoutState }` with `[app.rs:LoadedCircuit::open]`.
- `[app.rs:SchematicView]` `pub struct` implementing `gpui_kit::Render`, with `[app.rs:SchematicView::new]`, `[app.rs:SchematicView::handle_ipc_wire_request]`, and `[app.rs:SchematicView::render]`.
- `[app.rs:run_app]` / `[app.rs:run_app_with_socket]` Launch the GPUI application, bind keys, open the main window, and start the IPC server and file watcher.
- Crate-internal overlay builders in private `mod overlays`: `[overlays.rs:SchematicView::render_conflict_banner]`, `[overlays.rs:SchematicView::open_command_palette]`, `[overlays.rs:SchematicView::render_part_details_hud]`, and `[overlays.rs:SchematicView::render_active_drawer]`.

### Geometry, Camera & Scene Cache (`geometry.rs`, `camera.rs`, `scene.rs`, `router.rs`)
- `[geometry.rs:SCHEMATIC_GRID_MM]` (`1.27` mm), `[geometry.rs:WorldPoint]`, `[geometry.rs:WorldRect]`, `[geometry.rs:TransformedPin]`, `[geometry.rs:normalize_rotation_deg]`, `[geometry.rs:rotate_step_90]`, `[geometry.rs:snap_to_grid]`, `[geometry.rs:transform_local_point]`, `[geometry.rs:transform_local_vector]`, `[geometry.rs:pin_body_endpoint_local]`, `[geometry.rs:transform_pin]`, `[geometry.rs:tessellate_arc_local]`, `[geometry.rs:tessellate_circle_local]`, `[geometry.rs:tessellate_bezier_local]`, `[geometry.rs:compute_unit_world_bounds]`, `[geometry.rs:angle_between_deg]`.
- `[camera.rs:Camera]` (`pan_x`, `pan_y`, `zoom`) with `MIN_ZOOM_PX_PER_MM` (`1.5`), `MAX_ZOOM_PX_PER_MM` (`64.0`), `MAX_FOCUS_ZOOM_PX_PER_MM` (`16.0`), `DEFAULT_ZOOM_PX_PER_MM` (`6.0`), and methods `world_to_local`, `local_to_world`, `visible_world_rect`, `pan_by_pixels`, `zoom_at`, `fit_world`, and `focus_rect`.
- `[scene.rs:SceneCache]` with `build`, `rebuild_incremental`, `hit_test`, `hit_test_pin`, `hit_test_net`, `hit_test_unit`, `units_in_rect`, `units_with_components_in_rect`, plus `[scene.rs:PowerSymbolKind]`, `[scene.rs:RenderedGraphic]`, `[scene.rs:RenderedPin]`, `[scene.rs:UnitScene]`, and `[scene.rs:BlockRegion]`.
- `[router.rs:RouteCache]` with `build_all`, `update_incremental`, `hit_test_net`, plus `[router.rs:ROUTE_GRID_MM]`, `[router.rs:GridPoint]`, `[router.rs:WireSegment]`, `[router.rs:RoutedPinEndpoint]`, `[router.rs:RoutedNet]`, and `[router.rs:RoutingStats]`.

### Canvas & Minimap Painting (`canvas.rs`, `minimap.rs`)
- `[canvas.rs:CanvasPaintState]` and `[canvas.rs:paint_schematic_canvas]` Render the schematic world onto a GPUI `Window`.
- `[minimap.rs:MINIMAP_WIDTH_PX]` (`240.0`), `[minimap.rs:MINIMAP_HEIGHT_PX]` (`158.0`), `[minimap.rs:MinimapTransform]` (`new`, `world_to_local`, `local_to_world`, `viewport_rect_local`, `center_camera_at`), `[minimap.rs:MinimapPaintState]`, and `[minimap.rs:paint_minimap]`.

### Selection, Focus, Palette, HUD, Launcher & Drawers (`selection.rs`, `focus.rs`, `palette.rs`, `hud.rs`, `launcher.rs`, `drawers.rs`)
- `[selection.rs:PinRef]`, `[selection.rs:HitTarget]`, and `[selection.rs:SelectionState]` (`clear`, `is_empty`, `set_highlights`, `clear_highlights`, `has_any_illumination`, `is_net_illuminated`, `is_unit_highlighted`, `select_unit`, `select_units_marquee`, `select_pin`, `illuminate_net`, `apply_click`, `unit_touches_illuminated_net`, `should_dim_unit`, `should_dim_net`, `prune_for_circuit`).
- `[focus.rs:FocusTarget]`, `[focus.rs:format_unit_display_refdes]`, `[focus.rs:resolve_erc_diagnostic_target]`, `[focus.rs:resolve_review_pin_target]`, `[focus.rs:focus_target_bounds]`, and `[focus.rs:apply_focus_target]`.
- `[palette.rs:PaletteGroup]`, `[palette.rs:ThemeChoice]`, `[palette.rs:PaletteAction]`, `[palette.rs:PaletteEntry]`, and `[palette.rs:PaletteIndex]` (`build`, `entries`, `grouped`, `search`).
- `[hud.rs:assembly_bucket_label]`, `[hud.rs:UnitSummaryRow]`, `[hud.rs:PinConnectionRow]`, `[hud.rs:SourcingProjection]`, and `[hud.rs:PartDetailsProjection]` (`from_selection`, `for_component` — pure in-memory projection with zero filesystem I/O).
- `[launcher.rs:LaunchError]`, `[launcher.rs:ValidatedLocalDatasheet]`, `[launcher.rs:ValidatedExternalUrl]`, `[launcher.rs:validate_local_datasheet]`, `[launcher.rs:validate_external_url]`, `[launcher.rs:launch_local_datasheet_async]`, and `[launcher.rs:launch_external_url_async]`.
- `[drawers.rs:ActiveDrawer]`, `[drawers.rs:ErcFilter]`, `[drawers.rs:ReviewPinFilter]`, `[drawers.rs:ReviewPinCounts]`, `[drawers.rs:WaiverDraft]`, `[drawers.rs:NewReviewPinDraft]`, `[drawers.rs:ReplyReviewPinDraft]`, `[drawers.rs:DrawerState]` (lifecycle, filtering, waiver, review-pin add/reply/resolve methods), `[drawers.rs:default_review_target_for_selection]`, and `[drawers.rs:describe_review_target]`.

### Document Session, Layout State, IPC, Viewport & File Watcher (`layout_state.rs`, `session.rs`, `viewport.rs`, `ipc.rs`, `watcher.rs`)
- `[layout_state.rs:LayoutState]` (`from_circuit`, `layout`, `is_dirty`, `version`, `placement`, `snapshot`, `set_unit_positions_snapped`, `move_units_by`, `commit_drag_snapshot`, `rotate_units`, `undo`, `redo`, `save`, `sync_with_circuit`, `replace_layout`, `set_dirty`) and `[layout_state.rs:ensure_all_units_placed]`.
- `[session.rs:ExternalSyncAction]`, `[session.rs:UndoHistory]`, and `[session.rs:DocumentSession]` (`new`, `open`, `canonical_circuit_path`, `is_dirty`, `is_circuit_dirty`, `scene_refresh_count`, `last_synced_hashes`, `external_conflict`, `external_reload_count`, `check_external_disk_changes`, `apply_disk_check`, `resolve_conflict_reload`, `resolve_conflict_keep_local`, `rebuild_scene`, `rebuild_scene_full`, `commit_layout_drag`, `rotate_units`, `record_circuit_edit`, `handle_ipc_wire_request`, `validate_ipc_circuit`, `handle_ipc_envelope`, `handle_ipc_request`, `undo`, `redo`, `save_to_disk`, `export_handoff`).
- `[viewport.rs:DEFAULT_VIEWPORT_WIDTH_PX]` (`1440.0`), `[viewport.rs:DEFAULT_VIEWPORT_HEIGHT_PX]` (`900.0`), `[viewport.rs:camera_bounds]`, `[viewport.rs:build_viewport_state]`, `[viewport.rs:handle_live_ipc_wire_request]`, and `[viewport.rs:handle_viewport_request]`.
- `[ipc.rs:MAX_IPC_LINE_BYTES]` (`16 MiB`), `[ipc.rs:IpcCommand]`, `[ipc.rs:IpcBindError]`, `[ipc.rs:IpcSocketLock]`, `[ipc.rs:BoundIpcListener]`, `[ipc.rs:bind_single_instance_listener]`, `[ipc.rs:handle_ipc_connection]`, `[ipc.rs:IpcRuntime]`, and `[ipc.rs:start_gpui_ipc_server]`.
- `[watcher.rs:DEFAULT_DEBOUNCE_MS]` (`150`), `[watcher.rs:WatchedFileKind]`, `[watcher.rs:CircuitFileHashes]`, `[watcher.rs:ExternalDiskSnapshot]`, `[watcher.rs:DiskCheckOutcome]`, `[watcher.rs:ExternalConflict]`, `[watcher.rs:inspect_disk_changes]`, `[watcher.rs:event_touches_watched_circuit]`, `[watcher.rs:CircuitFileWatcher]`, `[watcher.rs:WatcherRuntime]`, and `[watcher.rs:start_gpui_file_watcher]`.

## Invariants

- **Coordinate Transform & Grid Snapping**:
  - `[geometry.rs:transform_local_point]` applies `mirror_x`/`mirror_y` in local Y-up space, CCW rotation (`[geometry.rs:normalize_rotation_deg]` in `[0, 360)`), then Y-up to Y-down conversion and translation by `(placement.x, placement.y)`.
  - `[geometry.rs:snap_to_grid]` snaps `value` to the nearest `grid_mm` (returning `value` unchanged when `grid_mm <= 0.0`) and normalizes `-0.0` to `+0.0`; callers such as `[layout_state.rs:LayoutState::set_unit_positions_snapped]` supply `SCHEMATIC_GRID_MM` (`1.27` mm) and mutate, mark dirty, and increment `version` only when delta exceeds `1e-6`.
  - `[layout_state.rs:ensure_all_units_placed]` preserves all existing placements and places unplaced units deterministically on the snapped grid (`MAX_COLS_PER_BLOCK=4`, `MAX_BLOCKS_PER_ROW=3`, `AUTO_COL_PITCH_MM=33.02`, `AUTO_ROW_PITCH_MM=27.94`, `BLOCK_GAP_MM=30.48`).
- **Scene, Routing & Hit-Testing**:
  - `[router.rs:collect_signal_net_endpoints]` collects all visible (`!pin.hide`), non-power-rail `PinState::Connected` pins; `[router.rs:RouteCache::build_all]` and `[router.rs:RouteCache::update_incremental]` route only nets with `>= 2` endpoints.
  - `[router.rs:RouteCache::update_incremental]` reuses a cached net verbatim (preserving `route_version`) only when its endpoints are unchanged, none are in `changed_units`, and no segment intersects any changed unit's `body_bounds.padded(0.15)` or unrelated visible pin stem padded by `0.15` (`[router.rs:net_collides_with_units]`).
  - `[router.rs:ObstacleMap::edge_step_cost]` forbids foreign nets from overlapping collinear edges, entering blocked body/stem cells, foreign pin tips, or foreign corners; perpendicular foreign crossings incur `CROSSING_PENALTY` (`35`). `[router.rs:route_single_net]` runs Prim's Manhattan MST + orthogonal A\* (`MAX_ASTAR_EXPANSIONS = 60_000`, `total_states <= 2_000_000`) with an orthogonal L-path fallback (`[router.rs:fallback_l_path]`).
  - `[scene.rs:SceneCache::hit_test]` enforces strict hit priority `Pin -> Net -> Unit`; `[scene.rs:SceneCache::hit_test_unit]` and `[scene.rs:SceneCache::hit_test_pin]` iterate units in reverse paint order so topmost units win.
- **Camera, Canvas & Overlay Occlusion**:
  - `[camera.rs:Camera::zoom_at]` clamps zoom to `[1.5, 64.0]` while preserving the world anchor point; `[camera.rs:Camera::focus_rect]` clamps zoom to `[1.5, 16.0]`; `fit_world` and `focus_rect` return early without mutation when `viewport_w <= 1.0 || viewport_h <= 1.0`.
  - `[canvas.rs:paint_schematic_canvas]` paints in fixed 7-layer z-order (background, adaptive grid capped at 400 lines/axis, block backdrops, non-illuminated nets, units/pins/labels, illuminated nets + badge, marquee) and culls against `visible_world.padded(20.0)`.
  - `[overlays.rs:occlude_overlay]` and `[app.rs:SchematicView::render]` call `.occlude()` and `cx.stop_propagation()` on floating overlays, HUD bars, and the corner minimap so pointer/scroll/pinch input does not bleed through to the canvas.
- **Selection, Drawers & Escape Precedence**:
  - `[selection.rs:SelectionState::clear_highlights]` clears highlights and `illuminated_net` while preserving `selected_units`, `selected_component`, `selected_pin`, and `active_block`. `[selection.rs:SelectionState::prune_for_circuit]` drops stale references after circuit mutations or reloads.
  - `[drawers.rs:DrawerState]` allows at most one slide-over drawer open at a time (`active_drawer: Option<ActiveDrawer>`). `[app.rs:SchematicView::handle_escape]` dismisses inline drafts first, then the active drawer (`[drawers.rs:DrawerState::dismiss_escape]`), and clears canvas selection/drag/status only when no drawer or draft was open.
  - `[launcher.rs:validate_local_datasheet]` enforces relative-only paths (no `Component::Prefix` or `Component::RootDir`), normalizes an empty `board_dir` to `.`, requires canonical containment inside `board_dir`, requires a regular file, and requires an ASCII case-insensitive `.pdf` extension on the canonical path. `[launcher.rs:validate_external_url]` trims outer whitespace, rejects internal Unicode whitespace/control characters, and uses `url::Url::parse` to require an `http` or `https` scheme with a non-empty host. `[app.rs:StatusMessageState]` guards asynchronous HUD status updates with a monotonic generation token so stale launches cannot overwrite newer status messages.
- **Session Undo/Dirty Tracking, External Sync & IPC**:
  - `[session.rs:DocumentSession::is_dirty]` is true iff `circuit_dirty || layout_state.is_dirty()`. `[session.rs:UndoHistory::push]` clears `redo_stack` and invalidates `saved_depth` when branching past a saved state.
  - `[session.rs:DocumentSession::apply_disk_check]` suppresses unchanged BLAKE3 hashes; if `is_dirty()`, preserves in-memory edits and records `ExternalConflict` instead of reloading; if clean, reloads from disk, resets `undo_history`, and increments `external_reload_count`.
  - `[session.rs:DocumentSession::validate_ipc_circuit]` canonicalizes `envelope.circuit` and rejects mismatches against `canonical_circuit_path` with `ErrorCode::CircuitMismatch`. `[viewport.rs:handle_live_ipc_wire_request]` validates the board path before routing viewport requests to `[viewport.rs:handle_viewport_request]` and all other requests to `[session.rs:DocumentSession::handle_ipc_request]`.
  - `[ipc.rs:bind_single_instance_listener]` acquires a non-blocking exclusive `File::try_lock()` on `ipc_lock_path(&sock_path)` before unlinking any stale socket (propagating non-`NotFound` errors), returning `IpcBindError::AlreadyRunning` on contention, applying `0o700` only to newly created parent directories without modifying existing parents, and enforcing `0o600` on the socket.
  - `[watcher.rs:inspect_disk_changes]` reads all three sibling board files (`circuit_yaml`, `symbols_kicad_sym`, `layout_yaml`) under a single shared advisory lock before hashing, returning `DiskCheckOutcome::Unchanged` without parsing when hashes match `last_synced`.

## Side Effects

- **Disk I/O & Advisory File Locking**:
  - `[app.rs:LoadedCircuit::open]` and `[session.rs:DocumentSession::open]` read board files from disk via `CircuitStore`.
  - `[session.rs:DocumentSession::save_to_disk]` writes dirty `circuit.yaml` and/or `layout.yaml` via `CircuitStore` / `[layout_state.rs:LayoutState::save]` and re-reads written files (`std::fs::read`) to update `last_synced_hashes`.
  - `[session.rs:DocumentSession::handle_ipc_request]` writes `symbols.kicad_sym` on successful `Request::SymbolRefresh`, writes dirty files on `Request::Save` and on successful `Request::Batch { save: true, .. }` (keeping the in-memory commit and returning an explicit partial-failure error with the new `revision` and `dirty: true` if `save_to_disk` fails), and exports KiCad handoff artifacts on `Request::Export` (`[session.rs:DocumentSession::export_handoff]`). `[viewport.rs:handle_live_ipc_wire_request]` and `[app.rs:SchematicView::handle_ipc_wire_request]` prune selection and refresh ERC drawers whenever `circuit.revision` advances (including after a partial-failure batch save).
  - `[watcher.rs:acquire_shared_lock_if_possible]` creates/opens `paths.lock_file` and acquires `File::lock_shared()` for `[watcher.rs:CircuitFileHashes::read_from_disk]` and `[watcher.rs:inspect_disk_changes]`.
- **OS Watchers, Unix Sockets & Subprocesses**:
  - `[watcher.rs:CircuitFileWatcher::start]` registers a non-recursive OS filesystem watcher via `notify_debouncer_mini` on the board's parent directory; `[watcher.rs:start_gpui_file_watcher]` spawns foreground and background GPUI async tasks that deliver disk-check outcomes to `SchematicView::handle_disk_check_outcome`.
  - `[ipc.rs:bind_single_instance_listener]` creates missing parent dirs (`0o700`), creates/exclusively locks `ipc.lock`, unlinks stale sockets, binds `AF_UNIX` `UnixListener` (`0o600`); `[ipc.rs:IpcSocketLock::drop]` removes `sock_path` from the filesystem. `[ipc.rs:start_gpui_ipc_server]` owns the shutdown broadcast channel, background accept task (with transient error retry/backoff), and foreground GPUI dispatcher task inside `IpcRuntime`.
  - `[launcher.rs:launch_local_datasheet_async]` and `[launcher.rs:launch_external_url_async]` spawn a dedicated `"netloom-open"` OS thread using `open::that_detached` (`ShellExecuteW`) on Windows and `open::commands` with `Stdio::null()`, a 1.5s per-candidate grace window, and same-thread child reaping on Unix.
- **In-Memory Database, UI & Global State**:
  - `[session.rs:DocumentSession]` maintains an in-memory SQLite `CircuitProjection` (`:memory:`) synchronized on init, edits, undo/redo, and reloads.
  - `[drawers.rs:DrawerState]` mutates `Circuit` via `netloom_core::engine::execute(..., ExecutionMode::Ipc)` for ERC waivers and Review Pin add/reply/resolve actions.
  - `[app.rs:run_app_with_socket]` initializes the GPUI application, binds keys, opens a native OS window, stores `IpcRuntime` and `WatcherRuntime` in GPUI globals (`cx.set_global`), and logs startup failures to stderr (`eprintln!`). `[canvas.rs:paint_schematic_canvas]` and `[minimap.rs:paint_minimap]` issue GPUI draw and text-shaping calls to `Window`.

## Verification

- Run: `cargo test -p netloom-gui`
