# Project-Local Antigravity Plugin Installer (`netloom agents install`)

*   **Author**: Brett Morgan
*   **Status**: Proposed
*   **Date**: 2026-12-20

--------------------------------------------------------------------------------

## Overview

`netloom` ships a native CLI, GUI, and stdio MCP server (`netloom mcp`), plus an Antigravity (AGY) plugin bundle in `plugins/netloom/`. Installing the `netloom` binary via `cargo install --path crates/netloom-cli` puts `netloom` on `PATH`, but leaves the plugin bundle behind in the source repository.

This design adds a `netloom agents install [--dir <PATH>]` subcommand that installs and updates the 4-file Antigravity-native plugin bundle (`plugin.json`, `mcp_config.json`, `assets/logo.svg`, and `skills/netloom/SKILL.md`) into a hardware project's `.agents/plugins/netloom/` directory from assets embedded in the `netloom` binary. Per Antigravity's workspace plugin specification (and validated with `agy plugin validate --strict`, which reports `skills 1 · mcpServers 1 · ✔ Validation passed`), placing the bundle under `.agents/plugins/netloom/` scopes `netloom mcp` and the `netloom` skill to circuit workspaces rather than every workspace on the machine.

## The Problem

Today, onboarding a new circuit project with Antigravity has two gaps:

1. **Missing install path for the plugin bundle**: `TUTORIAL.md` lists *"The Netloom Antigravity Plugin installed and enabled"* as Prerequisite #1, but provides no command to install it. Users who installed `netloom` via `cargo install` must still locate a local checkout of the `netloom` repository and manually copy `plugins/netloom/` (or run the `agy` CLI command `agy plugin install ./plugins/netloom` against that checkout).
2. **Global installation exposes `netloom mcp` in unrelated workspaces**: Installing the plugin globally under `~/.gemini/config/plugins/netloom/` causes Antigravity to launch `netloom mcp` and inject its 13 circuit-capture tools in every software workspace on the machine, unless the user manually toggles the plugin off and on between projects.

Adding `netloom agents install` lets any user with `netloom` on `PATH` set up or upgrade a circuit project's Antigravity integration in one command, scoped to that project.

## Goals

*   Provide a single command (`netloom agents install [--dir <PATH>]`) that installs the Antigravity plugin bundle into `<dir>/.agents/plugins/netloom/` (defaulting `<dir>` to the current working directory).
*   Work standalone from the installed `netloom` binary with no dependency on a local clone of the `netloom` source repository.
*   Keep `plugins/netloom/` as the single source of truth for the 4 Antigravity-native bundle files (`plugin.json`, `mcp_config.json`, `assets/logo.svg`, and `skills/netloom/SKILL.md`), excluding repo-only `README.md` and Claude Code's `.mcp.json` (which `agy plugin validate --strict` flags as an unused file), with automated tests enforcing recursive set-equality, byte-for-byte parity, and `plugin.json` version alignment with `CARGO_PKG_VERSION`.
*   Make re-running `netloom agents install` after upgrading `netloom` idempotent and safe: validate managed paths before writing, update changed files atomically with readable Unix permissions (`0o644`), skip byte-identical files, and report per-file status (`created`, `updated`, `unchanged`).
*   Preserve multi-circuit workspace support by keeping `mcp_config.json` configured with `command: "netloom"` and `args: ["mcp"]`.
*   Support `netloom`'s global `--output-format` (`text`, `json`, `jsonl`) and `--output-preset` (`auto`, `human`, `agent`, where `auto` detects whether stdout is a TTY) without leaking Antigravity plugin types into `netloom-core`.
*   Document the command in `TUTORIAL.md`, `plugins/netloom/README.md`, and `crates/netloom-cli/src/README.md`.

## Non-Goals

*   Supporting other agent hosts or harnesses (Claude Code, Cursor, Codex, VS Code Copilot) in v1.
*   Installing the plugin globally into `~/.gemini/config/plugins/netloom/`.
*   Coupling plugin installation into `netloom init`.
*   Interactive confirmation prompts, 3-way merging of local edits inside `.agents/plugins/netloom/`, or automatic `.gitignore` modification.
*   Remote downloading of plugin assets or crates.io packaging automation.
*   Automatic removal of unknown or user-created files inside `.agents/plugins/netloom/`.

