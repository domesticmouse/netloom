# Opt-In Partial Loading for Malformed `.kicad_sym` Libraries (Issue #70)

*   **Author:** Brett Morgan (`domesticmouse`)
*   **Status:** Proposed
*   **Date:** 2026-12-20

--------------------------------------------------------------------------------

## Overview

Netloom locks KiCad 10 symbol definitions into each Circuit's `<circuit>.symbols.kicad_sym` lockfile by reading external `.kicad_sym` libraries (`local_sym_files` and `kicad_lib_dirs`) during `symbol_refresh`. Today, `SymbolLibrary::parse` validates every `(symbol ...)` entry in a file strictly and aborts on the first malformed entry. As a result, a single broken symbol inside a multi-symbol vendor or KiCad library prevents Netloom from loading any valid symbol from that file.

This design introduces an opt-in `--skip-malformed` (`skip_malformed: bool`) mode for external `.kicad_sym` libraries across `netloom-core`, `netloom-cli`, and the MCP `symbol_refresh` tool. When enabled, Netloom isolates per-symbol validation failures inside syntactically valid S-expression files, skips unrelated broken symbols, and reports structured diagnostics (`{ source_file, symbol_id, kind, message }`) in `SymbolRefreshReport`. Default parsing and Circuit lockfile (`<circuit>.symbols.kicad_sym`) loading remain strictly validated so lockfiles fail fast instead of dropping symbols on save.

## The Problem

External `.kicad_sym` libraries—especially third-party vendor downloads (SnapEDA, EasyEDA, UltraLibrarian) and large multi-symbol KiCad collections—occasionally contain one malformed `(symbol ...)` definition alongside hundreds of valid ones (for example, a truncated `(property "Ref")`, a `(pin ...)` missing its number or electrical type, a `(text)` without content, or a broken `(extends ...)` chain).

