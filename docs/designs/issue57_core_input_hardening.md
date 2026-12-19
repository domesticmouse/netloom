# Hardening `netloom-core` External-Input Boundaries (Issue #57)

*   **Author:** Brett Morgan (`domesticmouse`)
*   **Status:** Proposed
*   **Date:** 2026-12-19

--------------------------------------------------------------------------------

## Overview

`netloom-core` is the domain engine behind Netloom's CLI, MCP server, and GUI. It ingests and emits external data across four surfaces: KiCad `.kicad_sym` symbol libraries (`symbol/`), `.circuit.yaml` and layout files (`persistence.rs`), exported KiCad and JLCPCB artifacts (`export.rs`), and structured edit/IPC requests (`engine.rs`, `ipc.rs`).

When an LLM drives Netloom over MCP or edits workspace files directly, malformed input can trigger slice-indexing panics, recursion stack overflows, silent revision wraps, or lexical path escapes outside configured directories. This design hardens those external-input boundaries across `netloom-core` so those failure modes return actionable `CoreError::Validation` errors—or, for fallback export titles, normalize into a single lexical filename segment—allowing an LLM to recover without crashing the hosting process.

## The Problem

An LLM operating on a circuit project can accidentally produce truncated S-expressions, deeply nested syntax, path-traversal strings, human-readable circuit titles containing `/`, or corrupted revision integers. Today, `netloom-core` fails in ways that leave the LLM unable to recover:

1.  **Process crashes via unchecked indexing:** `parse_property`, `parse_pin`, and `parse_text` in `crates/netloom-core/src/symbol/mod.rs` read optional slots with `.get(k).unwrap_or(...)` and then slice `&items[3..]` or `&items[2..]` unconditionally. Short inputs like `(property "Ref")`, `(pin passive)`, or `(text)` panic at runtime and crash the hosting MCP/GUI process. Twenty sibling `&items[k..]` slices in `symbol/mod.rs` depend on caller invariants and carry the same structural risk.
2.  **Process crashes via unbounded recursion:** `Parser::parse_expr` and `Parser::parse_list` in `crates/netloom-core/src/symbol/sexpr.rs` recurse without a depth cap, so deeply nested `((((...` input overflows the stack. Separately, `resolve_symbol` in `symbol/mod.rs` tracks visited names to stop `(extends ...)` cycles but does not bound acyclic chain length (`S0 -> S1 -> ... -> S10000`), which also overflows the stack.
3.  **Lexical directory escapes and export lockouts:** `lookup_in_kicad_dirs` (`symbol/resolver.rs`) and `export_to_dir` (`export.rs`, backed by `atomic_write` calling `fs::create_dir_all`) join untrusted `symbol_id` library names and `board_stem`/`circuit.name` values directly onto base directories. Path segments containing `/`, `\`, `..`, `:`, or absolute prefixes can read or create files outside `kicad_lib_dirs` or `out_dir`. At the same time, `Request::Export` passes `&circuit.name` directly with no `board_stem` override and `BatchOp` has no `RenameCircuit` op, so strictly rejecting `/` in `circuit.name` at export time would lock an MCP-only LLM out of exporting circuits with human-readable titles.
4.  **Revision overflow and silent data corruption:** `execute_batch` and `execute_review_pin` (handling design-review annotation threads attached to circuit targets, distinct from electrical symbol pins) in `engine.rs` run `working.revision += 1`. At `u64::MAX`, this panics in debug builds or silently wraps to `0` in release builds, breaking optimistic concurrency (`expected_revision`) and `CircuitProjection::synced_revision()` (which tracks the last revision synced to the in-memory SQLite query projection). Meanwhile, `f64::from_str` in `symbol/mod.rs` accepts `"NaN"` and `"inf"`, letting non-finite numbers leak into exported KiCad files, and `validate_socket_path_len` in `ipc.rs` does not reject interior NUL bytes before passing paths to the OS.

The proposed solution eliminates the identified slice-indexing, recursion, and revision-overflow panics and blocks lexical path escapes across `netloom-core`: strict `CoreError::Validation` feedback where silent defaulting would corrupt data or hide bad calls, and deterministic filename normalization on the `circuit.name` export fallback so human-readable circuit titles do not block MCP exports.

## Goals

*   Eliminate all reachable slice-indexing panics in `crates/netloom-core/src/symbol/mod.rs` (the three confirmed sites and all 20 sibling `&items[k..]` slices) and return `CoreError::Validation` when `property` values, `text` strings, or `pin` numbers are missing.
*   Enforce explicit recursion and inheritance bounds in `SExpr::parse` (`MAX_SEXPR_DEPTH = 256`) and `resolve_symbol` `(extends ...)` resolution (`MAX_EXTENDS_DEPTH = 64` hops, deterministic regardless of symbol naming order), returning `CoreError::Validation` instead of overflowing the stack.
*   Block lexical path escapes across Unix and Windows path-separator and drive-prefix conventions via a shared `validate_path_segment` helper applied to `symbol_id` library names (in both `lookup_in_kicad_dirs` and eagerly in `apply_add_component`) and to explicit `board_stem` in `export_to_dir`.
*   Prevent MCP export lockouts by deterministically normalizing fallback `circuit.name` into a single lexical filename segment in `export_to_dir` and routing `Request::Export` through that fallback path.
*   Replace unchecked `u64` revision increments in `engine.rs` (`execute_batch`, `execute_review_pin`) with `checked_add(1)` returning `CoreError::Validation` without mutating the in-memory circuit.
*   Ignore non-finite `f64` tokens (`NaN`, `inf`, `-inf`) in `parse_f64_at` (reused by `parse_pin_names_flags` and `parse_pin`) so they fall back to defaults rather than entering `SymbolDefinition` or exported KiCad files, and reject interior NUL bytes (`\0`) in `ipc.rs::validate_socket_path_len`.
*   Verify every hardened boundary with targeted unit and regression tests in `netloom-core`.

## Non-Goals

*   **File-size or S-expression node-count caps (OOM/CPU DoS limits):** Excluded to avoid false positives on large vendor `.kicad_sym` libraries (which can exceed tens of megabytes while remaining shallow).
*   **Canonicalized symlink containment in `kicad_lib_dirs` or `out_dir`:** Excluded so symlinked local KiCad libraries (Homebrew, Nix, user dotfile repositories) continue to work.
*   **Full NTFS reserved-filename validation:** Blocking Windows reserved device names (`CON`, `NUL`, `COM1`, etc.) or non-separator punctuation (`< > " | ? *`) is out of scope; lexical validation targets path separators, drive prefixes, traversal segments, and control characters.
*   **Property-based testing or fuzzing harnesses (`proptest`, `cargo-fuzz`):** Verification is limited to targeted unit and regression tests for this issue.
*   **Interactive loading and repair of broken `.kicad_sym` libraries:** Deferred as a separate follow-up feature.