## Open Questions

*   **Live Antigravity UI Workspace Discovery Check**: `agy plugin validate --strict` against a 4-file `.agents/plugins/netloom/` directory passes (`skills 1 · mcpServers 1`). Confirm once in a live Antigravity desktop session that opening a workspace containing `.agents/plugins/netloom/` activates both `mcp_config.json` and `skills/netloom/SKILL.md` with no global `~/.gemini/config/plugins/netloom/` entry.

## Critical User Journeys (CUJs)

### CUJ 1: First-Time Project Setup

*   **Given**: A user has `netloom` installed on `PATH` and has created a new hardware project directory (with no clone of the `netloom` repository required).
*   **When**: The user runs `netloom agents install` from the project root (or `netloom agents install --dir path/to/project`).
*   **Then**: `netloom` creates `<dir>/.agents/plugins/netloom/` containing `plugin.json`, `mcp_config.json`, `assets/logo.svg`, and `skills/netloom/SKILL.md`, prints the resolved install directory and `created` status for all 4 files, warns (non-fatally) if `netloom` is not on `PATH`, and notes to reload the workspace if it is already open in Antigravity.

### CUJ 2: Re-Running After Upgrading `netloom`

*   **Given**: A hardware project already contains `.agents/plugins/netloom/` from an earlier version of `netloom` (tracked in `git`), and the user has upgraded the `netloom` binary.
*   **When**: The user runs `netloom agents install` again in the project root.
*   **Then**: `netloom` atomically replaces only files whose contents differ from the embedded bundle, leaves byte-identical files untouched, and prints per-file `updated` vs. `unchanged` statuses so the user can review changes with `git diff` or revert with `git checkout` / `git restore`.

### CUJ 3: Idempotent Re-Run With No Changes

*   **Given**: A hardware project already contains an up-to-date `.agents/plugins/netloom/` matching the installed `netloom` binary.
*   **When**: The user or a script runs `netloom agents install --output-format json`.
*   **Then**: `netloom` writes zero files on disk, exits `0`, and emits structured JSON reporting every file as `unchanged` along with the resolved destination path.

## Technical Plan (Architecture)

### Crate Boundary & High-Level Flow

`netloom agents install` lives entirely inside `crates/netloom-cli` so `netloom-core` remains focused on circuit modeling, Electrical Rules Check (ERC), persistence, and the dual-mode protocol (live `netloom-gui` IPC over `AF_UNIX` with headless disk fallback).

```text
  netloom agents install [--dir <PATH>] [--output-preset ...] [--output-format ...]
        │
        ▼
  CLI Entrypoint (netloom-cli)
        │  bypasses dual-mode circuit dispatcher and netloom-core
        ▼
  Plugin Installer Module (netloom-cli)
        │
        ├── 1. Validate target project directory and resolve `<project>/.agents/plugins/netloom/`
        ├── 2. Pre-flight check managed root, subdirectories, and all 4 destination paths
        ├── 3. Write missing/changed/symlinked embedded assets atomically (skip identical files)
        ├── 4. Run non-fatal `PATH` check for executable `netloom`
        └── 5. Render result (`text` / `json` / `jsonl`) to stdout; propagate errors to stderr
```

### CLI Surface

Add a top-level `agents` command with an `install` subcommand matching the existing `<noun> <verb>` CLI pattern (`symbol refresh`, `parts search`, `review-pin add`, `viewport focus`):

*   `netloom agents install [--dir <PATH>]`
    *   `--dir <PATH>` (default `.`): Target project root directory. The bundle is written under `<dir>/.agents/plugins/netloom/`.
    *   Global flags `--output-preset` (`auto` | `human` | `agent`, where `auto` selects `human` on a TTY and `agent` otherwise) and `--output-format` (`text` | `json` | `jsonl`) are honored.
    *   Circuit-scoped global flags (`--circuit`, `--headless`, `--ipc-socket`) are ignored by `agents install`, matching `netloom parts`.

