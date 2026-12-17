# RTS Interactive Schematic Architecture with Full-Bleed Canvas and Overlay HUD

We adopt the **RTS Interactive Schematic** paradigm validated in `proto/rts-schematic` (Prototype D, 4.50/5.0 weighted score) as our primary desktop GUI architecture: a full-bleed KiCad 10 `.kicad_sym` vector schematic canvas with obstacle-avoiding orthogonal A* routing, a live corner minimap, click-to-illuminate **Nets** across both viewport and minimap, an occluded floating Part Details HUD, a `Cmd+K` command/theme palette, and non-intrusive popovers and slide-over drawers for **ERC** and **Review Pins**. Full-bleed viewport chrome (floating HUD + toggleable overlay drawers, with no permanent `DockArea` split panes) is locked as an architectural invariant, no runner-up views are cherry-picked into the initial circuit-construction cycle, and Prototype B's raw YAML `EditorState`/LSP is excluded from v1.

## Considered Options

- **Structured Workbench (`proto/workbench`, 3.70/5.0)**: 100% pure `gpui-kit` (`DockArea`, `DataTable`, `Tree`, `Command`, `v_form`) with great BOM/pin verification ergonomics, but scored 2/5 on circuit comprehension because tabular views lack spatial schematic overview. Its `DataTable` **BOM & Sourcing Audit** view is deferred to a post-initial-construction backlog item rather than folded into the v1 core loop.
- **Code-First Dual-Pane IDE (`proto/dual-pane-ide`, 2.40/5.0)**: `gpui-kit` `EditorState` + in-process Rust LSP traits over canonical `<board>.circuit.yaml` worked cleanly technically, but scored 1/5 on both comprehension and authoring ergonomics—flat UUID-keyed canonical YAML provides neither visual orientation nor SKiDL's parameterized subcircuit reuse.
- **Visual-First Hybrid Canvas (`proto/hybrid-canvas`, 4.00/5.0)**: Proved that pure-Rust KiCad 10 `.kicad_sym` vector rendering, strict no-overlap orthogonal A* routing, native `on_pinch` zoom, drag-grouped moves, and `R` rotation cross the schematic uncanny valley, but permanent `DockArea` side panels stole canvas real estate and kept comprehension/authoring at 4/5 instead of Prototype D's 5/5.

## Consequences

- The GUI maximizes spatial schematic comprehension during initial circuit construction and live AGY/CLI collaboration, keeping **ERC** diagnostics, **Review Pins**, and **Component**/**Pin** inspection one click or shortcut away without permanently splitting the viewport.
- Owning the pure-Rust `.kicad_sym` vector renderer, cached orthogonal A* wire router, and corner minimap is a bounded, tested maintenance commitment (~700 LOC in the prototype spike) layered over `gpui-kit`'s `Command` palette, `InputState`, theme system, and overlay primitives.
- Dedicated tabular BOM & **Assembly Bucket** sourcing review is explicitly sequenced after the initial circuit-construction cycle is polished, keeping v1 tightly focused while preserving a clean overlay/drawer slot for it later.