## Open Questions

None. All ideation decisions were resolved prior to drafting.

## Critical User Journeys (CUJs)

### CUJ 1: LLM Submits Truncated, Deeply Nested, or Non-Finite `.kicad_sym` Input

*   **Given:** A workspace containing a malformed or LLM-edited `.kicad_sym` file with truncated forms (`(property "Ref")`, `(pin passive)`, `(text)`), deeply nested parentheses (`> 256` levels), an acyclic `(extends ...)` chain exceeding `64` hops, or `NaN`/`inf` numeric tokens.
*   **When:** `netloom-core` parses the symbol library via `SymbolLibrary::parse` / `SymbolLibrary::parse_with_lib_prefix` or `SExpr::parse`.
*   **Then:** The process does not panic or overflow the stack. Truncated forms, excessive nesting, and deep `(extends ...)` chains return `Err(CoreError::Validation(...))` naming the offending construct or limit. Non-finite numeric tokens (`NaN`/`inf`) are ignored as invalid optional coordinates and fall back to default geometry values so they never leak into `SymbolDefinition` or exported KiCad files.

### CUJ 2: LLM Passes a Path-Traversal `symbol_id` or Explicit `board_stem`

*   **Given:** An active circuit and configured `kicad_lib_dirs` / `out_dir`.
*   **When:** An LLM calls `BatchOp::AddComponent` with `symbol_id: "../../etc/foo:Part"` or `"a\\b:Part"`, triggers `symbol_refresh` (which refreshes the cached `.symbols.kicad_sym` lockfile via `refresh_lockfile` and `lookup_in_kicad_dirs`) on a circuit containing such an ID, or calls `export_to_dir` with explicit `board_stem: "../escape"` or `"/tmp/pwn"`.
*   **Then:** `netloom-core` rejects the call with `CoreError::Validation` without reading, creating directories, or writing files outside the configured directories. Existing `.circuit.yaml` files with invalid `symbol_id`s can still be loaded, inspected (`describe`), and repaired (`RemoveComponent`).

### CUJ 3: MCP LLM Exports a Circuit with a Human-Readable `circuit.name`

*   **Given:** A `.circuit.yaml` whose `name` is `"Audio In/Out (Rev 1)"` (containing `/` and spaces).
*   **When:** An MCP client invokes `Request::Export { net, sch, bom, out_dir }`.
*   **Then:** `export_to_dir` treats `circuit.name` as a fallback title rather than an explicit `board_stem`, normalizes it into a single lexical filename segment (`"Audio In_Out (Rev 1)"`) under `out_dir`, writes the requested artifacts under `out_dir`, and returns the exact artifact paths in `ExportResult`.

### CUJ 4: LLM Mutates a Circuit Whose YAML `revision` Is `u64::MAX`