### Single Source of Truth & Compile-Time Embedding

The 4 Antigravity-native files in `plugins/netloom/` (`plugin.json`, `mcp_config.json`, `assets/logo.svg`, and `skills/netloom/SKILL.md`) are embedded directly into `netloom-cli` at compile time. `plugins/netloom/README.md` (repo documentation) and `plugins/netloom/.mcp.json` (kept in the source repo for `docs/spec.md` §5.3 / Claude Code parity, but rejected by `agy plugin validate --strict` as an unused filename) are intentionally excluded from the installed Antigravity bundle. An automated test enforces recursive set-equality between `plugins/netloom/` (minus that explicit allowlist) and the installed output so new bundle files cannot be silently omitted.

### Installation Invariants & Error Semantics

Installation proceeds as follows:

1. Validate that `<dir>` exists and is a directory (returning an error naming the invalid path if not) and resolve it to an absolute path for display.
2. Pre-flight check `.agents/plugins/netloom`, its managed subdirectories (`assets`, `skills`, `skills/netloom`), and all 4 destination paths before writing any file:
   * Reject any symlink or non-directory at `.agents/plugins/netloom` or its managed subdirectories (leaving `.agents/` and `.agents/plugins/` untouched so dotfile-managed setups continue to work).
   * Reject any directory or special file type (FIFO, socket, device) at a destination file path.
3. Write each asset:
   * If the destination is a regular file with byte-identical contents, skip the write and report `unchanged`.
   * If the destination is missing, write atomically with Unix mode `0o644` and report `created`.
   * If the destination is a regular file with different bytes or a symlink, replace the entry atomically with Unix mode `0o644` without following the symlink and report `updated`.

Deterministic path conflicts fail during pre-flight before any writes occur. Residual mid-write I/O errors (such as `ENOSPC` or permission errors) fail fast, propagate to `stderr` with a non-zero exit code, and are resolved by fixing the cause and re-running the idempotent command.

### `PATH` Sanity Check & Output Contract

Because `mcp_config.json` invokes `"command": "netloom"`, the installer checks whether an executable regular file named `netloom` (or `netloom.exe` on Windows) is resolvable on `PATH` (following symlinks such as Homebrew/Nix shims). If absent, it records a non-fatal warning rather than failing the install.

Output stays minimal and local to `netloom-cli`:
*   **Success (`stdout`, exit `0`)**:
    *   `text`: Concise readable summary showing the resolved install directory, per-file statuses (`created` / `updated` / `unchanged`), any `PATH` warnings, and a note to reload the workspace if already open in Antigravity.
    *   `json`: Single `AgentsInstallResult` JSON object (pretty-printed for `human`, compact for `agent`).
    *   `jsonl`: The same compact `AgentsInstallResult` JSON object on a single line.
*   **Failure (`stderr`, exit `1`)**: Standard `netloom: <error>` diagnostic via error propagation to `main()`.

## Non-Functional Requirements

*   **Security & Safety**:
    *   No `unsafe` code (`unsafe_code = "forbid"` workspace lint).
    *   No symlink following within `.agents/plugins/netloom/`: managed subdirectory checks plus atomic temp-file replacement prevent writing through symlinks inside the plugin directory to external targets.
    *   Installed files use Unix mode `0o644` rather than `tempfile`'s default `0o600`.
    *   No shell execution or network access during `netloom agents install`.
    *   Installed `mcp_config.json` passes the static security audit in `crates/netloom-cli/tests/plugin_bundle.rs` (zero hardcoded secrets, zero shell injection patterns, zero mutable package runners).
*   **Performance & Storage**:
    *   All 4 embedded assets total under 15 KiB.
    *   Target execution time is under 10 ms on local storage; idempotent re-runs perform zero disk writes.
