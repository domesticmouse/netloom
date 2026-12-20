# export

## Overview
Pure, deterministic KiCad 10 `.kicad_sch` schematic rendering submodule under `netloom-core::export`. Embeds flattened library symbols, resolves explicit or auto-generated unit placements, emits collision-free pin wire stubs with global net labels, places deduplicated no-connect markers, and injects isolated `power:PWR_FLAG` symbols for externally driven power rails.

## Interface
- `pub const KICAD_SCH_VERSION: u32 = 2025_1024` (`[schematic.rs:KICAD_SCH_VERSION]`) — KiCad 10 schematic format version emitted in the root S-expression header.
- `pub struct SchematicStats` (`[schematic.rs:SchematicStats]`) — Summary counts (`unit_count`, `pwr_flag_count`, `no_connect_count`, `layout_placed_units`, `auto_placed_units`) returned alongside rendered schematic text.
- `pub fn render_kicad_schematic(circuit: &Circuit, symbols: &SymbolLibrary, layout: Option<&SheetLayout>, circuit_stem: &str) -> (String, SchematicStats)` (`[schematic.rs:render_kicad_schematic]`) — Renders a complete `.kicad_sch` S-expression document and placement statistics.

## Invariants
- Virtual components (`is_virtual_refdes`) are excluded; physical components are sorted by natural refdes order then component ID, units by `unit_number`, and pins by natural pin number (`[schematic.rs:render_kicad_schematic]`, `[schematic.rs:resolve_unit_pin_geometries]`).
- All emitted UUIDs (root sheet, symbols, pins, wires, labels, no-connects, and `PWR_FLAG` instances) are deterministic via `deterministic_uuid` (`[schematic.rs:render_kicad_schematic]`, `[schematic.rs:emit_pin_net_stub]`, `[schematic.rs:build_placed_symbol_sexpr]`, `[schematic.rs:build_pwr_flag_symbol_sexpr]`).
- Coordinates snap to `SCHEMATIC_GRID_MM` (`1.27` mm) with `-0.0` normalized to `0.0` (`[schematic.rs:SCHEMATIC_GRID_MM]`, `[schematic.rs:snap_to_grid]`, `[schematic.rs:normalize_zero]`).
- Placement rotations normalize to `{0, 90, 180, 270}` degrees; Netloom `mirror_x` maps to KiCad `(mirror y)` with negated rotation, `mirror_y` maps to `(mirror x)` with negated rotation, and both flags combine into `(rot + 180) % 360` with no mirror (`[schematic.rs:placement_to_kicad]`, `[schematic.rs:normalize_angle_90]`).
- Symbol local Y-up coordinates and outward pin vectors rotate CCW before mirroring, then invert Y to sheet Y-down coordinates (`[schematic.rs:pin_world]`, `[schematic.rs:vector_world]`, `[schematic.rs:outward_local_dir]`).
- Units absent from `SheetLayout` are auto-placed in deterministic block-grouped grids (`circuit.blocks` order, then unknown blocks, then `None`) positioned below layout-placed units (`[schematic.rs:resolve_unit_placements]`).
- Missing `symbol_id`s in `SymbolLibrary` fall back to synthesized rectangular box `SymbolDefinition`s built from the component's units and pins (`[schematic.rs:collect_resolved_symbols]`, `[schematic.rs:synthesize_fallback_symbol]`).
- Embedded `lib_symbols` delegate to `SymbolDefinition::to_sexpr_with_lib_id(lib_id, true)`, using `"<Lib>:<Part>"` for top-level symbols and `"<Part>_<unit>_<style>"` (without `<Lib>:`) for child sub-symbols (`[schematic.rs:render_kicad_schematic]`).
- Connected pins emit a `PIN_STUB_MM` (`5.08` mm) outward wire stub only when neither midpoint nor endpoint collides (at integer micrometer quantization via `pt_key`) with any physical pin or previously occupied stub point; otherwise the `global_label` anchors directly at the pin coordinate (`[schematic.rs:emit_pin_net_stub]`, `[schematic.rs:pt_key]`).
- `PinState::NoConnect` emits deduplicated `(no_connect ...)` markers per quantized coordinate; `PinState::Floating` emits nothing (`[schematic.rs:render_kicad_schematic]`).
- Isolated `power:PWR_FLAG` instances (`#FLG01`, ...) are emitted only for `PowerRailDrive::External` power rails with at least one connected physical pin, sorted naturally and deduplicated, with `(in_bom no)` and `(on_board no)`. Its `(lib_symbols ...)` entry is emitted once (guarded against duplicate keys when a component also references `PWR_FLAG_SYMBOL_ID`), preferring `symbols.get(PWR_FLAG_SYMBOL_ID)` and falling back silently to a cached built-in KiCad 10 `SymbolDefinition` (`OnceLock` parsed via `SymbolLibrary::parse_with_lib_prefix`) serialized through `SymbolDefinition::to_sexpr_with_lib_id(PWR_FLAG_SYMBOL_ID, true)` (`[schematic.rs:render_kicad_schematic]`, `[schematic.rs:build_pwr_flag_symbol_sexpr]`, `[schematic.rs:builtin_pwr_flag_symbol]`).
- Physical symbols set `(dnp yes)` and `(in_bom no)` iff `comp.assembly_bucket == AssemblyBucket::Dnp` (else `(dnp no)` / `(in_bom yes)`), and normalize `"~"` datasheets to `""` (`[schematic.rs:build_placed_symbol_sexpr]`).
- Generated `.kicad_sch` headers emit version `20251024`, generator `"eeschema"` `"10.0"`, paper `"A3"`, single sheet instance `"/"` page `"1"`, and `(embedded_fonts no)` (`[schematic.rs:KICAD_SCH_VERSION]`, `[schematic.rs:render_kicad_schematic]`).

## Side Effects
- None

## Verification
- Run: `cargo test -p netloom-core`
