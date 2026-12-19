# `netloom-gui` Default Circuit Resolution and `netloom init`

*   **Author:** Brett Morgan
*   **Status:** Proposed
*   **Date:** 2026-12-19

--------------------------------------------------------------------------------

## Overview

`netloom-gui` is the native macOS schematic viewer and Sheet Layout editor paired with `netloom` (CLI) and `netloom mcp`. Today, starting a new Netloom project from an empty directory fails in two ways: running bare `netloom-gui` (with no arguments) attempts to open a hardcoded repo-relative test fixture that does not exist in installed builds, and running `netloom-gui main.circuit.yaml` fails because no `.circuit.yaml` file exists yet—while also leaving behind an orphan `.circuit.yaml.lock` file on disk.

This design aligns `netloom-gui`'s default target with `netloom` and `netloom mcp` (`main.circuit.yaml`), keeps `netloom-gui` strictly read-only on `.circuit.yaml` at startup with zero-side-effect fail-fast errors on `stderr`, and introduces an explicit `netloom init` subcommand in `netloom-cli` (backed by `netloom-core`) so users and agents can initialize a new board without hand-authoring YAML.

## The Problem

1.  **Repo-relative default in `netloom-gui`:** When invoked with no positional path argument, `netloom-gui` falls back to `fixtures/envelope-follower-u1/envelope_follower_u1.circuit.yaml` ([`crates/netloom-gui/src/main.rs`](../../crates/netloom-gui/src/main.rs)). Outside the Netloom source repository, this fails with a file-not-found error instead of opening `main.circuit.yaml` like `netloom` and `netloom mcp`.
2.  **Manual YAML boilerplate for first-run GUI onboarding:** Because `netloom-gui` requires `<circuit>.circuit.yaml` to exist before opening and `netloom` has no explicit initialization command, [`TUTORIAL.md`](../../TUTORIAL.md) instructs new users to either hand-author a 3-line YAML file containing internal schema fields (`schema_version: 1`, `revision: 0`) or start headless and open the GUI later.
3.  **Filesystem side effects on missing-file failures:** `CircuitStore::load_circuit()` acquires a shared advisory lock before reading `<circuit>.circuit.yaml`, which creates missing parent directories and an empty `<circuit>.circuit.yaml.lock` file even when the target circuit does not exist. Running `netloom-gui` in an empty folder or with a mistyped path pollutes disk before failing.
4.  **Inconsistent `stderr` diagnostics:** `netloom-gui` prints Rust's raw `anyhow` debug error chain (`Error: ... Caused by: ...`) rather than a formatted `netloom-gui: ...` message with an actionable recovery command.

**Proposed solution:** Share `main.circuit.yaml` as the default circuit filename across `netloom-core`, `netloom-cli`, and `netloom-gui`; make `netloom-gui` fail fast with zero disk writes and a `netloom init` hint when `<circuit>.circuit.yaml` is missing; and add `netloom init [--adopt]` to `netloom-cli` backed by an exclusive-locked initialization method in `netloom-core`.

## Goals