*   **Rollout, Upgrade & Rollback**:
    *   Upgrading `.agents/plugins/netloom/` after a `netloom` upgrade is a single re-run of `netloom agents install`.
    *   Rollback relies on `git checkout` / `git restore` for tracked project files.
    *   Future file removals or renames inside `plugins/netloom/` will not delete unrecognized files in `.agents/plugins/netloom/` automatically, avoiding accidental loss of user-added files.

## Alternatives Considered

### Alternative A: Global Antigravity Plugin Installation (`~/.gemini/config/plugins/netloom/`)

*   **Pros**: Installed once per machine; upgrades happen in a single directory without touching individual circuit repositories.
*   **Cons**: Antigravity launches `netloom mcp` and injects its 13 circuit-capture tools in every workspace on the machine—including unrelated software repos—unless the user manually toggles the plugin off and on.
*   **Reason for Rejection**: Global installation loads `netloom mcp` in unrelated non-hardware workspaces.

### Alternative B: Coupling Plugin Installation Into `netloom init`

*   **Pros**: New-project setup becomes a single command when starting from scratch.
*   **Cons**: `netloom init` is circuit-scoped, refuses to overwrite existing files, and runs in headless/CI environments where Antigravity is not used; updating `.agents/plugins/netloom/` in an existing repo would require re-running a circuit-initialization command.
*   **Reason for Rejection**: `netloom init` and Antigravity plugin installation have different lifecycles and overwrite rules.

### Alternative C: Manual Copy or `agy plugin install ./plugins/netloom` From a Repo Clone

*   **Pros**: Zero new CLI code in `netloom-cli`.
*   **Cons**: Breaks once users install `netloom` via `cargo install` without keeping a local checkout at a fixed path; leaves upgrades manual and undocumented in `TUTORIAL.md`.
*   **Reason for Rejection**: Leaves `netloom` unable to set up a project standalone after installation.

### Alternative D: Refuse to Overwrite Without `--force`

*   **Pros**: Prevents overwriting local edits inside `.agents/plugins/netloom/` unless the user explicitly opts in.
*   **Cons**: Adds friction to the primary repeat workflow (refreshing `.agents/plugins/netloom/` after upgrading `netloom`).
*   **Reason for Rejection**: Updating in place on re-run keeps upgrades single-step and relies on `git` for rollback if local edits need recovery.

### Alternative E: Bake `--circuit <PATH>` Into Generated `mcp_config.json`

*   **Pros**: Automatically defaults `netloom mcp` to a non-default circuit filename if the user specifies `--circuit`.
*   **Cons**: Unnecessary because every circuit-scoped MCP tool in `crates/netloom-cli/src/mcp.rs` already accepts an optional `circuit` parameter; breaks byte-for-byte parity with `plugins/netloom/mcp_config.json` and misleads users into thinking a project can only have one circuit.
*   **Reason for Rejection**: `netloom mcp` already supports multiple circuits per project via per-tool `circuit` overrides.

### Alternative F: Bare `netloom agents [--dir <PATH>]` Without `install` Subcommand

*   **Pros**: One fewer word to type.
*   **Cons**: Breaks the `<noun> <verb>` convention used across `crates/netloom-cli/src/cli.rs` (`symbol refresh`, `parts search`, `review-pin add`, `viewport focus`), and makes adding `status` or `uninstall` later a breaking CLI change.
*   **Reason for Rejection**: `netloom agents install` matches existing CLI grammar and preserves room for future subcommands.

### Alternative G: Emit `.mcp.json` Alongside `mcp_config.json` (5 Files)

*   **Pros**: Matches `plugins/netloom/` minus `README.md`.
*   **Cons**: Fails `agy plugin validate --strict` with warning `⚠ .mcp.json: never loaded: this is Claude Code's file name. Move the servers to mcp_config.json`.
*   **Reason for Rejection**: Emitting only the 4 Antigravity-native files makes every installed `.agents/plugins/netloom/` pass `agy plugin validate --strict` with zero warnings.

### Alternative H: Add `ResponseData::AgentsInstall` to `netloom-core::protocol`

