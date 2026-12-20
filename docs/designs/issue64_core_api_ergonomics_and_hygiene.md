# `netloom-core` API Ergonomics, Error Chains, and Workspace Lint Hygiene

*   **Author:** Brett Morgan (`domesticmouse`)
*   **Status:** Proposed
*   **Date:** 2026-12-20

--------------------------------------------------------------------------------

## Overview

This design covers an internal library and workspace hygiene pass across `netloom-core`, `netloom-cli`, and `netloom-gui` (tracking [domesticmouse/netloom#64](https://github.com/domesticmouse/netloom/issues/64)). Because `netloom-core` is an internal workspace crate with no external consumers, this work prioritizes compile-time safety, clear error diagnostics, self-documenting Rust signatures, and consistent lint enforcement over external crate semver stability.

## The Problem

A Rust review of `netloom-core` and its workspace consumers surfaced three sources of developer friction and maintenance risk, plus two items in issue #64 that should not be implemented:

1. **Lost error chains and third-party dependency leakage:** `CoreError::Query(String)` discards the underlying `rusqlite::Error`, `serde_json::Error`, or `TryFromIntError` by converting it to a `String`, breaking `std::error::Error::source()` inspection. Meanwhile, `CoreError::Yaml(serde_yaml_ng::Error)` exposes a community-forked YAML crate in `netloom-core`'s public error enum, and `netloom-gui` depends on `serde_yaml_ng` only to parse two YAML strings in its file watcher. Separately, `ErcRule::from_str` returns `Result<_, String>` instead of a `std::error::Error` type.
2. **Boolean blindness and API ergonomics gaps:** `CircuitStore::transact_with_symbols` returns `(T, bool, bool)` (easy to swap circuit vs. symbol save flags), `CircuitStore::transact_circuit` returns `(T, bool)`, and `Net::power_rail` / `PowerRail` use `externally_driven: bool` (paired with two redundant columns `is_power_rail` and `externally_driven` in the SQLite `nets` projection). In addition, `unit_number_to_label` returns `Option<String>` even though it never returns `None`, `resolve_highlight_targets` requires `&[String]` instead of accepting `&[&str]`, and `SExpr` plus nine public enums with `as_str()` do not implement `fmt::Display`.
3. **Unexplained lint suppressions and undocumented error contracts:** Bare `#[allow(clippy::...)]` attributes across the workspace lack written rationale and do not warn when a suppression becomes stale. Fallible public functions in `netloom-core` lack `# Errors` doc sections because `clippy::missing_errors_doc` is globally allowed in the workspace.

**Scope triage on issue #64:** Two items originally filed in #64 are excluded. Adding `#[non_exhaustive]` to six internal enums (`CoreError`, `ErrorCode`, `ErcRule`, `Request`, `BatchOp`, `ResponseData`) would force wildcard `_ =>` arms in `netloom-cli` and `netloom-gui`, sacrificing compile-time exhaustiveness checks for zero external benefit. S-expression rendering deduplication between `symbol/mod.rs` and `export/schematic.rs` is already complete on the current branch.

## Goals

*   Preserve `std::error::Error::source()` on `CoreError::Query` and `CoreError::Yaml` while keeping `rusqlite::Error`, `serde_json::Error`, and `serde_yaml_ng::Error` out of `netloom-core`'s public type signatures.
*   Remove `serde_yaml_ng` from `netloom-gui/Cargo.toml` by routing YAML string parsing through `netloom-core`.
*   Give `ErcRule::from_str` a typed `ParseErcRuleError` implementing `std::error::Error`.
*   Eliminate positional boolean traps in `CircuitStore::transact_with_symbols`, `CircuitStore::transact_circuit`, and `Net::power_rail` / `PowerRail` (with fail-fast rejection of legacy `externally_driven` YAML/JSON payloads), and collapse the SQLite `nets` power-rail columns into a single `power_rail_drive` column.
*   Make `resolve_highlight_targets` accept `&[impl AsRef<str>]`, return `String` directly from `unit_number_to_label`, and implement `fmt::Display` on `SExpr`, the nine existing public `as_str()` enums, and `PowerRailDrive` without altering KiCad S-expression output bytes.
*   Convert bare `#[allow(clippy::...)]` attributes across the workspace to `#[expect(clippy::..., reason = "...")]` (dropping unfulfilled ones and explicitly handling toolchain-conditional `unknown_lints`) and enable `clippy::missing_errors_doc` for `netloom-core`, passing `cargo clippy --workspace --all-targets -- -D warnings` and the full test suite.

## Non-Goals

*   Marking public enums `#[non_exhaustive]` (`CoreError`, `ErrorCode`, `ErcRule`, `Request`, `BatchOp`, `ResponseData`).
*   Publishing `netloom-core` as a standalone crate or maintaining external semver guarantees.
*   Preserving backward compatibility with existing `.circuit.yaml` files across the `PowerRail` schema change.
*   Deduplicating S-expression rendering between `symbol/mod.rs` and `export/schematic.rs` (already completed on this branch).
*   Enabling `clippy::missing_errors_doc` on `netloom-cli` or `netloom-gui`.

## Open Questions

None. All architectural and schema questions from brainstorming and review are resolved and recorded in the sections below.

## Critical User Journeys (CUJs)

### CUJ 1: Inspecting Error Causes Across Workspace Crates

*   **Given**: A `netloom-cli` or `netloom-gui` caller invokes a fallible `netloom-core` persistence or SQL projection API that fails due to malformed YAML or a SQLite query error.
*   **When**: The caller walks the returned `CoreError`'s `std::error::Error::source()` chain (`CoreError` -> `YamlError` / `QueryError` -> underlying error), or wraps it in `anyhow::Error`.
*   **Then**: The underlying cause (`serde_yaml_ng::Error`, `rusqlite::Error`, `serde_json::Error`, or `TryFromIntError`) is reachable through `Error::source()` while `netloom-gui` has no direct `serde_yaml_ng` dependency in `Cargo.toml`.

### CUJ 2: Persisting Circuit and Symbol Mutations Without Boolean Blindness

*   **Given**: A developer adds or modifies a command handler in `netloom-cli` or `netloom-gui` that runs inside `CircuitStore::transact_with_symbols` or `CircuitStore::transact_circuit`.
*   **When**: The closure decides whether to persist the circuit, symbols, or both.
*   **Then**: The return value uses named types (`PersistCircuit` struct fields or `PersistAction` enum variants) rather than positional booleans, eliminating positional swap mistakes at call sites.

### CUJ 3: Defining and Querying Power Rails Across YAML, Protocol, ERC, and SQLite

*   **Given**: An engineer or agent defines a power rail via `.circuit.yaml`, `BatchOp::AddNet`, or `Net::power_rail` and runs ERC, KiCad schematic export, or a SQLite read query.
*   **When**: The power rail is created with `PowerRailDrive::External` or `PowerRailDrive::Internal` (or a legacy file supplies `externally_driven: true`).
*   **Then**: YAML and JSON serialize `{ drive: "external" }` / `{ drive: "internal" }`, legacy `{ externally_driven: true }` payloads fail fast at parse time via `#[serde(deny_unknown_fields)]`, ERC skips undriven-rail errors and schematic export emits `PWR_FLAG` for `External` rails, CLI human output prints `[power_rail:external]`, and SQLite `nets.power_rail_drive` stores `'external'`, `'internal'`, or `NULL` for signal nets.

### CUJ 4: Enforcing Workspace Lint Hygiene in CI

*   **Given**: A developer modifies code in `netloom-core`, `netloom-cli`, or `netloom-gui`.
*   **When**: They run `cargo clippy --workspace --all-targets -- -D warnings`.
*   **Then**: Any new fallible public function in `netloom-core` missing an `# Errors` section fails the lint check, any stale `#[expect(clippy::...)]` triggers `unfulfilled_lint_expectations`, and all remaining suppressions carry an explicit `reason`.

## Technical Plan (Architecture)

The changes span three areas centered in `netloom-core`, with caller and dependency updates in `netloom-cli` and `netloom-gui`.

```text
  netloom-cli / netloom-gui
       |   (no direct serde_yaml_ng or rusqlite exposure)
       v
  +-------------------------------------------------------------------+
  |                           netloom-core                            |
  |  #![warn(clippy::missing_errors_doc)]                             |
  |                                                                   |
  |  error.rs          CoreError::Query(QueryError) -> Error::source  |
  |                    CoreError::Yaml(YamlError)   -> Error::source  |
  |  erc.rs            ErcRule::from_str -> ParseErcRuleError         |
  |  persistence.rs    parse_circuit_yaml / parse_layout_yaml         |
  |                    transact_with_symbols -> PersistCircuit        |
  |                    transact_circuit      -> PersistAction         |
  |  model/mod.rs      PowerRail { drive: PowerRailDrive }            |
  |       |            (#[serde(deny_unknown_fields)])                |
  |       +---> protocol.rs (BatchOp::AddNet, NetSummary, JsonSchema) |
  |       +---> projection.rs (SQLite nets.power_rail_drive TEXT)     |
  |       +---> erc.rs (check_power_rail_drive)                       |
  |       +---> export/schematic.rs (PWR_FLAG emission)               |
  |  viewport.rs       resolve_highlight_targets(&[impl AsRef<str>])  |
  |  symbol/           SExpr Display (no \n); to_kicad_string (+\n)   |
  |                    unit_number_to_label(u32) -> String            |
  +-------------------------------------------------------------------+
       |                         |
       v (crate-private)         v (crate-private)
  serde_yaml_ng               rusqlite / serde_json
```

### 1. Error Chains & Third-Party Dependency Encapsulation

*   **`QueryError` (`crates/netloom-core/src/error.rs` & `projection.rs`):**
    *   Introduce `#[derive(Debug, Error)] #[error(transparent)] pub struct QueryError(QueryErrorKind)` backed by a private `#[derive(Debug, Error)] enum QueryErrorKind`:
        *   `#[error("{0}")] Sqlite(#[source] rusqlite::Error)`
        *   `#[error("{0}")] Json(#[source] serde_json::Error)`
        *   `#[error("{0}")] IntOverflow(#[source] std::num::TryFromIntError)`
        *   `#[error("{0}")] InvalidSql(String)` (no `#[source]`)
    *   Using `#[source]` instead of `#[from]` generates `Display` and `std::error::Error::source()` via `thiserror` without leaking public `From<rusqlite::Error>` or `From<serde_json::Error>` impls. Provide `pub(crate)` constructors (`sqlite`, `json`, `int_overflow`, `invalid_sql`).
    *   Change `CoreError::Query(String)` to `CoreError::Query(#[from] QueryError)`. Keep `CoreError::code(&self)` mapping `Self::Query(_)` to `ErrorCode::Query`, and keep `#[error("query error: {0}")]` so `CoreError::to_string()` remains unchanged (accepting standard `thiserror` message repetition under `anyhow` `{err:#}` formatting rather than adding custom chain-formatting logic). Remove `sqlite_err` in `projection.rs`.
*   **`YamlError` & YAML parsing helpers (`crates/netloom-core/src/error.rs`, `persistence.rs`, `crates/netloom-gui/src/watcher.rs`, `crates/netloom-gui/Cargo.toml`):**
    *   Introduce `#[derive(Debug, Error)] #[error("{0}")] pub struct YamlError(#[source] serde_yaml_ng::Error)` with a `pub(crate) const fn new(err: serde_yaml_ng::Error) -> Self` constructor (no public `From<serde_yaml_ng::Error>` impl, and not `#[error(transparent)]` so `YamlError::source()` returns `Some(&serde_yaml_ng::Error)` rather than delegating to the leaf error's `None` source).
    *   Change `CoreError::Yaml(#[from] serde_yaml_ng::Error)` to `CoreError::Yaml(#[from] YamlError)`.
    *   Expose `pub fn parse_circuit_yaml(yaml: &str) -> Result<Circuit, CoreError>` and `pub fn parse_layout_yaml(yaml: &str) -> Result<SheetLayout, CoreError>` in `persistence.rs` (reused internally by `CircuitStore::load_circuit_unlocked` and `CircuitStore::load_layout`).
    *   Update `crates/netloom-gui/src/watcher.rs` (`parse_external_snapshot`) to call `parse_circuit_yaml` and `parse_layout_yaml`, and remove `serde_yaml_ng` from `crates/netloom-gui/Cargo.toml`.
*   **`ParseErcRuleError` (`crates/netloom-core/src/erc.rs`):**
    *   Introduce `#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)] #[error("unknown ERC rule '{input}'")] pub struct ParseErcRuleError { input: String }`.
    *   Update `impl FromStr for ErcRule` to use `type Err = ParseErcRuleError`. Keep `ErcRule::parse(raw: &str) -> Option<Self>` as the `Option`-returning helper.

### 2. Persistence Transaction Types & API Ergonomics

*   **`PersistCircuit` & `PersistAction` (`crates/netloom-core/src/persistence.rs`):**
    *   Add `#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)] pub struct PersistCircuit { pub circuit: bool, pub symbols: bool }` with no extra `const fn` constructors; callers construct it with named fields and `..Default::default()`.
    *   Change `CircuitStore::transact_with_symbols`'s closure signature from `Result<(T, bool, bool), CoreError>` to `Result<(T, PersistCircuit), CoreError>`.
    *   Add `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum PersistAction { Save, Discard }` and change `CircuitStore::transact_circuit`'s closure signature from `Result<(T, bool), CoreError>` to `Result<(T, PersistAction), CoreError>`.
    *   Update call sites in `crates/netloom-cli/src/dispatch.rs` and tests, and update stale `<board>.*` filename references in `persistence.rs` doc comments to `<circuit>.*` (scoped to `persistence.rs` only).
*   **`PowerRailDrive` & `PowerRail` (`model/mod.rs`, `protocol.rs`, `engine.rs`, `erc.rs`, `export/schematic.rs`, `projection.rs`, `format.rs`):**
    *   Introduce:
        ```rust
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum PowerRailDrive {
            #[default]
            Internal,
            External,
        }
        ```
        with `pub const fn as_str(self) -> &'static str` (`"internal"` / `"external"`) and `fmt::Display`.
    *   Change `PowerRail` from `{ pub externally_driven: bool }` to `#[serde(deny_unknown_fields)] pub struct PowerRail { #[serde(default)] pub drive: PowerRailDrive }`, adding `Default` to its derives (`Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema`).
    *   Update `Net::power_rail(name: impl Into<String>, net_class: Option<&str>, drive: PowerRailDrive) -> Self`.
    *   Propagate across `engine.rs` (`apply_add_net`), `erc.rs` (`check_power_rail_drive` checks `power_rail.drive == PowerRailDrive::External` and updates diagnostic text to reference `drive: external`), `export/schematic.rs` (`PWR_FLAG` filter checks `PowerRailDrive::External`), `protocol.rs` (doc comments and `schemars` schemas), `crates/netloom-cli/src/format.rs` (human output renders `" [power_rail:external]"` for `External` and `" [power_rail]"` for `Internal`; agent output keeps `" rail=ext"` / `" rail=int"`), committed YAML fixtures, `TUTORIAL.md`, and `projection.rs`:
        *   In `projection.rs`, replace `is_power_rail INTEGER NOT NULL, externally_driven INTEGER NOT NULL` on the `nets` table with a single `power_rail_drive TEXT` column (`NULL` for signal nets, `'internal'` or `'external'` for power rails). Update `sync_nets` and all SQL queries referencing `is_power_rail` or `externally_driven`.
*   **`resolve_highlight_targets` (`crates/netloom-core/src/viewport.rs`):**
    *   Change signature from `raw_targets: &[String]` to `raw_targets: &[impl AsRef<str>]`, passing `raw.as_ref()` to `resolve_highlight_target`. Type any untyped empty slice literals (`&[] as &[&str]`) at test/call sites.
*   **`fmt::Display` implementations:**
    *   Implement `fmt::Display` delegating to `self.as_str()` on all nine existing public enums with `as_str()` (`AssemblyBucket`, `PinElectricalType`, `ErcSeverity`, `ErcRule`, `PartsLibraryClass`, `ViewportStatus`, `ViewportTargetKind`, `ViewportDrawer`, `ExportArtifactKind`) plus `PowerRailDrive`.
    *   Implement `fmt::Display` on `SExpr` (`crates/netloom-core/src/symbol/sexpr.rs`) omitting the trailing newline (standard Rust `Display` convention), while `SExpr::to_kicad_string(&self)` appends a single trailing `'\n'` so `.kicad_sym`, `.kicad_sch`, and `.net` outputs remain byte-for-byte identical.
*   **`unit_number_to_label` (`crates/netloom-core/src/symbol/mod.rs`):**
    *   Change return type from `Option<String>` to `String` without panics or lossy casts, preserving its mapping contract: `1..=26` returns `"A"` through `"Z"`, and out-of-range values (`0` or `>= 27`) return `unit_number.to_string()`. Simplify its sole caller (`SymbolDefinition::instantiate_units` in `crates/netloom-core/src/symbol/mod.rs`).

### 3. Workspace Lint Hygiene & `# Errors` Documentation

*   **`#[allow(clippy::...)]` -> `#[expect(clippy::..., reason = "...")]`:**
    *   Audit every `#[allow(clippy::...)]` across `crates/netloom-core`, `crates/netloom-cli`, and `crates/netloom-gui` (both production and test code).
    *   Convert each active suppression to `#[expect(clippy::..., reason = "...")]` with a concrete reason, delete any unfulfilled suppression (explicitly including `#[allow(clippy::expect_used)]` at `crates/netloom-core/src/export/schematic.rs:992`), and handle `#[allow(unknown_lints, clippy::unused_async_trait_impl)]` at `crates/netloom-cli/src/mcp.rs:479` explicitly (remove if unused on the current toolchain; otherwise retain as a documented `#[allow]` exception).
*   **`clippy::missing_errors_doc` scoped to `netloom-core`:**
    *   Keep `missing_errors_doc = "allow"` in root `Cargo.toml` `[workspace.lints.clippy]` so `netloom-cli` and `netloom-gui` are unaffected.
    *   Add `#![warn(clippy::missing_errors_doc)]` at the top of `crates/netloom-core/src/lib.rs` (since Cargo does not allow per-lint overrides alongside `[lints] workspace = true`).
    *   Add accurate `# Errors` doc sections to every fallible public function and method in `netloom-core`, listing the `CoreError` variants and conditions under which they are returned.

## Alternatives Considered

### Alternative A: Mark Public Enums `#[non_exhaustive]`

*   **Pros**: Allows adding variants to `CoreError`, `ErrorCode`, `ErcRule`, `Request`, `BatchOp`, and `ResponseData` without semver-breaking external callers.
*   **Cons**: Forces wildcard `_ =>` match arms in `netloom-cli` and `netloom-gui`, silently swallowing newly added variants instead of flagging missing handlers at compile time.
*   **Reason for Rejection**: `netloom-core` is an internal workspace crate, so preserving compile-time exhaustiveness checks across `netloom-cli` and `netloom-gui` outweighs external semver protection.

### Alternative B: Expose `rusqlite::Error` Directly on `CoreError::Query` or Public `From<serde_yaml_ng::Error>` on `YamlError`

*   **Pros**: Less wrapper code than opaque newtypes with `pub(crate)` constructors.
*   **Cons**: `projection.rs` puts four distinct error kinds (`rusqlite::Error`, `serde_json::Error`, `TryFromIntError`, and plain SQL validation strings) into `CoreError::Query`, so wrapping `rusqlite::Error` alone does not compile for the other three. A public `From<serde_yaml_ng::Error>` impl still exposes `serde_yaml_ng::Error` in `netloom-core`'s public API and rustdoc.
*   **Reason for Rejection**: Opaque `QueryError` and `YamlError` newtypes derived with `thiserror::Error` and `#[source]` preserve `Error::source()` across all failure kinds while keeping third-party types out of the public API.

### Alternative C: Leave `serde_yaml_ng` in `netloom-gui` or Skip `YamlError`

*   **Pros**: Avoids adding `parse_circuit_yaml` / `parse_layout_yaml` helpers to `netloom-core` and avoids modifying `crates/netloom-gui/src/watcher.rs`.
*   **Cons**: Leaving `serde_yaml_ng` in `netloom-gui/Cargo.toml` leaves the GUI crate coupled to the YAML parser even if `CoreError::Yaml` is opaque; skipping `YamlError` leaves `serde_yaml_ng::Error` exposed in `CoreError` and breaks symmetry with `QueryError`.
*   **Reason for Rejection**: Encapsulating YAML parsing inside `netloom-core` isolates `serde_yaml_ng` to a single crate across the workspace.

### Alternative D: Bare `enum PowerRail { Internal, External }` or Constructor-Only Enum

*   **Pros**: A bare enum produces shorter YAML (`power_rail: external`) with no single-field wrapper struct; a constructor-only enum avoids touching YAML, JSON-RPC, and SQLite schemas.
*   **Cons**: A bare enum requires another breaking schema change if `PowerRail` later gains attributes such as nominal voltage or current. A constructor-only enum leaves `externally_driven: bool` in the struct, YAML, JSON-RPC, and SQLite schemas.
*   **Reason for Rejection**: `PowerRail { pub drive: PowerRailDrive }` removes the boolean field across Rust and serialized schemas while keeping `PowerRail` extensible for future fields.

### Alternative E: Keep `is_power_rail` Alongside `power_rail_drive` in SQLite `nets`

*   **Pros**: Existing SQL queries filtering `WHERE is_power_rail = 1` would continue working without edits.
*   **Cons**: Stores redundant state (`is_power_rail = 1` duplicates `power_rail_drive IS NOT NULL`), creating two ways to query power rails that could drift out of sync.
*   **Reason for Rejection**: A single `power_rail_drive TEXT` (`NULL | 'internal' | 'external'`) column mirrors `Option<PowerRail>` as a single source of truth.

### Alternative F: Keep `(T, bool)` on `CircuitStore::transact_circuit`

*   **Pros**: Smaller diff; a single boolean does not carry the positional swap bug that `(T, bool, bool)` had.
*   **Cons**: Leaves boolean blindness at `transact_circuit` call sites (`Ok((val, true))`) and creates asymmetry with `transact_with_symbols`.
*   **Reason for Rejection**: Introducing `PersistAction { Save, Discard }` makes both transaction APIs self-documenting.

### Alternative G: Enable `clippy::missing_errors_doc` in Root `Cargo.toml`

*   **Pros**: Configured in one place alongside other workspace clippy lints.
*   **Cons**: Forces `# Errors` doc boilerplate on internal functions in `netloom-cli` and `netloom-gui` (or requires duplicating the full `[workspace.lints]` table in `netloom-core/Cargo.toml` because Cargo forbids mixing `[lints] workspace = true` with per-lint overrides).
*   **Reason for Rejection**: `#![warn(clippy::missing_errors_doc)]` in `crates/netloom-core/src/lib.rs` scopes the lint strictly to `netloom-core` without duplicating workspace lint config.

--------------------------------------------------------------------------------

## Risks & Mitigations

*   **Silent electrical regression on legacy `.circuit.yaml` or JSON-RPC payloads:** Without strict field validation, Serde would silently ignore `externally_driven: true` and default `PowerRail.drive` to `Internal`, causing false `undriven_power_rail` ERC errors and silently omitting `PWR_FLAG` from KiCad exports.
    *   *Mitigation:* Apply `#[serde(deny_unknown_fields)]` to `PowerRail` so legacy payloads fail fast at parse time, and migrate both committed benchmark YAML fixtures (`fixtures/envelope-follower-u1/`, `fixtures/envelope-follower/`) and `TUTORIAL.md` in the same change.
*   **Unfulfilled `#[expect]` attributes across build targets:** Clippy lints that only fire in tests or are disabled in workspace config (such as `clippy::expect_used` in `export/schematic.rs:992` or `unknown_lints` in `mcp.rs:479`) fail builds under `-D warnings` if converted blindly to `#[expect]`.
    *   *Mitigation:* Verify with `cargo clippy --workspace --all-targets -- -D warnings`, delete unfulfilled suppressions, and keep `mcp.rs:479` as a documented `#[allow]` exception only if still required by `rmcp`.
*   **`# Errors` doc drift as error paths evolve:** Static doc sections can become stale when internal error behavior changes.
    *   *Mitigation:* Enforce `#![warn(clippy::missing_errors_doc)]` in `crates/netloom-core/src/lib.rs` so new fallible public APIs cannot be added without `# Errors` documentation.

## Non-Functional Requirements

*   **KiCad Output Determinism**: Implementing `fmt::Display` on `SExpr` must keep `.kicad_sym`, `.kicad_sch`, and `.net` outputs byte-for-byte identical to existing `SExpr::to_kicad_string` output.
*   **Backward Compatibility & Rollout**: Breaking `.circuit.yaml`, JSON-RPC `PowerRail`, and SQLite `nets` schema changes are accepted without a migration shim or dual-read fallback. Existing repository fixtures, tests, and `TUTORIAL.md` must be updated in the same change so CI stays green.
*   **Lint Safety**: All workspace targets must pass `cargo clippy --workspace --all-targets -- -D warnings` with zero warnings and zero unfulfilled `#[expect]` attributes.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

The implementation is partitioned into four incremental phases. Each phase leaves the workspace buildable and testable before moving to the next. Unless otherwise noted, every `#[allow(clippy::...)]` conversion in Phase 4 removes any suppression that clippy flags as unfulfilled under `--all-targets`.

### Phase 1: Error Chains & Workspace YAML Encapsulation

#### 1. `crates/netloom-core/src/error.rs` [Modify]
*   **Type / Scope**: Public error types.
*   **Proposed Changes**:
    *   Derive `#[derive(Debug, Error)] #[error(transparent)] pub struct QueryError(QueryErrorKind)` with private `#[derive(Debug, Error)] enum QueryErrorKind` (`#[error("{0}")] Sqlite(#[source] rusqlite::Error)`, `#[error("{0}")] Json(#[source] serde_json::Error)`, `#[error("{0}")] IntOverflow(#[source] std::num::TryFromIntError)`, `#[error("{0}")] InvalidSql(String)`).
    *   Add `pub(crate)` constructors on `QueryError` (`sqlite`, `json`, `int_overflow`, `invalid_sql`) with no public `From<rusqlite::Error>` or `From<serde_json::Error>`.
    *   Derive `#[derive(Debug, Error)] #[error("{0}")] pub struct YamlError(#[source] serde_yaml_ng::Error)` with `pub(crate) const fn new(err: serde_yaml_ng::Error) -> Self` (no public `From<serde_yaml_ng::Error>`).
    *   Change `CoreError::Query(String)` to `CoreError::Query(#[from] QueryError)` and `CoreError::Yaml(#[from] serde_yaml_ng::Error)` to `CoreError::Yaml(#[from] YamlError)`, keeping `CoreError::code` and `Display` strings unchanged.
    *   Add unit tests verifying `std::error::Error::source()` traversal for `CoreError::Yaml` and all four `QueryErrorKind` variants (`Some` for `Sqlite`, `Json`, `IntOverflow`; `None` for `InvalidSql`).

#### 2. `crates/netloom-core/src/projection.rs` [Modify]
*   **Type / Scope**: SQLite error wrapping.
*   **Proposed Changes**:
    *   Remove `sqlite_err` and replace stringified `CoreError::Query(...)` calls with `QueryError::sqlite`, `QueryError::json`, `QueryError::int_overflow`, and `QueryError::invalid_sql`.

#### 3. `crates/netloom-core/src/erc.rs` [Modify]
*   **Type / Scope**: Typed ERC rule parse error.
*   **Proposed Changes**:
    *   Add `#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)] #[error("unknown ERC rule '{input}'")] pub struct ParseErcRuleError { input: String }`.
    *   Update `impl FromStr for ErcRule` to `type Err = ParseErcRuleError` and add a unit test verifying `std::error::Error` and `Display`.

#### 4. `crates/netloom-core/src/persistence.rs` [Modify]
*   **Type / Scope**: YAML parse/serialize boundary.
*   **Proposed Changes**:
    *   Add `pub fn parse_circuit_yaml(yaml: &str) -> Result<Circuit, CoreError>` and `pub fn parse_layout_yaml(yaml: &str) -> Result<SheetLayout, CoreError>` mapping `serde_yaml_ng::from_str` errors through `YamlError::new`.
    *   Reuse `parse_circuit_yaml` in `CircuitStore::load_circuit_unlocked` and `parse_layout_yaml` in `CircuitStore::load_layout`; wrap `serde_yaml_ng::to_string` errors through `YamlError::new`.

#### 5. `crates/netloom-gui/Cargo.toml` and `crates/netloom-gui/src/watcher.rs` [Modify]
*   **Type / Scope**: GUI manifest and filesystem watcher.
*   **Proposed Changes**:
    *   Remove `serde_yaml_ng.workspace = true` from `crates/netloom-gui/Cargo.toml`.
    *   Update `parse_external_snapshot` in `crates/netloom-gui/src/watcher.rs` to call `netloom_core::persistence::parse_circuit_yaml` and `parse_layout_yaml`.

*   **Phase 1 Checkpoint**: `cargo test --workspace` must pass and `cargo tree -p netloom-gui --depth 1` must not list `serde_yaml_ng`.

---

### Phase 2: `PowerRailDrive` Schema, SQLite Projection, Fixtures & Docs

#### 6. `crates/netloom-core/src/model/mod.rs` [Modify]
*   **Type / Scope**: Domain model.
*   **Proposed Changes**:
    *   Add `pub enum PowerRailDrive { #[default] Internal, External }` (`Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema`, `#[serde(rename_all = "snake_case")]`) with `pub const fn as_str(self) -> &'static str` and `fmt::Display`.
    *   Update `PowerRail` to `#[serde(deny_unknown_fields)] pub struct PowerRail { #[serde(default)] pub drive: PowerRailDrive }`, adding `Default` to its derives.
    *   Update `Net::power_rail` to accept `drive: PowerRailDrive`.
    *   Add a unit test confirming legacy `{ externally_driven: true }` YAML fails deserialization.

#### 7. `crates/netloom-core/src/engine.rs`, `erc.rs`, `export.rs`, `export/schematic.rs`, `protocol.rs`, `projection.rs` [Modify]
*   **Type / Scope**: Core domain propagation.
*   **Proposed Changes**:
    *   `engine.rs`: Pass `pr.drive` into `Net::power_rail` in `apply_add_net`.
    *   `erc.rs`: Update `check_power_rail_drive` and `ErcRule::UndrivenPowerRail` doc/diagnostic text to check `power_rail.drive == PowerRailDrive::External`.
    *   `export/schematic.rs` and `export.rs`: Update `PWR_FLAG` rail filtering to `rail.drive == PowerRailDrive::External` and update test `Net::power_rail` calls.
    *   `protocol.rs`: Update doc comments referencing `externally_driven` to reference `drive`.
    *   `projection.rs`: Replace `is_power_rail INTEGER NOT NULL, externally_driven INTEGER NOT NULL` on the `nets` table DDL and `sync_nets` INSERT with a single `power_rail_drive TEXT` column storing `Option<&'static str>` (`None` -> `NULL`, `Some(pr)` -> `Some(pr.drive.as_str())`).

#### 8. `crates/netloom-cli/src/format.rs` [Modify]
*   **Type / Scope**: CLI `describe` formatter.
*   **Proposed Changes**:
    *   Update `format_describe_human` to match `pr.drive == PowerRailDrive::External` and render `" [power_rail:external]"` for `External` and `" [power_rail]"` for `Internal` (keeping `" rail=ext"` / `" rail=int"` in `format_describe_agent`). Update the unit test at `format.rs:1548`.

#### 9. Committed Fixtures & `TUTORIAL.md` [Modify]
*   **Type / Scope**: `fixtures/envelope-follower-u1/envelope_follower_u1.circuit.yaml`, `fixtures/envelope-follower/envelope_follower.circuit.yaml`, and `TUTORIAL.md`.
*   **Proposed Changes**:
    *   Migrate `+12V`, `-12V`, and `GND` in both fixture `.circuit.yaml` files from `externally_driven: true` to `drive: external`.
    *   Update lines 107, 167, and 236 in `TUTORIAL.md` from `externally_driven` to `drive: external` / `[power_rail:external]`.

#### 10. Core & CLI Integration Tests [Modify]
*   **Type / Scope**: `crates/netloom-core/tests/` (`circuit_model.rs`, `erc_engine.rs`, `protocol_engine.rs`, `sqlite_projection.rs`, `symbol_lockfile.rs`) and `crates/netloom-cli/tests/` (`check_and_review_pin_cli.rs`, `cli_roundtrip.rs`, `envelope_follower_u1_gate.rs`, `symbol_refresh_cli.rs`).
*   **Proposed Changes**:
    *   Update Rust `PowerRail` / `Net::power_rail` fixtures and JSON `power_rail` payloads to `PowerRailDrive::External` / `Internal` and `{ "drive": "external" }` / `{ "drive": "internal" }`.
    *   Update SQL queries in `envelope_follower_u1_gate.rs` (lines 1268, 1420, 1538) from `is_power_rail` / `externally_driven` to `power_rail_drive`.
    *   Add a SQL assertion in `crates/netloom-core/tests/sqlite_projection.rs` verifying `nets.power_rail_drive` returns `NULL`, `'internal'`, and `'external'`.

*   **Phase 2 Checkpoint**: `cargo test --workspace` must pass across all ERC, export, SQLite projection, CLI, and GUI fixture gate tests.

---

### Phase 3: Persistence Transaction Types, `Display` Impls, Viewport & Symbol Ergonomics

#### 11. `crates/netloom-core/src/persistence.rs`, `crates/netloom-cli/src/dispatch.rs`, `crates/netloom-gui/tests/fsevents_watcher.rs` [Modify]
*   **Type / Scope**: Transaction return types.
*   **Proposed Changes**:
    *   In `persistence.rs`, add `#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)] pub struct PersistCircuit { pub circuit: bool, pub symbols: bool }` (no extra `const fn` constructors) and update `CircuitStore::transact_with_symbols` closure return from `Result<(T, bool, bool), CoreError>` to `Result<(T, PersistCircuit), CoreError>`.
    *   In `persistence.rs`, add `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum PersistAction { Save, Discard }` and update `CircuitStore::transact_circuit` closure return from `Result<(T, bool), CoreError>` to `Result<(T, PersistAction), CoreError>`.
    *   Update unit tests in `persistence.rs`, `dispatch.rs` (`PersistCircuit { circuit: resp.ok, ..Default::default() }` and `PersistCircuit { symbols: resp.ok, ..Default::default() }`), and `fsevents_watcher.rs` (`PersistAction::Save` / `PersistAction::Discard`).
    *   Update stale `<board>.*` doc comments in `persistence.rs` to `<circuit>.*`.

#### 12. `crates/netloom-core/src/viewport.rs` [Modify]
*   **Type / Scope**: Viewport target resolution.
*   **Proposed Changes**:
    *   Change `resolve_highlight_targets` parameter from `raw_targets: &[String]` to `raw_targets: &[impl AsRef<str>]`, passing `raw.as_ref()` to `resolve_highlight_target`.
    *   Add a unit test calling `resolve_highlight_targets` with `&["U1", "PRE"]`.

#### 13. `crates/netloom-core/src/model/mod.rs`, `erc.rs`, `protocol.rs`, `symbol/sexpr.rs` [Modify]
*   **Type / Scope**: `fmt::Display` implementations.
*   **Proposed Changes**:
    *   Implement `fmt::Display` delegating to `as_str()` on all nine existing `as_str()` enums (`AssemblyBucket`, `PinElectricalType`, `ErcSeverity`, `ErcRule`, `PartsLibraryClass`, `ViewportStatus`, `ViewportTargetKind`, `ViewportDrawer`, `ExportArtifactKind`).
    *   In `symbol/sexpr.rs`, implement `fmt::Display for SExpr` writing tab-indented S-expressions with no trailing newline, and keep `to_kicad_string(&self)` appending a single trailing `'\n'` so KiCad outputs stay byte-for-byte identical. Add unit tests verifying `Display` vs. `to_kicad_string`.

#### 14. `crates/netloom-core/src/symbol/mod.rs` [Modify]
*   **Type / Scope**: Unit label helper.
*   **Proposed Changes**:
    *   Change `unit_number_to_label(unit_number: u32) -> Option<String>` to return `String` directly (`1..=26` -> `"A"`..`"Z"`; `0` or `>= 27` -> `unit_number.to_string()`), using `checked_sub(1)` + `u8::try_from` + `< 26` with zero panics or lossy casts.
    *   Simplify its caller in `SymbolDefinition::instantiate_units` and add unit tests for `0`, `1`, `26`, and `27`.

*   **Phase 3 Checkpoint**: `cargo test --workspace` must pass with byte-identical KiCad export golden tests.

---

### Phase 4: Workspace Lint Hygiene, `# Errors` Documentation & Module READMEs

#### 15. `crates/netloom-core/src/lib.rs` and Fallible Public `netloom-core` APIs [Modify]
*   **Type / Scope**: `crates/netloom-core/src/lib.rs`, `persistence.rs`, `projection.rs`, `viewport.rs`, `symbol/sexpr.rs`, `symbol/mod.rs`, `symbol/custom.rs`, `symbol/resolver.rs`, `export.rs`, `ipc.rs`.
*   **Proposed Changes**:
    *   Add `#![warn(clippy::missing_errors_doc)]` at the top of `crates/netloom-core/src/lib.rs`.
    *   Add `# Errors` doc sections to all fallible public functions:
        *   `persistence.rs`: `try_new`, `load_circuit`, `create_circuit`, `save_circuit`, `load_layout`, `save_layout`, `load_symbols`, `save_symbols`, `load_symbol_library`, `save_symbol_library`, `transact_with_symbols`, `transact_circuit`, `parse_circuit_yaml`, `parse_layout_yaml`.
        *   `projection.rs`: `new`, `from_circuit`, `sync`, `query`.
        *   `viewport.rs`: `resolve_focus_target`, `resolve_highlight_target`, `resolve_highlight_targets`.
        *   `symbol/sexpr.rs`: `SExpr::parse`.
        *   `symbol/mod.rs`: `SymbolLibrary::parse`, `SymbolLibrary::parse_with_lib_prefix`.
        *   `symbol/custom.rs`: `materialize_custom_symbol`.
        *   `symbol/resolver.rs`: `refresh_lockfile`.
        *   `export.rs`: `export_to_dir`.
        *   `ipc.rs`: `validate_socket_path_len`, `canonicalize_circuit_path`.

#### 16. Workspace `#[allow(clippy::...)]` -> `#[expect(clippy::..., reason = "...")]` [Modify]
*   **Type / Scope**:
    *   `crates/netloom-core/src/`: `engine.rs`, `export.rs`, `export/schematic.rs`, `symbol/mod.rs`, `symbol/custom.rs`.
    *   `crates/netloom-core/tests/`: `erc_and_review_pins.rs`, `export_exporters.rs`, `sqlite_projection.rs`.
    *   `crates/netloom-cli/src/`: `main.rs`, `dispatch.rs`, `format.rs`, `mcp.rs`.
    *   `crates/netloom-cli/tests/`: `check_and_review_pin_cli.rs`, `dual_mode_ipc_cli.rs`, `export_cli.rs`, `mcp_stdio.rs`, `phase4_envelope_follower_gate.rs`, `plugin_bundle.rs`, `viewport_cli.rs`.
    *   `crates/netloom-gui/src/`: `app.rs`, `canvas.rs`, `focus.rs`, `geometry.rs`, `layout_state.rs`, `minimap.rs`, `overlays.rs`, `router.rs`, `scene.rs`, `session.rs`.
    *   `crates/netloom-gui/tests/`: `fsevents_watcher.rs`, `geometry_and_layout.rs`, `hud_palette_drawers.rs`, `live_ipc_roundtrip.rs`, `phase3_agy_gate.rs`, `router_minimap_selection.rs`, `viewport_steering.rs`.
*   **Proposed Changes**:
    *   Convert each active `#[allow(clippy::...)]` to `#[expect(clippy::..., reason = "...")]` with a concrete rationale.
    *   Remove `#[allow(clippy::expect_used)]` at `crates/netloom-core/src/export/schematic.rs:992` (not enabled in workspace config).
    *   Audit `#[allow(unknown_lints, clippy::unused_async_trait_impl)]` at `crates/netloom-cli/src/mcp.rs:479`: remove it if unnecessary on the current toolchain; otherwise retain it as an explicitly commented `#[allow]` exception.

#### 17. `crates/netloom-core/src/` Module READMEs [Modify]
*   **Type / Scope**: `crates/netloom-core/src/README.md`, `model/README.md`, `export/README.md`, `symbol/README.md`.
*   **Proposed Changes**:
    *   Update documented public APIs and invariants for `QueryError`, `YamlError`, `ParseErcRuleError`, `parse_circuit_yaml`, `parse_layout_yaml`, `PersistCircuit`, `PersistAction`, `PowerRailDrive`, `nets.power_rail_drive`, and `unit_number_to_label -> String`.

*   **Phase 4 Checkpoint**: `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` must pass with zero warnings.

### Verification Plan

*   **Compilation & Linting**: `cargo clippy --workspace --all-targets -- -D warnings` must exit 0 with zero warnings, zero missing `# Errors` docs in `netloom-core`, and zero unfulfilled `#[expect]` attributes.
*   **Dependency Verification**: `cargo tree -p netloom-gui --depth 1` must not list `serde_yaml_ng` as a direct dependency of `netloom-gui`.
*   **Unit & Integration Tests**: `cargo test --workspace` (or `cargo nextest run --workspace`) must pass across all unit tests, golden KiCad S-expression export tests, ERC tests, SQLite projection tests, CLI roundtrip tests, and GUI tests.
*   **Error Chain & Display Coverage**: Targeted unit tests in `netloom-core` must verify `Error::source()` on `CoreError::Yaml` and `CoreError::Query`, `#[serde(deny_unknown_fields)]` rejection of legacy `PowerRail` payloads, `ParseErcRuleError`, `Display` on all 10 enums and `SExpr` (confirming `to_kicad_string` appends `\n` while `Display` does not), `unit_number_to_label` edge cases (`0`, `1`, `26`, `27`), `resolve_highlight_targets` with `&[&str]`, and SQLite `nets.power_rail_drive` values (`NULL`, `'internal'`, `'external'`).

--------------------------------------------------------------------------------

*Drafted with EGM*
