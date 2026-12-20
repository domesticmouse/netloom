# Stable-Rust Property-Based & Adversarial Input Testing for `netloom-core` (Issue #69)

*   **Author**: Brett Morgan (`domesticmouse`)
*   **Status**: Proposed
*   **Date**: 2026-12-20

--------------------------------------------------------------------------------

## Overview

`netloom-core` ingests external files and identifiers—KiCad S-expressions, `.kicad_sym` symbol libraries, path and export-stem strings, and `.circuit.yaml` / `.layout.yaml` workspace files—that can originate from third-party tools or LLMs. While [issue #57](https://github.com/domesticmouse/netloom/issues/57) added targeted unit and regression tests for known malformed inputs, unanticipated syntax, nesting depths, or Unicode/path edge cases can still trigger panics or stack overflows.

This design introduces stable-Rust property-based tests (using `proptest`) and deterministic deep-nesting stress tests for the four external-input boundaries listed in [issue #69](https://github.com/domesticmouse/netloom/issues/69). All tests run inside `cargo nextest` on Linux x86_64 and macOS ARM64 with no nightly compiler or external fuzzing toolchain required.

## The Problem

Targeted unit tests only exercise the specific malformed inputs an author thought to write. Because `netloom-core` is the shared core crate for the CLI, MCP server, and desktop GUI, an unhandled panic or stack overflow in any parser or validator crashes the calling process instead of returning a `CoreError`.

Introducing fuzzing or property testing into this repository has concrete operational constraints:

*   The workspace builds and tests on stable Rust across both Linux CI and local macOS ARM64 development machines, ruling out nightly-only tools (`cargo-fuzz`) and Linux-centric external fuzzing toolchains (`cargo-afl`).
*   CI runs `cargo nextest`, `cargo clippy --all-targets --all-features --locked -- -D warnings`, `cargo deny check`, `cargo llvm-cov nextest`, and a daily `cargo-mutants` sweep over `netloom-core`. Any test suite that writes regression files to disk, performs disk/lock I/O inside property loops, or exceeds the 2-second runtime budget will leave untracked files in working trees or multiply daily mutation-testing runtime.
*   Random string generators rarely construct 256+ levels of nesting or near-valid `.kicad_sym` / YAML structures, so naive arbitrary-string testing leaves deep parser paths and stack-overflow boundaries unverified.

The proposed solution pairs grammar-aware and adversarial `proptest` suites with deterministic deep-nesting stack-overflow tests across the four boundaries in issue #69, executing in memory inside `cargo nextest`.

## Goals

*   Verify panic freedom and stack-overflow safety across all four `netloom-core` external-input boundaries in issue #69:
    1.  `SExpr::parse` (and formatting of successfully parsed trees via `to_kicad_string`) in [sexpr.rs](../../crates/netloom-core/src/symbol/sexpr.rs).
    2.  `.kicad_sym` parsing (`SymbolLibrary::parse` and `SymbolLibrary::parse_with_lib_prefix`) in [symbol/mod.rs](../../crates/netloom-core/src/symbol/mod.rs).
    3.  Path and identifier validation: `symbol_id` library validation in [resolver.rs](../../crates/netloom-core/src/symbol/resolver.rs), export `board_stem` / `circuit.name` validation in [export.rs](../../crates/netloom-core/src/export.rs), and lexical path safety (`validate_path_segment`, `sanitize_fallback_stem`, `validate_circuit_path_lexical`) in [path_safety.rs](../../crates/netloom-core/src/path_safety.rs).
    4.  Persistence YAML deserialization (`.circuit.yaml` and `.layout.yaml`) in [persistence.rs](../../crates/netloom-core/src/persistence.rs).
*   Run on stable Rust inside `cargo nextest` on both Linux x86_64 and macOS ARM64 with zero external fuzzing binaries.
*   Keep added wall-clock runtime at `<= 2 seconds` for default `cases: 128` in `cargo nextest`, set `PROPTEST_CASES=32` and `PROPTEST_MAX_SHRINK_ITERS=0` in [mutants.yml](../../.github/workflows/mutants.yml) to avoid mutation-testing timeouts, and support deeper local sweeps via `PROPTEST_CASES`.
*   Produce zero untracked files on disk (`failure_persistence: None`) and zero disk or `flock(2)` I/O inside property loops.
*   Pass `cargo deny check` and `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, while preserving `unsafe_code = "forbid"` and `netloom-core`'s normal-dependency isolation check.
*   Fix any panic or stack-overflow path uncovered in `netloom-core` during implementation and capture it as a permanent deterministic `#[test]` regression (any third-party `serde_yaml_ng` alias-bomb hang/overflow is tracked as a targeted follow-up issue with its probe test marked `#[ignore]`).

## Non-Goals

*   Nightly Rust toolchains, `cargo-fuzz`, or `libfuzzer-sys` targets.
*   Linux-centric or external fuzzing toolchains such as `cargo-afl` / AFL++.
*   Property testing of MCP/JSON protocol or batch deserializers outside the four areas named in issue #69.
*   Broad algebraic or semantic round-trip test suites (for example, full `SExpr` AST round-trip equality, `SymbolLibrary::to_kicad_sym` round-tripping, or full `Circuit` YAML round-trip equivalence) beyond panic freedom, stack-overflow safety, and direct path-validator post-conditions.
*   Filesystem-level `TempDir` / `flock(2)` stress testing inside property loops (existing deterministic `CircuitStore` unit tests continue to cover I/O and locking).
*   Memory-DoS profiling of `merge_extended_symbol` (quadratic cloning across `extends` depth and per-symbol graphic/pin counts) or speculative pre-parse YAML scanners in `persistence.rs` ahead of empirical evidence that `serde_yaml_ng` fails on adversarial inputs.

## Open Questions

None.

## Critical User Journeys (CUJs)

### CUJ 1: Local Developer Verification on macOS ARM64 or Linux

*   **Given**: A developer has a standard stable Rust toolchain and `cargo-nextest` installed on macOS ARM64 or Linux, with no nightly toolchain or external fuzzer installed.
*   **When**: The developer runs `cargo nextest run -p netloom-core --all-features --locked`.
*   **Then**: All property-based tests (128 cases per property) and deterministic 2 MiB stack-overflow tests execute in memory, add `<= 2 seconds` of wall-clock runtime, leave no `proptest-regressions/` files in the working tree, and pass with zero warnings.

### CUJ 2: On-Demand Deep Adversarial Sweep Before a Release or Parser Change

*   **Given**: A developer modifies `SExpr::parse`, `SymbolLibrary::parse`, path validation, or YAML persistence structs.
*   **When**: The developer runs `PROPTEST_CASES=5000 cargo nextest run -p netloom-core --all-features --locked`.
*   **Then**: `proptest` scales all property tests to 5,000 cases per property without code changes; if a panic is found, `proptest` shrinks the input and prints the minimal failing case and seed so the developer can fix the bug and add a permanent deterministic `#[test]` regression.

### CUJ 3: CI Pull Request Gate and Daily `cargo-mutants` Sweep

*   **Given**: A pull request triggers [ci.yml](../../.github/workflows/ci.yml) or the daily schedule triggers [mutants.yml](../../.github/workflows/mutants.yml).
*   **When**: CI executes `cargo deny check`, `cargo clippy --all-targets --all-features --locked -- -D warnings`, `cargo nextest`, `cargo llvm-cov nextest`, and `cargo mutants`.
*   **Then**: `netloom-core`'s normal dependency tree remains unchanged (`proptest` is dev-only with `default-features = false, features = ["std"]`), `cargo-llvm-cov` instrumented builds pass the 2 MiB stack-overflow tests without aborting, and `mutants.yml` runs with `PROPTEST_CASES=32` and `PROPTEST_MAX_SHRINK_ITERS=0` without stray regression files or shrinking timeouts.

## Technical Plan (Architecture)

```text
cargo nextest / cargo llvm-cov / cargo mutants
  │
  ▼
netloom-core (unit-test binary, stable Rust, unsafe_code = forbid)
  │
  ├── #[cfg(test)] proptest_support  (shared config, 2 MiB stack runner, combinator strategies)
  │     ├── proptest_config(): cases = 128 (or PROPTEST_CASES), failure_persistence = None
  │     └── run_with_2mib_stack(f): std::thread::Builder::new().stack_size(2 * 1024 * 1024)
  │
  ├── Boundary 1: symbol/sexpr.rs #[cfg(test)]
  │     ├── proptest: arbitrary UTF-8 + S-expr delimiter/escape/comment sequences -> parse + to_kicad_string
  │     └── 2 MiB stack tests: existing depth bounds extended to over-limit balanced/unclosed nesting
  │
  ├── Boundary 2: symbol/mod.rs #[cfg(test)]
  │     ├── proptest: raw strings + structured (kicad_symbol_lib ...) with extends/sub-symbols/pins/tagged lists
  │     └── 2 MiB stack tests: existing build_extends_chain_lib extended to over-limit chains, cycles, nested S-exprs
  │
  ├── Boundary 3: path_safety.rs, symbol/resolver.rs, export.rs #[cfg(test)]
  │     ├── proptest: validate_path_segment, validate_circuit_path_lexical, sanitize_fallback_stem
  │     ├── proptest: lookup_in_kicad_dirs(symbol_id, &[], &mut cache) + independent first-colon invariants
  │     └── proptest: resolve_board_stem(board_stem, circuit_name) + safe-segment post-condition
  │
  └── Boundary 4: persistence.rs #[cfg(test)]
        ├── private pure seams: fn parse_circuit_yaml(&str), fn parse_layout_yaml(&str)
        ├── proptest: arbitrary UTF-8 + combinator-mutated serialized Circuit/SheetLayout defaults
        └── 2 MiB stack tests: YAML syntax fixtures, deep nesting, and alias-bomb probes
```

### 1. Dependency & Configuration Design

*   **Workspace & Crate Dependency**: Add `proptest = { version = "1", default-features = false, features = ["std"] }` to `[workspace.dependencies]` in [Cargo.toml](../../Cargo.toml) and `[dev-dependencies]` in [crates/netloom-core/Cargo.toml](../../crates/netloom-core/Cargo.toml).
    *   Disabling default features drops `fork` (`rusty-fork`) and `timeout` (`wait-timeout`), which are redundant under `cargo nextest` (each test already runs in its own process with timeouts) and keeps the `cargo deny check` dependency surface smaller.
    *   Because `proptest` is a dev-dependency only, [ci.yml](../../.github/workflows/ci.yml)'s `cargo tree -p netloom-core --edges normal` isolation check is unaffected.
    *   All strategies use `proptest` combinators (`prop_oneof!`, `prop::collection::vec`, `prop::char::any`, etc.) rather than `string_regex` or `any::<String>()`, avoiding runtime regex compilation and shrinking structurally along combinator boundaries.
*   **Shared Test Support Module (`crates/netloom-core/src/proptest_support.rs`)**:
    *   Wired via `#[cfg(test)] pub(crate) mod proptest_support;` in [lib.rs](../../crates/netloom-core/src/lib.rs).
    *   `proptest_config() -> ProptestConfig`: starts from `ProptestConfig::default()` (so `PROPTEST_CASES`, `PROPTEST_MAX_SHRINK_ITERS`, and `PROPTEST_RNG_SEED` environment variables work without custom parsing), overrides `cases` to `128` only when `PROPTEST_CASES` is unset, and sets `failure_persistence: None` so failures in `cargo-mutants` sweeps never write `proptest-regressions/*.txt` files to the repository.
    *   `run_with_2mib_stack(f)`: spawns a thread with `stack_size(2 * 1024 * 1024)` and joins it, propagating any panic. This standardizes stack-overflow testing across Linux and macOS ARM64, including debug builds instrumented with `cargo-llvm-cov`.
    *   Shared combinator strategies bounded to `<= 256` chars so property runs stay within the 2-second runtime budget.
*   **Mutation-Testing Environment Overrides**: In [mutants.yml](../../.github/workflows/mutants.yml), set `PROPTEST_CASES: "32"` and `PROPTEST_MAX_SHRINK_ITERS: "0"` so killed mutants fail immediately without running up to 1,024 shrink iterations. [ci.yml](../../.github/workflows/ci.yml) remains unchanged.

### 2. Pure Seam Extraction in `persistence.rs`

`CircuitStore::load_circuit_unlocked` and `CircuitStore::load_layout` in [persistence.rs](../../crates/netloom-core/src/persistence.rs) currently call `serde_yaml_ng::from_str` inline after acquiring `flock(2)` locks and reading files from disk.

To test the production deserialization entry points without disk I/O or lock contention, extract two private pure helper functions inside [persistence.rs](../../crates/netloom-core/src/persistence.rs):

```rust
fn parse_circuit_yaml(content: &str) -> Result<Circuit, CoreError>
fn parse_layout_yaml(content: &str) -> Result<SheetLayout, CoreError>
```

`load_circuit_unlocked` delegates to `parse_circuit_yaml(&content)` and `load_layout` delegates to `parse_layout_yaml(&content)`. Because tests are co-located in `persistence.rs`'s `#[cfg(test)]` module, these helpers require no `pub(crate)` widening, and no public API signatures or error types change.

### 3. Per-Boundary Test Strategy

1.  **Boundary 1 — `SExpr::parse` ([sexpr.rs](../../crates/netloom-core/src/symbol/sexpr.rs))**:
    *   *Property strategy*: Arbitrary UTF-8 and mixed S-expression delimiter/escape/comment sequences checked for panic freedom on `SExpr::parse`, plus `to_kicad_string()` on every `Ok(expr)`.
    *   *Stack-overflow strategy*: Wrap existing `MAX_SEXPR_DEPTH` tests in `run_with_2mib_stack` (calling `to_kicad_string()` on the valid depth-256 `SExpr` before dropping it) and add over-limit balanced and unclosed nesting checks.

2.  **Boundary 2 — `.kicad_sym` Parsing ([symbol/mod.rs](../../crates/netloom-core/src/symbol/mod.rs))**:
    *   *Property strategy*: Raw adversarial strings plus bounded structured `(kicad_symbol_lib ...)` documents with randomized `(extends ...)` graphs (chains, cycles, dangling parents), sub-symbol `_` suffixes, pin entries, and generic tagged graphic sub-lists fed into `SymbolLibrary::parse` and `SymbolLibrary::parse_with_lib_prefix`. Symbol and child counts stay small to avoid memory amplification in `merge_extended_symbol` (which clones inherited pins and graphics across `extends` hops).
    *   *Stack-overflow & depth-bound strategy*: Reuse the existing `build_extends_chain_lib` helper under `run_with_2mib_stack` for `extends` depth limits and cycles, plus deeply nested S-expressions inside `(kicad_symbol_lib ...)`.

3.  **Boundary 3 — Path & Identifier Validators ([path_safety.rs](../../crates/netloom-core/src/path_safety.rs), [resolver.rs](../../crates/netloom-core/src/symbol/resolver.rs), [export.rs](../../crates/netloom-core/src/export.rs))**:
    *   *Property strategy*: Arbitrary UTF-8 and adversarial path/separator/control/NUL/whitespace strings tested against `validate_path_segment`, `sanitize_fallback_stem`, `validate_circuit_path_lexical`, private `lookup_in_kicad_dirs` (passing `kicad_lib_dirs = &[]` so validation runs before directory iteration with zero disk I/O), and private `resolve_board_stem`.
    *   *Post-condition invariants*:
        *   `validate_path_segment` and `resolve_board_stem`: every `Ok` result is a single `Component::Normal(_)` segment with no disallowed characters or leading/trailing whitespace.
        *   `sanitize_fallback_stem`: output is always accepted by `validate_path_segment`.
        *   `validate_circuit_path_lexical`: every `Ok(())` result satisfies the lexical safety post-conditions enumerated in Phase 3.
        *   `lookup_in_kicad_dirs`: never panics; when `symbol_id` contains `:` with a first-colon prefix that is empty, has leading/trailing whitespace, or contains `/`, `\`, `..`, NUL, or control chars, returns `Err(CoreError::Validation(_))`; otherwise returns `Ok(None)` when `kicad_lib_dirs` is `&[]`.

4.  **Boundary 4 — Persistence / YAML ([persistence.rs](../../crates/netloom-core/src/persistence.rs))**:
    *   *Property strategy*: Arbitrary UTF-8 and `proptest` combinator-driven mutations of serialized `Circuit::new("test")` and `SheetLayout::default()` strings fed into `parse_circuit_yaml` and `parse_layout_yaml`.
    *   *Deterministic syntax & stack-overflow strategy*: Small deterministic fixtures for YAML syntax edge cases (duplicate keys, merge keys, tags, non-finite floats) plus 2 MiB stack tests covering deep YAML nesting and self-referential / exponential alias-bomb probes to verify `serde_yaml_ng` returns errors without aborting or hanging.

### 4. Linting & Regression Hygiene

*   Keep `unsafe_code = "forbid"` untouched across the crate.
*   Confine any `#[allow(...)]` attributes required by `proptest!` macro expansions under `clippy::pedantic` to the `#[cfg(test)]` property-test submodules so production code retains full `-D warnings` enforcement.
*   Every panic or stack overflow uncovered in `netloom-core` during implementation or future CI/`cargo-mutants` sweeps is fixed in production code and captured as a standalone deterministic `#[test]` function (third-party `serde_yaml_ng` alias-bomb hangs/overflows are tracked via a follow-up issue with the probe test marked `#[ignore]`).

## Risks & Mitigations

*   **`cargo-mutants` Shrinking Timeouts, Runtime Multiplication & Nondeterminism**: Default `proptest` runs up to 1,024 shrink iterations with unlimited shrink time when a test fails. Because failing is the normal outcome for killed mutants, shrinking can turn `CAUGHT` mutants into `TIMEOUT`s and multiply daily sweep duration; unseeded random runs at 32 cases can also cause borderline parser/validator mutants to flip between `CAUGHT` and `MISSED` across daily runs. **Mitigation**: Set `PROPTEST_CASES: "32"` and `PROPTEST_MAX_SHRINK_ITERS: "0"` in [mutants.yml](../../.github/workflows/mutants.yml), keep all generators bounded and in memory, rely on deterministic unit tests for boundary mutation coverage, and verify killed-mutant runtime in the [Verification Plan](#verification-plan).
*   **Unseeded Random Runs in PR CI**: Running `proptest` with default random seeds on every PR means a newly discovered latent bug can fail an unrelated PR; clicking "Re-run failed jobs" would likely pass and silently lose the finding. **Mitigation**: Operational triage rule—when a property test fails in CI, capture the printed minimal failing input and seed as a deterministic `#[test]` regression (or open an issue) before re-running CI.
*   **`cargo-llvm-cov` Stack-Frame Inflation on Valid Depth-256 `SExpr`**: `SExpr::parse` uses mutual recursion (`parse_expr` ↔ `parse_list`, 512 frames at `MAX_SEXPR_DEPTH = 256`) plus recursive `fmt_indented` and `Drop`. Unoptimized debug builds instrumented with `cargo-llvm-cov` have larger stack frames and may approach 2 MiB. **Mitigation**: Run `cargo llvm-cov nextest` in the [Verification Plan](#verification-plan) to verify headroom on a fixed 2 MiB stack; if valid depth-256 overflows under `llvm-cov`, treat it as a bug to fix directly (for example, making `parse_list` or `Drop` iterative) rather than inflating the test stack size.
*   **Third-Party `serde_yaml_ng` Alias Bombs**: Exponential YAML alias expansion can consume CPU or memory without hitting `serde_yaml_ng`'s recursion limit. **Mitigation**: Deterministic alias-bomb probes verify `serde_yaml_ng` 0.10 directly during Phase 4; if `serde_yaml_ng` hangs or overflows, mark the triggering probe `#[ignore = "tracked in #<id>"]` so CI stays green and file a targeted follow-up issue.
*   **`cargo deny check` Transitive Dev-Dependencies**: `proptest` with `default-features = false, features = ["std"]` still pulls transitive dev-dependencies (including `rand`, `regex-syntax`, `bit-set`, `num-traits`). **Mitigation**: Run `cargo deny check` in Phase 1 immediately after updating `Cargo.lock` to catch any license or ban issue before writing tests.

## Alternatives Considered

### Alternative A: `cargo-fuzz` (`libfuzzer-sys`)

*   **Pros**: Coverage-guided mutation reaches deep parser states automatically without hand-written grammar generators; supports AddressSanitizer for memory/stack diagnostics.
*   **Cons**: Requires a Rust nightly toolchain (`-Zsanitizer=address`, `-Cpasses=sancov-module`); runs as a separate time-bounded campaign outside `cargo nextest` and requires a separate `fuzz/` crate outside the main workspace.
*   **Reason for Rejection**: The project builds and tests on stable Rust only and will not adopt a nightly toolchain.

### Alternative B: `cargo-afl` (AFL++)

*   **Pros**: Coverage-guided fuzzing that runs on stable Rust.
*   **Cons**: Requires installing and maintaining an external AFL++ toolchain outside Cargo (Linux-centric setup with extra friction on macOS ARM64) and does not integrate with `cargo nextest`.
*   **Reason for Rejection**: Testing must run inside `cargo nextest` on both Linux and macOS ARM64 with no external fuzzing binaries.

### Alternative C: `bolero` Unified Fuzz and Property Harness

*   **Pros**: Single harness API (`bolero::check!()`) that runs property tests under `cargo nextest` on stable Rust and can attach AFL++ or libFuzzer later.
*   **Cons**: Adds an additional dependency abstraction (`bolero` + `bolero-generator`) and extra `cargo deny check` surface for multi-engine support that is not planned.
*   **Reason for Rejection**: Unnecessary abstraction and dependency footprint when no coverage-guided engine is planned.

### Alternative D: Arbitrary UTF-8 `proptest` Strings Without Structured Generators or Deterministic Depth Tests

*   **Pros**: Minimal test code (~30 lines total); no custom generators to maintain.
*   **Cons**: Arbitrary UTF-8 strings fail on byte 0–1 of `(kicad_symbol_lib ...)` and YAML documents, leaving `extends` resolution, sub-symbol parsing, pin extraction, and `serde` state machines largely untouched; random strings almost never reach 256+ nesting depths to test stack overflows.
*   **Reason for Rejection**: Fails to exercise deep parser states or stack-overflow boundaries.

### Alternative E: Driving Property Tests Through Disk I/O (`CircuitStore::load_*` and `export_to_dir` with `TempDir`)

*   **Pros**: Zero internal refactoring in `persistence.rs`; tests full file-read and `flock(2)` paths on every generated case.
*   **Cons**: Hundreds of `TempDir` creations and `flock(2)` syscalls per test run multiply across every mutant in [mutants.yml](../../.github/workflows/mutants.yml); OS filesystem limits (such as `ENAMETOOLONG` or case-insensitive macOS APFS behavior) obscure parser and validator checks.
*   **Reason for Rejection**: In-memory testing via extracted pure YAML helpers avoids disk and lock overhead in `cargo nextest` and `cargo-mutants`.

### Alternative F: Calling `serde_yaml_ng::from_str` Directly in Tests Without Extracting Helpers in `persistence.rs`

*   **Pros**: Zero production code changes in `persistence.rs`; stays in memory.
*   **Cons**: Decouples the tests from `persistence.rs`; if `persistence.rs` later adds custom YAML decoding or validation, tests calling `serde_yaml_ng::from_str` directly would bypass the production entry point.
*   **Reason for Rejection**: Property tests must exercise the production deserialization entry points (`parse_circuit_yaml` / `parse_layout_yaml`).

### Alternative G: Single Consolidated `adversarial_tests.rs` Module

*   **Pros**: Single location for all property tests and strategies; easy single-module filter in `cargo nextest`; keeps `proptest!` lint attributes out of production files.
*   **Cons**: Separates adversarial tests from the production modules they guard and requires widening private helpers (`lookup_in_kicad_dirs`, `resolve_board_stem`, `parse_circuit_yaml`, `parse_layout_yaml`) to `pub(crate)`.
*   **Reason for Rejection**: Co-locating `#[cfg(test)]` blocks inside each source file keeps tests next to the functions under test and preserves private visibility.

### Alternative H: Fixed Deterministic RNG Seed in CI (or Event-Branched Seeding in `ci.yml`)

*   **Pros**: Repeatable PR CI runs with zero chance of an unrelated PR failing due to a newly generated random input.
*   **Cons**: A fixed seed everywhere stops discovering new edge cases after the first run unless overridden manually; splitting seeding across `pull_request` vs. `schedule` in [ci.yml](../../.github/workflows/ci.yml)'s top-level `env:` block requires conditional omission because `proptest` fails if `PROPTEST_RNG_SEED` is set to an empty string.
*   **Reason for Rejection**: Default random seeds per run (with `failure_persistence: None` and printed shrunk seeds on failure) provide continuous discovery across PRs without adding conditional env-var logic to `ci.yml`, while `mutants.yml` bounds runtime via `PROPTEST_CASES=32` and `PROPTEST_MAX_SHRINK_ITERS=0`.

## Non-Functional Requirements

*   **Performance & CI Runtime Budget**: Total added wall-clock runtime for all property tests (at default `cases: 128`) and deterministic 2 MiB stack tests must be `<= 2 seconds` in `cargo nextest`. All generated strings and trees are size-bounded (`<= 256` chars for strings, `<= 8` symbols per generated `.kicad_sym`, `<= 2 KiB` for generated YAML).
*   **Dependency & License Policy**: `proptest` is added under `[dev-dependencies]` with `default-features = false, features = ["std"]`, preserving `netloom-core`'s normal-dependency isolation check and passing `cargo deny check` in [ci.yml](../../.github/workflows/ci.yml).
*   **Cross-Platform Parity**: Tests must compile and pass on both Linux x86_64 and macOS ARM64 on stable Rust, including under `cargo llvm-cov nextest` debug instrumentation.

## Additional Resources

*   [GitHub Issue #69](https://github.com/domesticmouse/netloom/issues/69) — originating scope and acceptance criteria
*   [GitHub Issue #57](https://github.com/domesticmouse/netloom/issues/57) — predecessor targeted unit and regression tests
*   [testing-and-ipc.md](../agents/testing-and-ipc.md) — `cargo-mutants` and testing conventions
*   [ci.yml](../../.github/workflows/ci.yml) and [mutants.yml](../../.github/workflows/mutants.yml) — CI and mutation-testing workflows

## Future Improvements

*   **Protocol & Batch Deserializer Coverage**: Extend the same `proptest_support` pattern to MCP/CLI JSON protocol and `batch` command deserialization in `netloom-core` in a follow-up issue.
*   **Scheduled Coverage-Guided Fuzzing**: If the project later adds a Linux-only scheduled workflow for `cargo-afl` (or opts into nightly CI solely for a standalone fuzz job), the grammar-aware generators and regression tests established here can serve as seed corpora.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

Implementation is partitioned into four incremental phases; each phase leaves the workspace buildable and testable.

### Phase 1: Dependency, Shared Test Support & Mutation-Testing Config

#### 1. `Cargo.toml` (Modify)

*   **Type / Scope**: Workspace dependency configuration.
*   **Rationale**: Centralize the `proptest` version and feature flags at the workspace level and omit `fork` / `timeout` features redundant under `cargo nextest`.
*   **Proposed Changes**:
    *   Add `proptest = { version = "1", default-features = false, features = ["std"] }` under `[workspace.dependencies]`.

#### 2. `crates/netloom-core/Cargo.toml` (Modify)

*   **Type / Scope**: Crate dev-dependency configuration.
*   **Rationale**: Make `proptest` available to `netloom-core` unit tests without adding it to `[dependencies]`, preserving the normal-dependency isolation gate in `ci.yml`.
*   **Proposed Changes**:
    *   Add a `[dev-dependencies]` section containing `proptest.workspace = true`.

#### 3. `Cargo.lock` (Modify)

*   **Type / Scope**: Workspace lockfile.
*   **Rationale**: CI executes all builds and tests with `--locked`.
*   **Proposed Changes**:
    *   Refresh `Cargo.lock` by running `cargo test -p netloom-core --all-features --no-run` once (without `--locked`, avoiding bare `cargo update` so unrelated dependencies are not upgraded).

#### 4. `crates/netloom-core/src/lib.rs` (Modify)

*   **Type / Scope**: Crate root module wiring.
*   **Rationale**: Expose the shared `#[cfg(test)]` property-test helper module to all co-located test modules across `netloom-core`.
*   **Proposed Changes**:
    *   Add `#[cfg(test)] pub(crate) mod proptest_support;` alongside the existing module declarations.

#### 5. `crates/netloom-core/src/proptest_support.rs` (Create)

*   **Type / Scope**: Test-only support module (`#[cfg(test)]`).
*   **Rationale**: Avoid duplicating `ProptestConfig`, 2 MiB thread-stack execution, and adversarial string combinators across six source files, and skip `string_regex` runtime compilation and shrinking overhead.
*   **Proposed Changes**:
    *   `pub(crate) fn proptest_config() -> ProptestConfig`:
        *   Constructs `ProptestConfig::default()`, sets `failure_persistence = None`, and sets `cases = 128` unless the `PROPTEST_CASES` environment variable is set (preserving native `PROPTEST_CASES`, `PROPTEST_MAX_SHRINK_ITERS`, and `PROPTEST_RNG_SEED` overrides).
    *   `pub(crate) fn run_with_2mib_stack<F: FnOnce() + Send + 'static>(f: F)`:
        *   Spawns a thread with `std::thread::Builder::new().stack_size(2 * 1024 * 1024)`, executes `f`, joins the handle, and propagates panics via `std::panic::resume_unwind`.
    *   Shared combinator strategies (all bounded to `<= 256` chars, avoiding `string_regex` and `any::<String>()`):
        *   `pub(crate) fn arb_utf8_string() -> impl Strategy<Value = String>`: built via `prop::collection::vec(any::<char>(), 0..=256)` collected into `String`.
        *   `pub(crate) fn adversarial_path_string() -> impl Strategy<Value = String>`: mixes ASCII segments, `/`, `\`, `:`, `.`, `..`, NUL (`\0`), control chars (`\x01..\x1f`, `\x7f`), leading/trailing ASCII and Unicode whitespace (`\u{00A0}`, `\u{2003}`), and multibyte UTF-8 (`<= 256` chars).
        *   `pub(crate) fn adversarial_sexpr_string() -> impl Strategy<Value = String>`: mixes `(`, `)`, `"`, `\`, `#`, `;`, `\n`, `\r`, `\t`, NUL, ASCII atoms, numbers, and multibyte UTF-8 (`<= 256` chars).

#### 6. `.github/workflows/mutants.yml` (Modify)

*   **Type / Scope**: Daily mutation-testing workflow configuration.
*   **Rationale**: Prevent `proptest`'s default 128 cases and 1,024 shrink iterations from causing mutant timeouts or excessive sweep duration.
*   **Proposed Changes**:
    *   Add `PROPTEST_CASES: "32"` and `PROPTEST_MAX_SHRINK_ITERS: "0"` to the workflow `env:` block.

*   **Phase 1 Checkpoint**:
    *   `cargo deny check`
    *   `cargo test -p netloom-core --all-features --locked --no-run`

---

### Phase 2: S-Expression & `.kicad_sym` Parsers (Boundaries 1 & 2)

#### 7. `crates/netloom-core/src/symbol/sexpr.rs` (Modify)

*   **Type / Scope**: Boundary 1 unit, property, and stack-overflow tests (`#[cfg(test)]`).
*   **Rationale**: Verify `SExpr::parse` (and `to_kicad_string` on valid outputs) against malformed tokens, escapes, comments, multibyte UTF-8, and deep nesting beyond `MAX_SEXPR_DEPTH` (256).
*   **Proposed Changes**:
    *   Add a `#[cfg(test)] mod proptests` submodule using `proptest_support::proptest_config()`:
        *   `sexpr_parse_arbitrary_utf8_never_panics`: calls `SExpr::parse(&s)`; if `Ok(expr)`, calls `expr.to_kicad_string()`.
        *   `sexpr_parse_adversarial_tokens_never_panics`: uses `adversarial_sexpr_string()` and verifies `SExpr::parse` + `to_kicad_string` never panic.
    *   Wrap the existing depth-limit test (`parse_enforces_max_sexpr_depth_and_resets_depth_between_siblings`) in `run_with_2mib_stack` and add deterministic 2 MiB stack-overflow `#[test]` functions:
        *   Exact limit `MAX_SEXPR_DEPTH` (256 nested balanced parens): asserts `Ok(expr)` and `expr.to_kicad_string()` completes without overflow.
        *   Over-limit depths `MAX_SEXPR_DEPTH + 1` (257), `1_000`, and `10_000` (both balanced `(((...)))` and unclosed `(((...`): asserts `Err(CoreError::Validation(_))` without stack overflow.
    *   Fix any panic or overflow discovered and capture it as a deterministic `#[test]`.

#### 8. `crates/netloom-core/src/symbol/mod.rs` (Modify)

*   **Type / Scope**: Boundary 2 unit, property, and stack-overflow tests (`#[cfg(test)]`).
*   **Rationale**: Exercise `SymbolLibrary::parse` and `SymbolLibrary::parse_with_lib_prefix` beyond top-level syntax rejection, including `extends` resolution, sub-symbol suffix parsing, pin parsing, and tagged graphic sub-lists.
*   **Proposed Changes**:
    *   Add a `#[cfg(test)] mod proptests` submodule with a bounded grammar-aware `.kicad_sym` generator (`1..=8` symbols per library, bounded children per symbol to prevent memory amplification in `merge_extended_symbol`):
        *   `symbol_library_parse_arbitrary_never_panics`: feeds `arb_utf8_string()` and `adversarial_sexpr_string()` to `SymbolLibrary::parse` and `SymbolLibrary::parse_with_lib_prefix` (with arbitrary `lib_name`).
        *   `symbol_library_parse_structured_never_panics`: generates `(kicad_symbol_lib ...)` documents with randomized `(symbol ...)` names, `(extends ...)` edges (chains, self-cycles, multi-node cycles, dangling parents), boundary and malformed sub-symbol suffixes (`_0_0`, `_1_2`, `_4294967296_1`, `___`), pin entries (unknown types, missing numbers, `NaN`/`inf`/`-inf`/`1e309`), and generic tagged graphic sub-lists (`(polyline|rectangle|circle|arc|bezier|text <random atoms/numbers/lists>)`). Asserts no panic on `parse` and `parse_with_lib_prefix`.
    *   Reuse existing `build_extends_chain_lib(hops, ascending)` in `mod tests` under `run_with_2mib_stack`:
        *   `extends` chain at `MAX_EXTENDS_DEPTH` (64, `Ok`), `MAX_EXTENDS_DEPTH + 1` (65, `Err(CoreError::Validation(_))`), and `500` (`Err(CoreError::Validation(_))`), plus self-cycle, 2-node cycle, and 500-deep nested S-expression inside `(kicad_symbol_lib ...)` (all `Err(CoreError::Validation(_))`).
    *   Fix any panic or overflow discovered and capture it as a deterministic `#[test]`.

*   **Phase 2 Checkpoint**:
    *   `cargo nextest run -p netloom-core --all-features --locked symbol::`

---

### Phase 3: Path & Identifier Validators (Boundary 3)

#### 9. `crates/netloom-core/src/path_safety.rs` (Modify)

*   **Type / Scope**: Boundary 3 lexical path-safety property tests (`#[cfg(test)]`).
*   **Rationale**: Verify panic freedom and path-safety post-conditions on `validate_path_segment`, `sanitize_fallback_stem`, and `validate_circuit_path_lexical` across arbitrary Unicode and adversarial path inputs.
*   **Proposed Changes**:
    *   Add a `#[cfg(test)] mod proptests` submodule:
        *   `validate_path_segment_postconditions`: tests `arb_utf8_string()` and `adversarial_path_string()`; whenever `Ok(v)` is returned, asserts `v == input`, `!v.is_empty()`, `v == v.trim()`, no `/`, `\`, `:`, or control characters, and `Path::new(v).components()` yields `[Component::Normal(_)]`.
        *   `sanitize_fallback_stem_always_valid`: tests `arb_utf8_string()` and `adversarial_path_string()`; asserts `validate_path_segment(&sanitize_fallback_stem(&s), "board_stem").is_ok()`.
        *   `validate_circuit_path_lexical_postconditions`: tests `Path::new(&s)` on `arb_utf8_string()` and `adversarial_path_string()`; whenever `Ok(())` is returned, asserts non-empty path, no interior NUL bytes, no trailing `/` or `\`, valid UTF-8 filename, and that the filename with any recognized `CIRCUIT_SUFFIXES` entry stripped passes `validate_path_segment`.

#### 10. `crates/netloom-core/src/symbol/resolver.rs` (Modify)

*   **Type / Scope**: Boundary 3 `symbol_id` library validation property tests (`#[cfg(test)]`).
*   **Rationale**: Verify panic freedom and traversal rejection on the private `lookup_in_kicad_dirs` entry point without touching the filesystem (validation runs before iterating `kicad_lib_dirs`).
*   **Proposed Changes**:
    *   Add a `#[cfg(test)] mod proptests` submodule:
        *   `lookup_in_kicad_dirs_adversarial_symbol_id_invariants`: calls private `lookup_in_kicad_dirs(&symbol_id, &[], &mut HashMap::new())` with `arb_utf8_string()`, `adversarial_path_string()`, and `<adversarial_lib>:<adversarial_sym>` pairs. Asserts no panic and independent safety invariants: whenever `symbol_id.split_once(':')` yields a first-colon prefix that is empty, has leading/trailing whitespace, is `.` or `..`, or contains `/`, `\`, `:`, NUL, or control chars, assert `matches!(res, Err(CoreError::Validation(_)))`; whenever `Ok(val)` is returned with `kicad_lib_dirs = &[]`, assert `val.is_none()`.

#### 11. `crates/netloom-core/src/export.rs` (Modify)

*   **Type / Scope**: Boundary 3 export `board_stem` / `circuit.name` validation property tests (`#[cfg(test)]`).
*   **Rationale**: Verify panic freedom and post-conditions on private `resolve_board_stem` across arbitrary `board_stem` and `circuit_name` combinations without creating export files on disk.
*   **Proposed Changes**:
    *   Add a `#[cfg(test)] mod proptests` submodule:
        *   `resolve_board_stem_never_panics_and_returns_safe_segment`: calls private `resolve_board_stem(&board_stem, &circuit_name)` on pairs of `arb_utf8_string()` and `adversarial_path_string()`. Asserts no panic and that every `Ok(stem)` satisfies `crate::path_safety::validate_path_segment(&stem, "board_stem").is_ok()`.

*   **Phase 3 Checkpoint**:
    *   `cargo nextest run -p netloom-core --all-features --locked`

---

### Phase 4: Persistence / YAML Boundary (Boundary 4)

#### 12. `crates/netloom-core/src/persistence.rs` (Modify)

*   **Type / Scope**: Boundary 4 private pure parsing helpers and YAML property/stress tests (`fn` helpers + `#[cfg(test)]`).
*   **Rationale**: Decouple YAML deserialization from disk I/O and `flock(2)` so property tests exercise the production parsing entry points in memory without widening visibility.
*   **Proposed Changes**:
    *   Extract private `fn parse_circuit_yaml(content: &str) -> Result<Circuit, CoreError>` and `fn parse_layout_yaml(content: &str) -> Result<SheetLayout, CoreError>`.
    *   Update `CircuitStore::load_circuit_unlocked` to call `parse_circuit_yaml(&content)` and `CircuitStore::load_layout` to call `parse_layout_yaml(&content)`.
    *   Add a `#[cfg(test)] mod proptests` submodule:
        *   `parse_circuit_yaml_and_layout_yaml_arbitrary_never_panic`: feeds `arb_utf8_string()` to both `parse_circuit_yaml` and `parse_layout_yaml`.
        *   `parse_circuit_yaml_and_layout_yaml_mutated_defaults_never_panic`: drives mutations of serialized `Circuit::new("test")` and `SheetLayout::default()` YAML via `proptest` combinators (not ad-hoc RNG), truncated to `<= 2 KiB`, into `parse_circuit_yaml` and `parse_layout_yaml`. Asserts no panic.
    *   Add small deterministic `#[test]` fixtures for YAML syntax edge cases (duplicate keys, merge keys `<<`, tags `!!str`/`!!binary`, non-finite floats `NaN`/`.inf`/`-.inf`).
    *   Add deterministic 2 MiB stack-overflow `#[test]` functions via `run_with_2mib_stack`:
        *   Deeply nested YAML flow sequences (`[[[...`), flow mappings (`{a: {a: ...}}`), and block mappings at depths `256` and `2_000` for both `parse_circuit_yaml` and `parse_layout_yaml`.
        *   YAML alias-bomb probes: self-referential `&a [*a]` and a 20-level 2-way exponential anchor chain (`a0: &a0 [1, 1]`, `a1: &a1 [*a0, *a0]`, ..., `a19: &a19 [*a18, *a18]`) for both `parse_circuit_yaml` and `parse_layout_yaml`.
        *   Assert an `Err` result without stack overflow or hang. If `serde_yaml_ng` hangs or overflows on any probe during implementation, mark that specific probe `#[ignore = "tracked in #<id>"]` so CI remains green and file a targeted follow-up issue rather than adding an ad-hoc pre-parser here.

*   **Phase 4 Checkpoint**: Run the full Verification Plan below.

### Verification Plan

*   **Dependency & Policy Check**:
    *   `cargo deny check`
    *   `cargo tree -p netloom-core --edges normal | grep -Eq '\b(gpui|gpui-kit|tokio|rmcp|reqwest|hyper|ureq|proptest)\b'` (must return non-zero / no matches)
*   **Formatting & Linting**:
    *   `cargo fmt --all -- --check`
    *   `cargo clippy -p netloom-core -p netloom-cli --all-targets --all-features --locked -- -D warnings` (Linux CI scope in `ci.yml`; run `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` on macOS to match `macos-workspace`)
*   **Unit, Property & Stack-Overflow Tests (Default CI Profile)**:
    *   `cargo nextest run -p netloom-core --all-features --locked` (verify added runtime is `<= 2 seconds` and `git status` shows zero `proptest-regressions/` files)
*   **On-Demand Deep Sweep**:
    *   `PROPTEST_CASES=2000 cargo nextest run -p netloom-core --all-features --locked`
*   **Coverage-Instrumented Stack Safety Check**:
    *   `cargo llvm-cov nextest -p netloom-core --all-features --locked` (verifies 2 MiB stack-overflow tests pass with debug/coverage frame inflation)
*   **Mutation-Testing Smoke Check**:
    *   `PROPTEST_CASES=32 PROPTEST_MAX_SHRINK_ITERS=0 cargo mutants --test-tool=nextest -p netloom-core --all-features --cargo-arg=--locked --file crates/netloom-core/src/path_safety.rs --file crates/netloom-core/src/persistence.rs` (observable pass criteria: exit code 0, zero untracked `proptest-regressions/` files, zero mutant timeouts)

--------------------------------------------------------------------------------

<!-- Provenance: Indicates initial structural drafting via EGM (Elephant & Goldfish Model). -->

*Drafted with EGM (Elephant & Goldfish Model)*