*   **Pros**: Reuses `format::format_response` directly with the standard `Response` envelope.
*   **Cons**: Couples `netloom-core`'s domain protocol and `schemars` types to CLI harness scaffolding and requires dummy `ResponseMeta` fields (`revision: 0`, `dirty: false`, `mode: Headless`).
*   **Reason for Rejection**: Keeping `AgentsInstallResult` local to `netloom-cli` keeps agent-harness scaffolding out of `netloom-core`.

## Future Improvements

*   **`netloom agents status` / `--check`**: Read-only drift check comparing `.agents/plugins/netloom/` against the installed `netloom` binary for CI or quick diagnostics.
*   **`netloom agents uninstall`**: Remove `.agents/plugins/netloom/` (or only the tracked Netloom files).
*   **Multi-harness targets**: Optional support for other hosts (e.g., Claude Code, Cursor, Codex) once demand warrants maintaining additional schemas.
*   **crates.io packaging**: Stage `plugins/netloom/` inside `crates/netloom-cli/` via a release script if `publish = false` in `crates/netloom-cli/Cargo.toml` is ever lifted.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

### Target Files to Create/Modify

#### 1. `crates/netloom-cli/src/agents.rs` (Create)

*   **Type / Scope**: Rust CLI module (unit-tested).
*   **Proposed Changes**:
    *   Define `pub const PLUGIN_REL_DIR: &str = ".agents/plugins/netloom";` and `pub struct EmbeddedAsset { pub rel_path: &'static str, pub bytes: &'static [u8] }`.
    *   Populate `pub const EMBEDDED_ASSETS: &[EmbeddedAsset]` using `include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../plugins/netloom/", ...))` for all 4 Antigravity-native files:
        *   `plugin.json`
        *   `mcp_config.json`
        *   `assets/logo.svg`
        *   `skills/netloom/SKILL.md`
    *   Define `Serialize` output types (`#[derive(Debug, Clone, PartialEq, Eq, Serialize)]`):
        *   `FileStatus` (`#[serde(rename_all = "snake_case")]`: `Created`, `Updated`, `Unchanged`)
        *   `InstalledFile { path: String, status: FileStatus }` where `path` is the forward-slash bundle-relative path (`asset.rel_path.to_owned()`, e.g., `"skills/netloom/SKILL.md"`).
        *   `AgentsInstallResult { plugin_name: &'static str, plugin_version: &'static str, install_dir: String, files: Vec<InstalledFile>, warnings: Vec<String> }`.
    *   Define an internal helper `write_file_atomic(dest: &Path, bytes: &[u8]) -> Result<()>` using `tempfile::NamedTempFile::new_in(parent)` + `write_all(bytes)` + `flush()` + `as_file().sync_all()` + setting mode `0o644` on `#[cfg(unix)]` (`PermissionsExt::from_mode(0o644)`) + `persist(dest)` (using the existing `tempfile` workspace dependency).
    *   Implement `pub fn install_agy_plugin(project_dir: &Path) -> Result<AgentsInstallResult>`:
        *   Validate `project_dir` exists and is a directory (`fs::metadata(project_dir)`), returning an error naming the path if not.
        *   Resolve `resolved_project_dir = fs::canonicalize(project_dir).or_else(|_| std::env::current_dir().map(|cwd| cwd.join(project_dir)))?` and compute `install_dir = resolved_project_dir.join(PLUGIN_REL_DIR)`.
        *   Pre-flight validate `.agents/plugins/netloom` and its managed subdirectories (`assets`, `skills`, `skills/netloom`) via `fs::symlink_metadata`: if an entry exists and is a symlink or non-directory, return an `anyhow::Error` before writing any files.
        *   Pre-flight validate all 4 destination paths via `fs::symlink_metadata`: on `NotFound`, regular file, or symlink, proceed; on directory, any other special file type (`!is_file() && !is_symlink()`), or non-`NotFound` I/O error, return an `anyhow::Error` with path context before writing any files.
        *   Iterate over `EMBEDDED_ASSETS`; for each `dest = install_dir.join(asset.rel_path)`:
            *   If `NotFound`: `fs::create_dir_all(parent)`, call `write_file_atomic(&dest, asset.bytes)`, record `FileStatus::Created`.
            *   If regular file: read bytes; if identical to `asset.bytes`, skip write and record `FileStatus::Unchanged`; otherwise call `write_file_atomic(&dest, asset.bytes)` and record `FileStatus::Updated`.
            *   If symlink: call `write_file_atomic(&dest, asset.bytes)` (replaces the symlink entry without following it) and record `FileStatus::Updated`.
        *   Check `is_netloom_on_path(std::env::var_os("PATH").as_deref())`, which checks `fs::metadata(&candidate).is_ok_and(|m| m.is_file() && is_executable(&m))` (Unix `mode() & 0o111 != 0`, binary `"netloom"` on non-Windows / `"netloom.exe"` on Windows). If absent, push a non-fatal warning string onto `warnings`.
    *   Implement `pub fn format_install_result(result: &AgentsInstallResult, preset: ResolvedPreset, format: OutputFormat) -> Result<String>`:
        *   `OutputFormat::Json`: `serde_json::to_string_pretty(result)` for `ResolvedPreset::Human`; `serde_json::to_string(result)` for `ResolvedPreset::Agent`.
        *   `OutputFormat::Jsonl`: `serde_json::to_string(result)` (single compact JSON line).
        *   `OutputFormat::Text`: Concise readable summary showing `install_dir`, per-file `<status> <path>` lines, any `warning:` lines, and a reload hint for open Antigravity workspaces.
    *   Include unit tests for `is_netloom_on_path` (executable found, directory named `netloom` ignored, missing `PATH`, plus `#[cfg(unix)]` non-executable file ignored), `format_install_result` across `Text`, `Json` (`Human`/`Agent`), and `Jsonl`, and pre-flight rejection of directory conflicts and managed-root symlinks.
    *   Satisfy workspace lints (`unsafe_code = "forbid"`, `missing_docs = "warn"`, `clippy::pedantic = "warn"`).

