# Match KiCad 10 Stock `power:PWR_FLAG` to Eliminate `lib_symbol_mismatch` Warnings

*   **Author:** brett (`domesticmouse`)
*   **Status:** Proposed
*   **Date:** 2026-12-19
*   **Issue:** [domesticmouse/netloom#48](https://github.com/domesticmouse/netloom/issues/48)

--------------------------------------------------------------------------------

## Overview

Netloom exports KiCad 10 `.kicad_sch` schematics that include synthetic `power:PWR_FLAG` symbols (`#FLG01`, `#FLG02`, ...) so KiCad's Electrical Rules Checker (ERC) recognizes externally driven power rails as driven nets. Currently, running unsandboxed `kicad-cli sch erc --severity-all --format json` (that is, `kicad-cli` with access to the host's installed KiCad 10 `sym-lib-table` and global symbol libraries) on the reference 80-part `envelope_follower` board reports 0 errors and 0 `lib_symbol_mismatch` warnings across all 80 circuit components, but reports 3 `lib_symbol_mismatch` warnings exclusively on Netloom's embedded `power:PWR_FLAG` definition.

This design eliminates those `lib_symbol_mismatch` warnings using lockfile-first resolution with a built-in fallback: `symbol_refresh` resolves `power:PWR_FLAG` from local `.kicad_sym` files or configured KiCad library directories into the board's `SymbolLibrary` lockfile on a best-effort basis, while `render_kicad_schematic` stays I/O-free and silently falls back to a KiCad 10-matching built-in `power:PWR_FLAG` definition when no local KiCad library is available.

## The Problem

In KiCad 10, ERC compares each symbol embedded inside a schematic's `(lib_symbols ...)` section against the matching symbol in the user's configured KiCad symbol library tables (`power.kicad_sym`). Regular circuit components pass this check because Netloom loads them from the user's installed KiCad `.kicad_sym` libraries during `symbol_refresh` and stores them in the project's `SymbolLibrary` lockfile (`<board>.symbols.kicad_sym`).

`power:PWR_FLAG` bypasses that pipeline in two ways:

1.  **Hardcoded definition drift:** `render_kicad_schematic` unconditionally embeds a handwritten `power:PWR_FLAG` S-expression (`builtin_pwr_flag_lib_symbol_sexpr`) that omits `(property "ki_keywords" "flag power" ...)` from KiCad 10's stock `power.kicad_sym`, triggering `Symbol 'PWR_FLAG' doesn't match copy in library 'power'` on every placed `#FLG` instance.
2.  **Lossy symbol IR round-tripping:** Even if `power:PWR_FLAG` were loaded from `power.kicad_sym` into `SymbolLibrary`, Netloom's current `SymbolDefinition` representation relocates unit-0 shared pins (`PWR_FLAG_0_0`) into Unit 1 (`PWR_FLAG_1_1`) and collapses `(power global)` to bare `(power)`, which causes KiCad 10 ERC to flag a library mismatch.

The result is a noisy ERC report on otherwise clean boards, preventing Netloom's ERC verification gate and downstream KiCad users from treating 0-warning `kicad-cli sch erc --severity-all` as a strict pass criterion.

## Goals

*   Eliminate all `lib_symbol_mismatch` warnings on `power:PWR_FLAG` under unsandboxed `kicad-cli sch erc --severity-all --format json` (achieving 0 errors, 0 electrical warnings, and 0 `lib_symbol_mismatch` warnings on `envelope_follower` and introducing 0 `PWR_FLAG`-related warnings on any circuit) when `power:PWR_FLAG` is resolved from KiCad 10's `power.kicad_sym`.
*   Achieve the same 0 `lib_symbol_mismatch` ERC result when exporting offline or without a local KiCad installation via a KiCad 10-matching built-in `power:PWR_FLAG` fallback routed through the same symbol serializer.
*   Keep `render_kicad_schematic` pure (I/O-free) and keep `export_to_dir` reading only workspace inputs with zero reads of external system KiCad library directories.
*   Preserve offline and CI compatibility in `refresh_lockfile` by resolving `power:PWR_FLAG` on a best-effort basis whenever `power.kicad_sym` is present, without failing when KiCad libraries are absent or unreadable.
*   Preserve KiCad 10 round-trip fidelity for unit-0 shared pins (`_0_0`) and power scope (`(power global)` / `(power local)`) in `SymbolDefinition`, backed by a single `(symbol ...)` S-expression serializer.
*   Prevent duplicate `(symbol "power:PWR_FLAG" ...)` definitions inside `(lib_symbols ...)` if a circuit component also references `power:PWR_FLAG`.

## Non-Goals

