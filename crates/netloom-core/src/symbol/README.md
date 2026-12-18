# symbol

## Overview
KiCad 10 `.kicad_sym` symbol library domain types, zero-dependency S-expression parser and deterministic formatter (`sexpr.rs`), `(extends ...)` inheritance flattener and unit/pin instantiator (`mod.rs`), inline custom symbol materializer (`custom.rs`), and multi-source deterministic symbol lockfile resolver (`resolver.rs`).

## Interface
- `pub mod custom` (`[mod.rs:custom]`), `pub mod resolver` (`[mod.rs:resolver]`), `pub mod sexpr` (`[mod.rs:sexpr]`) — Submodules with top-level re-exports `CustomSymbolSpec`, `CustomUnitSpec`, `materialize_custom_symbol`, `SymbolRefreshOptions`, `SymbolRefreshReport`, and `refresh_lockfile` (`[mod.rs:CustomSymbolSpec]`, `[mod.rs:SymbolRefreshOptions]`).
- `pub const KICAD_SYM_VERSION: u32 = 2024_1209` (`[mod.rs:KICAD_SYM_VERSION]`) — KiCad `.kicad_sym` version emitted by the lockfile serializer.
- Symbol geometry and model types: `pub struct Point`, `pub struct Stroke`, `pub enum FillType`, `pub enum SymbolGraphic`, `pub struct PinGraphicStyle`, `pub struct SymbolPin`, `pub struct SymbolProperty`, `pub struct SymbolUnit`, `pub struct SymbolDefinition` (with `property_value`, `instantiate_units`, `to_sexpr`), `pub struct SymbolLibrary` (with `new`, `parse`, `parse_with_lib_prefix`, `get`, `insert`, `to_kicad_sym`), and `pub fn unit_number_to_label(unit_number: u32) -> Option<String>` (`[mod.rs:Point]`, `[mod.rs:SymbolDefinition]`, `[mod.rs:SymbolLibrary]`, `[mod.rs:unit_number_to_label]`).
- Custom symbol materialization: `pub struct CustomUnitSpec`, `pub struct CustomSymbolSpec`, and `pub fn materialize_custom_symbol(spec: &CustomSymbolSpec) -> Result<SymbolDefinition, CoreError>` (`[custom.rs:CustomUnitSpec]`, `[custom.rs:CustomSymbolSpec]`, `[custom.rs:materialize_custom_symbol]`).
- Lockfile refresh: `pub struct SymbolRefreshOptions`, `pub struct SymbolRefreshReport`, and `pub fn refresh_lockfile(existing: &SymbolLibrary, circuit: &Circuit, options: &SymbolRefreshOptions) -> Result<(SymbolLibrary, SymbolRefreshReport), CoreError>` (`[resolver.rs:SymbolRefreshOptions]`, `[resolver.rs:SymbolRefreshReport]`, `[resolver.rs:refresh_lockfile]`).
- S-expression codec: `pub enum SExpr { Atom(String), Quoted(String), List(Vec<Self>) }` (with `as_str`, `as_list`, `tag`, `parse`, `to_kicad_string`) and `pub fn fmt_f64(v: f64) -> String` (`[sexpr.rs:SExpr]`, `[sexpr.rs:fmt_f64]`).

## Invariants
- Top-level `.kicad_sym` input must parse as an S-expression list tagged `kicad_symbol_lib`; cyclic `(extends ...)` chains fail with `CoreError::Validation` and unresolved parents fail with `CoreError::NotFound { kind: "symbol" }` (`[mod.rs:parse_library_internal]`, `[mod.rs:resolve_symbol]`).
- Every resolved `SymbolDefinition` has at least Unit 1: unit-0 shared pins are placed into Unit 1 when no numbered units exist (or appended to all numbered units), and symbols with no numbered units receive an empty Unit 1 (`body_style: 1`); non-extending symbols default `in_bom` and `on_board` to `!is_power` (`[mod.rs:resolve_symbol]`).
- `parse_with_lib_prefix` qualifies only bare symbol names (not containing `:`) as `{prefix}:{name}` and synchronizes `def.symbol_id` with the library map key (`[mod.rs:parse_library_internal]`).
- Sub-symbol names must end with `_<unit>_<style>` parseable as `u32` (alternate De Morgan `body_style > 1` are ignored), and parsed pins require a recognized 12-variant KiCad electrical type token and non-empty `number` (`[mod.rs:parse_sub_symbol]`, `[mod.rs:parse_pin]`).
- Serialization is deterministic and flattened: `SymbolDefinition::to_sexpr` emits zero `(extends ...)` forms and orders `STANDARD_SYMBOL_PROPS` (`Reference`, `Value`, `Footprint`, `Datasheet`, `Description`) before `BTreeMap`-sorted custom properties; `SymbolLibrary::to_kicad_sym` sorts symbols by `symbol_id` (`[mod.rs:SymbolDefinition::to_sexpr]`).
- `instantiate_units` assigns unit labels (`1..=26` -> `A..Z`, otherwise decimal string) only when `units.len() > 1`; single-unit symbols get `None` (`[mod.rs:SymbolDefinition::instantiate_units]`).
- `materialize_custom_symbol` rejects empty/whitespace `symbol_id`, empty `units`, `unit_number < 1`, duplicate `unit_number`, empty/whitespace `pin.number`, and duplicate `pin.number` across units with `CoreError::Validation`, laying out a `5.08` mm half-width rectangular body with `2.54` mm-grid pins (`[custom.rs:materialize_custom_symbol]`, `[custom.rs:build_custom_unit]`, `[custom.rs:build_custom_properties]`).
- `refresh_lockfile` resolves the `BTreeSet`-sorted union of existing, circuit component, requested, and custom symbol IDs in strict precedence order: (1) `options.custom_symbols`, (2) `options.local_sym_files` (exact/file-stem match before bare-name match), (3) `options.kicad_lib_dirs` (colon-qualified `<lib_name>:<sym_name>` only), (4) `existing` lockfile, returning `CoreError::NotFound { kind: "symbol", target }` if unresolved (`[resolver.rs:refresh_lockfile]`, `[resolver.rs:lookup_in_local_libs]`, `[resolver.rs:lookup_in_kicad_dirs]`).
- `SExpr::parse` requires exactly one top-level S-expression after skipping ASCII whitespace and `#`/`;` line comments; `SExpr::to_kicad_string` formats deterministically with tab indentation and trailing `\n`; `fmt_f64` normalizes `-0.0` to `"0"` and rounds to 6 decimal places without trailing zeros (`[sexpr.rs:SExpr::parse]`, `[sexpr.rs:SExpr::to_kicad_string]`, `[sexpr.rs:fmt_f64]`).

## Side Effects
- `refresh_lockfile` reads all files in `options.local_sym_files` from disk via `std::fs::read_to_string` (`[resolver.rs:refresh_lockfile]`).
- `lookup_in_kicad_dirs` probes `<dir>/<lib_name>.kicad_sym` via `Path::is_file` and `load_cached_kicad_lib` reads matched `.kicad_sym` files from disk via `std::fs::read_to_string` (cached in memory for the duration of the call) (`[resolver.rs:lookup_in_kicad_dirs]`, `[resolver.rs:load_cached_kicad_lib]`).

## Verification
- Run: `cargo test -p netloom-core`