#### 2. `crates/netloom-cli/src/cli.rs` (Modify)

*   **Type / Scope**: Rust CLI argument definitions (`clap`).
*   **Proposed Changes**:
    *   Add `Agents(AgentsArgs)` variant to `pub enum Command` with doc comment explaining project-local Antigravity plugin installation.
    *   Add `pub struct AgentsArgs { #[command(subcommand)] pub command: AgentsSubcommand }`.
    *   Add `pub enum AgentsSubcommand { Install(AgentsInstallArgs) }`.
    *   Add `pub struct AgentsInstallArgs { #[arg(long, value_name = "PATH", default_value = ".")] pub dir: PathBuf }`.

#### 3. `crates/netloom-cli/src/main.rs` (Modify)

*   **Type / Scope**: Rust CLI entrypoint.
*   **Proposed Changes**:
    *   Register `mod agents;`.
    *   Import `AgentsSubcommand` from `crate::cli`.
    *   Add an early-returning arm `Command::Agents(agents_args)` inside `match args.command` (reusing the already-computed `preset` and `output_format` before `dispatch_dual_mode`):
        *   On `AgentsSubcommand::Install(install_args)`: call `agents::install_agy_plugin(&install_args.dir)?`, render via `agents::format_install_result(&result, preset, output_format)?`, emit via `write_stdout_line`, and return `Ok(true)`. Errors propagate via `?` to `main()` (`stderr` + `ExitCode::FAILURE`).
    *   Add `Command::Agents(_)` to the inner `unreachable!()` arm.

#### 4. `crates/netloom-cli/tests/plugin_bundle.rs` (Modify)