*   **Given:** A `.circuit.yaml` externally edited to `revision: 18446744073709551615` (`u64::MAX`).
*   **When:** An LLM runs a `batch` mutation or a `review_pin` action (design-review annotation thread operation) through `engine.rs`.
*   **Then:** `engine.rs` does not panic or wrap `revision` to `0`; it returns `Response { ok: false }` with `ErrorCode::Validation` (mapped from `CoreError::Validation`) explaining the overflow and leaves the in-memory `Circuit` unchanged at `u64::MAX`.

## Technical Plan (Architecture)

All changes stay inside `crates/netloom-core/src/` with no new external dependencies and no IPC/MCP wire-protocol changes. The design introduces one crate-internal module (`path_safety.rs`) for cross-platform lexical path validation and fallback stem normalization, plus targeted boundary guards across four existing modules (`symbol/sexpr.rs`, `symbol/mod.rs`, `engine.rs`, `ipc.rs`).

### Boundary Architecture

```text
External Inputs into netloom-core
=============================================================================

  [.kicad_sym text]
        │
        ▼
  symbol/sexpr.rs :: Parser (depth <= MAX_SEXPR_DEPTH = 256)
        │  └─ exceeds depth ──► Err(CoreError::Validation)
        ▼
  symbol/mod.rs :: SymbolLibrary::parse / parse_library_internal
        ├─ safe tail slicing everywhere (zero unchecked &items[k..])
        ├─ strict missing-value checks on property / text / pin ──► Err(Validation)
        ├─ finite-float filter in parse_f64_at ──► ignored / default fallback
        └─ resolve_symbol (deterministic extends hops <= MAX_EXTENDS_DEPTH = 64) ──► Err(Validation)

  [symbol_id / board_stem / circuit.name]
        │
        ▼
  path_safety.rs (pub(crate))
        ├─ validate_path_segment(value, label)
        │     rejects: empty/blank, leading/trailing whitespace, '/', '\', '\0', ':',
        │              control chars, or Path::components() != [Component::Normal(_)]
        │     used by:
        │       • symbol/resolver.rs :: lookup_in_kicad_dirs (lib_name)
        │       • engine.rs          :: apply_add_component  (lib part of lib:part)
        │       • export.rs          :: export_to_dir        (non-blank board_stem)
        └─ sanitize_fallback_stem(circuit_name)
              normalizes disallowed chars to '_', collapses/trims '_' and whitespace,
              falls back to "circuit" when only dots/underscores remain
              used by:
                • export.rs :: export_to_dir when board_stem is blank
                • engine.rs :: Request::Export passes "" as board_stem

  [BatchOp / ReviewPinAction]
        │
        ▼
  engine.rs :: next_revision(current: u64)
        └─ checked_add(1) overflow ──► Response::failure(ErrorCode::Validation)

  [IPC Unix socket path]
        │
        ▼
  ipc.rs :: validate_socket_path_len
        └─ rejects interior '\0' bytes AND len >= MAX_UNIX_SOCKET_PATH_BYTES (104) ──► Err(Validation)
```

### Component Design

1.  **Shared Lexical Path Safety (`path_safety.rs`, crate-private):**
    *   Provides one strict validator (`validate_path_segment`) for single lexical path segments across Unix and Windows path-separator and drive-prefix conventions, rejecting empty/padded strings, traversal components, separators, drive colons, and control/NUL characters.
    *   Provides one deterministic fallback normalizer (`sanitize_fallback_stem`) that maps arbitrary human-readable circuit titles into a single valid filename segment by replacing disallowed characters with `_`, collapsing and trimming leading/trailing `_` and whitespace, and falling back to `"circuit"` whenever only dots/underscores or an empty string remain (ensuring the result always satisfies `validate_path_segment`).
2.  **Export Stem Resolution (`export.rs` & `engine.rs`):**
    *   Splits export stem handling by caller intent: an explicit non-blank `board_stem` (`!board_stem.trim().is_empty()`) is validated strictly with `CoreError::Validation` before any file is rendered or written, whereas a blank `board_stem` falls back to `sanitize_fallback_stem(&circuit.name)`.
    *   `Request::Export` in `engine.rs` routes through the blank-stem fallback path so human-readable circuit titles never block MCP exports, while preserving `export_to_dir`'s existing public signature.
3.  **Symbol Library & Component `symbol_id` Validation (`symbol/resolver.rs` & `engine.rs`):**
    *   Validates the `lib_name` prefix of `lib:part` IDs at both the filesystem boundary (`lookup_in_kicad_dirs`) and eagerly in `apply_add_component` (which can otherwise persist components with inline unit specs—pin/unit definitions supplied directly without a lockfile lookup—until a later `symbol_refresh`). Bare `symbol_id`s without `:` and `load_circuit`/`RemoveComponent` remain unaffected so pre-existing invalid files remain recoverable.