*   Remove `DEFAULT_FIXTURE_CIRCUIT` from `netloom-gui` and default bare `netloom-gui` to `main.circuit.yaml`, matching `netloom` CLI and `netloom mcp`.
*   Preserve `netloom-gui`'s single-circuit-per-process lifecycle and read-only startup behavior on `.circuit.yaml`.
*   Ensure missing-file failures in `netloom-gui` perform zero filesystem writes (no `.lock` file or parent directory creation), exit with `ExitCode::FAILURE`, and print the resolved path plus a shell-quoted `netloom init` hint to `stderr`.
*   Provide an explicit `netloom init [--adopt]` command in `netloom-cli` that initializes `<circuit>.circuit.yaml` (with `name` derived from the filename stem) and `<circuit>.symbols.kicad_sym` under an exclusive advisory lock, auto-creating missing parent directories and emitting the standard `Response` envelope across `--output-format` and `--output-preset`.
*   Protect existing work during `netloom init` with zero disk writes on rejection: never overwrite an existing `<circuit>.circuit.yaml`, and fail by default when pre-existing sibling files (`.symbols.kicad_sym`, `.layout.yaml`) are found while listing them and hinting `--adopt`.
*   Reject invalid directory, empty-stem, or dot-path inputs (`.`, `..`, `foo/.`, `boards/.circuit.yaml`, trailing separators, existing directories) across `netloom init` and `netloom-gui`.
*   Update [`TUTORIAL.md`](../../TUTORIAL.md) (including fixing Option B's inaccurate `symbol_refresh` claim and Final Project Layout stem drift) and crate `README.md` documentation.

## Non-Goals

*   Adding a `--create` flag to `netloom-gui`.
*   Adding an interactive directory-scanning file picker, welcome screen, or multi-document switching inside `netloom-gui`.
*   Spawning native macOS alert popups when `netloom-gui` fails to find a circuit file.
*   Adding a `--name` override flag to `netloom init`.
*   Adding custom empty-canvas onboarding overlays in `netloom-gui`.

## Open Questions

None. All scoping decisions from brainstorming and review are resolved.

## Critical User Journeys (CUJs)

### CUJ 1: Starting a New Project from an Empty Directory

*   **Given:** A user creates an empty directory `my-module/` with no `.circuit.yaml` or sibling files.
*   **When:** The user runs `netloom init` followed by `netloom-gui`.
*   **Then:** `netloom init` creates `main.circuit.yaml` (`schema_version: 1`, `name: main`, `revision: 0`) and an empty `main.symbols.kicad_sym`, then exits `0`. Bare `netloom-gui` opens `main.circuit.yaml` in an empty canvas, binds its `AF_UNIX` IPC server and file watcher, and is ready for live MCP edits.

### CUJ 2: Running `netloom-gui` in an Empty Directory or with a Typo

*   **Given:** A directory does not contain `main.circuit.yaml` (or the user passes a mistyped path such as `netloom-gui typodir/board.circuit.yaml`).
*   **When:** The user runs `netloom-gui` (or `netloom-gui typodir/board.circuit.yaml`).
*   **Then:** `netloom-gui` exits non-zero (`ExitCode::FAILURE`) without launching a window, creates no `.lock` file or parent directory on disk, and prints the resolved missing path plus a `netloom init` (or `netloom --circuit typodir/board.circuit.yaml init`) hint to `stderr` (shell-quoting the argument if it contains spaces or shell metacharacters).

### CUJ 3: Running `netloom init` When `<circuit>.circuit.yaml` Already Exists

*   **Given:** `main.circuit.yaml` already exists on disk.
*   **When:** The user runs `netloom init` (with or without `--adopt`).
*   **Then:** `netloom init` exits non-zero, reports that `main.circuit.yaml` already exists, and performs zero filesystem writes (leaving `.circuit.yaml`, sibling files, and any absent `.lock` file untouched).

### CUJ 4: Running `netloom init` When Only Sibling Files Exist

*   **Given:** `main.circuit.yaml` is missing, while `main.symbols.kicad_sym` and/or `main.layout.yaml` already exist on disk.
*   **When:** The user runs `netloom init`, and then re-runs `netloom init --adopt`.
*   **Then:** The initial `netloom init` exits non-zero with zero filesystem writes, lists the existing sibling file(s), and hints `netloom init --adopt`. Re-running `netloom init --adopt` creates `main.circuit.yaml` (and `main.symbols.kicad_sym` only if absent) while preserving existing sibling files.

### CUJ 5: Initializing a Custom-Named Board in a New Subdirectory

*   **Given:** A project directory where `boards/` does not exist yet.
*   **When:** The user runs `netloom --circuit boards/vco.circuit.yaml init` (or stem `boards/vco`) and then `netloom-gui boards/vco.circuit.yaml`.
*   **Then:** `netloom init` creates `boards/`, writes `boards/vco.symbols.kicad_sym` and `boards/vco.circuit.yaml` with `name: vco`, and `netloom-gui boards/vco.circuit.yaml` opens the new board.

## Technical Plan (Architecture)

### Component Boundaries & Data Flow

Circuit lifecycle creation lives in `netloom-core` and `netloom-cli`, while `netloom-gui` remains strictly read-only on `.circuit.yaml` at startup:

```text
  netloom [--circuit PATH] init [--adopt]        netloom-gui [CIRCUIT] [--ipc-socket PATH]
                 |                                                   |
                 v                                                   v
      CircuitStore::try_new(raw)                         CircuitStore::try_new(raw)
      (lexical check + validate_path_segment             (default: DEFAULT_CIRCUIT_FILE)
       + reject existing dirs)                                       |
                 |                                                   v
                 v                                         LoadedCircuit::open(path)
  CircuitStore::create_circuit(adopt)                        1. CircuitStore::load_circuit()
    1. pre-flight check (0 disk writes on error)                - path.try_exists() FIRST
    2. acquire_exclusive_lock()                                 - false -> NotFound (0 disk writes)
       (auto-creates parent dirs + .lock)                       - true -> acquire_shared_lock() + read
    3. re-run pre-flight check inside lock                   2. load_symbol_library() + load_layout()
    4. write EMPTY_SYMBOL_LIB if symbols absent              3. launch GPUI window (IPC + FSEvents)
    5. atomic_write circuit_yaml LAST (commit marker)
                 |
                 v
       ResponseData::Init -> format_response()
```

### Shared Default Path & Validated Store Construction (`netloom-core`)

*   Export a single `DEFAULT_CIRCUIT_FILE = "main.circuit.yaml"` constant in [`crates/netloom-core/src/persistence.rs`](../../crates/netloom-core/src/persistence.rs) and reference it from both `netloom-cli` and `netloom-gui`.
*   Add a single fallible constructor `CircuitStore::try_new(raw) -> Result<Self, CoreError>` (using `CoreError::Validation(String)` so no new error type is added) that enforces path invariants before `CircuitPaths::from_path` runs:
    *   Inspect the raw `OsStr`/lexical string *before* `std::path::Path` normalization strips trailing separators or `/.`, rejecting empty paths, trailing path separators, and raw trailing `.` / `..` segments.
    *   Strip known circuit suffixes directly from the final filename segment (avoiding `strip_circuit_suffix`'s `parent.join("")` / `parent.join(".")` behavior on `boards/.circuit.yaml` and `boards/..circuit.yaml`) and delegate validation of the resulting stem segment to existing `netloom_core::path_safety::validate_path_segment`.
    *   Reject paths where either the raw path or the resolved `.circuit.yaml` path is an existing directory (`is_dir()`).

### Zero-Side-Effect Missing-File Read (`CircuitStore::load_circuit`)

*   Check `self.paths.circuit_yaml.try_exists()?` before calling `acquire_shared_lock()`.
*   When `try_exists()` returns `Ok(false)`, return `CoreError::Io(ErrorKind::NotFound)` immediately without calling `open_lock_file()`, guaranteeing zero filesystem writes (no parent directories and no `.circuit.yaml.lock` file).
*   `transact_circuit` and `transact_with_symbols` continue calling `load_circuit_unlocked()` inside `acquire_exclusive_lock()`, leaving headless CLI/MCP auto-initialization unchanged.

### Double-Checked Exclusive-Locked Creation (`CircuitStore::create_circuit`)

*   Add `CircuitStore::create_circuit(&self, adopt_siblings: bool) -> Result<CreatedCircuit, CreateCircuitError>` using a small private read-only pre-flight helper (`check_creation_preconditions`):
    1.  **Pre-lock check (zero disk writes on rejection):** Check `circuit_yaml.try_exists()?` (returning `CircuitAlreadyExists` if present) and scan `[symbols_kicad_sym, layout_yaml]` with `try_exists()?` (returning `ExistingSiblings` if non-empty and `!adopt_siblings`).
    2.  **Exclusive lock + re-check:** Acquire `acquire_exclusive_lock()` (auto-creating missing parent directories) and re-run `check_creation_preconditions` inside the lock to close the TOCTOU window against concurrent headless mutations.
    3.  **Commit-marker write order:** Reuse the `symbols_kicad_sym` existence boolean from step 2; write `EMPTY_SYMBOL_LIB` atomically only if absent, then write `Circuit::new(self.paths.circuit_name())` (`schema_version: 1`, `revision: 0`, stem-derived `name`) to `circuit_yaml` last. If writing `.circuit.yaml` fails after `.symbols.kicad_sym` is written, a retry is recoverable via `netloom init --adopt`.
*   `CreateCircuitError` contains only `CircuitAlreadyExists`, `ExistingSiblings`, and `Core(CoreError)` (no unreachable `InvalidPath` variant, since validation happens in `CircuitStore::try_new`).

### `netloom init` Subcommand & `Response` Envelope (`netloom-core` + `netloom-cli`)

*   Add `InitResult` and `ResponseData::Init(InitResult)` to [`crates/netloom-core/src/protocol.rs`](../../crates/netloom-core/src/protocol.rs), and add `Human`, `Agent`, and `Jsonl` rendering arms in [`crates/netloom-cli/src/format.rs`](../../crates/netloom-cli/src/format.rs).
*   Add `Command::Init(InitArgs)` (`--adopt`) to [`crates/netloom-cli/src/cli.rs`](../../crates/netloom-cli/src/cli.rs).
*   In [`crates/netloom-cli/src/main.rs`](../../crates/netloom-cli/src/main.rs), handle `Command::Init` alongside `Command::Parts` (bypassing `dispatch_dual_mode`, which routes live-GUI IPC vs. headless disk execution for circuit queries/mutations, since `init` only creates a new circuit on disk). Construct a `Response::ok(Headless, ResponseData::Init(...))` on success or `Response::err(Headless, ...)` on failure (`ErrorCode::Validation` for invalid path, `ErrorCode::Conflict` for `CircuitAlreadyExists` and `ExistingSiblings` with structured `details` listing the siblings and shell-quoted `--adopt` hint, `ErrorCode::Io` for I/O errors), and route through `format_response` so `--output-format` (`text`/`json`/`jsonl`) and `--output-preset` (`human`/`agent`) work identically to all other `netloom` subcommands.

### Read-Only `netloom-gui` Startup & Diagnostics (`netloom-gui`)

*   Remove `DEFAULT_FIXTURE_CIRCUIT` from [`crates/netloom-gui/src/main.rs`](../../crates/netloom-gui/src/main.rs), default `[CIRCUIT]` to `DEFAULT_CIRCUIT_FILE`, and add `version` to clap's `#[command(...)]`.
*   Extract a window-free startup helper (`load_circuit_for_cli`) that calls `CircuitStore::try_new` for validation, delegates to `LoadedCircuit::open`, and formats `stderr` diagnostics cleanly via `ExitCode::FAILURE`.
*   Because `CircuitStore::load_symbol_library` and `CircuitStore::load_layout` explicitly convert `ErrorKind::NotFound` into `Ok(SymbolLibrary::new())` and `Ok(None)`, a `CoreError::Io(e)` with `e.kind() == ErrorKind::NotFound` in `LoadedCircuit::open`'s `anyhow` chain uniquely identifies a missing `<circuit>.circuit.yaml`. Append the shell-quoted `netloom init` hint **only** in that case (never for YAML parse errors, permission errors, or corrupt sibling files).

## Alternatives Considered

### Alternative A: Keep the Hardcoded Benchmark Fixture Fallback (`DEFAULT_FIXTURE_CIRCUIT`)

*   **Pros:** Allows running bare `cargo run -p netloom-gui` from the Netloom source repository root to preview the `envelope_follower_u1` benchmark fixture without typing a path.
*   **Cons:** Fails in every installed `netloom-gui` binary outside the Netloom repository with a repo-relative path error, and disagrees with `netloom` CLI and `netloom mcp` (both default to `main.circuit.yaml`).
*   **Reason for Rejection:** Rejected by author: repo-only test fixtures should not leak into installed binary defaults.

### Alternative B: Scan the Directory for `*.circuit.yaml` and Show a Select-or-Create Picker UI in `netloom-gui`

*   **Pros:** Lets users discover existing custom-named boards or confirm creating a new board directly inside the GUI without returning to a terminal, while avoiding silent writes on launch.
*   **Cons:** Breaks `netloom-gui`'s single-circuit-for-the-life-of-the-GUI invariant; requires a two-mode root state (unbound picker before IPC and file-watcher binding, transitioning into the live canvas) plus directory-scan edge cases (recursive vs. non-recursive, large folders like `~`).
*   **Reason for Rejection:** Rejected by author: preserving the single-circuit-per-process invariant keeps startup, IPC, and file-watcher lifecycle simple.

### Alternative C: Put Circuit Creation on `netloom-gui --create` (Alone or Alongside `netloom init`)

*   **Pros:** Enables one-command tutorial onboarding (`netloom-gui --create`) that initializes and opens a live window in one step.
*   **Cons:** Pushes disk-mutating circuit creation into `netloom-gui`, which is otherwise strictly read-only on `.circuit.yaml` at startup; adding both `--create` and `netloom init` creates two user-facing ways to do the same operation.
*   **Reason for Rejection:** Rejected by author: keeping creation exclusively in `netloom init` preserves the boundary where `netloom` owns circuit lifecycle mutations and `netloom-gui` stays read-only at startup.

### Alternative D: Print Missing-File Errors to `stdout` and Show a GUI Popup Dialog

*   **Pros:** Makes missing-file errors visible if `netloom-gui` is launched outside a terminal (such as from Finder or Spotlight).
*   **Cons:** Printing errors to `stdout` breaks Unix CLI/piping conventions; spawning a GPUI window or macOS alert dialog just to report a missing file blocks terminal users, scripts, and automated tests waiting for a button click.
*   **Reason for Rejection:** Rejected by author: `stdout` logging was replaced with `stderr` and a non-zero exit code, and the GUI popup was dropped in favor of fail-fast terminal diagnostics.

### Alternative E: Silently Adopt or Unconditionally Reject Pre-Existing Sibling Files on `netloom init`

*   **Pros:** Silent adoption matches `CircuitStore::transact_circuit` and requires no extra flag; unconditional rejection guarantees an empty stem.
*   **Cons:** Silent adoption hides stale or leftover `.symbols.kicad_sym` / `.layout.yaml` files from an abandoned attempt; unconditional rejection blocks intentional recovery of a deleted `.circuit.yaml` alongside valid locked symbols.
*   **Reason for Rejection:** Rejected by author: failing by default while listing the existing sibling files and hinting `--adopt` gives both users and agents a clear decision point to delete or adopt those files.

### Alternative F: Require Parent Directories to Already Exist on `netloom init`

*   **Pros:** Catches misspelled directory names (e.g., `baords/vco.circuit.yaml`) instead of creating new folders on disk.
*   **Cons:** Forces a separate `mkdir -p` step when intentionally placing a board in a subdirectory, and diverges from `CircuitStore::atomic_write` and `transact_circuit`.
*   **Reason for Rejection:** Rejected by author: auto-creating missing parent directories matches existing `CircuitStore` write behavior.

### Alternative G: Add an Optional `--name <NAME>` Flag on `netloom init`

*   **Pros:** Lets users keep the default `main.circuit.yaml` filename while writing a custom `name:` value (e.g., `my_module`) into the YAML on creation.
*   **Cons:** Adds an extra CLI flag to document, validate, and test for a field that can already be set by choosing the board filename or edited afterward.
*   **Reason for Rejection:** Rejected by author: always deriving `name` from the filename stem keeps the CLI minimal and matches `CircuitStore::transact_circuit`.

### Alternative H: Keep `netloom init` Plain-Text-Only or Use an Ad-Hoc Flat JSON Shape

*   **Pros:** Avoids adding an `Init` variant to `netloom_core::protocol::ResponseData` and `crates/netloom-cli/src/format.rs`.
*   **Cons:** Breaks `--output-format json|jsonl` and `--output-preset` consistency across `netloom` subcommands, or creates a second incompatible JSON schema.
*   **Reason for Rejection:** Rejected by author: routing `netloom init` through the standard `Response` envelope and `format_response` guarantees uniform CLI formatting on both success and failure.

## Non-Functional Requirements

*   **Atomicity & Concurrency:** Exclusive advisory locking (`File::lock`) on `<circuit>.circuit.yaml.lock` prevents TOCTOU races between concurrent `netloom init` and headless `netloom` / `netloom mcp` commands. Writing `.symbols.kicad_sym` before `.circuit.yaml` guarantees that `.circuit.yaml` only appears after `.symbols.kicad_sym` exists.
*   **Filesystem Hygiene:** Both missing-file failures in `netloom-gui` and rejection paths (`CircuitAlreadyExists`, `ExistingSiblings`) in `netloom init` perform zero filesystem writes because pre-flight `try_exists()` checks run before acquiring locks. `Path::try_exists()` follows symlinks and treats broken symlinks as absent; `create_circuit` does not special-case broken symlinks.
*   **Backward Compatibility:** Removing `DEFAULT_FIXTURE_CIRCUIT` changes bare `cargo run -p netloom-gui` in the repo root (which now targets `./main.circuit.yaml` instead of `fixtures/envelope-follower-u1/...`). No automated tests depend on `DEFAULT_FIXTURE_CIRCUIT`.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

### Target Files to Create/Modify

#### 1. [`crates/netloom-core/src/persistence.rs`](../../crates/netloom-core/src/persistence.rs) (Modify)

*   **Type / Scope:** Core Persistence Library & Unit Tests
*   **Rationale & Proposed Changes:** Centralize default filename, lexical path validation, zero-side-effect missing-file reads, and double-checked exclusive-locked board initialization.
    *   Export `pub const DEFAULT_CIRCUIT_FILE: &str = "main.circuit.yaml";`.
    *   Add `pub fn try_new(path: impl AsRef<Path>) -> Result<Self, CoreError>` on `CircuitStore`:
        *   Reject empty paths, raw trailing `/` or `std::path::MAIN_SEPARATOR`, and raw trailing `.` / `..` segments before `Path::components()` normalization.
        *   Extract the final filename segment, strip any known circuit suffix (`.circuit.yaml.lock`, `.circuit.yaml`, `.symbols.kicad_sym`, `.layout.yaml`), and validate the resulting stem segment with `crate::path_safety::validate_path_segment`.
        *   Reject when `fs::metadata(raw)` or `fs::metadata(&paths.circuit_yaml)` reports `is_dir() == true`.
    *   Update `CircuitStore::load_circuit(&self)` to check `self.paths.circuit_yaml.try_exists()?` before calling `acquire_shared_lock()`; on `Ok(false)`, return `Err(CoreError::Io(io::Error::new(ErrorKind::NotFound, ...)))` without calling `open_lock_file()`.
    *   Add `pub struct CreatedCircuit { pub circuit: Circuit, pub adopted_siblings: Vec<PathBuf>, pub created_symbols: bool }` and `pub enum CreateCircuitError { CircuitAlreadyExists { path: PathBuf }, ExistingSiblings { circuit_yaml: PathBuf, siblings: Vec<PathBuf> }, Core(#[from] CoreError) }`.
    *   Add a private helper `check_creation_preconditions(&self, adopt_siblings: bool) -> Result<(bool, Vec<PathBuf>), CreateCircuitError>` returning `(symbols_exists, adopted_siblings)`.
    *   Add `pub fn create_circuit(&self, adopt_siblings: bool) -> Result<CreatedCircuit, CreateCircuitError>` calling `check_creation_preconditions` before `acquire_exclusive_lock()` (zero disk writes on rejection), re-running it inside the lock, writing `EMPTY_SYMBOL_LIB` only if `!symbols_exists`, and writing `Circuit::new(self.paths.circuit_name())` to `circuit_yaml` last.
    *   Add unit tests in `persistence::tests` covering `try_new` (empty, `.`, `..`, `foo/.`, `boards/`, `boards/.circuit.yaml`, `boards/..circuit.yaml`, existing dir on raw and on resolved `.circuit.yaml`), `create_circuit` (fresh create, nested parent dirs, `CircuitAlreadyExists` with zero `.lock` created, `ExistingSiblings` rejected with zero `.lock` created, `ExistingSiblings` preserved with `adopt_siblings = true`), and `load_circuit` `NotFound` with zero `.lock` / parent-dir creation.

#### 2. [`crates/netloom-core/src/protocol.rs`](../../crates/netloom-core/src/protocol.rs) (Modify)

*   **Type / Scope:** Protocol Response Envelope Types
*   **Rationale & Proposed Changes:** Provide the typed payload for `netloom init` so `netloom-cli` formats it through `format_response`.
    *   Add `pub struct InitResult { pub name: String, pub circuit_yaml: String, pub symbols_kicad_sym: String, pub created_symbols: bool, pub adopted_siblings: Vec<String> }` (`Serialize`, `Deserialize`, `JsonSchema`, `Debug`, `Clone`, `PartialEq`, `Eq`).
    *   Add `ResponseData::Init(InitResult)` variant to `ResponseData`.

#### 3. [`crates/netloom-cli/src/cli.rs`](../../crates/netloom-cli/src/cli.rs) (Modify)

*   **Type / Scope:** CLI Argument Definitions
*   **Rationale & Proposed Changes:** Expose `netloom init [--adopt]` and reference the shared default constant.
    *   Replace `default_value = "main.circuit.yaml"` on `Cli::circuit` with `default_value = netloom_core::persistence::DEFAULT_CIRCUIT_FILE`.
    *   Add `Command::Init(InitArgs)` and `pub struct InitArgs { #[arg(long)] pub adopt: bool }`.

#### 4. [`crates/netloom-cli/src/format.rs`](../../crates/netloom-cli/src/format.rs) (Modify)

*   **Type / Scope:** CLI Response Formatters & Unit Tests
*   **Rationale & Proposed Changes:** Render `ResponseData::Init` consistently across `Human`, `Agent`, `Json`, and `Jsonl` outputs.
    *   Add `ResponseData::Init(init)` arms in `format_response` (JSONL emitting `{"kind": "init", ...}` after the `meta` line, matching other variants) and `format_init_human` / `format_init_agent` text formatters.
    *   Add a unit test verifying `ResponseData::Init` across `Human`, `Agent`, `Json`, and `Jsonl`.

#### 5. [`crates/netloom-cli/src/main.rs`](../../crates/netloom-cli/src/main.rs) (Modify)

*   **Type / Scope:** CLI Command Execution
*   **Rationale & Proposed Changes:** Execute `netloom init` locally against `CircuitStore::try_new` + `create_circuit` and wrap the result into a `Response` for `format_response` (matching `Command::Parts`).
    *   Handle `Command::Init(init_args)` alongside `Command::Parts` (and add `Command::Init(_)` to the `unreachable!()` arm at line 129).
    *   Add a private 5-line POSIX single-quote helper for shell-quoting `--circuit <arg>` values containing characters outside `[A-Za-z0-9_./:-]`.
    *   Map `Ok(created)` to `Response::ok(ResponseMeta { revision: created.circuit.revision, dirty: false, mode: ExecutionMode::Headless }, ResponseData::Init(...))`.
    *   Map `Err` to `Response::err(ExecutionMode::Headless, code, message, details)`:
        *   `CoreError::Validation` -> `ErrorCode::Validation`.
        *   `CreateCircuitError::CircuitAlreadyExists` -> `ErrorCode::Conflict`.
        *   `CreateCircuitError::ExistingSiblings` -> `ErrorCode::Conflict` with message listing the sibling paths and hinting `netloom init --adopt` (or `netloom --circuit <quoted-arg> init --adopt`), plus structured `details` containing `{ siblings, hint }`.
        *   `CreateCircuitError::Core(e)` -> `e.code()`.

#### 6. [`crates/netloom-gui/src/main.rs`](../../crates/netloom-gui/src/main.rs) (Modify)

*   **Type / Scope:** GUI Binary Entrypoint & Unit Tests
*   **Rationale & Proposed Changes:** Remove the repo-relative fixture fallback, align default target with `netloom` CLI/MCP, and emit formatted `stderr` diagnostics with a `NotFound`-only `netloom init` hint.
    *   Delete `DEFAULT_FIXTURE_CIRCUIT`, default `cli.circuit` to `PathBuf::from(DEFAULT_CIRCUIT_FILE)`, add `version` to `#[command(...)]`, and document the `main.circuit.yaml` default in clap help text.
    *   Extract `load_circuit_for_cli(cli_circuit: Option<&Path>) -> Result<LoadedCircuit, String>` calling `CircuitStore::try_new` for validation, calling `LoadedCircuit::open`, and formatting errors with `{err:#}`.
    *   Inspect `err.chain().find_map(|e| e.downcast_ref::<CoreError>())` for `CoreError::Io(io) if io.kind() == ErrorKind::NotFound`; only in that case append `hint: run 'netloom init' to create it` (default) or `hint: run 'netloom --circuit <quoted-arg> init' to create it` (explicit path, using the same 5-line private shell-quote helper).
    *   Switch `fn main() -> ExitCode`, printing errors via `eprintln!("netloom-gui: {msg}")` and returning `ExitCode::FAILURE`.
    *   Add unit tests in `main.rs` (`--bin netloom-gui`) covering `load_circuit_for_cli` default/custom hints, shell quoting on spaces, and non-`NotFound` error suppression.

#### 7. `crates/netloom-cli/tests/init_cli.rs` (Create)

*   **Type / Scope:** CLI Integration Tests (`CARGO_BIN_EXE_netloom`)
*   **Rationale & Proposed Changes:** Verify end-to-end `netloom init` exit codes, `Response` envelopes, and disk invariants:
    *   Fresh `netloom init` creates `main.circuit.yaml` (`name: main`, `revision: 0`) and `main.symbols.kicad_sym`.
    *   Custom stem in a non-existent subdirectory (`--circuit boards/vco init`) auto-creates `boards/` and sets `name: vco`.
    *   `--output-format json`, `--output-format jsonl`, and `--output-preset human` / `agent` render valid envelopes.
    *   Collision on existing `.circuit.yaml` exits non-zero, preserves files byte-for-byte, and leaves no new `.lock` file.
    *   Pre-existing `.symbols.kicad_sym` / `.layout.yaml` (both default path and custom `--circuit` path, including a path with spaces) exits non-zero with `--adopt` hint and leaves no new `.lock` file.
    *   `netloom init --adopt` creates `.circuit.yaml` while preserving existing sibling contents.
    *   Invalid inputs (`.`, `..`, `foo/.`, `boards/.circuit.yaml`, existing directory) fail with `ErrorCode::Validation`.

#### 8. `crates/netloom-gui/tests/cli_startup.rs` (Create)

*   **Type / Scope:** GUI CLI Subprocess & Empty-Circuit Startup Tests (`CARGO_BIN_EXE_netloom-gui`)
*   **Rationale & Proposed Changes:** Verify `netloom-gui` fail-fast behavior without launching a window and verify an empty `netloom init` circuit loads without error:
    *   Bare `netloom-gui` in an empty temp dir exits non-zero, prints resolved `main.circuit.yaml` + `netloom init` hint to `stderr`, prints nothing to `stdout`, and leaves the directory empty (no `.lock` files).
    *   `netloom-gui typodir/board.circuit.yaml` exits non-zero with `netloom --circuit typodir/board.circuit.yaml init` hint and does not create `typodir/`.
    *   Malformed `.circuit.yaml` exits non-zero without the `netloom init` hint.
    *   `netloom-gui .` and `netloom-gui foo/.` exit non-zero without creating `.lock` files.
    *   Library test: `CircuitStore::create_circuit(false)` -> `LoadedCircuit::open` -> `DocumentSession` -> `SceneCache` -> `Camera::fit_world` / `MinimapTransform::new` asserts finite non-`NaN` bounds.

#### 9. [`TUTORIAL.md`](../../TUTORIAL.md) (Modify)

*   **Type / Scope:** User Documentation
*   **Rationale & Proposed Changes:** Replace manual 3-line YAML authoring with `netloom init` + bare `netloom-gui` and fix existing doc drift.
    *   Update Step 1 Option A to run `netloom init` (or `netloom --circuit my_module.circuit.yaml init`) instead of manually writing `schema_version` / `name` / `revision` YAML.
    *   Correct Step 1 Option B to state that `batch` (not `symbol_refresh`, which only writes `.symbols.kicad_sym`) initializes `main.circuit.yaml`.
    *   Update Step 2 to show bare `netloom-gui` as the default invocation and note that a newly initialized board opens as an empty canvas ready for live edits.
    *   Update Troubleshooting (`netloom-gui` missing-file entry) to recommend `netloom init`.
    *   Align Final Project Layout (`kicad/board.*` -> `kicad/main.*`) and Step 9 wording with `main.circuit.yaml`.

#### 10. [`crates/netloom-core/src/README.md`](../../crates/netloom-core/src/README.md) (Modify)

*   **Type / Scope:** Crate Contract Documentation
*   **Rationale & Proposed Changes:** Update `## Interface` (lines 12, 16) and `## Invariants` (line 28) to document `DEFAULT_CIRCUIT_FILE`, `CircuitStore::try_new`, `CreatedCircuit`, `CreateCircuitError`, `CircuitStore::create_circuit`, the pre-lock `try_exists` guard in `load_circuit`, and `InitResult` / `ResponseData::Init`.

#### 11. [`crates/netloom-cli/src/README.md`](../../crates/netloom-cli/src/README.md) (Modify)

*   **Type / Scope:** Crate Contract Documentation
*   **Rationale & Proposed Changes:** Document `Command::Init(InitArgs)` (`--adopt`), `DEFAULT_CIRCUIT_FILE` on `Cli::circuit`, and `ResponseData::Init` formatting in `format.rs`.

#### 12. [`crates/netloom-gui/src/README.md`](../../crates/netloom-gui/src/README.md) (Modify)

*   **Type / Scope:** Crate Contract Documentation
*   **Rationale & Proposed Changes:** Replace `[main.rs:DEFAULT_FIXTURE_CIRCUIT]` with `DEFAULT_CIRCUIT_FILE`, `version`, `ExitCode`, and `load_circuit_for_cli` fail-fast behavior.

### Verification Plan

*   **Compilation/Build:** `cargo build --workspace`
*   **Unit & Integration Tests:**
    *   `cargo test -p netloom-core`
    *   `cargo test -p netloom-cli` (including `init_cli`)
    *   `cargo test -p netloom-gui --bin netloom-gui --lib --test cli_startup`
*   **Static Analysis & Linting:** `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`
*   **Mutation Testing:** `cargo mutants --in-diff` on both `netloom-core` and `netloom-cli` changes (per [`docs/agents/testing-and-ipc.md`](../agents/testing-and-ipc.md)) to confirm zero surviving mutants in `try_new`, `load_circuit`, `create_circuit`, `Command::Init`, and `format_response`.

--------------------------------------------------------------------------------

<!-- Provenance: Indicates initial structural drafting via EGM. -->

*Drafted with EGM*