*   **Type / Scope**: Rust integration test suite (note: file is gated with `#![cfg(unix)]`).
*   **Proposed Changes**:
    *   Add a version-alignment assertion in `plugin_manifest_and_mcp_configs_are_valid_and_pass_security_audit` checking `plugin.json["version"] == env!("CARGO_PKG_VERSION")`.
    *   Add integration test `agents_install_writes_identical_bundle_and_is_idempotent`:
        *   Spawn `CARGO_BIN_EXE_netloom` with `agents install --dir <tempdir> --output-format json` (isolating `PATH` if asserting on `warnings`).
        *   Assert exit `0`, recursively enumerate `plugins/netloom/` excluding `["README.md", ".mcp.json"]`, and assert exact set equality against `<tempdir>/.agents/plugins/netloom/`.
        *   Assert every installed file is byte-for-byte identical to `plugins/netloom/<rel_path>`, has Unix mode `0o644`, and reports `"created"` with bundle-relative `path`.
        *   Run `assert_mcp_config_passes_security_audit` on installed `mcp_config.json`.
        *   Re-run `agents install --dir <tempdir> --output-format json`; assert all 4 statuses are `"unchanged"`.
        *   Modify `skills/netloom/SKILL.md` in `<tempdir>/.agents/plugins/netloom/`; re-run and assert `skills/netloom/SKILL.md` is `"updated"` (and matches `plugins/netloom/skills/netloom/SKILL.md`) while the other 3 are `"unchanged"`.
    *   Add integration test `agents_install_replaces_symlink_without_following_target`:
        *   Place a symlink at `<tempdir>/.agents/plugins/netloom/plugin.json` pointing to a sentinel file outside `.agents/`.
        *   Run `netloom agents install --dir <tempdir> --output-format json`; assert the sentinel file is untouched, the installed `plugin.json` is now a regular file matching `plugins/netloom/plugin.json`, and its status is `"updated"`.
        *   Also verify that symlinking `<tempdir>/.agents/plugins/netloom` itself causes a non-zero exit with zero writes to the symlink target.
    *   Add integration test `agents_install_errors_and_output_formats`:
        *   Verify non-zero exit and non-empty `stderr` diagnostic when `--dir` does not exist or is a file.
        *   Verify `--output-format jsonl` emits a single parseable JSON line containing `"install_dir"` and `"files"`, and `--output-format text` prints the resolved destination path and reload hint.

#### 5. `TUTORIAL.md` (Modify)

*   **Type / Scope**: User documentation.
*   **Proposed Changes**:
    *   Update Prerequisite #1 and Step 1 to instruct users to run `netloom agents install` inside their new project directory (creating `.agents/plugins/netloom/`) and note that re-running it updates the plugin after upgrading `netloom`.
    *   Update `## Final Project Layout` to include `.agents/plugins/netloom/`.

#### 6. `plugins/netloom/README.md` (Modify)

*   **Type / Scope**: Plugin bundle documentation.
*   **Proposed Changes**:
    *   Add an `Installation` section documenting `netloom agents install` for project-local setup (`.agents/plugins/netloom/`).

#### 7. `crates/netloom-cli/src/README.md` (Modify)

*   **Type / Scope**: Crate directory contract index.
*   **Proposed Changes**:
    *   Add `agents.rs` to the module inventory and document `[cli.rs:Command::Agents]` (`AgentsArgs`, `AgentsSubcommand::Install`, `AgentsInstallArgs`) under `## Interface`, `agents.rs` invariants under `## Invariants`, and compile-time embedding, atomic file writes, and `PATH` reads under `## Side Effects`.

### Verification Plan

*   **Compilation/Build**: `cargo build --workspace --locked`.
*   **Unit & Integration Tests**: `cargo test -p netloom-cli --locked` (including `agents` unit tests and all `plugin_bundle` integration tests) and `cargo test --workspace --locked`.
*   **Static Analysis & Linting**: `cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo fmt --all -- --check`.
*   **Plugin Manifest Validation (local sign-off; skip in CI if `agy` is not installed)**: Run `netloom agents install --dir <tempdir>` followed by `agy plugin validate --strict <tempdir>/.agents/plugins/netloom`.
*   **Manual E2E Check**: Open a temporary project directory containing `.agents/plugins/netloom/` in Antigravity and confirm the `netloom` MCP server tools and `netloom` skill are discovered and active without any global `~/.gemini/config/plugins/netloom/` entry.

--------------------------------------------------------------------------------

<!-- Provenance: Indicates initial structural drafting via EGM. -->

*Drafted with EGM*