4.  **Bounded S-Expression Parsing (`symbol/sexpr.rs`):**
    *   Bounds list nesting depth in `Parser` to `MAX_SEXPR_DEPTH = 256`, returning `CoreError::Validation` when exceeded. Because every parsed `SExpr` tree has depth `<= 256`, both `fmt_indented` and derived `Drop` recurse at most `MAX_SEXPR_DEPTH` frames on parsed inputs.
5.  **Panic-Free Symbol Parsing & Deterministic `extends` Depth (`symbol/mod.rs`):**
    *   Replaces all unchecked tail slices across `symbol/mod.rs` with bounds-safe slicing.
    *   Enforces strict `CoreError::Validation` on missing `property` values and missing `text` content (`parse_pin` already returns `CoreError::Validation("pin missing number")` once its slice panic is removed).
    *   Tracks resolved inheritance depth per symbol alongside cycle detection in `resolve_symbol`, enforcing `MAX_EXTENDS_DEPTH = 64` `extends` hops deterministically regardless of `BTreeMap` iteration order.
    *   Centralizes float parsing through `parse_f64_at` and filters out non-finite values (`NaN`, `inf`, `-inf`) so they fall back to optional defaults rather than entering `SymbolDefinition` or exported KiCad files.
6.  **Checked Revision Increment (`engine.rs`):**
    *   Replaces unchecked `u64` addition in `execute_batch` and `execute_review_pin` with checked increment logic that returns `Response::failure` (`ErrorCode::Validation`) and leaves the in-memory `Circuit` unchanged on overflow.
7.  **IPC Socket Path NUL-Byte Guard (`ipc.rs`):**
    *   Rejects interior NUL bytes inside `validate_socket_path_len` with `CoreError::Validation` before the `MAX_UNIX_SOCKET_PATH_BYTES` (`104`) length check.

## Alternatives Considered

### Alternative A: Patch Only the Four Exact Line Numbers from Issue #57

*   **Pros:** Minimal diff confined strictly to the four findings listed in the original Rust review issue.
*   **Cons:** Leaves closely related external-input hazards intact in the same crate, including an unbounded acyclic `(extends ...)` stack overflow in `resolve_symbol`, 20 caller-dependent `&items[k..]` slices in `symbol/mod.rs`, `NaN`/`inf` floats leaking into exported KiCad files, and unchecked interior NUL bytes in `ipc.rs`.
*   **Reason for Rejection:** Leaving sibling stack-overflow and unchecked-slice paths open breaks the goal of eliminating uncontrolled panics and silent data corruption across `netloom-core`'s external-input boundaries.

### Alternative B: Enforce File-Size / Node-Count Caps and Canonicalized Symlink Containment

*   **Pros:** Defends against memory exhaustion or CPU stalls on multi-gigabyte files and closes symlink-based escapes inside `kicad_lib_dirs` or `out_dir`.
*   **Cons:** High false-positive risk for normal local KiCad workflows—vendor `.kicad_sym` libraries routinely span tens of megabytes (while staying shallow in nesting depth), and local KiCad installations or project folders often use symlinks (Homebrew, Nix, user dotfile repositories). Canonicalizing non-existent export targets also introduces platform-specific edge cases.
*   **Reason for Rejection:** Avoiding false positives on legitimate large or symlinked KiCad setups outweighs defending against a hostile local filesystem in a single-user desktop/CLI/MCP tool.

### Alternative C: Add Property-Based Fuzzing (`proptest` / `cargo-fuzz`) Alongside Unit Tests