*   Migrating legacy board lockfiles (Netloom is in early development with no existing production boards).
*   Generalizing synthetic-symbol resolution or injection to symbols other than `power:PWR_FLAG`.
*   Emitting `power:PWR_FLAG` in `.net` netlist exports or JLCPCB BOM CSV exports.
*   Adding built-in fallback warnings or new status fields to `SchematicStats` (the summary counts struct returned by schematic export), CLI output, or MCP protocol payloads.

## Open Questions

None. The empirical KiCad 10.0.1 ERC check was executed against unsandboxed `kicad-cli sch erc --severity-all --format json` with `(power global)`, `PWR_FLAG_0_0`, `PWR_FLAG_0_1`, and `(property "ki_keywords" "flag power" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))`: KiCad 10.0.1 reported **0 `lib_symbol_mismatch` warnings** and **0 `lib_symbol_issues` warnings**. Omitting `(in_pos_files yes)`, `(duplicate_pin_numbers_are_jumpers no)`, `(show_name no)`, and `(do_not_autoplace no)` does not trigger ERC warnings, so no additional IR fields beyond `power_scope` and `shared_pins` are required.

## Critical User Journeys (CUJs)

### CUJ 1: Online `symbol_refresh` and Export with KiCad 10 Installed

*   **Given:** A user has KiCad 10 symbol libraries installed (containing `power.kicad_sym`) and an ERC-clean Netloom circuit with one or more externally driven power rails (such as `envelope_follower` with `GND`, `+9V`, `-9V`).
*   **When:** The user runs `symbol_refresh` (resolving symbols into the board's `SymbolLibrary` lockfile) and then exports the KiCad schematic (`export --sch`), followed by unsandboxed `kicad-cli sch erc --severity-all --format json`.
*   **Then:** `refresh_lockfile` locks `power:PWR_FLAG` from `power.kicad_sym` into `SymbolLibrary`, `render_kicad_schematic` embeds that locked definition without reading disk, `.net` and BOM CSV exports contain zero `PWR_FLAG` entries, and `kicad-cli sch erc` reports 0 errors, 0 electrical warnings, and 0 `lib_symbol_mismatch` warnings.

### CUJ 2: Offline or Sandboxed Export Without Local KiCad Libraries

*   **Given:** A user or CI runner operates without KiCad 10 symbol libraries installed (for example, using only local `.kicad_sym` or custom symbols) and an ERC-clean circuit with externally driven power rails.
*   **When:** The user runs `symbol_refresh` (which cannot find `power.kicad_sym`) and then runs `export --sch`.
*   **Then:** `symbol_refresh` succeeds without `CoreError::NotFound` for `power:PWR_FLAG`, `render_kicad_schematic` silently falls back to the KiCad 10-matching built-in `power:PWR_FLAG` definition, and when that exported `.kicad_sch` is checked by unsandboxed KiCad 10 `kicad-cli sch erc --severity-all`, `power:PWR_FLAG` introduces 0 errors and 0 `lib_symbol_mismatch` warnings.

### CUJ 3: Adding an Externally Driven Power Rail After `symbol_refresh`

*   **Given:** A user ran `symbol_refresh` with KiCad 10 libraries configured on a circuit that had zero externally driven power rails at the time.
*   **When:** The user later marks a net as an `externally_driven` power rail and runs `export --sch` without re-running `symbol_refresh`.
*   **Then:** Because `refresh_lockfile` locks `power:PWR_FLAG` on a best-effort basis whenever `power.kicad_sym` is found, `render_kicad_schematic` already finds `power:PWR_FLAG` in `SymbolLibrary` and embeds the local KiCad 10 definition directly.

## Technical Plan (Architecture)

The design uses lockfile-first resolution with a built-in fallback, keeping `render_kicad_schematic` I/O-free while routing both online and offline `power:PWR_FLAG` definitions through a single symbol serializer.

### Data Flow

```mermaid
flowchart LR
    K["Local KiCad power.kicad_sym\nor local_sym_files"] -->|"best-effort lookup\n(skip if absent or unreadable)"| R["refresh_lockfile()\nresolver.rs"]
    R -->|"SymbolLibrary lockfile\n(preserves _0_0 & power global)"| L["SymbolLibrary\n(<board>.symbols.kicad_sym)"]
    L -->|"symbols.get(power:PWR_FLAG)"| E{"render_kicad_schematic()\nschematic.rs (I/O-free)"}
    E -->|"Found in lockfile"| S["def.to_sexpr_with_lib_id\n('power:PWR_FLAG', strip=true)"]
    E -->|"Absent from lockfile\n(offline / CI)"| B["builtin_pwr_flag_symbol()\n-> to_sexpr_with_lib_id(...)"]
    S --> OUT[".kicad_sch (lib_symbols)"]
    B --> OUT
```

### 1. Lossless Power-Symbol IR (`crates/netloom-core/src/symbol/mod.rs`)

KiCad sub-symbols follow the `<name>_<unit>_<body_style>` naming convention, where unit `0` is shared across all units and body style `0` is shared across all body styles (`1` is the standard body style). Stock KiCad 10 `power:PWR_FLAG` stores its pin in `PWR_FLAG_0_0` and its graphic in `PWR_FLAG_0_1`, and declares `(power global)`.

To preserve these two structural properties needed for `power:PWR_FLAG` round-tripping without introducing illegal states:

*   **Single `power_scope` representation:** Replace the boolean `is_power` field on `SymbolDefinition` with an optional `PowerScope` enum (`Unspecified`, `Global`, `Local`) plus an `is_power()` helper method. This eliminates the impossible state of a non-power symbol carrying a power scope while representing bare `(power)`, `(power global)`, and `(power local)` faithfully.
*   **Unit-0 shared pins (`shared_pins`):** Keep unit-0 pins parsed from `*_0_0` (or `*_0_1`) in a dedicated `shared_pins` collection on `SymbolDefinition` instead of copying them into Unit 1. `units` continues to guarantee at least Unit 1 so existing unit-count invariants hold.
*   **Pin consumers:** Expose a `unit_pins(unit_number)` helper on `SymbolDefinition` for per-unit consumers (`instantiate_units`, `resolve_unit_pin_geometries`, GUI unit bounds in `geometry.rs`, and GUI canvas rendering in `scene.rs`). The symbol-wide netlist builder (`build_libparts_expr` in `export.rs`) iterates `units` and appends `shared_pins` once so shared pins are not visited redundantly on multi-unit parts.

### 2. Unified S-Expression Serializer (`crates/netloom-core/src/symbol/mod.rs` & `crates/netloom-core/src/export/schematic.rs`)

Currently, `SymbolDefinition::to_sexpr` (`symbol/mod.rs`) and `symbol_def_to_lib_symbol_sexpr` (`export/schematic.rs`) duplicate the `(symbol ...)` S-expression emitter, differing only in whether child sub-symbol names strip the `<Lib>:` prefix.

*   Consolidate both into `SymbolDefinition::to_sexpr_with_lib_id(lib_id, strip_lib_prefix_for_subsymbols)` in `symbol/mod.rs`, with `SymbolDefinition::to_sexpr` delegating for `.kicad_sym` lockfiles and `render_kicad_schematic` delegating with prefix stripping for `.kicad_sch` `(lib_symbols ...)`.
*   The unified serializer emits `(power global)` / `(power local)` / `(power)` from `power_scope`, emits `<sub_prefix>_0_0` for `shared_pins`, emits `<sub_prefix>_0_1` for `shared_graphics`, and omits empty numbered unit sub-symbols so symbols whose pins and graphics live entirely in unit 0 do not emit a spurious empty `_1_1` sub-symbol.

### 3. Best-Effort `power:PWR_FLAG` Lockfile Resolution (`crates/netloom-core/src/symbol/resolver.rs`)

`refresh_lockfile` resolves required symbol IDs (the union of `existing` lockfile entries, `circuit.components`, `options.requested_symbols`, and `options.custom_symbols`) using a 4-tier precedence order: (1) inline `custom_symbols`, (2) `local_sym_files`, (3) `kicad_lib_dirs`, and (4) `existing` lockfile entries. Because tier 4 preserves already-locked entries when external libraries are absent, an offline refresh after an online lock never fails with `CoreError::NotFound`.

*   Keep the required resolution loop unchanged so an explicit request for `power:PWR_FLAG` in `options.requested_symbols` still returns `CoreError::NotFound` if missing.
*   After the required loop, if `power:PWR_FLAG` is not yet in the resulting `SymbolLibrary`, attempt an optional lookup in `local_sym_files` then `kicad_lib_dirs`. If found, lock it and record it in `report.refreshed`; if absent or if reading/parsing `power.kicad_sym` fails, skip silently so corrupt or missing global libraries cannot break unrelated boards.
*   Netlist and BOM isolation remain intact because `build_libparts_expr` and `render_jlcpcb_bom_csv` in `export.rs` iterate `circuit.components`, not `symbols.symbols`.

### 4. I/O-Free Schematic Export & Single-Serializer Built-In Fallback (`crates/netloom-core/src/export/schematic.rs`)

*   In `render_kicad_schematic`, when the circuit has externally driven power rails (`pwr_flag_rails`, the sorted list of externally driven power nets with at least one connected pin) and `power:PWR_FLAG` is not already in `resolved_symbols` (the map of component symbols embedded for `circuit.components`):
    *   Use `symbols.get("power:PWR_FLAG")` if present in the lockfile.
    *   Otherwise silently fall back to a cached `SymbolDefinition` parsed once from an embedded KiCad 10 stock `power:PWR_FLAG` `.kicad_sym` snippet (including `ki_keywords = "flag power"`).
    *   Serialize whichever `SymbolDefinition` is chosen through `to_sexpr_with_lib_id("power:PWR_FLAG", true)`, eliminating the ~87-line hand-built `SExpr` AST in `builtin_pwr_flag_lib_symbol_sexpr()` and guaranteeing structural parity between online and offline paths.

## Risks & Mitigations

*   **Cross-KiCad-version lockfile skew:** A board refreshed on KiCad 10.0 and opened on KiCad 11.0 without re-running `symbol_refresh` could hit `lib_symbol_mismatch` if KiCad changes `power:PWR_FLAG`. *Mitigation:* Running `symbol_refresh` against the target KiCad install immediately updates the locked `power:PWR_FLAG` without requiring a Netloom release.
*   **Unconditional lockfile entry on circuits with zero power rails:** Resolving `power:PWR_FLAG` whenever `power.kicad_sym` is present adds one extra entry to `<board>.symbols.kicad_sym` and increments `SymbolRefreshReport.refreshed` / `total_locked` on boards that have no externally driven power rails. *Mitigation:* Netlist and BOM exporters iterate `circuit.components` rather than `SymbolLibrary.symbols`, so `.net` and BOM outputs are unaffected; tests that configure KiCad library directories containing `power.kicad_sym` explicitly account for the locked symbol.
*   **Malformed local `power.kicad_sym` during optional lookup:** A corrupt `power.kicad_sym` on disk could break `symbol_refresh` for unrelated boards if errors were propagated with `?`. *Mitigation:* The optional post-loop lookup ignores errors (`Ok(Some(def))`), while the required loop retains `?` so explicit requests for `power:*` symbols still surface parse errors.
*   **Regressions across pin consumers when moving unit-0 pins to `shared_pins`:** Moving unit-0 pins out of `units[1].pins` could cause a consumer that reads `unit.pins` directly to miss pins on unit-0 symbols. *Mitigation:* Every pin consumer across `netloom-core` and `netloom-gui` is updated in Phase 1 and verified with unit and integration tests for unit-0 shared pins.

## Alternatives Considered

### Alternative A: Built-In-Only Fix in `schematic.rs`

Update only the built-in `power:PWR_FLAG` definition in `crates/netloom-core/src/export/schematic.rs` to match KiCad 10's stock `power:PWR_FLAG` and skip lockfile resolution, `SymbolDefinition` IR changes, and serializer unification.

*   **Pros:** Smallest diff (~10–20 lines), zero changes to `SymbolDefinition`, `refresh_lockfile`, or lockfiles, and identical output whether KiCad 10 is installed or not.
*   **Cons:** Hardcodes a single KiCad 10 property/geometry snapshot that drifts if a future KiCad release edits `power:PWR_FLAG` values, properties, or graphics, and leaves `_0_0` pin relocation, `(power global)` stripping, and duplicated S-expression serializers unresolved.
*   **Reason for Rejection:** Does not protect against future KiCad `power.kicad_sym` property or geometry edits and leaves known power-symbol round-trip and serializer-duplication defects in `netloom-core` (see [Issue #48](https://github.com/domesticmouse/netloom/issues/48)).

### Alternative B: Staged Split (Built-In-Only for #48 + Separate Issue for IR Round-Tripping)

Ship Alternative A first to close [Issue #48](https://github.com/domesticmouse/netloom/issues/48) and open a separate follow-up issue for `SymbolDefinition` `_0_0` pin preservation, `(power global)`, serializer unification, and lockfile `power:PWR_FLAG` resolution.

*   **Pros:** Delivers 0-warning ERC in a small first PR and isolates the IR/serializer refactor into its own change.
*   **Cons:** Requires touching `export/schematic.rs` and ERC gate tests twice, creates intermediate churn in the built-in AST builder that would immediately be deleted during serializer unification, and defers fixing the `_0_0` / `(power global)` round-trip defects.
*   **Reason for Rejection:** Landing the unified serializer and IR fix in one change avoids throwaway edits to `builtin_pwr_flag_lib_symbol_sexpr()` and keeps the `power:PWR_FLAG` work cohesive.

### Alternative C: Direct KiCad Library Lookup During `export --sch`

Have `export_to_dir` or `render_kicad_schematic` probe the local KiCad installation directory directly for `power.kicad_sym` at export time if `power:PWR_FLAG` is not in `SymbolLibrary`.

*   **Pros:** Works without updating `refresh_lockfile` and does not store an ERC-only symbol in `<board>.symbols.kicad_sym`.
*   **Cons:** Breaks the architectural boundary that `render_kicad_schematic` is I/O-free and `export_to_dir` reads only workspace files, and creates a second KiCad library lookup mechanism separate from `refresh_lockfile`.
*   **Reason for Rejection:** External `.kicad_sym` disk reads must remain confined to `symbol_refresh` so export stays self-contained and reproducible from workspace files alone.

### Alternative D: Hard Requirement on Local KiCad `power:PWR_FLAG`

Fail `refresh_lockfile` or `export --sch` with an error whenever a circuit has externally driven power rails and `power:PWR_FLAG` cannot be resolved from a local `.kicad_sym` library.

*   **Pros:** Eliminates any built-in `power:PWR_FLAG` fallback definition.
*   **Cons:** Breaks offline development, sandboxed environments, CI runners, and unit/integration tests that run without KiCad 10 installed.
*   **Reason for Rejection:** Offline and CI workflows without a local KiCad installation are required to succeed.

### Alternative E: Explicit Warning on Built-In `PWR_FLAG` Fallback

Use the same lockfile-first resolution and fallback, but emit a warning (or add a status field in `SchematicStats` / CLI / MCP output) whenever `render_kicad_schematic` falls back to the built-in `power:PWR_FLAG`.

*   **Pros:** Makes fallback visible if a future KiCad release causes a built-in mismatch on an unrefreshed board.
*   **Cons:** Adds warning noise to offline and CI runs that intentionally operate without KiCad installed and expands `SchematicStats` and CLI/MCP schemas.
*   **Reason for Rejection:** Silent fallback to a KiCad 10-matching built-in avoids false-positive noise in offline/CI runs and avoids protocol surface expansion.

### Alternative F: Conditional `refresh_lockfile` Trigger (Externally Driven Rails Only)

Only attempt best-effort `power:PWR_FLAG` resolution in `refresh_lockfile` when `circuit.nets` already contains at least one net with `power_rail.externally_driven == true`.

*   **Pros:** Keeps lockfiles and `SymbolRefreshReport` counts unchanged for circuits with zero externally driven power rails.
*   **Cons:** If a user runs `symbol_refresh` before marking a rail as `externally_driven`, export silently falls back to the built-in definition until the user re-runs `symbol_refresh`.
*   **Reason for Rejection:** Always locking `power:PWR_FLAG` when `power.kicad_sym` is present ensures boards use the local KiCad installation's `power:PWR_FLAG` even when externally driven rails are added after `symbol_refresh` (CUJ 3).

## Non-Functional Requirements

*   **Determinism:** `refresh_lockfile` must keep `report.refreshed` sorted lexicographically and `SymbolLibrary.symbols` (`BTreeMap`) deterministically ordered; `render_kicad_schematic` must produce byte-identical `.kicad_sch` output for identical `(Circuit, SymbolLibrary, SheetLayout, board_stem)` inputs.
*   **Offline & Sandbox Compatibility:** `refresh_lockfile` must never fail solely because `power.kicad_sym` is absent or unreadable during optional lookup, and `render_kicad_schematic` must perform zero filesystem I/O.
*   **Serialization Compatibility:** No existing JSON/YAML fixtures in the workspace serialize `is_power`. New fields on `SymbolDefinition` (`power_scope`, `shared_pins`) use `#[serde(default, skip_serializing_if = "Option::is_none")]` and `#[serde(default, skip_serializing_if = "Vec::is_empty")]` so serialized fixtures deserialize without error, defaulting omitted fields, without emitting empty fields.
*   **Documentation Lints:** Workspace `Cargo.toml` enforces `missing_docs = "warn"`; all new `pub` types, enum variants, fields, constants, and methods must include `///` doc comments.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

The work is partitioned into three incremental phases; each phase leaves the workspace buildable and testable.

### Phase 1: Symbol IR, Pin Consumers, and Unified Serializer

#### 1. `crates/netloom-core/src/symbol/mod.rs` (Modify)

*   **Type / Scope:** Core symbol IR, parser, flattener, and S-expression serializer.
*   **Proposed Changes:**
    *   Add `pub enum PowerScope { Unspecified, Global, Local }` deriving `Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema` with `#[serde(rename_all = "snake_case")]` and `///` doc comments on the enum and all variants.
    *   Re-export `PWR_FLAG_SYMBOL_ID` from `resolver`.
    *   On `SymbolDefinition` (replacing `pub is_power: bool`) and `RawSymbol` (replacing `is_power: bool`):
        *   Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub power_scope: Option<PowerScope>`.
        *   Add `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub shared_pins: Vec<SymbolPin>` on `SymbolDefinition`.
        *   Add `pub const fn is_power(&self) -> bool { self.power_scope.is_some() }`.
    *   Update `parse_raw_symbol`: parse `(power global)` as `Some(PowerScope::Global)`, `(power local)` as `Some(PowerScope::Local)`, and bare `(power)` (or any unrecognized scope token) as `Some(PowerScope::Unspecified)`.
    *   Update `resolve_symbol`:
        *   In the `(extends ...)` branch: merge `power_scope` so a child `Some(Global | Local)` overrides the parent, while a child `Some(Unspecified)` preserves a parent's `Some(Global | Local)` (or sets `Some(Unspecified)` if parent was `None`); append `raw.shared_pins` via `merged.shared_pins.extend(raw.shared_pins.clone())`.
        *   In the non-extending branch: keep `raw.shared_pins` in `SymbolDefinition.shared_pins` instead of copying them into `units[1].pins`; still guarantee `units` contains at least an empty Unit 1 (`unit_number: 1, body_style: 1`); default `in_bom` and `on_board` to `raw.power_scope.is_none()`.
    *   Add `pub fn unit_pins(&self, unit_number: u32) -> impl Iterator<Item = &SymbolPin>` yielding pins from `self.units.get(&unit_number)` followed by `self.shared_pins`, and update `instantiate_units(&self)` to iterate `self.unit_pins(su.unit_number)`.
    *   Add `pub fn to_sexpr_with_lib_id(&self, lib_id: &str, strip_lib_prefix_for_subsymbols: bool) -> SExpr` and delegate `SymbolDefinition::to_sexpr(&self)` to `self.to_sexpr_with_lib_id(&self.symbol_id, false)`:
        *   Top-level symbol name is always `lib_id`. When `strip_lib_prefix_for_subsymbols` is `true`, compute `<sub_prefix>` via `lib_id.split_once(':').filter(|(l, p)| !l.is_empty() && !p.is_empty()).map_or(lib_id, |(_, part)| part)` (matching `export::split_symbol_id`); otherwise use `lib_id`.
        *   Emit `(power global)` for `Some(PowerScope::Global)`, `(power local)` for `Some(PowerScope::Local)`, `(power)` for `Some(PowerScope::Unspecified)`, and nothing for `None`.
        *   Keep `pin_to_sexpr`'s existing `(hide yes)` placement (after `(name ...)` and `(number ...)`).
        *   Emit `<sub_prefix>_0_0` when `!self.shared_pins.is_empty()` and `<sub_prefix>_0_1` when `!self.shared_graphics.is_empty()`.
        *   Emit `<sub_prefix>_<unit_number>_<body_style>` for each unit in `self.units.values()` only when `!unit.graphics.is_empty() || !unit.pins.is_empty()`.
    *   Update `parse_library_flags_prefix_inheritance_and_to_sexpr_roundtrip` (`L1675–1684`) to assert `pwr.is_power()`, `pwr.shared_pins.len() == 1`, `u1.pins.is_empty()`, `pwr.unit_pins(1).count() == 1`, and `_0_0` output; update `assert!(pwr.is_power)` / `assert!(!def.is_power)` to method calls; add unit tests for `(power global)`, `(power local)`, and `(extends ...)` merging of `power_scope` and `shared_pins`.

#### 2. `crates/netloom-core/src/symbol/custom.rs` (Modify)

*   **Type / Scope:** Inline custom symbol materializer.
*   **Proposed Changes:** Replace `is_power: false` with `power_scope: None` and `shared_pins: Vec::new()` in `materialize_custom_symbol`.

#### 3. `crates/netloom-core/src/export.rs` (Modify)

*   **Type / Scope:** KiCad `.net` netlist exporter and test fixtures.
*   **Proposed Changes:**
    *   In `build_libparts_expr`, after iterating `def.units.values()`, also iterate `&def.shared_pins` once to record shared pins without per-unit duplication.
    *   Replace `is_power: false` with `power_scope: None` and `shared_pins: Vec::new()` in the test `SymbolDefinition` literal.

#### 4. `crates/netloom-core/src/export/schematic.rs` (Modify — Phase 1 Portion)

*   **Type / Scope:** I/O-free KiCad 10 `.kicad_sch` schematic exporter.
*   **Proposed Changes:**
    *   Delete `symbol_def_to_lib_symbol_sexpr` and the 6 private items used exclusively by it (`STANDARD_SYMBOL_PROPS`, `lib_property_to_sexpr`, `lib_pin_to_sexpr`, `graphic_to_sexpr`, `stroke_to_sexpr`, `fill_to_sexpr`). Replace call sites in `render_kicad_schematic` and `symbol_graphics_and_lib_symbol_flags_serialize_cleanly` (`L1710`, `L1734`, `L1741`) with `def.to_sexpr_with_lib_id(lib_id, true)`.
    *   In `resolve_unit_pin_geometries`, keep the `sym_def.units.get(&unit.unit_number)` guard and iterate `sym_def.unit_pins(unit.unit_number)` instead of `&sym_unit.pins`.
    *   Replace `is_power` with `power_scope` (`None` in `synthesize_fallback_symbol`, `Some(PowerScope::Unspecified)` in `symbol_graphics_and_lib_symbol_flags_serialize_cleanly`) and add `shared_pins: Vec::new()`.

#### 5. `crates/netloom-gui/src/geometry.rs` (Modify)

*   **Type / Scope:** GUI unit bounding-box geometry and test helpers.
*   **Proposed Changes:**
    *   In `compute_unit_world_bounds`, inside `if let Some(sym_unit) = def.units.get(&unit_number)`, iterate `def.unit_pins(unit_number)` instead of `&sym_unit.pins`.
    *   Replace `is_power: false` with `power_scope: None` and `shared_pins: Vec::new()` in `make_symbol`.

#### 6. `crates/netloom-gui/src/scene.rs` (Modify)

*   **Type / Scope:** GUI schematic canvas scene builder.
*   **Proposed Changes:**
    *   Update `build_rendered_pins` to accept `sym_pins: impl IntoIterator<Item = &'a SymbolPin>` instead of `&[SymbolPin]`.
    *   In `SceneCache::build_internal`, inside `if let Some(sym_unit) = sym_def.units.get(&unit.unit_number)`, pass `sym_def.unit_pins(unit.unit_number)` to `build_rendered_pins`.

#### 7. `crates/netloom-gui/tests/geometry_and_layout.rs` & `crates/netloom-gui/tests/router_minimap_selection.rs` (Modify)

*   **Type / Scope:** GUI integration tests.
*   **Proposed Changes:** Replace `is_power: false` with `power_scope: None` and `shared_pins: Vec::new()` in `make_box_symbol` (`router_minimap_selection.rs`) and inline inside `scene_renders_all_kicad_graphic_primitive_kinds` (`geometry_and_layout.rs:L202–218`).

*   **Phase 1 Checkpoint:** `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.

---

### Phase 2: Optional `power:PWR_FLAG` Lockfile Resolution

#### 8. `crates/netloom-core/src/symbol/resolver.rs` (Modify)

*   **Type / Scope:** Symbol lockfile resolver (`refresh_lockfile`).
*   **Proposed Changes:**
    *   Define `/// Canonical KiCad 10 symbol ID for synthetic power-rail ERC flags.` and `pub const PWR_FLAG_SYMBOL_ID: &str = "power:PWR_FLAG";`.
    *   Keep the required `target_ids` loop unchanged so explicit requests for `power:PWR_FLAG` in `options.requested_symbols` still return `CoreError::NotFound` if missing (and still propagate parse errors via `?`).
    *   After the required loop, if `!next_lib.symbols.contains_key(PWR_FLAG_SYMBOL_ID)`:
        *   Check `lookup_in_local_libs(PWR_FLAG_SYMBOL_ID, &local_libs)`, falling back to `lookup_in_kicad_dirs(PWR_FLAG_SYMBOL_ID, &options.kicad_lib_dirs, &mut kicad_cache).ok().flatten()`.
        *   If `Some(def)`, insert into `next_lib`, push `PWR_FLAG_SYMBOL_ID.to_owned()` into `report.refreshed`, and call `report.refreshed.sort()`.
        *   If `None` (absent or unreadable), skip silently.
    *   Keep `report.total_locked = next_lib.symbols.len()`.

#### 9. `crates/netloom-core/tests/symbol_lockfile.rs` (Modify)

*   **Type / Scope:** Symbol lockfile integration tests.
*   **Proposed Changes:**
    *   Add tests for `(power global)` / `(power local)` and `_0_0` shared-pin parse/serialize round-tripping without emitting an empty `_1_1` sub-symbol.
    *   Add tests verifying `refresh_lockfile`:
        *   Locks `power:PWR_FLAG` when `power.kicad_sym` is present in `kicad_lib_dirs` or `local_sym_files` (including on circuits with zero externally driven power rails).
        *   Skips silently when `power.kicad_sym` is absent or malformed.
        *   Preserves an already-locked `power:PWR_FLAG` during offline refresh.
        *   Returns `CoreError::NotFound` if `power:PWR_FLAG` is explicitly requested in `options.requested_symbols` and missing.

*   **Phase 2 Checkpoint:** `cargo test -p netloom-core`.

---

### Phase 3: Lockfile-First `PWR_FLAG` Embedding, Single-Serializer Fallback, ERC Gate, and Docs

#### 10. `crates/netloom-core/src/export/schematic.rs` (Modify — Phase 3 Portion)

*   **Type / Scope:** KiCad 10 `.kicad_sch` schematic exporter (`PWR_FLAG` emission).
*   **Proposed Changes:**
    *   Replace the ~87-line hand-built `builtin_pwr_flag_lib_symbol_sexpr()` with `builtin_pwr_flag_symbol() -> &'static SymbolDefinition` backed by `std::sync::OnceLock` parsing an embedded stock KiCad 10 `power:PWR_FLAG` `.kicad_sym` constant—retaining `(power global)`, `(in_bom yes)`, `(on_board yes)` (so `resolve_symbol` does not default them to `no` for power symbols), `(property "ki_keywords" "flag power" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))`, `PWR_FLAG_0_0`, and `PWR_FLAG_0_1`—via `SymbolLibrary::parse_with_lib_prefix`.
    *   Move the `PinElectricalType` import (`schematic.rs:L16`) into `#[cfg(test)] mod tests` since removing `builtin_pwr_flag_lib_symbol_sexpr()` eliminates its only non-test use (preventing `unused_imports` under `clippy -D warnings`).
    *   In `render_kicad_schematic`, when `!pwr_flag_rails.is_empty() && !resolved_symbols.contains_key(PWR_FLAG_SYMBOL_ID)`, select `symbols.get(PWR_FLAG_SYMBOL_ID).unwrap_or_else(|| builtin_pwr_flag_symbol())` and emit `def.to_sexpr_with_lib_id(PWR_FLAG_SYMBOL_ID, true)`.
    *   Replace the hardcoded `"power:PWR_FLAG"` string in `build_pwr_flag_symbol_sexpr` with `PWR_FLAG_SYMBOL_ID`.

#### 11. `crates/netloom-core/tests/export_exporters.rs` (Modify)

*   **Type / Scope:** Exporter integration tests.
*   **Proposed Changes:**
    *   Remove `"lib_symbol_mismatch"` from the ignored-violation match in `verify_with_kicad_cli` (`L563–568`).
    *   Add unit/integration tests verifying `render_kicad_schematic`:
        *   Embeds the lockfile's `power:PWR_FLAG` when present in `SymbolLibrary`.
        *   Silently falls back to the built-in `power:PWR_FLAG` (including `ki_keywords`, `(power global)`, `PWR_FLAG_0_0`, and `PWR_FLAG_0_1`) when absent.
        *   Guards against duplicate `(symbol "power:PWR_FLAG" ...)` entries in `(lib_symbols ...)` when a component also references `power:PWR_FLAG`.
        *   Emits 0 `PWR_FLAG` entries in `.net` and JLCPCB BOM CSV outputs.

#### 12. `crates/netloom-cli/tests/phase4_envelope_follower_gate.rs` (Modify)

*   **Type / Scope:** End-to-end `envelope_follower` ERC verification gate test.
*   **Proposed Changes:**
    *   Remove `"lib_symbol_mismatch"` from the ignored-violation match in `verify_kicad_cli_erc_and_parity` (`L244–249`) so any `lib_symbol_mismatch` warning fails the test when running unsandboxed `kicad-cli sch erc --severity-all --format json`.

#### 13. `crates/netloom-core/src/symbol/README.md` & `crates/netloom-core/src/export/README.md` (Modify)

*   **Type / Scope:** Module documentation.
*   **Proposed Changes:**
    *   In `symbol/README.md`: document `PowerScope`, `SymbolDefinition.power_scope`, `SymbolDefinition.shared_pins`, `SymbolDefinition::is_power`, `SymbolDefinition::unit_pins`, `SymbolDefinition::to_sexpr_with_lib_id`, `PWR_FLAG_SYMBOL_ID`, and best-effort `power:PWR_FLAG` resolution in `refresh_lockfile`.
    *   In `export/README.md`: document lockfile-first `power:PWR_FLAG` embedding with single-serializer built-in fallback, duplicate `lib_symbols` guard, and delegation to `SymbolDefinition::to_sexpr_with_lib_id`.

### Verification Plan

*   **Compilation/Build:** `cargo check --workspace --all-targets`
*   **Unit & Integration Tests:** `cargo test --workspace` (or `cargo nextest run --workspace`)
*   **Static Analysis & Linting:** `cargo clippy --workspace --all-targets -- -D warnings`
*   **E2E / KiCad 10 ERC Verification (Unsandboxed — host `sym-lib-table` accessible):**
    1. Run `symbol_refresh` with KiCad 10 symbol libraries configured, export `envelope_follower.kicad_sch`, and run `kicad-cli sch erc --severity-all --format json` — verify **0 errors**, **0 electrical warnings**, and **0 `lib_symbol_mismatch` warnings** across all 80 components and `#FLG01`–`#FLG03`.
    2. Export `envelope_follower.kicad_sch` with `power:PWR_FLAG` omitted from `SymbolLibrary` (exercising the offline built-in fallback path) and run `kicad-cli sch erc --severity-all --format json` — verify **0 errors**, **0 electrical warnings**, and **0 `lib_symbol_mismatch` warnings**.

--------------------------------------------------------------------------------

*Drafted with EGM*