Strict validation (established in issue #57, hardening `netloom-core` external-input boundaries) prevents silent data corruption, but propagating a per-symbol validation error out of the whole file blocks loading valid symbols from the same file:

1. **Unrelated failures block valid work:** A user or LLM agent requesting `Vendor:GoodPart` from a 200-symbol library is blocked if `Vendor:UnrelatedBrokenPart` in the same file fails validation.
2. **Naive lenient loading is unsafe:** Relaxing validation globally or on `<circuit>.symbols.kicad_sym` would silently drop broken symbols from a Circuit's lockfile on the next save, violating issue #57's data-integrity guarantees.
3. **Opaque failure on requested symbols:** Skipping broken entries without distinguishing "unrelated broken symbol" from "requested broken symbol" would turn a malformed requested symbol into a misleading `NotFound` error—or silently load a stale copy from a lower-precedence source without warning the user.

This design resolves all three constraints by scoping partial loading strictly to opt-in external library reads, reporting every skipped malformed symbol and duplicate symbol name as structured diagnostics, and failing with `CoreError::Validation` (naming any available lower-precedence fallback) whenever a requested symbol is malformed.

## Goals

*   Allow users and LLM agents to opt into `--skip-malformed` (`skip_malformed: bool`) on `symbol_refresh` (via `netloom-core`, `netloom-cli`, and MCP `symbol_refresh`) so valid symbols load from syntactically valid external `.kicad_sym` files that contain unrelated malformed `(symbol ...)` entries.
*   Keep default `SymbolLibrary::parse*` calls and all `<circuit>.symbols.kicad_sym` lockfile reads strictly validated so malformed lockfiles fail fast instead of dropping symbols on save.
*   Surface deterministic, structured diagnostics (`{ source_file, symbol_id, kind, message }`) in `SymbolRefreshReport` (and CLI Human, Agent, and JSONL output) covering both skipped malformed symbols (`skipped_malformed`) and duplicate symbol names in the same file (`duplicate_symbol`), including unnamed `(symbol)` entries tagged as `"<unnamed #N>"` and diagnostics from best-effort `power:PWR_FLAG` probes.
*   Fail with `CoreError::Validation` whenever a *requested* symbol (or its `(extends ...)` parent) is malformed in a matched external source—never returning a generic `NotFound` and never silently falling back—while naming the lower-precedence source when a valid fallback exists.
*   Preserve wire compatibility for `Request::SymbolRefresh` and `SymbolRefreshReport` over live GUI `AF_UNIX` IPC.

## Non-Goals

*   Interactive symbol repair, editing workflows, or automatic patching of `.kicad_sym` files on disk.
*   Partial or lenient loading of Circuit lockfiles (`<circuit>.symbols.kicad_sym`) or changing default strict parsing behavior.
*   Recovering from raw S-expression syntax errors (unbalanced parentheses, invalid top-level `(kicad_symbol_lib ...)` form, or nesting deeper than `MAX_SEXPR_DEPTH`, currently `256` in `symbol/sexpr.rs`).
*   Adding line, column, or byte-offset span tracking to `SExpr`.
*   Sub-symbol or pin-level partial recovery (dropping individual malformed pins or properties inside a symbol would corrupt netlists and ERC).
*   Adding `--allow-fallback` override flags or batching multiple `target_id` failures into one error envelope.

## Open Questions

None.

## Critical User Journeys (CUJs)

### CUJ 1: Loading a Valid Symbol from a Library Containing an Unrelated Malformed Symbol

*   **Given**: A Circuit requests `Vendor:GoodOpAmp`, and `Vendor.kicad_sym` is syntactically valid S-expression text containing valid `GoodOpAmp` and malformed `BrokenPart` (e.g., truncated `(property "Ref")`).
*   **When**: The user or agent runs `symbol_refresh` with `--skip-malformed` (`skip_malformed: true`).
*   **Then**: `Vendor:GoodOpAmp` is locked into `<circuit>.symbols.kicad_sym`, the command exits `0` (`ok: true`), and `SymbolRefreshReport.diagnostics` contains one `skipped_malformed` entry with `{ source_file: ".../Vendor.kicad_sym", symbol_id: "Vendor:BrokenPart", kind: "skipped_malformed", message: "..." }`. Without `--skip-malformed`, the same command fails strictly with `CoreError::Validation`.

### CUJ 2: Requesting a Symbol That Is Malformed (With a Valid Fallback in a Lower-Precedence Source)

*   **Given**: A Circuit requests `Device:R`. A higher-precedence source (`local_sym_files` or an earlier `kicad_lib_dirs` entry) contains a malformed `Device:R`, while a lower-precedence source (a later `kicad_lib_dirs` entry or the existing Circuit lockfile) contains a valid `Device:R`.
*   **When**: The user or agent runs `symbol_refresh --skip-malformed`.
*   **Then**: `symbol_refresh` does not silently fall back and does not return `NotFound`. It fails with `CoreError::Validation` describing the parse error in the higher-precedence source and noting that a valid fallback is available in the lower-precedence source.

### CUJ 3: Handling Transitive `(extends ...)`, Unnamed `(symbol)`, and Duplicate Names in One File

*   **Given**: An external library file contains (a) `Parent` with a malformed pin and `Child` with `(extends "Parent")`, (b) an unnamed `(symbol (property "Reference" "U"))` entry, and (c) two `(symbol "DupPart" ...)` definitions where the first is malformed and the second is valid.
*   **When**: The user or agent runs `symbol_refresh --skip-malformed` requesting `DupPart`.
*   **Then**: `DupPart` loads using the second (last-write-wins) definition; `SymbolRefreshReport.diagnostics` reports `duplicate_symbol` for `DupPart`, `skipped_malformed` for the superseded first `DupPart`, `skipped_malformed` for `Parent`, `skipped_malformed` for `Child` citing that it extends malformed `Parent` (not `NotFound`), and `skipped_malformed` for `"<unnamed #N>"` (unqualified).

### CUJ 4: Protecting the Circuit Lockfile and Rejecting Broken S-Expression Syntax

*   **Given**: Either (a) `<circuit>.symbols.kicad_sym` contains a malformed symbol, or (b) an external `.kicad_sym` file has unbalanced parentheses.
*   **When**: Any Netloom command loads the Circuit lockfile, or `symbol_refresh --skip-malformed` reads the syntactically broken external file.
*   **Then**: Loading fails immediately with a validation error; no symbols are silently dropped from `<circuit>.symbols.kicad_sym`, and no partial recovery is attempted on syntactically invalid S-expression files.

## Technical Plan (Architecture)

### Existing System Context

`refresh_lockfile` resolves the deterministic union of `target_ids` (all symbols already in the existing lockfile, all `Component.symbol_id` values in the `Circuit`, explicit `requested_symbols`, and any inline `custom_symbols`) across four sources in precedence order:

1. **Inline `custom_symbols`:** Pin-only custom symbol specifications materialized into KiCad 10 symbols via `materialize_custom_symbol()` (always strict; short-circuits external lookups).
2. **Project-local `local_sym_files`:** Searched in two passes—Pass 1 checks exact `symbol_id` match or matching filename stem (`file_stem` equal to the library prefix `want_lib` of `symbol_id`) plus bare symbol name (`req_name`); Pass 2 checks bare `req_name` in any supplied local file.
3. **KiCad library directories (`kicad_lib_dirs`):** Searched in directory order for `<dir>/<lib_name>.kicad_sym`, cached by file path per refresh run.
4. **Existing Circuit lockfile:** Loaded strictly from `<circuit>.symbols.kicad_sym` by `CircuitStore::load_symbol_library_unlocked`.

After resolving `target_ids`, if `power:PWR_FLAG` (KiCad's synthetic power-rail flag symbol used by ERC and schematic export for externally driven power rails) is not yet in the lockfile, `refresh_lockfile` probes `local_sym_files` and `kicad_lib_dirs` on a best-effort basis so offline exports do not fail if no power library is installed.

`Request::SymbolRefresh` is dispatched through `engine::execute_read_only` because it mutates only the in-memory `SymbolLibrary` (leaving `Circuit` unmodified); the outer `CircuitStore::transact_with_symbols` (headless) or `DocumentSession` (GUI) persists the updated lockfile. `SymbolRefreshReport` summarizes `refreshed` (from external files), `materialized_custom` (from inline customs), `preserved` (kept from existing lockfile), and `total_locked`.

### High-Level Data Flow

```text
CLI (--skip-malformed) / MCP (skip_malformed)
        │
        ▼
Request::SymbolRefresh { ..., skip_malformed: bool }
        │   (headless OR live GUI AF_UNIX IPC -> engine::execute_read_only)
        ▼
refresh_lockfile(existing, circuit, &SymbolRefreshOptions { ..., skip_malformed })
        │
        ├── 1. custom_symbols ───────► materialize_custom_symbol() [always strict]
        │
        ├── 2. local_sym_files ──────► strict:  SymbolLibrary::parse()
        │                              opt-in:  SymbolLibrary::parse_partial()
        │                                       └─► PartialSymbolLibrary { library, diagnostics, .. }
        │
        ├── 3. kicad_lib_dirs ───────► strict:  SymbolLibrary::parse_with_lib_prefix()
        │      (cached by PathBuf)     opt-in:  SymbolLibrary::parse_with_lib_prefix_partial()
        │                                       └─► PartialSymbolLibrary { library, diagnostics, .. }
        │
        ├── 4. existing lockfile ────► [always loaded strictly by CircuitStore::load_symbol_library_unlocked]
        │
        ▼
For each target_id in sorted target_ids:
  Ordered Source Cursor: LocalPass1 -> LocalPass2 -> KicadDir -> Existing
  ├─ Found(def)     ─► insert into next_lib
  ├─ Malformed(...) ─► advance the same cursor in best-effort mode to find first valid fallback
  │                    └─► return Err(CoreError::Validation("<parse error>[; a valid fallback is available in <source>]"))
  └─ NotFound       ─► Err(CoreError::NotFound)
        │
        ▼
Best-effort power:PWR_FLAG probe (if absent from next_lib):
  ├─ Found(def) ─► insert into next_lib
  ├─ Malformed / NotFound / I/O error ─► ignore error (diagnostics from parsed power.kicad_sym still collected)
        │
        ▼
SymbolRefreshReport { refreshed, materialized_custom, preserved, total_locked, diagnostics }
```

### 1. Pure Parser Layer (`crates/netloom-core/src/symbol/mod.rs`)

Keep `symbol/mod.rs` free of filesystem I/O and `Path` dependencies. Add `SymbolLibrary::parse_partial` and `SymbolLibrary::parse_with_lib_prefix_partial` sharing the same internal two-phase parser as strict `parse` and `parse_with_lib_prefix` so strict and partial validation rules cannot drift.

*   **Public output (`PartialSymbolLibrary`):** Exposes `library: SymbolLibrary` (all valid, flattened symbols), `diagnostics: Vec<SymbolParseDiagnostic>` (`kind`, `symbol_id`, `message`), and a read-only `failure_reason(&self, symbol_id: &str) -> Option<&str>` method backed by an internal failure map for symbols whose final outcome in the file is malformed.
*   **File-level validation stays strict:** Raw S-expression syntax errors, non-list roots, and missing `(kicad_symbol_lib ...)` tags always return `Err(CoreError::Validation)`.
*   **Per-symbol isolation (Phase 1):**
    *   Unnamed `(symbol)` entries (missing or non-string/non-atom first child) are skipped in partial mode and reported with `symbol_id: "<unnamed #N>"` (1-based top-level `(symbol ...)` index). Synthetic `"<unnamed #N>"` identifiers are **exempt** from `lib_prefix` qualification.
    *   Duplicate symbol names in the same file (checked on the post-`lib_prefix` qualified name) emit `duplicate_symbol` and follow last-write-wins semantics: a later valid definition supersedes an earlier failure, and a later malformed definition supersedes an earlier valid one. Every malformed `(symbol ...)` encountered in Phase 1 emits `skipped_malformed` immediately (even if superseded by a later valid duplicate), while the internal failure map tracks only the final outcome so a superseded valid symbol loads as `Found`.
*   **Transitive `(extends ...)` resolution (Phase 2):**
    *   In partial mode, `resolve_symbol` receives Phase 1's failure map and walks `raw_symbols` to the root ancestor failure without depending on `BTreeMap` iteration order. When an ancestor failed Phase 1, `Child` fails with `CoreError::Validation` citing that it extends a malformed parent rather than returning `NotFound`.
*   **Diagnostic `symbol_id` convention:** Diagnostics from `kicad_lib_dirs` use the library-qualified ID (`<LibName>:<name>` via `parse_with_lib_prefix_partial`); diagnostics from `local_sym_files` use the raw symbol name as written in the file (via `parse_partial`); unnamed entries always use `"<unnamed #N>"`.

### 2. Multi-Source Resolver & Unified Precedence Cursor (`crates/netloom-core/src/symbol/resolver.rs`)

*   **Options & Report:** Add opt-in `skip_malformed: bool` to `SymbolRefreshOptions` and `diagnostics: Vec<SymbolRefreshDiagnostic>` (`{ source_file, symbol_id, kind, message }`) to `SymbolRefreshReport`.
*   **Unified Precedence Cursor:** Replace separate imperative fallback resumption logic with a single ordered source cursor stepping through `LocalPass1` (exact `symbol_id`, then `want_lib == file_stem` + bare `req_name`), `LocalPass2` (bare `req_name` in any local file), `KicadDir` (ordered `kicad_lib_dirs` with per-path caching), and `Existing` (in-memory lockfile). Each step yields `Found(def)`, `Malformed { source_file, symbol_id, message }`, or `NotFound`.
    *   On `Found`, resolution succeeds immediately.
    *   On `Malformed`, capture the primary error and advance the **same** cursor in best-effort mode (swallowing I/O or syntax errors in lower-precedence files so they never mask the primary error). If a lower-precedence source yields `Found`, append `"; a valid fallback is available in <source>"` (file path or `"the existing Circuit lockfile"`) to the `CoreError::Validation` message.
*   **Best-Effort `power:PWR_FLAG` & Deterministic Diagnostics:** An unrequested `power:PWR_FLAG` returning `Malformed` does not fail the refresh. Diagnostics are collected once per unique parsed `PathBuf` (deduplicated across both `local_sym_files` and `kicad_cache`, including `power.kicad_sym` when probed) and sorted deterministically by `(source_file, symbol_id, kind, message)` (ADR-0003).

### 3. Protocol, Engine, CLI, and MCP Plumbing

*   **Protocol & Engine (`protocol.rs`, `engine.rs`):** Add `skip_malformed: bool` (omitted when `false` on the wire) to `Request::SymbolRefresh` and pass it into `SymbolRefreshOptions`. Live GUI `AF_UNIX` IPC (`crates/netloom-gui/src/session.rs`) forwards `Request::SymbolRefresh` directly to `execute_read_only` with no production IPC changes (only an existing unit test struct literal in `session.rs` requires updating).
*   **CLI & MCP (`cli.rs`, `main.rs`, `mcp.rs`):** Expose `--skip-malformed` on `netloom symbol refresh` and `skip_malformed` on the MCP `symbol_refresh` tool, documenting opt-in external-library-only behavior and lockfile strictness.
*   **Formatting (`format.rs`):**
    *   When `report.diagnostics` is empty, Human, Agent, and JSONL outputs remain unchanged.
    *   When non-empty, JSONL emits the full lossless `report.diagnostics` array; Human and Agent text presets emit up to **20** diagnostic lines followed by a truncation summary line (`... and <N> more diagnostics (use --format jsonl for full list)`) when capped, reusing existing text sanitization in `format.rs` to keep Agent lines single-line and parseable.

### 4. Lockfile Integrity Guarantee

`CircuitStore::load_symbol_library_unlocked` (`crates/netloom-core/src/persistence.rs`) continues to call `SymbolLibrary::parse(&content)` directly. No opt-in path exists from `CircuitStore` to `parse_partial`, preventing `CircuitStore` from partially loading `<circuit>.symbols.kicad_sym` or dropping malformed symbols on save.

## Alternatives Considered

### Alternative A: Full Interactive Loading and Repair Workflow (Original Issue #70 Framing)

*   **Pros**: Allows users or LLM agents to inspect, edit, and patch broken `.kicad_sym` entries directly inside Netloom.
*   **Cons**: Introduces stateful repair sessions, source-file mutation hazards (especially for read-only system KiCad libraries), and adds CLI, MCP, and GUI surface area before confirming whether skipping malformed entries resolves external library import failures.
*   **Reason for Rejection**: Skipping broken symbols in external libraries with structured feedback addresses the immediate import blocker without stateful repair complexity; interactive repair can be layered on later if needed.

### Alternative B: Partial Loading on Circuit Lockfiles (`<circuit>.symbols.kicad_sym`)

*   **Pros**: Allows opening a Circuit even if its lockfile was manually edited into a broken state.
*   **Cons**: Because `CircuitStore::transact_with_symbols` rewrites `<circuit>.symbols.kicad_sym` via `to_kicad_sym()`, skipping a malformed symbol during lockfile load would silently delete that symbol from disk on the next save.
*   **Reason for Rejection**: Lockfiles must remain strictly validated to prevent silent symbol deletion on save.

### Alternative C: Resynchronizing Raw S-Expression Syntax Errors

*   **Pros**: Could recover valid symbols from a `.kicad_sym` file even when another symbol has unbalanced parentheses or truncated S-expression framing.
*   **Cons**: Requires a resynchronizing tokenizer/parser that guesses where the next top-level `(symbol ...)` starts, risking mis-parsed symbols or subtle corruption from unbalanced nesting.
*   **Reason for Rejection**: Only syntactically valid S-expression files are eligible for partial loading; raw syntax errors must fail the file.

### Alternative D: Line, Column, and Byte-Offset Span Tracking in `SExpr`

*   **Pros**: Gives exact file coordinates for every malformed node inside a `.kicad_sym` file.
*   **Cons**: Complicates the zero-dependency `SExpr` enum and parser across all callers and tests when `{ source_file, symbol_id, kind, message }` already identifies the failing symbol.
*   **Reason for Rejection**: `{ source_file, symbol_id, kind, message }` provides sufficient diagnostic feedback without modifying `SExpr`.

### Alternative E: Default-On Partial Loading for External Libraries

*   **Pros**: Unblocks broken third-party libraries automatically without passing a flag.
*   **Cons**: Weakens issue #57's strict external-input boundary by default and could mask regressions in project-local `.kicad_sym` files during CI or automated runs.
*   **Reason for Rejection**: Partial loading must be opt-in (`--skip-malformed`) so strict validation remains the default everywhere.

### Alternative F: Silent Fallback to Lower-Precedence Sources on Malformed Requested Symbols

*   **Pros**: Keeps `symbol_refresh` succeeding if a local override is broken but a KiCad library or existing lockfile has a valid copy.
*   **Cons**: Silently serves stale or lower-precedence symbol geometry when the user provided a higher-precedence override, hiding the fact that their override was broken.
*   **Reason for Rejection**: A malformed requested symbol must fail with `CoreError::Validation` while naming any available valid fallback in a lower-precedence source.

### Alternative G: Poison-on-Error for Duplicate Symbol Names in the Same File

*   **Pros**: Guarantees that any malformed occurrence of `"Foo"` prevents `"Foo"` from loading from that file regardless of ordering.
*   **Cons**: Diverges from strict mode's last-write-wins (`BTreeMap::insert`) behavior and blocks a valid appended override in a file that has an earlier broken entry.
*   **Reason for Rejection**: Last-write-wins with `duplicate_symbol` and `skipped_malformed` diagnostics preserves strict-mode ordering while surfacing both the duplicate name and any malformed occurrence.

### Alternative H: Failing the Entire File on Unnamed `(symbol)` Entries

*   **Pros**: Avoids synthetic `"<unnamed #N>"` identifiers in diagnostics.
*   **Cons**: A single truncated `(symbol)` form without a name token blocks every valid symbol in the library.
*   **Reason for Rejection**: Skipping unnamed `(symbol)` entries with a 1-based ordinal tag (`"<unnamed #N>"`) keeps unrelated valid symbols loadable.

### Alternative I: Suppressing Diagnostics from Best-Effort `power:PWR_FLAG` Probes

*   **Pros**: Keeps `SymbolRefreshReport.diagnostics` focused strictly on libraries referenced by `target_ids`.
*   **Cons**: Hides malformed symbols encountered in `power.kicad_sym` when debugging `power:PWR_FLAG` resolution.
*   **Reason for Rejection**: All files parsed during `refresh_lockfile` should report their diagnostics uniformly.

### Alternative J: `--allow-partial` Flag and Separate `skipped_symbols` / `warnings` Report Fields

*   **Pros**: `skipped_symbols` lets callers count skipped entries without filtering by `kind`.
*   **Cons**: `--allow-partial` can be misread as allowing partial pin/property recovery inside a single symbol, and splitting `skipped_symbols` and `warnings` creates two separate reporting channels on `SymbolRefreshReport`.
*   **Reason for Rejection**: `--skip-malformed` names the behavior directly, and a single `diagnostics` list with `kind` avoids maintaining parallel fields on `SymbolRefreshReport` and allows adding new `SymbolDiagnosticKind` variants without changing the report schema.

## Risks & Limits

*   **Diagnostic Payload Volume on Heavily Broken Libraries:** A large vendor `.kicad_sym` file with hundreds of broken symbols produces a large `SymbolRefreshReport.diagnostics` list. To protect terminal readability and LLM context windows without adding protocol pagination or losing data, `netloom-core` and JSONL remain lossless while `format.rs` caps Human and Agent text output at 20 diagnostics plus a summary line directing callers to `--format jsonl`.
*   **Existing-Lockfile Collision During Incremental Refresh:** Because `refresh_lockfile` includes every symbol already in `existing` inside `target_ids`, adding a new `--kicad-lib-dir` that contains a malformed copy of an already-locked symbol causes `symbol_refresh --skip-malformed` to fail with a fallback hint pointing to the existing Circuit lockfile. Users can resolve this by omitting the offending directory, supplying a healthy `--local-sym`, or overriding the symbol via `custom_symbols`.
*   **Path Safety & Local Path Disclosure:** Fallback probes into `kicad_lib_dirs` continue to execute behind the existing `crate::path_safety::validate_path_segment(lib_name, "symbol library name")?` guard (`resolver.rs:201`), preventing path traversal. Diagnostic `source_file` strings expose local filesystem paths to CLI/MCP callers, matching existing error messages in `netloom-cli`.
*   **Duplicate-Symbol Behavioral Split:** Under `--skip-malformed`, a valid file containing duplicate symbol names emits `duplicate_symbol` diagnostics, whereas strict `SymbolLibrary::parse` silently applies last-write-wins. This is an accepted trade-off to surface duplicate-name hazards when inspecting external libraries.

## Non-Functional Requirements

*   **Determinism (ADR-0003):** `SymbolRefreshReport.diagnostics` is deterministically ordered by `(source_file, symbol_id, kind, message)` and deduplicated per parsed `PathBuf`, independent of `HashMap` iteration order (`kicad_cache`).
*   **Backward & Wire Compatibility:** Both `Request::SymbolRefresh.skip_malformed` and `SymbolRefreshReport.diagnostics` omit default values on the wire (`false` / empty `Vec`), so existing CLI, MCP, and live GUI IPC callers with `skip_malformed = false` see identical JSON, JSONL, and text payloads.
*   **Performance:** Zero extra parsing work when `skip_malformed = false`. Under `--skip-malformed`, each external `.kicad_sym` file is parsed at most once per `refresh_lockfile` run; the fallback probe runs only on the error path when a requested symbol is malformed.

## Additional Resources

*   GitHub Issue #70: `domesticmouse/netloom#70`
*   GitHub Issue #57: Hardening `netloom-core` external-input boundaries
*   `crates/netloom-core/src/symbol/README.md`
*   `docs/adr/0003-yaml-circuit-symbol-lockfile-and-sqlite-projection.md`

## Future Improvements

*   **Interactive symbol repair workflow:** Once real-world malformed `.kicad_sym` diagnostics accumulate from `--skip-malformed`, a follow-up MCP/CLI command could inspect or patch specific broken symbols into a project-local override file without mutating read-only system libraries.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

All new public types, enum variants, fields, and methods must include Rust doc comments to satisfy `[workspace.lints.rust] missing_docs = "warn"` under `-D warnings`.

### Execution Phases & Checkpoints

*   **Phase 1 — Pure Partial Parser (`netloom-core`):** Implement Item 1 (`symbol/mod.rs`) and its unit tests.
    *   *Checkpoint:* `cargo test -p netloom-core --lib symbol::tests`
*   **Phase 2 — Resolver, Protocol, Engine, & Workspace Call-Site Wiring:** Implement Items 2–8 (`resolver.rs`, `protocol.rs`, `engine.rs`, `crates/netloom-gui/src/session.rs` test literal, `cli.rs`, `main.rs`, `mcp.rs`, and `symbol_lockfile.rs`) so the entire workspace compiles cleanly with the new `skip_malformed` field.
    *   *Checkpoint:* `cargo test --workspace`
*   **Phase 3 — CLI Formatting & End-to-End CLI/MCP Tests:** Implement Items 9–11 (`format.rs`, `symbol_refresh_cli.rs`, `mcp_stdio.rs`).
    *   *Checkpoint:* `cargo test -p netloom-cli`
*   **Phase 4 — Documentation & Full Verification:** Implement Items 12–13 (`symbol/README.md`, `netloom-cli/src/README.md`) and run the full Verification Plan.
    *   *Checkpoint:* `cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --all -- --check && cargo test --workspace`

### Target Files to Modify

#### 1. `crates/netloom-core/src/symbol/mod.rs` (Modify)

*   **Type / Scope**: Core Rust module (`netloom-core`) + unit tests.
*   **Proposed Changes**:
    *   Define and export:
        *   `SymbolDiagnosticKind` (`SkippedMalformed`, `DuplicateSymbol`), deriving `Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema` with `#[serde(rename_all = "snake_case")]`, plus `pub const fn as_str(self) -> &'static str` returning `"skipped_malformed"` / `"duplicate_symbol"`.
        *   `SymbolParseDiagnostic { pub symbol_id: String, pub kind: SymbolDiagnosticKind, pub message: String }`, deriving `Debug, Clone, PartialEq, Eq, PartialOrd, Ord`.
        *   `PartialSymbolLibrary { pub library: SymbolLibrary, pub diagnostics: Vec<SymbolParseDiagnostic>, pub(crate) failed_symbols: BTreeMap<String, String> }`, deriving `Debug, Clone, PartialEq`, with `pub fn failure_reason(&self, symbol_id: &str) -> Option<&str>`.
    *   Re-export `SymbolRefreshDiagnostic` from `resolver`.
    *   Add `SymbolLibrary::parse_partial(input: &str) -> Result<PartialSymbolLibrary, CoreError>` and `SymbolLibrary::parse_with_lib_prefix_partial(input: &str, lib_name: &str) -> Result<PartialSymbolLibrary, CoreError>`.
    *   Refactor `parse_library_internal(input, lib_prefix, strict: bool)` so strict `parse` and `parse_with_lib_prefix` delegate with `strict = true` and return `partial.library`.
    *   In Phase 1 (`symbol` child loop):
        *   Keep `SExpr::parse`, top-level list, and `(kicad_symbol_lib ...)` checks unconditionally strict.
        *   Track 1-based `symbol_index: usize` and `seen_names: BTreeSet<String>` (keyed by post-`lib_prefix` qualified name).
        *   If the `(symbol)` child has a missing or non-string/non-atom first token: return `Err` in strict mode; in partial mode push `SymbolParseDiagnostic { symbol_id: format!("<unnamed #{symbol_index}>"), kind: SymbolDiagnosticKind::SkippedMalformed, message: "symbol missing name".to_owned() }` (exempt from `lib_prefix`) and continue.
        *   Compute `qualified_name` using `lib_prefix` (if `Some(prefix)` and `!raw_name.contains(':')`). If `!seen_names.insert(qualified_name.clone())` in partial mode, push `SymbolParseDiagnostic { symbol_id: qualified_name.clone(), kind: SymbolDiagnosticKind::DuplicateSymbol, message: "duplicate symbol definition; later definition takes precedence".to_owned() }`.
        *   Call `parse_raw_symbol(child)`: on `Ok(raw)`, insert into `raw_symbols` (keyed by `raw_name`) and remove `raw_name` from `phase1_errors`; on `Err(err)` in partial mode, push `SkippedMalformed` for `qualified_name` immediately, remove `raw_name` from `raw_symbols`, and record `(raw_name, err.to_string())` in `phase1_errors`.
    *   In Phase 2 (`resolve_symbol`):
        *   Pass only `&phase1_errors` into `resolve_symbol`. When `raw_map.get(current)` is `None` and `phase1_errors.get(current)` is `Some(parent_err)`, return `CoreError::Validation(format!("symbol '{start_name}' extends malformed symbol '{current}': {parent_err}"))` instead of `CoreError::NotFound`. Walking `raw_map` to the root failure keeps error attribution independent of `BTreeMap` iteration order.
        *   In partial mode, on `Err(err)` record `(qualified_name, err.to_string())` in `failed_symbols` and push a `SkippedMalformed` diagnostic; also copy remaining `phase1_errors` entries into `failed_symbols` keyed by their `lib_prefix`-qualified name.
    *   Add unit tests covering: partial load skipping malformed `property`/`pin`/`text`/sub-symbol, strict mode unchanged, raw S-expression syntax error still failing partial mode, transitive `(extends ...)` malformed parent attribution (order-independent), unnamed `(symbol)` `"<unnamed #N>"` staying unqualified under `parse_with_lib_prefix_partial`, and duplicate symbol name last-write-wins (valid-then-malformed, malformed-then-valid, and bare vs. pre-qualified collision) emitting `DuplicateSymbol` and `SkippedMalformed`.

#### 2. `crates/netloom-core/src/symbol/resolver.rs` (Modify)

*   **Type / Scope**: Core Rust module (`netloom-core`) + unit tests.
*   **Proposed Changes**:
    *   Add `#[serde(default, skip_serializing_if = "std::ops::Not::not")] pub skip_malformed: bool` to `SymbolRefreshOptions`.
    *   Define `pub struct SymbolRefreshDiagnostic { pub source_file: String, pub symbol_id: String, pub kind: SymbolDiagnosticKind, pub message: String }` deriving `Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema`. (Field order directly matches the ADR-0003 deterministic sort key `(source_file, symbol_id, kind, message)`.)
    *   Add `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub diagnostics: Vec<SymbolRefreshDiagnostic>` to `SymbolRefreshReport`.
    *   Parse `local_sym_files` and cached `kicad_lib_dirs` files via `parse_partial` / `parse_with_lib_prefix_partial` when `options.skip_malformed` is `true`, and via strict `parse` / `parse_with_lib_prefix` (wrapped in an empty-diagnostic `PartialSymbolLibrary`) when `false`. Format `source_file` using `path.display().to_string()`.
    *   Implement an internal 3-state `SymbolLookup { Found(SymbolDefinition), Malformed { source_file: String, symbol_id: String, message: String }, NotFound }` and a unified ordered source cursor (`LocalPass1(idx) -> LocalPass2(idx) -> KicadDir(idx) -> Existing`):
        *   In `LocalPass1`, check each local file in order: (1) `library.get(symbol_id)` -> `Found`, (2) `failure_reason(symbol_id)` -> `Malformed`, (3) if `want_lib == file_stem`: `library.get(req_name)` -> `Found`, (4) if `want_lib == file_stem`: `failure_reason(req_name)` -> `Malformed`.
        *   In `LocalPass2`, check each local file for bare `req_name` (`library.get(req_name)` -> `Found`, then `failure_reason(req_name)` -> `Malformed`).
        *   In `KicadDir`, validate `lib_name` via `validate_path_segment`, load/cache `<dir>/<lib_name>.kicad_sym`, and check `library.get(symbol_id)` / `failure_reason(symbol_id)` / `library.get(sym_name)` / `failure_reason(sym_name)`.
        *   In `Existing`, check `existing.get(symbol_id)` -> `Found`.
    *   When a `target_id` resolves to `Malformed { source_file, symbol_id, message }`, advance the same cursor in best-effort mode (swallowing I/O or syntax errors in later sources) to locate the first valid fallback (`fallback_label`: file path or `"the existing Circuit lockfile"`). Return `CoreError::Validation` formatted as:
        *   Without fallback: `format!("requested symbol '{symbol_id}' is malformed in '{source_file}': {message}")`
        *   With fallback: `format!("requested symbol '{symbol_id}' is malformed in '{source_file}': {message}; a valid fallback is available in {fallback_label}")`
    *   Keep the best-effort `power:PWR_FLAG` lookup non-fatal on `Malformed`.
    *   Collect diagnostics once per unique parsed `PathBuf` using a single `HashSet<PathBuf>` across both `local_libs` and `kicad_cache` (including `power.kicad_sym` when probed), then call `report.diagnostics.sort()`.
    *   Update the two existing unit tests (`resolver.rs:242-289`) for the new internal lookup types, and add unit tests covering: two-pass local precedence with malformed Pass 1 vs. Pass 2 collisions, a malformed symbol in the first `kicad_lib_dirs` entry with fallback guidance pointing to the second, fallback guidance pointing to the existing lockfile, a best-effort fallback probe surviving a syntax-broken lower-precedence file, cross-source duplicate path deduplication, and `power:PWR_FLAG` non-fatal probe + diagnostic inclusion.

#### 3. `crates/netloom-core/src/protocol.rs` (Modify)

*   **Type / Scope**: Core IPC/RPC protocol schema (`netloom-core`) + unit test.
*   **Proposed Changes**:
    *   Add `#[serde(default, skip_serializing_if = "std::ops::Not::not")] skip_malformed: bool` to `Request::SymbolRefresh`.
    *   Add a unit test asserting `Request::SymbolRefresh` defaults `skip_malformed` to `false` on deserialization, omits it on serialization when `false`, and exposes `skip_malformed` and `SymbolRefreshReport.diagnostics` in `schemars::schema_for!(Request)` / `schemars::schema_for!(Response)`.

#### 4. `crates/netloom-core/src/engine.rs` (Modify)

*   **Type / Scope**: Core execution engine (`netloom-core`).
*   **Proposed Changes**:
    *   Destructure `skip_malformed` in the `Request::SymbolRefresh` match arm of `execute_read_only` and pass it into `SymbolRefreshOptions { ..., skip_malformed }`.

#### 5. `crates/netloom-gui/src/session.rs` (Modify)

*   **Type / Scope**: GUI session unit test (`netloom-gui`).
*   **Proposed Changes**:
    *   Add `skip_malformed: false` to the exhaustive `Request::SymbolRefresh` struct literal in unit test `generation_ignores_reads_and_failed_edits_and_query_never_serves_stale_rows` (`session.rs:1160-1165`).

#### 6. `crates/netloom-cli/src/cli.rs` (Modify)

*   **Type / Scope**: CLI argument parser (`netloom-cli`).
*   **Proposed Changes**:
    *   Add `#[arg(long)] pub skip_malformed: bool` to `SymbolRefreshArgs` with help text noting it opts into skipping unrelated malformed `(symbol ...)` entries in external `.kicad_sym` libraries and reporting diagnostics.

#### 7. `crates/netloom-cli/src/main.rs` (Modify)

*   **Type / Scope**: CLI request builder (`netloom-cli`).
*   **Proposed Changes**:
    *   Forward `skip_malformed: args.skip_malformed` in `parse_symbol_refresh_request` when constructing `Request::SymbolRefresh`.

#### 8. `crates/netloom-cli/src/mcp.rs` (Modify)

*   **Type / Scope**: MCP tool schema & handler (`netloom-cli`).
*   **Proposed Changes**:
    *   Add `#[serde(default)] pub skip_malformed: bool` to `SymbolRefreshParams` with a doc comment explaining opt-in external-library-only behavior.
    *   Forward `skip_malformed: params.skip_malformed` into `Request::SymbolRefresh` in `NetloomMcpServer::symbol_refresh`.
    *   Update the `#[tool(name = "symbol_refresh", description = "...")]` description to document `skip_malformed`, strict lockfile preservation, and errors with fallback guidance when a requested symbol is malformed.

#### 9. `crates/netloom-core/tests/symbol_lockfile.rs` (Modify)

*   **Type / Scope**: Integration tests (`netloom-core`).
*   **Proposed Changes**:
    *   Add `skip_malformed: false` to the two existing exhaustive struct literals: `SymbolRefreshOptions` (lines 408–435) and `Request::SymbolRefresh` (lines 612–617).
    *   Add end-to-end integration tests for `Request::SymbolRefresh` with `skip_malformed: true` vs. `false`: unrelated malformed symbol skipped + diagnostic returned, requested malformed symbol returning `Validation` error with fallback guidance, custom symbol overriding a malformed external symbol without error, and strict lockfile loading rejecting a corrupted `<circuit>.symbols.kicad_sym`.

#### 10. `crates/netloom-cli/src/format.rs` (Modify)

*   **Type / Scope**: CLI output formatter (`netloom-cli`) + unit tests.
*   **Proposed Changes**:
    *   Define `const MAX_TEXT_SYMBOL_DIAGNOSTICS: usize = 20;`.
    *   Update `ResponseData::SymbolRefresh(report)` formatting in `format_text`:
        *   **Human preset**: Keep the existing 1-line summary when `report.diagnostics.is_empty()`. When non-empty, append `\nDiagnostics ({count}):` followed by up to 20 bulleted lines (`- [{kind}] {symbol_id} ({source_file}): {message}` using `diag.kind.as_str()`), plus `\n... and {remaining} more diagnostics (use --format jsonl for full list)` if `report.diagnostics.len() > 20`.
        *   **Agent preset**: Keep the existing 1-line summary when `report.diagnostics.is_empty()`. When non-empty, append ` diagnostics={count}` to the `ok ...` line, followed by up to 20 key=value lines (`diagnostic kind={kind} symbol="{symbol_id}" source="{source_file}" message={sanitized_message}`) reusing `sanitize_human_cell_text` (replacing `\r`/`\n`/`\t` and control characters) and escaping quotes in `symbol` / `source`, plus `... and {remaining} more diagnostics (use --format jsonl for full list)` if truncated.
    *   JSONL (`append_jsonl_data`) already serializes `report` directly inside `{"kind": "symbol_refresh", "data": report}` (omitting `diagnostics` when empty).
    *   Add formatter unit tests verifying: empty diagnostics omit extra output, non-empty diagnostics match the specified Human, Agent (including spaces/newlines escaping), and JSONL formats, and >20 diagnostics trigger the truncation summary in Human/Agent while remaining lossless in JSONL.

#### 11. `crates/netloom-cli/tests/symbol_refresh_cli.rs` (Modify)

*   **Type / Scope**: CLI integration tests (`netloom-cli`).
*   **Proposed Changes**:
    *   Add tests invoking `netloom symbol refresh --skip-malformed` in Human, Agent, and JSONL formats against a temporary `.kicad_sym` containing both valid and malformed symbols, asserting exit code `0`, lockfile contents, and deterministic diagnostic output; also verify failure without `--skip-malformed` and failure with fallback guidance when requesting the malformed symbol.

#### 12. `crates/netloom-cli/tests/mcp_stdio.rs` (Modify)

*   **Type / Scope**: MCP stdio integration tests (`netloom-cli`).
*   **Proposed Changes**:
    *   Add a test exercising the `symbol_refresh` MCP tool with `skip_malformed: true`, verifying the returned `SymbolRefreshReport.diagnostics` payload over MCP JSON-RPC.

#### 13. `crates/netloom-core/src/symbol/README.md` (Modify)

*   **Type / Scope**: Module documentation.
*   **Proposed Changes**:
    *   Document `SymbolDiagnosticKind`, `SymbolParseDiagnostic`, `PartialSymbolLibrary`, `SymbolLibrary::parse_partial`, `SymbolLibrary::parse_with_lib_prefix_partial`, `SymbolRefreshDiagnostic`, `SymbolRefreshOptions::skip_malformed`, and the partial-loading and fallback-guidance invariants.

#### 14. `crates/netloom-cli/src/README.md` (Modify)

*   **Type / Scope**: Module documentation.
*   **Proposed Changes**:
    *   Document the `--skip-malformed` CLI flag, MCP `skip_malformed` parameter, and Human/Agent/JSONL diagnostic formatting (including the 20-line text cap) for `symbol refresh`.

### Verification Plan

*   **Compilation/Build**: `cargo check --workspace`
*   **Unit & Integration Tests**: `cargo test -p netloom-core -p netloom-cli` and `cargo test --workspace` (covering `netloom-gui` compilation and IPC tests)
*   **Static Analysis & Linting**: `cargo clippy --workspace --all-targets -- -D warnings`
*   **Formatting**: `cargo fmt --all -- --check`
*   **Mutation Check (before opening PR if `resolver.rs` precedence cursor logic changes)**: `cargo mutants -p netloom-core --file crates/netloom-core/src/symbol/resolver.rs` to verify precedence and fallback-probe invariants have no surviving mutants.

--------------------------------------------------------------------------------

<!-- Provenance: Drafted with Elephant-Goldfish Model (EGM). -->

*Drafted with EGM*