*   **Pros:** Automatically searches for unanticipated panic paths in `SymbolLibrary::parse`, `SExpr::parse`, and path validators across arbitrary byte sequences.
*   **Cons:** Adds a new dev-dependency or fuzzing harness setup and extra CI/test runtime beyond what is required to verify the defined boundaries.
*   **Reason for Rejection:** Targeted unit and regression tests (paired with the repository's existing `cargo-mutants` PR diff workflow) cover the defined boundaries without adding new dependencies.

### Alternative D: Strictly Reject Unsafe Fallback `circuit.name` on Export (With or Without Adding `board_stem` to `Request::Export`)

*   **Pros:** Keeps one uniform strict validation rule for both explicit `board_stem` and `circuit.name` with zero filename normalization, and matches issue #57's literal wording.
*   **Cons:** Without a protocol change, rejecting `/` or `:` in `circuit.name` locks an MCP-only LLM out of `Request::Export` on human-readable circuit titles because `Request::Export` has no `board_stem` field and `BatchOp` has no `RenameCircuit` op. Adding `board_stem` to `Request::Export` expands the IPC/MCP wire protocol beyond internal `netloom-core` hardening.
*   **Reason for Rejection:** Strict `CoreError::Validation` on explicit `board_stem` paired with deterministic normalization on fallback `circuit.name` prevents MCP lockouts without expanding the IPC/MCP protocol.

### Alternative E: Keep Lenient `""` Defaulting for Truncated `(property "Ref")` and `(text)`

*   **Pros:** Eliminates the slice panic with minimal behavior change and allows partial third-party `.kicad_sym` files to load even when a property value or text string is omitted.
*   **Cons:** Silently accepts truncated LLM-authored `.kicad_sym` entries as blank strings, hiding data corruption until a later schematic or BOM inspection.
*   **Reason for Rejection:** Failing fast with `CoreError::Validation` prevents silent data corruption; broken third-party symbols are better handled by a dedicated future interactive load-and-repair workflow.

### Alternative F: Validate `symbol_id` Only at the Filesystem Boundary (`lookup_in_kicad_dirs`)

*   **Pros:** Smallest surface area; never rejects unconventional `lib:part` strings that are not resolved from `kicad_lib_dirs`.
*   **Cons:** When `BatchOp::AddComponent` is called with inline `units`, a traversal-shaped `symbol_id` succeeds, is written into `.circuit.yaml`, and only fails turns later during `symbol_refresh`, decoupling the error from the call that introduced it.
*   **Reason for Rejection:** Validating `lib_name` both in `lookup_in_kicad_dirs` and eagerly in `apply_add_component` gives immediate feedback on invalid `AddComponent` calls while still allowing `load_circuit` and `RemoveComponent` to recover pre-existing files.

### Alternative G: Use `saturating_add(1)` or `wrapping_add(1)` on `circuit.revision`

*   **Pros:** Avoids returning an error on mutation when `revision == u64::MAX`.
*   **Cons:** `saturating_add(1)` stalls `revision` at `u64::MAX`, breaking optimistic concurrency (`expected_revision`) and `CircuitProjection::synced_revision()` change detection; `wrapping_add(1)` wraps to `0`, violating monotonic revision invariants.
*   **Reason for Rejection:** `checked_add(1)` returning `CoreError::Validation` is the only option that preserves concurrency and projection cache-invalidation invariants.

## Risks & Mitigations

*   **Caller-controlled `out_dir` trust boundary:** `Request::Export { out_dir, .. }` accepts an arbitrary directory path from the caller and passes it to `export_to_dir` -> `atomic_write` (`fs::create_dir_all`). Lexical stem validation guarantees that exported filenames stay as single segments under the chosen `out_dir`, not that `out_dir` itself is sandboxed to a project root. *Mitigation:* Document this boundary explicitly; project-root sandboxing belongs in any future multi-tenant or remote server layer, not `netloom-core`.
*   **Fallback stem collisions:** Distinct `circuit.name` titles that differ only in disallowed characters (for example, `"Audio In/Out"` and `"Audio In:Out"`) normalize to the same stem (`"Audio In_Out"`) and overwrite prior exports in the same `out_dir`. *Mitigation:* `ExportResult.artifacts` returns the exact written file paths on every export, and direct callers can pass an explicit `board_stem` to disambiguate.
*   **Residual resource and symlink exposure:** Because file-size caps and canonicalized symlink containment are out of scope, multi-gigabyte inputs can still exhaust memory and symlinks inside `kicad_lib_dirs` or `out_dir` are followed. *Mitigation:* Accepted trade-off for a single-user local tool where large vendor libraries and symlinked KiCad installs are common.
*   **Strict parsing of malformed third-party `.kicad_sym` files:** Returning `CoreError::Validation` on missing `property` values or `text` strings fails loading the enclosing `.kicad_sym` library if a third-party file contains truncated entries. *Mitigation:* Standard KiCad 10 libraries always emit both slots; an interactive load-and-repair workflow is tracked under Future Improvements.

## Non-Functional Requirements

*   **Security & Containment:** Lexical path validation blocks cross-platform traversal sequences (`/`, `\`, `..`, `.`, `:`, `\0`, control chars) before any filesystem read, `create_dir_all`, or write in `symbol/resolver.rs` and `export.rs`.
*   **Performance & Latency:** All added checks are `O(len)` string scans or `O(1)` integer depth/overflow checks. `validate_path_segment`, `next_revision`, `MAX_SEXPR_DEPTH`, and `validate_socket_path_len` perform zero heap allocations on the success path; `resolve_board_stem` and `sanitize_fallback_stem` allocate one `String` per export (matching existing `normalize_board_stem` behavior).
*   **Backward Compatibility:** No changes to `.circuit.yaml`, `.kicad_sym`, or IPC/MCP wire schemas. Existing valid circuits and KiCad libraries continue to load unchanged; circuits with human-readable `circuit.name` titles containing `/` or `:` continue to export via `Request::Export` using deterministic stem normalization.

## Additional Resources

*   GitHub Issue: [domesticmouse/netloom#57](https://github.com/domesticmouse/netloom/issues/57)
*   Testing & IPC Guidelines: [../agents/testing-and-ipc.md](../agents/testing-and-ipc.md)

## Future Improvements

*   **Interactive Symbol Load-and-Repair Workflow:** Add a dedicated path for loading malformed third-party or LLM-authored `.kicad_sym` files with structured diagnostics so an LLM or user can inspect and repair broken symbols interactively without relaxing strict default validation.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

### Phase 1: Shared Lexical Path Safety

#### 1. `crates/netloom-core/src/path_safety.rs` (Create)

*   **Type / Scope**: Crate-private Rust helper module (`pub(crate)`)
*   **Proposed Changes**:
    *   Define `pub(crate) fn validate_path_segment<'a>(value: &'a str, label: &str) -> Result<&'a str, CoreError>`.
        *   Reject strings with leading or trailing whitespace (`value != value.trim()`; this catches `"   "` while `Path::components()` below catches `""` without a redundant `value.trim().is_empty()` branch under `cargo mutants --in-diff`).
        *   Reject any string containing `'/'`, `'\\'`, `':'`, or any character where `c.is_control()` (which covers `'\0'`; do **not** match `'\0'` separately, avoiding an equivalent mutant).
        *   Verify `Path::new(value).components()` yields exactly one `Component::Normal(_)` (do **not** add a separate redundant `value == "." || value == ".."` check, because `Path::components()` already rejects `"."` as `CurDir`, `".."` as `ParentDir`, and `""` as empty).
        *   Return `CoreError::Validation` naming both `label` and the rejected value.
    *   Define `pub(crate) fn sanitize_fallback_stem(circuit_name: &str) -> String`.
        *   Trim `circuit_name`.
        *   Replace any disallowed character (`'/'`, `'\\'`, `':'`, or `c.is_control()`) with `'_'`.
        *   Collapse consecutive `'_'` characters into a single `'_'`, then trim leading and trailing `'_'` and whitespace.
        *   If every character in the result is `'.'` or `'_'` (which also covers `""`, `"."`, `".."`, and `".._.."`), return `"circuit".to_owned()`.
    *   Add unit tests covering:
        *   `validate_path_segment`: valid names (`"Resistor"`, `"My Board"`), empty `""`, `"   "`, padded `" foo "`, `"."`, `".."`, `"../evil"`, `"a/b"`, `"a/"` (trailing slash, which `Path::components()` strips on Unix, killing deletion of `'/'`), `"a\\b"`, `"/abs"`, `"C:evil"`, `"a\0b"`, `"\n"`, `"\t"`.
        *   `sanitize_fallback_stem` exact outputs (also asserting `validate_path_segment(&out, "board_stem").is_ok()` on every case): `"Audio In/Out"` -> `"Audio In_Out"`, `"Audio In///Out"` -> `"Audio In_Out"`, `"../.."` -> `"circuit"`, `"/../"` -> `"circuit"`, `"///"` -> `"circuit"`, `"."` -> `"circuit"`, `"  /  "` -> `"circuit"`, `""` -> `"circuit"`.

#### 2. `crates/netloom-core/src/lib.rs` (Modify)

*   **Type / Scope**: Crate root module declarations
*   **Proposed Changes**:
    *   Declare `pub(crate) mod path_safety;`.
*   **Phase 1 Checkpoint:** `cargo nextest run -p netloom-core path_safety` passes.

### Phase 2: Bounded & Panic-Free Symbol Parsing

#### 3. `crates/netloom-core/src/symbol/sexpr.rs` (Modify)

*   **Type / Scope**: S-expression parser
*   **Proposed Changes**:
    *   Add `pub const MAX_SEXPR_DEPTH: usize = 256;`.
    *   Add a `depth: usize` field (initialized to `0`) to `Parser`.
    *   In `Parser::parse_list`, check `if self.depth >= MAX_SEXPR_DEPTH` before incrementing `self.depth` and parsing child items; decrement `self.depth` before returning `Ok(SExpr::List(items))`. On limit exceeded, return `CoreError::Validation` stating the nesting depth limit and byte offset.
    *   Add unit tests confirming:
        *   Nested depth `== MAX_SEXPR_DEPTH` returns `Ok(...)`.
        *   Nested depth `== MAX_SEXPR_DEPTH + 1` returns `Err(CoreError::Validation(...))` without stack overflow.
        *   A shallow list with `MAX_SEXPR_DEPTH + 1` sequential sibling `()` lists (`(() () ... ())`) returns `Ok(...)` (kills mutants on `self.depth -= 1`).

#### 4. `crates/netloom-core/src/symbol/mod.rs` (Modify)

*   **Type / Scope**: KiCad `.kicad_sym` parser and symbol resolver
*   **Proposed Changes**:
    *   Add `pub const MAX_EXTENDS_DEPTH: usize = 64;` (maximum `extends` hops: 64 hops / 65 symbols pass; 65 hops / 66 symbols fail).
    *   Replace all unchecked `&items[k..]` / `&sub[1..]` / `&pts[1..]` / `&eff[1..]` / `&font[1..]` slices — the 3 confirmed panic sites (`parse_property` L854, `parse_pin` L974, `parse_text` L1295) plus all 20 sibling slices (lines `571`, `746`, `793`, `816`, `899`, `1101`, `1124`, `1148`, `1164`, `1165`, `1177`, `1178`, `1192`, `1207`, `1222`, `1237`, `1253`, `1273`, `1304`, `1308`) — with `.get(k..).unwrap_or_default()`.
    *   In `parse_property`, replace `.unwrap_or("")` for `items.get(2)` with `.ok_or_else(|| CoreError::Validation("property missing value".into()))?`.
    *   In `parse_text`, replace `.unwrap_or("")` for `items.get(1)` with `.ok_or_else(|| CoreError::Validation("text missing content".into()))?`. Note that `parse_pin` (L1020) already returns `CoreError::Validation("pin missing number")` once its slice panic is removed.
    *   In `parse_library_internal` and `resolve_symbol`, pass `resolved_depth: &mut BTreeMap<String, usize>` alongside `resolved` and replace recursion with an iterative walk: walk `raw.extends` into a local `chain: Vec<&str>` while checking `visiting` for cycles and `raw_map.get` for `NotFound`, then merge bottom-up from the resolved ancestor, computing `let depth = base_depth + 1;`, rejecting `if depth > MAX_EXTENDS_DEPTH` with `CoreError::Validation` naming the symbol and hop limit, and recording `resolved_depth.insert(name.to_owned(), depth)` (`0` for symbols without `extends`). This eliminates call-stack recursion overflow, enforces the 64-hop limit deterministically regardless of `BTreeMap` iteration order, and uses a single depth guard with no redundant `cargo-mutants` branch.
    *   Update `parse_f64_at` to append `.filter(|v| v.is_finite())` so `"NaN"`, `"inf"`, and `"-inf"` tokens are rejected as coordinates or offsets, and refactor `parse_pin_names_flags` (L801–805) and `parse_pin` (L986–990) to call `parse_f64_at(l, 1)` instead of duplicating `str::parse::<f64>()`.
    *   Add unit tests covering:
        *   Truncated `(property "Ref")`, `(pin passive)`, and `(text)` returning `Err(CoreError::Validation(...))`.
        *   Empty `()` lists passed to graphics/property helpers without panicking.
        *   Acyclic `(extends ...)` chains of `MAX_EXTENDS_DEPTH` hops (65 symbols, pass) vs. `MAX_EXTENDS_DEPTH + 1` hops (66 symbols, fail with `CoreError::Validation`) in **both** alphabetical orderings (`A000` extending `A001` ... and `Z065` extending `Z064` ...).
        *   `"NaN"`, `"inf"`, and `"-inf"` tokens in `at`, pin `length`, and `pin_names` `offset` falling back to defaults (`0.0`, `2.54`, and `None`) without entering `SymbolDefinition`.
*   **Phase 2 Checkpoint:** `cargo nextest run -p netloom-core symbol` passes.

### Phase 3: Filesystem, Engine, and IPC Boundary Guards

#### 5. `crates/netloom-core/src/symbol/resolver.rs` (Modify)

*   **Type / Scope**: KiCad symbol library filesystem resolver
*   **Proposed Changes**:
    *   In `lookup_in_kicad_dirs`, validate `lib_name` with `crate::path_safety::validate_path_segment(lib_name, "symbol library name")?` immediately after `symbol_id.split_once(':')` and before building `format!("{lib_name}.kicad_sym")` or calling `dir.join(...)`.
    *   Add unit tests verifying `symbol_id` values `"../evil:Part"`, `"a/b:Part"`, `"a\\b:Part"`, `"/abs:Part"`, `"..:Part"`, `".:Part"`, `"a\0b:Part"`, and `" Device :Part"` return `Err(CoreError::Validation)` without touching the filesystem.

#### 6. `crates/netloom-core/src/export.rs` (Modify)

*   **Type / Scope**: KiCad netlist, schematic, and JLCPCB BOM exporter
*   **Proposed Changes**:
    *   Replace `normalize_board_stem(board_stem: &str, circuit_name: &str) -> String` with `resolve_board_stem(board_stem: &str, circuit_name: &str) -> Result<String, CoreError>`:
        *   If `board_stem.trim()` is non-empty, validate via `crate::path_safety::validate_path_segment(trimmed, "board_stem")?` and return `Ok(trimmed.to_owned())`.
        *   If `board_stem.trim()` is empty, return `Ok(crate::path_safety::sanitize_fallback_stem(circuit_name))`.
    *   Call `let stem = resolve_board_stem(board_stem, &circuit.name)?;` in `export_to_dir` before rendering or writing any artifact.
    *   Update the three `normalize_board_stem(...)` assertions in the existing unit test `helpers_handle_edge_cases_deterministically` (`export.rs:852-854`) to call `resolve_board_stem(...)`.

#### 7. `crates/netloom-core/src/engine.rs` (Modify)

*   **Type / Scope**: Transactional command engine
*   **Proposed Changes**:
    *   Add `fn next_revision(current: u64) -> Result<u64, CoreError>` calling `current.checked_add(1)` and returning `CoreError::Validation` instructing the caller to reset `revision` in `.circuit.yaml` on overflow.
    *   In `execute_batch` and `execute_review_pin` (both of which return `Response`, not `Result`), replace `working.revision += 1` with a `match next_revision(working.revision)` block that assigns `working.revision = next` on `Ok(next)` and returns `Response::failure(ResponseMeta { mode, revision: circuit.revision, dirty: false }, &err)` on `Err(err)` without mutating `*circuit`.
    *   In `apply_add_component`, if `let Some((lib_name, _)) = symbol_id.split_once(':')`, call `crate::path_safety::validate_path_segment(lib_name, "symbol library name")?` before unit instantiation or insertion.
    *   In `Request::Export` handling, pass `""` instead of `&circuit.name` as the `board_stem` argument to `export_to_dir` so MCP exports route through `sanitize_fallback_stem(&circuit.name)`.

#### 8. `crates/netloom-core/src/ipc.rs` (Modify)

*   **Type / Scope**: Unix domain socket path validation
*   **Proposed Changes**:
    *   In `validate_socket_path_len`, inspect `let bytes = sock_path.as_os_str().as_encoded_bytes();` and return `Err(CoreError::Validation(...))` if `bytes.contains(&0)` before checking `bytes.len() >= MAX_UNIX_SOCKET_PATH_BYTES`. Update the function's doc comment to document the NUL-byte check (do not expand to `fits_unix_sun_path`).
    *   Add a unit test verifying a socket path containing an interior `'\0'` byte returns `Err(CoreError::Validation)`.
*   **Phase 3 Checkpoint:** `cargo nextest run -p netloom-core --lib` passes.

### Phase 4: Integration Tests, Documentation & Full Verification

#### 9. Integration & Regression Tests (Modify)

*   **Files**:
    *   `crates/netloom-core/tests/export_exporters.rs`: Add tests verifying unsafe explicit `board_stem` values (`"../escape"`, `"/tmp/pwn"`, `"a/b"`, `"a\\b"`, `"C:evil"`, `"a\0b"`) return `CoreError::Validation` and write no files, while blank `board_stem` with `circuit.name = "Audio In/Out"` normalizes to `"Audio In_Out"` under `out_dir`.
    *   `crates/netloom-core/tests/protocol_engine.rs`: Add tests for `Request::Batch` and `Request::ReviewPin` at `circuit.revision == u64::MAX` (returning `ok: false`, `ErrorCode::Validation`, circuit unchanged), eager `BatchOp::AddComponent` rejection of traversal-shaped `lib:part` `symbol_id`s (while bare `symbol_id`s succeed and `RemoveComponent` removes pre-existing invalid symbol IDs), and `Request::Export` succeeding on `circuit.name = "Audio In/Out"`.
    *   `crates/netloom-core/tests/symbol_lockfile.rs`: Add regression tests for traversal-shaped `symbol_id`s during `refresh_lockfile` and malformed/deep `.kicad_sym` files.

#### 10. Crate Documentation (Modify)

*   **Files**:
    *   `crates/netloom-core/src/README.md`: Document `path_safety.rs`, update line 21's `commit with revision += 1` invariant to reflect checked revision overflow, document export stem validation/normalization, and document IPC NUL-byte validation.
    *   `crates/netloom-core/src/symbol/README.md`: Document `MAX_SEXPR_DEPTH`, `MAX_EXTENDS_DEPTH` (deterministic hop cap), strict missing-value validation on `property`/`text`/`pin`, finite-float filtering in `parse_f64_at`, and `lib_name` lexical path validation.

### Verification Plan

*   **Compilation/Build:** `cargo build -p netloom-core`
*   **Unit & Integration Tests:** `cargo nextest run -p netloom-core` and full workspace `cargo nextest run --workspace` to verify no downstream regressions in `netloom-cli`, `netloom-mcp`, or `netloom-gui`.
*   **Static Analysis & Linting:** `cargo clippy --workspace --all-targets -- -D warnings`
*   **Mutation Testing (per `docs/agents/testing-and-ipc.md`):** `cargo mutants --in-diff` against the PR diff to confirm boundary guards (`>=`, `>`, `checked_add`, character checks, `self.depth -= 1`) have no surviving mutants.

--------------------------------------------------------------------------------

*Drafted with EGM*
