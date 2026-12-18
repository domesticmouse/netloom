# GPUI Kit Capabilities, API, and Gaps

> **Historical research note:** Pre-implementation research carried over from `gpui-kit-exploration`. See [`docs/spec.md`](../spec.md) and [`docs/adr/`](../adr/) for the implemented Netloom architecture.

**Research date:** 2026-12-16  
**Target crate:** `gpui-kit` `1.0.0` ([crates.io](https://crates.io/crates/gpui-kit), [GitHub `longbridge/gpui-kit`](https://github.com/longbridge/gpui-kit), [docs](https://gpui-kit.com))  
**Local environment verified:** `rustc 1.100.0 (0ef1bc386 2026-11-09)`, `cargo 1.100.0`, macOS 27.2.1 (`aarch64-apple-darwin`), Xcode Command Line Tools at `/Applications/Xcode.app/Contents/Developer`.

---

## 1. Crate & Build Reality

### Version, License, and Maintenance
- **Latest version:** `gpui-kit = "1.0.0"`, published `2026-12-14` (`crates.io/api/v1/crates/gpui-kit`).
- **License:** `Apache-2.0` (`crates/kit/Cargo.toml`, `LICENSE-APACHE`).
- **Repository & ownership:** [`longbridge/gpui-kit`](https://github.com/longbridge/gpui-kit), extracted from and maintained alongside the commercial Longbridge Pro desktop app (`README.md`).
- **Release cadence & traction:** Very active — weekly releases on Mondays (`0.6.6` → `0.13.0` → `1.0.0` between September and December 2026), ~956k total downloads and ~945k recent downloads on crates.io.
- **Edition & MSRV:** Workspace uses `edition = "2024"` (`Cargo.toml`). No `rust-version` (MSRV) field is declared in crates.io metadata (`rust_version: null`); CI runs on `stable` (`actions-rust-lang/setup-rust-toolchain@v1` in `.github/workflows/ci.yml`), with `nightly-2026-10-31` used only for `wasm32` multithreaded (`web-threads`) builds. Our local `rustc 1.100.0` satisfies Rust 2024 edition and stable requirements cleanly.

### Unified Facade & Underlying `gpui` Dependency
`gpui-kit` is designed as a **single-dependency facade** (`crates/kit/src/lib.rs`, `README.md`): applications depend only on `gpui-kit = "1"` and import `use gpui_kit::*;`, reaching layers as `gpui_kit::component`, `gpui_kit::base`, `gpui_kit::assets`, and `gpui_kit::platform`.

- **Default engine (`gpui-pre` feature, on by default):** Pins the standalone official GPUI crates strictly:
  - `gpui = "=0.3.0"`
  - `gpui_platform = "=0.3.0"` (features: `font-kit`, `wayland`, `runtime_shaders`; `x11` added via default `x11` feature on Linux/FreeBSD)
  - `gpui_platform_web = "=0.3.0"` (wasm32)
  - `gpui-pre-macros = "=0.3.16"` (aliased as `gpui_macros`) — intentionally used instead of official `gpui-macros` so derives like `#[derive(Action)]`, `#[derive(IntoElement)]`, and `#[gpui_kit::test]` expand to `::gpui_kit::` rather than `::gpui::`, avoiding a separate `gpui` dependency (`Cargo.toml` lines 75–84, `crates/kit/src/lib.rs` lines 108–119).
- **Optional alternative engine (`gpui-fast` feature):** Selects Longbridge's [`gpui-fast`](https://github.com/longbridge/gpui-fast) `0.1.23` (`gpui-fast`, `gpui-fast-platform`, `gpui-fast-web`), which adds retained subtree replay and native overlay support for `gpui-webview`. Switching requires `default-features = false, features = ["gpui-fast", "component", "assets"]` if you want to avoid compiling upstream `gpui` alongside it (`README.md` lines 143–153).
- **Layered crate architecture:**
  - `gpui-base` (`1.0.0`, always enabled): unstyled interaction behavior, state machines, motion, AccessKit a11y, `Root`, `UndoHistory`, `plot` primitives.
  - `gpui-component` (`1.0.0`, default-on `component` feature): 75+ styled desktop components, themes, `DataTable`, `Dock`, `Editor`, `Chart`.
  - `gpui-kit-assets` (`1.0.0`, default-on `assets` feature): bundled Lucide SVG icons (`gpui_kit::assets::Assets`). Without `.with_assets(gpui_kit::assets::Assets)`, component icons render blank (`crates/kit/src/lib.rs` line 34).

### Cargo, macOS, and Build Quirks
- **macOS build requirements:** Uses `gpui_platform` (Metal shaders compiled at runtime via `runtime_shaders` feature) plus `objc2` `0.6`, `objc2-app-kit` `0.3`, `objc2-foundation` `0.3`, and `core-text = "=21.0.0"` (`crates/component/Cargo.toml` lines 217–231). Requires Xcode / macOS SDK (present on this machine).
- **Debug-mode runtime performance quirk:** Unoptimized `gpui`, `taffy`, `resvg`, `ttf-parser`, `ropey`, and `tree-sitter` make debug builds noticeably sluggish. `longbridge/gpui-kit`'s own root `Cargo.toml` (lines 150–193) explicitly configures `[profile.dev]` with `debug = "limited"`, `split-debuginfo = "unpacked"`, and `[profile.dev.package]` with `opt-level = 3` for `gpui`, `gpui_platform`, `gpui_platform_apple`, `taffy`, `resvg`, `ttf-parser`, `ropey`, `tree-sitter`, `gpui_sum_tree`, etc. Our prototypes should mirror this `[profile.dev.package]` block.
- **Built-in testing & automation features:**
  - `test-support`: enables `#[gpui_kit::test]` and `gpui_kit::test` headless UI integration testing (pointer/keyboard simulation, focus/layout/a11y assertions).
  - `driver`: enables `gpui_kit::driver` (`GPUI_KIT_DRIVER=stdin`), an in-process automation and screenshot driver for debug builds on macOS/Linux (`docs/DRIVER.md`, `crates/kit/Cargo.toml` lines 36–47).
- **Exact-pin warning (`=0.3.0`):** Because `gpui-kit` pins `gpui = "=0.3.0"`, adding third-party GPUI crates that expect a different `gpui` minor/patch version will cause duplicate-crate type mismatches. Depend on `gpui-kit` alone whenever possible.
- **Syntax highlighting feature choices:** `tree-sitter` (plus per-language `tree-sitter-*` or `tree-sitter-languages`) is opt-in and pulls C grammars; `syntect` is a lighter opt-in alternative (~200 languages, regex/line-based, no folding/AST). When both are enabled, `tree-sitter` wins (`crates/component/Cargo.toml` lines 26–32).

---

## 2. Component & Layout Catalog

Verified against `crates/component/src/lib.rs`, `crates/base/src/lib.rs`, and `skills/gpui-kit/SKILL.md`.

| Area | Available in `gpui-kit` (`gpui_kit::component::*`) | Strength / Maturity | Notable Gaps or Caveats |
| --- | --- | --- | --- |
| **Tables / Data Grids** | `table::{DataTable, TableState, TableDelegate, Column, ColumnGroup}` + simpler `table::Table`; `virtual_list::{v_virtual_list, h_virtual_list}` | **Strong.** Virtualized rows & columns, frozen/fixed left/right columns, multi-level group headers, resizable + double-click auto-fit (`fit_column`), draggable column reorder, single & multi-column sort hooks (`perform_sort`, `perform_multi_sort`), row/column/cell selection, keyboard nav (arrows, Home/End, PageUp/PageDown), right-click context menus, skeleton loading, `load_more`. | **No built-in inline cell editing, column filtering, row grouping/folding, or multi-row range selection.** The repo's own `crates/kit/examples/data_table_workflows.rs` demonstrates that filtering, collapsible row groups, and inline cell editing (embedding an `Entity<InputState>` in `render_td`) must be implemented by the application's `TableDelegate`. |
| **Trees / Outlines** | `tree::{Tree, TreeState, TreeItem, TreeEntry, TreeEvent}` (backed by `gpui_base::Tree` using `uniform_list`) | **Moderate.** Virtualized flat rendering via `uniform_list`, keyboard nav (Up/Down/Left/Right), expand/collapse (`TreeEvent::Expanded`/`Collapsed`), lazy folders (`.folder(true)`), per-row context menus, disabled rows, drag-friendly click handling (mouse-down drag doesn't spuriously select/toggle). | **Single selection only** (`selected_ix: Option<usize>` in `crates/base/src/tree.rs`). No built-in multi-select, no built-in drag-and-drop reparenting (apps attach GPUI `on_drag`/`on_drop` manually), no built-in filter/search or multi-column tree-table. |
| **Split Panes & Docking** | `resizable::{h_resizable, v_resizable, resizable_panel, resize_handle, ResizableState}` and `dock::{DockArea, DockSkin, DockAreaState, Panel, PanelRegistry, TabGroup, PaneTree}` | **Very strong.** Nested horizontal/vertical splits, fixed-size panels (`ResizablePanel::fixed`), full IDE-style docking with left/right/bottom collapsible edge docks, draggable tabs, zoom/close actions, and **serializable layout persistence** (`DockAreaState`, `PanelRegistry`). | `DockArea` requires implementing both `BasePanel` (`gpui_base::dock::Panel`) and `component::dock::Panel` + registering panels in `PanelRegistry` for persistence — higher ceremony than `h_resizable`/`v_resizable` for simple 2–3 pane layouts. |
| **Forms & Inputs** | `input::{Input, InputState, Textarea, TextareaState, Editor, EditorState, NumberInput, OtpInput}`, `checkbox::Checkbox`, `switch::Switch`, `radio::{Radio, RadioGroup}`, `slider::{Slider, SliderState}`, `color_picker::ColorPicker`, `time::{calendar, date_picker, time_field}`, `form::{v_form, h_form, field}`, `speech::SpeechButton` | **Very strong.** Single-line, multi-line, masked/password, numeric stepper (`decimal` feature), inline tokens, spell-check hooks, native context menus, auto-grow textareas, full form grid layout. | Form validation is application-driven (no declarative schema/form-state validator); `InputState`, `TextareaState`, `EditorState`, and `OtpState` are distinct entity types (unified via `AnyInputState` when needed). |
| **Select / Combobox** | `select::{Select, SelectState}`, `combobox::{Combobox, ComboboxState}`, `searchable_list`, `list::{List, ListState, ListDelegate}` | **Strong.** Dropdown select, searchable combobox, virtualized searchable list with keyboard navigation and reconciliation on item updates. | Multi-select tag comboboxes require composing `Combobox` + `Tag` in app code rather than a single turnkey multi-value combobox. |
| **Tabs** | `tab::{Tab, TabBar, TabVariant}` (including `Folder` variant, overflow menu, sliding active indicator) | **Strong.** Polished native look, overflow handling, integrates with `Dock` or standalone `TabBar`. | Stateless `TabBar` expects the parent view to own the active tab index and render the active pane. |
| **Modals, Drawers & Popovers** | `dialog::Dialog`, `alert_dialog` (`WindowExt::open_dialog`, `open_alert_dialog`), `sheet::Sheet` (`open_sheet` side drawer), `popover::Popover`, `hover_card::HoverCard`, `tooltip::Tooltip`, `menu::{PopupMenu, DropdownMenu}`, `native_menu::NativeMenu` (macOS AppKit `NSMenu`) | **Very strong.** Managed by `gpui_base::Root` overlay stack; built-in `FocusTrapElement` on `Dialog`/`Sheet`; real macOS `NSMenu` support via `NativeMenu`. | Requires using `gpui_kit::open_window` (which mounts `base::Root`) and calling `gpui_kit::init(cx)` first, or `WindowExt` overlay calls will not render. |
| **Command Palette** | `command::{Command, CommandState, CommandGroup}` | **Strong.** Dedicated command palette component with grouped commands, filtering, keyboard navigation, and `kbd::Kbd` shortcut display. | Application supplies command items/actions and opens it inside a `Dialog` or `Popover`. |
| **Badges, Pills & Feedback** | `badge::Badge`, `tag::Tag` (closable), `marker::Marker`, `alert::Alert`, `progress::{Progress, ProgressCircle}`, `spinner::Spinner`, `skeleton::Skeleton`, `shimmer::ShimmerText`, `empty::Empty`, `avatar::Avatar`, `description_list::DescriptionList` | **Strong.** Covers status badges, pills/tags, inline markers, loading skeletons, and key-value inspector panels. | — |
| **Notifications** | `notification::Notification` via `WindowExt::push_notification` (backed by `gpui_base::toast`) | **Strong.** Toast stack managed by `Root`, supports variants, actions, and auto-dismiss. | — |
| **Scroll Views** | `scroll::{ScrollableElement, Scrollbar, ScrollbarMode}`, `gpui_base::{ScrollBounce, ScrollableMask}`, `virtual_list`, `message_scroller::MessageScroller` | **Strong.** Custom overlay/always-visible scrollbars, macOS-native `NSScrollView`-like bounce on trackpad gestures (`ScrollBounce`), horizontal wheel chaining (`ScrollableMask::vertical_wheel`), variable-height `VirtualList`. | Standard GPUI scroll containers are 1D/2D pixel-offset viewports without built-in zoom/camera transforms (see Section 3). |
| **Theming** | `theme::{Theme, ThemeColor, ThemeMode, ThemeRegistry, ActiveTheme}` (`cx.theme()`) + 20+ bundled JSON themes in `themes/` (Catppuccin, Tokyo Night, Gruvbox, Solarized, macOS Classic, etc.) | **Very strong.** Comprehensive semantic tokens (`primary`, `background`, `foreground`, `border`, `muted`, chart/syntax colors), light/dark mode switching, JSON schema (`.theme-schema.json`), live theme switching. | — |
| **Keyboard Shortcuts & Focus** | GPUI `actions!`, `cx.bind_keys`, `key_context`, `on_action`, `FocusHandle`, `track_focus`, `FocusTrapElement`, AccessKit a11y roles/names/states | **Strong.** Scoped key contexts prevent shortcut collisions across panels; `FocusTrapElement` keeps Tab inside modals/drawers; `gpui_kit::actions!` macro works without a direct `gpui` dependency. | Requires explicit `FocusHandle` plumbing on every interactive view and `track_focus` on containers; missing `key_context` or focus causes silent action misses. |
| **Rich Content & Charts** | `text::TextView` (Markdown & HTML), `diff::Diff` (unified/Git diffs), `chart::{AreaChart, BarChart, LineChart, PieChart, RadarChart}`, `plot::Plot` (`#[derive(IntoPlot)]`, including `Sankey`), `grid_layout::GridLayout` (draggable dashboard grid) | **Strong for dashboards/docs.** Native GPU-rendered Markdown, diffs, and standard statistical charts. | **No node-graph, schematic, CAD, or pan/zoom canvas widget.** `plot` is aimed at statistical charts (axes/scales/series), not arbitrary interactive diagrams. |

---

## 3. Custom Canvas & Vector Drawing

### How Raw GPUI Primitives Compose with `gpui-kit`
Because `gpui-kit` re-exports all of `gpui` (`=0.3.0`) at the crate root, custom drawing composes seamlessly inside any `gpui-kit` layout (`DockArea`, `h_resizable`, `TabBar`, `Dialog`, `div()`). Two official patterns are used inside `gpui-kit` itself:

1. **`canvas(prepaint, paint)` inside an interactive `div()`** — demonstrated in `examples/brush/src/main.rs` (lines 197–250):
   - Wrap `canvas(...)` in a `div().id("canvas").size_full().on_mouse_down(...).on_mouse_move(...).on_mouse_up(...).on_scroll_wheel(...)`.
   - Use `.on_prepaint(|bounds, _, cx| ...)` to record `Bounds<Pixels>` so mouse coordinates (`event.position - bounds.origin`) map into canvas-local space.
   - Inside the paint closure, draw vector strokes/fills with `PathBuilder::stroke(width)` / `PathBuilder::fill()` (`move_to`, `line_to`, `curve_to`, `cubic_bezier_to`, `arc_to`, `add_polygon`, `close`, `dash_array`) and `window.paint_path(path, color)`, plus `window.paint_quad(...)`, `window.paint_svg(...)`, and `window.paint_image(...)`.
2. **Custom `Element` trait (`request_layout`, `prepaint`, `paint`)** — demonstrated in `crates/base/src/plot/element.rs` and `skills/gpui-kit/references/gpui/element-api.md`:
   - Gives full control over occlusion-aware hitboxes (`window.insert_hitbox(bounds, HitboxBehavior::Normal)`), element-scoped persistent state (`window.with_element_state` / `window.use_keyed_state`), clipping (`window.with_content_mask`), and hybrid child overlays (`overlay.prepaint_as_root(...)` + `overlay.paint(...)`) so standard `gpui-kit` tooltips/popovers/badges can float cleanly over custom vector graphics.
   - **Critical performance detail from `crates/base/src/plot/element.rs` (lines 167–169):** On mouse move / hover inside a custom element, call `cx.notify(view)` (where `view = window.current_view()`), **never** `window.refresh()`, which invalidates every sibling view's cache on every pixel of pointer motion.

### Text Layout & Shaping on a Canvas
Verified in `crates/base/src/plot/label.rs`:
- GPUI exposes `window.text_system().shape_line(text, font_size, &[TextRun { ... }], None) -> ShapedLine`.
- `ShapedLine::width()` provides exact measurement before painting, and `line.paint(origin, line_height, window, cx)` paints crisp GPU-cached glyphs at arbitrary canvas coordinates.
- However, **GPUI text shaping is axis-aligned (horizontal)** — `ShapedLine::paint` does not take a rotation matrix (vertical/90° schematic pin labels either need to be drawn as vector/SVG paths or kept horizontal).

### Honest Assessment: Where `gpui-kit` + `gpui` Shines vs. Fights Back for Circuit / Schematic / Graph Visualization

**Where it shines:**
- **120 FPS GPU rendering of quads, rounded rects, crisp text, and moderate vector scenes** with zero DOM/WebView bridge overhead.
- **Seamless hybrid UI:** Floating `gpui-kit` popovers, context menus, property inspectors, `DataTable` BOMs, and `Editor` panes compose directly beside or over a custom `Element`/`canvas` in the same Metal frame, sharing `cx.theme()` tokens and `FocusHandle`/action routing.
- **Occlusion-aware hit-testing at the viewport boundary:** `Hitbox::is_hovered(window)` automatically respects `Dialog`, `Popover`, and `PopupMenu` overlays above the canvas (`crates/base/src/plot/element.rs` line 117).

**Where it fights back (and what you must build yourself):**
1. **No GPU camera / 2D transform stack for arbitrary paths:** As explicitly documented in `crates/base/src/plot/path_cache.rs` (lines 26–27): *"A finished `Path` can no longer be moved, so a path is reused only while the shape stays at the same origin."* `TransformationMatrix` exists in GPUI (used for `window.paint_svg` in `crates/shell/src/materialize/repeat.rs` line 268), **not** as a general `window.with_transform(...)` around `paint_path`/`paint_quad`/`ShapedLine::paint`. Therefore:
   - You own the world↔screen camera math (`screen = (world - pan) * zoom + bounds.origin`).
   - During pan or zoom, every visible `Path` must be re-projected and re-tessellated in Rust on CPU. For schematics/graphs with hundreds to a few thousand wires/symbols, this is fast enough with viewport culling and `[profile.dev.package]` `opt-level = 3`, especially if you render orthogonal Manhattan wires as thin `paint_quad` rectangles (zero tessellation cost!) and reserve `PathBuilder` for curves, arcs, junctions, and symbol geometry.
2. **No scene graph or per-primitive hit-testing:** GPUI only knows about rectangular `Hitbox`es. Picking wires, pins, Bezier edges, or rotated symbols requires your own spatial index (e.g., bounding-box / segment-distance hit test in world space inside `on_mouse_move` / `on_mouse_down`).
3. **No built-in pan/zoom gesture controller:** You must handle `on_scroll_wheel` (distinguishing trackpad pan vs. Ctrl/Cmd+wheel zoom, and watch out for macOS trackpad pinch/zoom events vs. scroll deltas) plus middle-mouse / Space+drag panning manually.
4. **No rotated text primitives:** `ShapedLine` is horizontal-only; schematic reference designators or vertical pin names at 90° cannot use `shape_line` directly.
5. **No built-in SVG-to-path scene editor or canvas export:** `window.paint_svg` renders static SVG assets (with `TransformationMatrix`), which is great for pre-baked component symbols/icons, but dynamic schematic overlays must be drawn via `paint_quad`/`paint_path`.

---

## 4. State, Reactivity & Editing Ergonomics

### `Entity<T>`, `Context<T>`, `cx.observe`, and `cx.subscribe`
Verified in `skills/gpui-kit/references/gpui/event.md`, `skills/gpui-kit/SKILL.md`, and `crates/kit/src/lib.rs`:
- **Ownership model:** GPUI uses a single-threaded `App`-owned entity arena. Stateful components and domain models live as `Entity<T>` handles created via `cx.new(|cx| ...)`. Stateless UI uses `RenderOnce` structs rebuilt cheaply each frame.
- **Reactivity primitives:**
  - `cx.notify()`: marks the current entity dirty so views rendering or observing it re-render on the next frame.
  - `cx.observe(&entity, |this, observed, cx| ...)`: fires whenever `observed` calls `cx.notify()`. Good for syncing derived view state or repainting a canvas when a shared model entity mutates.
  - `cx.subscribe(&entity, |this, emitter, event, cx| ...)` and `cx.subscribe_in(&entity, window, |this, emitter, event, window, cx| ...)`: typed pub-sub for entities implementing `EventEmitter<E>` (e.g., `InputEvent`, `TableEvent`, `TreeEvent`, `DockToggleEvent`).
  - **Subscription lifetime gotcha:** Both `observe` and `subscribe` return a `Subscription` guard that **unsubscribes when dropped**. Store them in `_subscriptions: Vec<Subscription>` on the owning struct (or `.detach()` for app-lifetime listeners).
  - **Re-entrancy constraint:** Updating entity `A` from inside an `A.update(cx, ...)` borrow panics at runtime (`Entity` is leased out). Cross-entity edits inside delegates (like `TableDelegate::fit_column` or `TableDelegate::render_td`) must not re-entrantly update their own `TableState` (`crates/component/src/table/delegate.rs` lines 61–62).

### Inline Editing in Tables and Forms
- **Forms:** Ergonomic and batteries-included. Hold `Entity<InputState>` / `Entity<SelectState>` / `Entity<ComboboxState>` on the inspector/form view, subscribe via `cx.subscribe_in`, and lay them out with `v_form()`/`h_form()`/`field()`.
- **Tables (`DataTable`):** As shown in `crates/kit/examples/data_table_workflows.rs`, `DataTable` supports `TableEvent::DoubleClickedCell(row, col)` and cell selection, but **inline editing is opt-in application code**:
  - The delegate stores `editing: Option<ActiveCellEdit>` (containing row/record ID, an `Entity<InputState>`, validation error, and its `Subscription`).
  - `render_td` checks whether `(row_ix, col_ix)` matches `editing` and conditionally renders `Input::new(&edit.input)` instead of static text.
  - Because `DataTable` virtualizes rows, the edit state must track stable domain IDs (not row indices) and clear or re-map if sorting/filtering hides the row (`data_table_workflows.rs` lines 148–170).
  - **Ergonomic verdict:** Very doable for a BOM/netlist/properties table (one active cell editor at a time), but noticeably more boilerplate than spreadsheet-first grids.

### Multi-Line Text and DSL Editing Ergonomics
Verified in `crates/component/src/input/`, `crates/base/src/input/editor/`, and `crates/component/src/highlighter/registry.rs`:
- **Three distinct tiers:**
  1. `Input` / `InputState`: single-line text, masks, validation, inline tokens.
  2. `Textarea` / `TextareaState`: multi-line plain text, wrapping, auto-grow, `set_submit_on_enter`.
  3. `Editor` / `EditorState`: full Rope-backed (`ropey =2.0.0-beta.1`) source-code editor tested to 200K lines (`README.md`), with line numbers/custom gutter (`EditorLineNumberRenderer`), search/replace, soft-wrap, code folding, and inline decorations (`LineDecorationProvider`, `SpacerProvider`).
- **Custom DSL support is surprisingly strong:**
  - **Syntax highlighting:** Register any custom `tree_sitter::Language` + highlight/injection/local queries via `LanguageRegistry::singleton().register(LanguageConfig::new(...))` (`crates/component/src/highlighter/registry.rs`), or use `syntect` for regex-based grammars, or implement `gpui_base::input::InputHighlighter` directly for a custom tokenizer without writing a tree-sitter grammar.
  - **In-process LSP traits (no external LSP server process required!):** `gpui_base::input::editor::lsp::Lsp` accepts Rust trait implementations directly: `CompletionProvider`, `HoverProvider`, `DefinitionProvider`, `CodeActionProvider`, `DocumentColorProvider`, `InlayHintProvider`, `DocumentRangeSemanticTokensProvider`, plus `DiagnosticSet` squiggles. For a circuit/netlist/schematic DSL (like SKiDL, SPICE, or a custom netlist DSL), you can wire live diagnostics, hover pinouts, and autocompletion directly in Rust!
  - **External editor host escape hatch:** `gpui_kit::base::text::editor_host` also exists for rendering external document models (`release-notes.md` line 14).

### Undo / Redo Considerations
- **Text inputs/editors:** `InputState`, `TextareaState`, and `EditorState` each have their own built-in `UndoManager` (`crates/base/src/input/base/undo_manager.rs`) with transaction coalescing, cursor restoration, and `Undo`/`Redo` actions.
- **Application / document / canvas undo:** `gpui-kit` ships a generic, reusable transaction stack `gpui_kit::component::history::UndoHistory<T>` (re-exported from `crates/base/src/undo_history.rs`) supporting `max_undos`, timed coalescing (`group_interval`), explicit `start_grouping()`/`end_grouping()` (ideal for drag operations on a schematic!), and `set_ignoring(bool)`.
- **Key tension:** Because every `InputState`/`EditorState` owns its own internal `UndoManager`, **global document undo (Cmd+Z across canvas + inspector form + table + DSL editor) is not unified automatically**. While an `Input` or `Editor` has focus, Cmd+Z triggers its local text undo; once focus leaves (or when editing a table cell/inspector field that commits to a shared document entity), you must explicitly push domain commands onto your document's `UndoHistory<Command>` and decide whether text-editor edits sync continuously or commit as transactions.

---

## 5. Implications for Prototype Design

These five concrete findings should directly shape our 2–3 throwaway prototypes:

1. **Prototype the pan/zoom vector canvas early — specifically testing `paint_quad` + `PathBuilder` re-projection performance and hit-testing.**  
   Because GPUI has no general GPU camera transform for `Path` (finished `Path`s are pinned to absolute window coordinates), we must prove early that our schematic/graph canvas feels locked at 120 FPS while panning/zooming with realistic element counts, using `paint_quad` for Manhattan wires/grids, `PathBuilder` for curves/symbols, viewport culling, `cx.notify(view)` (never `window.refresh()`), and `[profile.dev.package]` `opt-level = 3`.
2. **Test the hybrid Canvas ↔ `gpui-kit` Workbench seam (Dock + DataTable + Inspector).**  
   `DockArea`, `h_resizable`/`v_resizable`, `DataTable`, `Tree`, and `Popover`/`NativeMenu` are `gpui-kit`'s biggest superpowers. A prototype should validate how cleanly a shared domain `Entity<Document>` drives synchronized selection and live updates across a custom canvas, a `Tree` outline, a `DataTable` (with single-cell inline editing via `TableDelegate`), and a property inspector — without hitting GPUI entity re-entrancy panics.
3. **Exploit `Editor` + in-process `Lsp` traits for DSL / text-and-diagram dual editing.**  
   `EditorState` with `InputHighlighter` / `tree-sitter` and in-process `CompletionProvider`, `HoverProvider`, `DiagnosticSet`, and `InlayHintProvider` is an unusually strong built-in capability. If our app pairs a text DSL (or netlist/spec) with a visual view, prototyping bidirectional sync between `EditorState` and a canvas/table will show whether `gpui-kit` gives us a Zed-caliber dual-pane experience for cheap.
4. **Design around `DataTable` and `Tree` gaps rather than fighting them.**  
   Do not expect Excel-style multi-cell range editing, built-in table filtering, or multi-select/drag-reparenting `Tree` out of the box. Keep table inline editing scoped to single-cell domain-ID-keyed edits (following `data_table_workflows.rs`), and treat `Tree` as a single-select navigator (or budget custom logic if multi-select/DnD is essential).
5. **Plan an explicit cross-pane Undo/Redo and Focus strategy from day one.**  
   `gpui_kit::component::history::UndoHistory<T>` gives us drag-grouping and timed coalescing for free, but `InputState`/`EditorState` intercept Cmd+Z when focused. Prototypes should test focus transitions (`FocusHandle`, `key_context`) and commit boundaries between inspector inputs, inline table cells, and canvas drags so undo/redo never feels split-brained.
