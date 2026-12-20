# MCP Circuit Initialization (`init`), `symbol_refresh` Auto-Init, and Stale-Server Detection (Issue #90)

*   **Author:** Brett Morgan (@domesticmouse)
*   **Status:** Approved
*   **Date:** 2026-12-20

--------------------------------------------------------------------------------

## Overview

`netloom mcp` lets AI agents inspect, edit, validate, and export Netloom Circuits over stdio without shelling out to the CLI. Most commands are **dual-mode**: they route over `AF_UNIX` IPC to a running `netloom-gui` window when one is open for the target Circuit, and fall back to **headless** execution directly against disk files under an exclusive `.lock` file when no GUI is running.

Today, two gaps break the pure-MCP workflow when starting a new Circuit or iterating after rebuilding the `netloom` binary:

1. Agents cannot initialize a new Circuit through MCP, and calling `symbol_refresh` in headless mode before `<circuit>.circuit.yaml` exists writes an orphan `.symbols.kicad_sym` lockfile that blocks subsequent initialization.
2. Long-lived `netloom mcp` processes do not expose their git commit or check whether the installed `netloom` binary on disk has changed, so agents keep calling an outdated server process without realizing a restart is required.

This design closes both gaps across three incremental phases:

*   **Phase 1:** Adds a zero-dependency `crates/netloom-build-info` leaf crate exposing `<version> (<short_sha>)` to `netloom --version`, `netloom-gui --version` (an intentional CLI/GUI parity addition beyond `#90`), and MCP `serverInfo.version` without invalidating `netloom-core` on commits, and makes headless `symbol_refresh` persist `.circuit.yaml` alongside `.symbols.kicad_sym` when the Circuit file is missing.
*   **Phase 2:** Wires the shared version string into CLI, GUI, and MCP `serverInfo.version`, adds an MCP `init` tool (`circuit` and `adopt: bool`), validates headless paths uniformly with `CircuitStore::try_new`, and updates tests, `SKILL.md`, `TUTORIAL.md`, and repository READMEs.
*   **Phase 3:** Adds active on-disk binary drift detection in `netloom mcp` that emits a one-line refresh or restart warning in `content[1]` on every tool response while stale (gated on [domesticmouse/netloom#99](https://github.com/domesticmouse/netloom/issues/99), decoupled from Phases 1–2).

## The Problem

Both failure modes were observed in an envelope-follower capture trace (`testing_loom`, documented in [domesticmouse/netloom#90](https://github.com/domesticmouse/netloom/issues/90)):

1. **No MCP `init` tool and the `symbol_refresh` ordering trap:**
    *   `netloom mcp` exposes 13 tools, none of which initializes a new Circuit.
    *   When an agent called `symbol_refresh` on a path where `<circuit>.circuit.yaml` did not exist yet, headless dispatch wrote `<circuit>.symbols.kicad_sym` without writing `<circuit>.circuit.yaml`.
    *   A follow-up `describe` failed with `No such file or directory`, and dropping to a shell to run `netloom --circuit ... init` failed with `Conflict: sibling file(s) already exist ... run init --adopt`, requiring four turns before the Circuit was usable.
2. **Undetected stale `netloom mcp` process:**
    *   MCP hosts such as Antigravity keep one `netloom mcp` stdio process alive across multiple conversations.
    *   After rebuilding and reinstalling `~/.cargo/bin/netloom` with newly implemented `.kicad_sch` schematic export support, the already-running `netloom mcp` process still returned `"KiCad 10 export for .kicad_sch is not yet implemented"`.
    *   Because `ServerInfo` reports only `CARGO_PKG_VERSION` (`0.1.0`) and tool responses never check whether the executable on disk changed, the agent had no signal that the server process was stale and aborted export.

## Goals

*   Enable an agent to initialize a new Circuit and lock symbols purely through MCP tools, without shelling out to `netloom init` or `netloom init --adopt`.
*   Eliminate the `init` / `symbol_refresh` ordering conflict on a new Circuit path (where neither `.circuit.yaml` nor `.symbols.kicad_sym` exists initially), regardless of whether a caller runs `init` before `symbol_refresh` or `symbol_refresh` before `init`.
*   Surface MCP-native remediation guidance (`adopt: true`) when MCP `init` encounters pre-existing sibling files, rather than instructing the caller to run a shell command.
*   Make the running build identity (`<version> (<short_sha>)`, falling back to `<version>` outside git) inspectable in `netloom --version`, `netloom-gui --version` (intentional CLI/GUI parity addition), and MCP `serverInfo.version`, without triggering `netloom-core` recompilation on git commits.
*   Detect when the `netloom` binary on disk has been replaced or removed since `netloom mcp` started, and notify the agent and user on every MCP tool response while stale (with zero extra output while fresh).
*   Keep `netloom_core::protocol::ResponseMeta` and every MCP tool's `output_schema` / `structuredContent` contract unchanged.
*   Update the `netloom` skill (`plugins/netloom/skills/netloom/SKILL.md`) and MCP server instructions to document the pure-MCP bootstrap flow and how to respond to stale-server warnings.

## Non-Goals

*   Adding a custom `name` override parameter to MCP `init`, CLI `netloom init`, or `CircuitStore::create_circuit` (Circuit names continue to be derived from the filename stem).
*   Modifying `netloom_core::protocol::ResponseMeta`, changing CLI/IPC JSON response envelopes, or adding custom `_meta` fields to `CallToolResult`.
*   Automatically restarting, exec'ing, or hot-reloading the `netloom mcp` process from inside the server (stdio child-process lifecycles are owned by the MCP host).
*   Opening or switching an already-running `netloom-gui` window when MCP `init` creates files on disk.
*   Tracking dirty working-tree status (`-dirty`) in `build.rs` on every incremental compile.

## Open Questions

*   **Antigravity `content[1]` forwarding ([domesticmouse/netloom#99](https://github.com/domesticmouse/netloom/issues/99)):** Phase 3 places the stale-binary plain-text warning in a second `ContentBlock::text` (`content[1]`) so `content[0]` contains only the formatted tool output (such as `query` TSV rows). Backlog issue `#99` gates Phase 3 (not Phases 1–2) to verify live that Antigravity forwards `content[1]` to the agent and user. If `#99` shows Antigravity drops or hides `content[1]`, Phase 3 uses the pre-specified `content[0]` fallback (appending `"\n\n<warning>"` after trimming any trailing newline on non-empty `content[0]`).

## Critical User Journeys (CUJs)

### CUJ 1: Pure-MCP Bootstrap of a New Circuit

*   **Given:** A workspace directory `/work/demo` with no existing `envelope-follower.circuit.yaml` or sibling files, and a fresh `netloom mcp` server.
*   **When:** An agent calls MCP `init` with `{ "circuit": "/work/demo/envelope-follower" }`, then calls `symbol_refresh` to lock required symbols, then calls `describe`.
*   **Then:** `init` creates `/work/demo/envelope-follower.circuit.yaml` and `/work/demo/envelope-follower.symbols.kicad_sym` on disk and returns `ok: true` with the created paths; `symbol_refresh` locks the symbols; `describe` succeeds on revision `0` without any shell commands.

### CUJ 2: Calling `symbol_refresh` Before `init` on a New Path

*   **Given:** A workspace directory `/work/demo` where `envelope-follower.circuit.yaml` and `envelope-follower.symbols.kicad_sym` do not exist yet.
*   **When:** An agent calls `symbol_refresh` on `"/work/demo/envelope-follower"` with valid symbol sources, then calls `describe`.
*   **Then:** `symbol_refresh` succeeds and persists `envelope-follower.symbols.kicad_sym` and `envelope-follower.circuit.yaml` in sequence under the exclusive lock; `describe` succeeds instead of failing with `NotFound`, and no orphan lockfile trap occurs. If `symbol_refresh` fails validation, neither `.circuit.yaml` nor `.symbols.kicad_sym` is created.

### CUJ 3: Adopting Pre-Existing Sibling Files via MCP `init`

*   **Given:** A workspace directory `/work/demo` containing an existing `envelope-follower.symbols.kicad_sym` or `envelope-follower.layout.yaml` without `envelope-follower.circuit.yaml`.
*   **When:** An agent calls MCP `init` with `{ "circuit": "/work/demo/envelope-follower" }` (`adopt` omitted or `false`), receives a `CONFLICT` error, and retries with `{ "circuit": "/work/demo/envelope-follower", "adopt": true }`.
*   **Then:** The first call returns `CONFLICT` with an MCP-native hint telling the caller to re-run `init` with `adopt: true` (not a shell command); the retry succeeds, preserves the existing sibling files, creates `envelope-follower.circuit.yaml`, and reports the adopted sibling paths in `InitResult.adopted_siblings`.

### CUJ 4: Detecting a Stale `netloom mcp` Process After Rebuild

*   **Given:** A long-lived `netloom mcp` process started from an older `~/.cargo/bin/netloom` binary, followed by `cargo install --path crates/netloom-cli` replacing that binary on disk.
*   **When:** An agent in the same or a new conversation invokes any MCP tool (including `describe`, `init`, `parts_search`, `parts_datasheet`, `export`, or a tool call that returns a domain or validation error).
*   **Then:** The server detects that the on-disk executable's file identity changed (or returned `NotFound`) and emits a one-line plain-text warning in `content[1]` (or the `#99` `content[0]` fallback) directing the user to refresh or restart the MCP server. When the binary on disk has not changed, no warning block is emitted and `content[0]` is byte-for-byte unchanged.

## Technical Plan (Architecture)

The design separates the work into five parts: (1) a zero-dependency `crates/netloom-build-info` leaf crate for shared version identity across `netloom` and `netloom-gui`, (2) a symmetric persistence invariant inside `CircuitStore::transact_with_symbols`, (3) a shared `init` execution path exposed as a 14th MCP tool, (4) an MCP-layer `BinaryWatcher` wired into a single `NetloomMcpServer::finalize_tool_result` chokepoint, and (5) server instruction, skill, and documentation updates. `netloom_core::protocol::Response` and `ResponseMeta` remain unchanged.

```text
  MCP Client (Antigravity / Claude Code / Codex)
       │
       ├── initialize ──▶ NetloomMcpServer::get_info()
       │                    └── serverInfo.version = netloom_build_info::DISPLAY_VERSION
       │                        ("<version> (<short_sha>)" or "<version>")
       │
       └── tools/call (all 14 tools)
            ├── 11 dual-mode tools ──▶ self.dispatch() ──▶ dispatch_dual_mode()
            │     └── dispatch_headless() ──▶ CircuitStore::transact_with_symbols()
            │           (under exclusive .lock: if symbols persisted & circuit was missing,
            │            write .symbols.kicad_sym first, then persist .circuit.yaml)
            ├── init (headless) ─────▶ spawn_blocking(execute_init(..., InitHintMode::Mcp))
            ├── parts_search ────────▶ PartsClient::search()
            └── parts_datasheet ─────▶ PartsClient::datasheet()
                                              │
                                              ▼
                       NetloomMcpServer::finalize_tool_result(&Response)
                         ├── BinaryWatcher::is_stale() [single stat() on current_exe]
                         ├── structuredContent = Response (matches outputSchema)
                         ├── content[0] = formatted Response text (unchanged when fresh)
                         └── if stale: content[1] = 1-line refresh or restart warning
```

### 1. Zero-Dependency Build Identity Leaf Crate (`crates/netloom-build-info`)

Both `netloom-cli` and `netloom-gui` need `<version> (<short_sha>)` while sharing `version.workspace = true`. Placing `build.rs` in a zero-dependency leaf workspace crate (`crates/netloom-build-info`) depended on by `netloom-cli` and `netloom-gui` (and *not* by `netloom-core`) keeps `netloom-core` cache-hit across git commits and branch switches while eliminating build-script duplication.

*   `crates/netloom-build-info/build.rs` checks `NETLOOM_GIT_SHA` first (returning early without running `git` if non-empty after trimming), otherwise runs `git rev-parse --short HEAD`, emits worktree-safe `cargo:rerun-if-changed` directives guarded by `Path::exists()` (handling both loose refs and `packed-refs`), and formats `NETLOOM_DISPLAY_VERSION` at compile time (falling back to `<version>` without failing the build outside git).
*   `netloom_build_info::DISPLAY_VERSION` (`&'static str`) is wired identically into `netloom --version`, `netloom-gui --version`, and MCP `serverInfo.version`.

### 2. Symmetric Persistence Invariant in `CircuitStore::transact_with_symbols`

In live GUI IPC mode, `netloom-gui` already has an open `.circuit.yaml`, so the missing-circuit trap occurs exclusively in headless mode (`dispatch_headless`, the headless disk fallback inside `crates/netloom-cli/src/dispatch.rs`). In headless mode, `CircuitStore::transact_with_symbols` executes a caller closure under an exclusive `.lock` file and inspects the returned `PersistCircuit { circuit, symbols }` flags to decide which files to write. It already constructs an in-memory `Circuit` when `.circuit.yaml` is missing and already writes an empty `.symbols.kicad_sym` when `persist.circuit` is true and the lockfile is absent.

*   Track whether `.circuit.yaml` was missing inside the exclusive `.lock` critical section (eliminating any TOCTOU race).
*   When `persist.symbols` is true (which only happens when `symbol_refresh` succeeds) and `.circuit.yaml` was missing, write `.symbols.kicad_sym` first and then persist `.circuit.yaml`. Writing `.symbols.kicad_sym` before `.circuit.yaml` matches `create_circuit()`'s crash-recovery order: an interrupted write leaves a recoverable state rather than a Circuit file referencing missing symbols.
*   When `symbol_refresh` fails validation, `persist.symbols` is false and neither `.circuit.yaml` nor `.symbols.kicad_sym` is written.
*   Replace `CircuitStore::new` with `CircuitStore::try_new` uniformly at the entry of `dispatch_headless` so invalid/directory paths fail with `ErrorCode::Validation` before lock creation across all headless commands.

### 3. Shared `execute_init` and MCP `init` Tool

*   Extract `execute_init` from `crates/netloom-cli/src/main.rs` into `crates/netloom-cli/src/dispatch.rs` parameterized by `InitHintMode::{Cli, Mcp}`:
    *   `InitHintMode::Cli` preserves the existing shell-quoted `netloom ... init --adopt` hint on sibling conflicts.
    *   `InitHintMode::Mcp` emits an MCP-native hint directing the caller to re-run MCP `init` with `adopt: true`.
*   Expose `init` on `NetloomMcpServer` accepting `circuit: Option<String>` (resolved via `resolve_circuit`, which defaults when omitted or blank to the server's `--circuit` startup path, itself defaulting to `main.circuit.yaml` in the server CWD) and `adopt: bool`.
*   Reuse existing `ResponseData::Init(InitResult)` and `format_response` with `output_schema = schema_for_output::<Response>()`, execute inside `tokio::task::spawn_blocking` (mapping worker join failures to internal `ErrorPayload`), and state in the tool description that `init` creates files locally (headless-only) and does not open or switch an already-running `netloom-gui` window.

### 4. Active Stale-Binary Detection (`BinaryWatcher`) and Centralized Finalizer

*   `BinaryWatcher` lives inside `crates/netloom-cli/src/mcp.rs`. At server startup, it records `std::env::current_exe()` and its initial file identity via `std::fs::metadata` (Unix `(dev, ino, mtime, mtime_nsec, size)` via safe `MetadataExt`; portable `(modified, len)` on non-Unix), plus a `pub(crate)` path-injectable constructor for deterministic tests. If `current_exe()` or the initial `metadata()` fails at startup, the watcher is disabled (`None`, logged at `tracing::debug!`) so `NetloomMcpServer::new()` remains infallible.
*   `BinaryWatcher::is_stale(&self) -> bool` performs one `stat()` on the recorded path:
    *   Matching identity -> `false` (fresh).
    *   Differing identity or `ErrorKind::NotFound` (`ENOENT`, e.g., unlinked or mid-install binary) -> `true` (stale), emitting a single `tracing::warn!` on `stderr` via an `AtomicBool` on first detection.
    *   Any other I/O error -> fail-open (`false`), logged at `tracing::debug!`, never failing an MCP tool call.
*   Route all 14 MCP tool handlers (`dispatch()`, `init()`, `parts_search()`, `parts_datasheet()`) through `NetloomMcpServer::finalize_tool_result(&self, &Response) -> CallToolResult`.
    *   When fresh: returns `content[0]` and `structuredContent` unchanged (zero extra blocks or bytes).
    *   When stale: appends a second `ContentBlock::text` (`content[1]`):
        `"Warning: netloom mcp is running a stale build (<display_version>); the binary on disk changed. Refresh or restart the MCP server."`
        (If `#99` shows Antigravity drops `content[1]`, append `"\n\n<warning>"` to `content[0]` after trimming any trailing newline.)
*   Log the running build version and resolved executable path at MCP server startup on `stderr` while preserving existing startup log message compatibility.

### 5. Server Instructions, Skill, and Documentation Updates

*   Update `NetloomMcpServer::get_info().instructions` to mention `init` for new Circuits.
*   Update `plugins/netloom/skills/netloom/SKILL.md` with a concise bootstrap step (recommending absolute `circuit` paths in shared long-lived MCP sessions, documenting `init`, `adopt: true`, and `symbol_refresh` auto-init), add `init` to the Tool Surface table, and (in Phase 3, once `BinaryWatcher` ships) add a one-line rule instructing agents to ask the human to refresh or restart the MCP server on stale-binary warnings rather than attempting to restart it via shell.
*   Derive tool-count assertions from the canonical tool list and update repository/plugin READMEs and `TUTORIAL.md` to reflect the four-crate workspace, remove stale tool counts and inaccurate blanket `"dual-mode"` phrasing, and remove the outdated `symbol_refresh` orphan-lockfile workaround note.

## Alternatives Considered

### Alternative A: Strict `init`-first (`symbol_refresh` fails fast on missing `.circuit.yaml`)

*   **Pros**: Prevents misspelled `circuit` paths in `symbol_refresh` from silently creating new `.circuit.yaml` and `.symbols.kicad_sym` files; enforces a single explicit creation entry point (`init`) and preserves `create_circuit`'s sibling-collision guard for pre-existing `.layout.yaml` files.
*   **Cons**: Forces a mandatory extra tool turn (`init` before `symbol_refresh`) on every new Circuit, and leaves an inconsistency with `Request::Batch` / `Request::ReviewPin`, which already auto-initialize `.circuit.yaml` on `NotFound` inside `transact_with_symbols`.
*   **Reason for Rejection**: Eliminating the `symbol_refresh` vs. `init` ordering trap in both directions takes priority over enforcing a two-step call order.

### Alternative B: Leave `symbol_refresh` unchanged and rely on MCP `init(adopt=true)`

*   **Pros:** Minimal code diff; requires no changes to `CircuitStore::transact_with_symbols` or `dispatch.rs`.
*   **Cons:** Preserves the underlying orphan-lockfile bug—calling `symbol_refresh` first still leaves a half-initialized directory where `describe` fails with `NotFound` and `init` without `adopt: true` fails with `CONFLICT`, adding an extra recovery turn.
*   **Reason for Rejection:** Moving the conflict-recovery loop from shell into MCP does not eliminate the ordering trap.

### Alternative C: Add an optional `name` parameter to MCP `init` (and CLI `netloom init --name`)

*   **Pros**: Allows setting a logical `Circuit.name` different from the `.circuit.yaml` filename stem at creation time (e.g., `main.circuit.yaml` named `"Envelope Follower"`).
*   **Cons**: Requires changing `CircuitStore::create_circuit`'s signature (or adding a second method) in `netloom-core`, adding `--name` to CLI `InitArgs` for parity, defining blank/whitespace validation rules, and accepting asymmetry with `symbol_refresh` auto-init (which only has the filename stem).
*   **Reason for Rejection**: Stem-derived naming keeps exact CLI/MCP parity with zero `netloom-core` creation API changes.

### Alternative D: Put build identity and stale status in `netloom_core::protocol::ResponseMeta` (or place `build.rs` inside `netloom-core`)

*   **Pros**: Surfaces build identity uniformly across CLI JSON, live GUI IPC, and MCP `structuredContent`; placing `build.rs` in `netloom-core` avoids adding a fourth workspace crate.
*   **Cons**: Changing `ResponseMeta` churns CLI/IPC/protocol golden tests for a server-lifecycle concern, and placing a `HEAD`-tracking `build.rs` in `netloom-core` triggers full workspace cascade rebuilds on every git commit or branch switch.
*   **Reason for Rejection**: Isolating build metadata into a zero-dependency `netloom-build-info` leaf crate and keeping staleness in the MCP layer preserves `netloom-core`'s wire protocol and incremental build cache.

### Alternative E: Emit the stale-binary warning once per conversation or server process

*   **Pros**: Avoids repeating a ~25–35 token warning block on subsequent tool calls while stale.
*   **Cons**: A stdio `netloom mcp` process is long-lived and shared across multiple conversations, and MCP `tools/call` requests carry no conversation ID. Suppressing after one warning per process hides staleness from every subsequent conversation on that same stale process.
*   **Reason for Rejection**: Emitting the warning on every response while stale ensures every conversation sees it, while adding zero bytes when the server is fresh.

### Alternative F: Append the stale-binary warning as a trailing line inside `content[0]`

*   **Pros**: Visible in any MCP host that forwards `content[0]`, even if it ignores `content[1]`.
*   **Cons**: Mixes a diagnostic warning line into `content[0]` text (for example, trailing after TSV rows from `query`).
*   **Reason for Rejection**: Deferred for Phase 3 in favor of a separate `content[1]` text block pending live Antigravity verification in [domesticmouse/netloom#99](https://github.com/domesticmouse/netloom/issues/99); retained as the pre-specified fallback if `#99` shows `content[1]` is dropped.

### Alternative G: Format build identity as SemVer build metadata (`0.1.0+<short_sha>`)

*   **Pros:** Strictly valid SemVer 2.0 for any client that parses `serverInfo.version` with a strict SemVer library.
*   **Cons:** Differs from the `rustc --version` / `cargo --version` parenthetical convention used across the Rust toolchain.
*   **Reason for Rejection:** Parenthetical `0.1.0 (<short_sha>)` matches the `rustc --version` / `cargo --version` convention across `netloom --version`, `netloom-gui --version`, and `serverInfo.version`.

### Alternative H: Attach custom `_meta` fields (`{ server_version, git_sha, stale }`) to every `CallToolResult`

*   **Pros:** Provides machine-readable build identity and staleness on every individual tool response without altering `structuredContent`.
*   **Cons:** Introduces a custom MCP `_meta` wire contract with no automated consumer today, duplicates `serverInfo.version`, and adds `rmcp::model::MetaObject` plumbing across all tool tests.
*   **Reason for Rejection:** `serverInfo.version` on `initialize` plus the `content` stale warning already satisfy all inspection and alerting requirements without a custom `_meta` schema.

### Alternative I: Subprocess framing shim that auto-delegates to the on-disk binary on drift

*   **Pros:** Rebuilt binaries could take effect without restarting the MCP host.
*   **Cons:** Adds per-call subprocess spawn latency, serialization overhead, lifecycle management complexity, and schema-drift edge cases when new tools or parameters are added mid-session.
*   **Reason for Rejection:** Adds subprocess lifecycle and schema-drift complexity disproportionate to Issue `#90`, whereas a single `stat()` check and a one-line warning satisfy the detection requirement.

## Risks & Mitigations

*   **Relative or omitted `circuit` paths in a shared long-lived MCP server (Filesystem Trust Boundary):** Because one `netloom mcp` process is shared across conversations, omitting `circuit` or passing a relative stem resolves against the server's fixed startup CWD (not the user's current chat workspace), and `validate_circuit_path_lexical` (the lexical path validator used by `CircuitStore::try_new`) does not chroot paths to a workspace root. *Mitigation:* Document the host-user filesystem boundary explicitly, recommend absolute `circuit` paths in `init`'s tool description and `SKILL.md`, and surface exact created paths in `InitResult`.
*   **Protocol-level `rmcp` routing and deserialization errors bypass `finalize_tool_result`:** When a client calls a newly added tool name or parameter against a stale server, `rmcp`'s `#[tool_router]` returns a JSON-RPC error before any tool handler or `finalize_tool_result` runs, so no stale-binary warning is emitted on that call. *Mitigation:* `serverInfo.version` on `initialize` remains inspectable and any valid tool call (including domain/validation errors) emits the stale warning.
*   **Symlink-only upgrades on Linux (`std::env::current_exe()` limitation):** On Linux, `current_exe()` reads `/proc/self/exe`, which resolves symlinks to the canonical target binary. Package-manager upgrades (Homebrew, Nix) that repoint a symlink while leaving the old versioned target intact will not trigger stale detection on Linux (`cargo install` replaces `~/.cargo/bin/netloom` in place and is detected). *Mitigation:* Accept as a documented platform limitation rather than introducing custom `PATH`/`argv[0]` parsing; users on symlink-repointing package managers can inspect `serverInfo.version` or restart the MCP server after upgrading.
*   **Auto-init side effects on misspelled paths and `.circuit.yaml.lock` on failed `symbol_refresh`:** Calling `symbol_refresh` with a misspelled `circuit` path will create a new `.circuit.yaml` + `.symbols.kicad_sym` on disk if symbol resolution succeeds (matching existing `batch` and `review_pin` behavior), and `acquire_exclusive_lock()` creates `<circuit>.circuit.yaml.lock` even when `symbol_refresh` fails validation. *Mitigation:* Validate paths with `CircuitStore::try_new` before locking so invalid/directory paths create zero files, never persist `.circuit.yaml` or `.symbols.kicad_sym` when `resp.ok == false`, and position `init` as the primary bootstrap entry point in `SKILL.md`.
*   **Multi-host `content[1]` rendering beyond Antigravity:** Issue `#99` verifies `content[1]` forwarding in Antigravity, but other MCP hosts (Claude Code, Codex) are not covered by `#99` and could ignore secondary `content` blocks. *Mitigation:* Decouple Phase 3 from Phases 1–2 so `init`, `symbol_refresh` auto-init, and build identity ship unblocked, and keep the `content[0]` trailing-line fallback ready if any primary host drops `content[1]`.
*   **`build.rs` `packed-refs` first-commit staleness:** On a freshly packed branch where no loose ref file exists yet, the first commit creates a loose ref without modifying `packed-refs` or `HEAD`. *Mitigation:* When the loose ref path does not exist, emit `cargo:rerun-if-changed` for both `packed-refs` (if it exists) and the loose ref's nearest existing ancestor directory (walking `Path::ancestors()`, e.g., `.git/refs/heads` for `refs/heads/feat/foo`), and guard every `cargo:rerun-if-changed` path with `Path::exists()` so Cargo never triggers unconditional rebuilds.

## Non-Functional Requirements

*   **Performance & Latency:** `BinaryWatcher::is_stale()` executes a single local `std::fs::metadata` (`stat()`) call per MCP tool invocation with zero subprocess spawning and zero network calls. `init` executes `CircuitStore::create_circuit` inside `tokio::task::spawn_blocking` so file locking and `fsync` never block Tokio async workers.
*   **Token Overhead:** Zero extra bytes or content blocks when the running binary is fresh; one warning (~25–35 tokens) per tool call only while stale. Adding the 14th tool (`init`) adds ~150–200 tokens once to `tools/list`.
*   **Build Performance:** `crates/netloom-build-info/build.rs` runs only inside the leaf crate and emits `Path::exists()`-guarded `cargo:rerun-if-changed` directives for `HEAD`, its ref (or nearest existing ancestor directory + `packed-refs`), and `NETLOOM_GIT_SHA`—never scanning working-tree dirtiness and never invalidating `netloom-core`.
*   **Safety & Portability:** Complies with workspace `unsafe_code = "forbid"` (`Cargo.toml`). Unix `(dev, ino, mtime, mtime_nsec, size)` uses safe `std::os::unix::fs::MetadataExt` gated behind `#[cfg(unix)]`, with portable `(modified, len)` fallback on non-Unix targets. `stat()` errors other than `NotFound` fail-open and never fail an MCP tool call.
*   **Backward Compatibility & Rollout:** `netloom_core::protocol::Response` and `ResponseMeta` are unchanged, and every MCP tool keeps `output_schema = schema_for_output::<Response>()`. Existing `mcp_stdio.rs` assertions on `content[0]` and `stderr` startup logs remain unchanged when fresh.

## Additional Resources

*   Originating issue: [domesticmouse/netloom#90](https://github.com/domesticmouse/netloom/issues/90)
*   Phase 3 verification issue (`content[1]` forwarding in Antigravity): [domesticmouse/netloom#99](https://github.com/domesticmouse/netloom/issues/99)

## Future Improvements

*   **Custom Circuit `name` override**: If users frequently keep default `main.circuit.yaml` filenames while wanting distinct logical Circuit names, add `--name` to `netloom init`, `name: Option<String>` to MCP `init`, and `create_circuit_with_name` to `CircuitStore` in a dedicated follow-up.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

Work is partitioned into three incremental phases. Phases 1 and 2 ship `netloom-build-info`, `symbol_refresh` auto-init, CLI/GUI `--version`, and the MCP `init` tool without being blocked by `#99`. Phase 3 adds `BinaryWatcher` and stale-binary warnings once `#99` confirms `content[1]` vs. `content[0]` placement. Each phase leaves the workspace buildable and all tests passing.

### Phase 1: Shared Build-Info Leaf Crate & Core Persistence Auto-Init

#### 1. `Cargo.toml`, `Cargo.lock`, and `crates/netloom-build-info/` (`Cargo.toml`, `build.rs`, `src/lib.rs`, `README.md`) (Create / Modify)

*   **Type / Scope:** Workspace Leaf Crate (Zero Dependencies) + Unit Tests + Crate README
*   **Rationale:** Provide a single source of truth for `<version> (<short_sha>)` shared by `netloom-cli` and `netloom-gui` without invalidating `netloom-core` on git commits.
*   **Proposed Changes:**
    *   Register `"crates/netloom-build-info"` in root `Cargo.toml` `workspace.members` and update `Cargo.lock` (required by `--locked` checks).
    *   Create `crates/netloom-build-info/Cargo.toml` inheriting `version.workspace = true`, `edition.workspace = true`, `license.workspace = true`, `repository.workspace = true`, `publish = false`, and `[lints] workspace = true` with zero dependencies.
    *   Create `crates/netloom-build-info/build.rs`:
        *   Emit `cargo:rerun-if-env-changed=NETLOOM_GIT_SHA`.
        *   Resolve `git_sha`: if `NETLOOM_GIT_SHA` is set and non-empty after trimming, use that trimmed value and skip invoking `git` and git-path `rerun-if-changed` directives. Otherwise run `git rev-parse --short HEAD`, emit `Path::exists()`-guarded `cargo:rerun-if-changed` for `HEAD`, the resolved ref (or `ref_path.ancestors().skip(1).find(|p| p.exists())` when the loose ref does not exist yet so slash-nested packed branches are tracked), and `packed-refs` whenever it exists; fall back to `None` outside git without failing compilation.
        *   Compute the display string at compile time (`"<CARGO_PKG_VERSION> (<sha>)"` or `"<CARGO_PKG_VERSION>"`) and emit `cargo:rustc-env=NETLOOM_DISPLAY_VERSION=<value>`.
        *   Do not invoke `git status` or track dirty working-tree state.
    *   Create `crates/netloom-build-info/src/lib.rs` (with crate-level `//!` and item `///` doc comments to satisfy workspace `missing_docs = "warn"`) exposing:
        *   `pub const DISPLAY_VERSION: &str = env!("NETLOOM_DISPLAY_VERSION");`
        *   Private `format_display_version(pkg_version: &str, git_sha: Option<&str>) -> String` helper + unit tests validating `Some("a1b2c3d")` -> `"0.1.0 (a1b2c3d)"` and `None` / `Some("   ")` -> `"0.1.0"`.
    *   Add a brief `crates/netloom-build-info/README.md` matching the per-crate README links in `crates/README.md`.

#### 2. `crates/netloom-core/src/persistence.rs` (Modify)

*   **Type / Scope**: Core Persistence (`CircuitStore::transact_with_symbols`) + Unit Tests
*   **Rationale**: Eliminate orphan `<circuit>.symbols.kicad_sym` creation when headless `symbol_refresh` runs against a missing `<circuit>.circuit.yaml`, keeping the existence check atomic under the exclusive `.lock`.
*   **Proposed Changes**:
    *   In `CircuitStore::transact_with_symbols`, record `circuit_was_missing: bool` when `load_circuit_unlocked()` returns `Err(CoreError::Io(e)) if e.kind() == ErrorKind::NotFound`.
    *   In the post-closure persistence block, when `persist.symbols` is `true`:
        1. Write `<circuit>.symbols.kicad_sym` first via `atomic_write`.
        2. If `circuit_was_missing` is `true` and `persist.circuit` is `false`, persist `&circuit` via `self.save_circuit_unlocked(&circuit)?`.
    *   Preserve existing behavior when `persist.circuit` is `true` and when both flags are `false` (writes neither `.circuit.yaml` nor `.symbols.kicad_sym`).
    *   Add unit tests verifying:
        *   `PersistCircuit { circuit: false, symbols: true }` on a missing Circuit writes both `.symbols.kicad_sym` and `.circuit.yaml`.
        *   `PersistCircuit { circuit: false, symbols: false }` on a missing Circuit writes neither file.
        *   Existing `.circuit.yaml` is not rewritten when `PersistCircuit { circuit: false, symbols: true }`.

*   **Phase 1 Verification:** `cargo nextest run -p netloom-build-info -p netloom-core` and `cargo clippy -p netloom-build-info -p netloom-core --all-targets -- -D warnings`.

---

### Phase 2: CLI/GUI `--version`, Shared `execute_init`, MCP `init` Tool, `serverInfo.version`, and Docs

#### 3. `crates/netloom-cli/Cargo.toml`, `crates/netloom-gui/Cargo.toml`, `crates/netloom-cli/src/cli.rs`, and `crates/netloom-gui/src/main.rs` (Modify)

*   **Type / Scope:** Dependency Wiring + CLI/GUI `--version`
*   **Rationale:** Surface the same `<version> (<short_sha>)` suffix in both `netloom --version` and `netloom-gui --version`, and remove hardcoded `"13"` tool-count prose from `cli.rs`.
*   **Proposed Changes:**
    *   Add `netloom-build-info = { path = "../netloom-build-info" }` to `crates/netloom-cli/Cargo.toml` and `crates/netloom-gui/Cargo.toml`.
    *   In `crates/netloom-cli/src/cli.rs`: set `#[command(name = "netloom", version = netloom_build_info::DISPLAY_VERSION, about)]` and remove the hardcoded `"13"` count from `Command::Mcp`'s doc comment.
    *   In `crates/netloom-gui/src/main.rs`: set `#[command(name = "netloom-gui", version = netloom_build_info::DISPLAY_VERSION, about = ...)]`.

#### 4. `crates/netloom-cli/src/dispatch.rs` and `crates/netloom-cli/src/main.rs` (Modify)

*   **Type / Scope**: Shared `execute_init` Helper + Uniform `CircuitStore::try_new` in `dispatch_headless`
*   **Rationale**: Share initialization logic between CLI `netloom init` and MCP `init` with transport-appropriate `ExistingSiblings` hints, and validate paths before lock creation across all headless commands.
*   **Proposed Changes**:
    *   Define `pub enum InitHintMode { Cli, Mcp }` in `dispatch.rs`.
    *   Move `execute_init(circuit_arg: &Path, adopt: bool, hint_mode: InitHintMode) -> Response` (and `shell_quote_arg`) from `main.rs` into `dispatch.rs` (`pub(crate)`).
    *   On `CreateCircuitError::ExistingSiblings`:
        *   `InitHintMode::Cli`: preserve exact existing shell-quoted message (`"sibling file(s) already exist for ...; run 'netloom ... init --adopt' to adopt them"`).
        *   `InitHintMode::Mcp`: return `"sibling file(s) already exist for <circuit_yaml>: <siblings>; re-run the MCP 'init' tool with adopt: true to adopt them"`.
    *   In `dispatch_headless`, replace `let store = CircuitStore::new(circuit_path);` at entry with `CircuitStore::try_new(circuit_path)`, returning `Response::failure(ResponseMeta { mode: ExecutionMode::Headless, revision: 0, dirty: false }, &err)` on validation error.
    *   In `crates/netloom-cli/src/main.rs`: remove private `execute_init` / `shell_quote_arg` and call `dispatch::execute_init(&args.circuit, init_args.adopt, InitHintMode::Cli)`.
    *   Add unit tests in `dispatch.rs` covering both `InitHintMode::Cli` and `InitHintMode::Mcp` `ExistingSiblings` messages and confirming a directory path passed to `dispatch_headless` returns `ErrorCode::Validation` with zero lockfile writes.

#### 5. `crates/netloom-cli/src/mcp.rs` (Modify — Phase 2 Scope)

*   **Type / Scope:** MCP `init` Tool, `serverInfo.version`, and Tool-List Updates
*   **Rationale:** Expose `init` as the 14th MCP tool and report `<version> (<short_sha>)` in MCP `serverInfo.version`.
*   **Proposed Changes:**
    *   Add `InitParams` (`#[serde(default)] pub circuit: Option<String>`, `#[serde(default)] pub adopt: bool`) deriving `Debug, Default, Deserialize, JsonSchema`.
    *   Add `#[tool(name = "init", description = "...", output_schema = schema_for_output::<Response>(), annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false))]` on `NetloomMcpServer`:
        *   Description states that `init` creates files on disk locally (headless-only), does not open or switch `netloom-gui`, and recommends an absolute `circuit` path in shared long-lived MCP sessions.
        *   Resolves `circuit` via `self.resolve_circuit(params.circuit.as_deref())`, executes `dispatch::execute_init(&circuit_path, params.adopt, InitHintMode::Mcp)` inside `tokio::task::spawn_blocking`, maps `JoinError` via `internal_join_error(&err)`, and returns via `response_to_call_tool_result(&response)` (upgraded to `finalize_tool_result` in Phase 3).
    *   Update `ServerHandler::get_info()`:
        *   Set `Implementation::new("netloom", netloom_build_info::DISPLAY_VERSION)`.
        *   Update `instructions` to mention `init` for bootstrapping new Circuits.
    *   Update `EXPECTED_TOOL_NAMES` to include `"init"`, rename `server_info_and_tool_router_expose_all_13_tools_with_schemas` (`mcp.rs:592`), assert `tools.len() == EXPECTED_TOOL_NAMES.len()`, and remove hardcoded `"13"` doc comments.
    *   Add unit tests for `init` schema, fresh creation, `ExistingSiblings` MCP hint, and `adopt: true` recovery.

#### 6. `crates/netloom-cli/tests/mcp_stdio.rs`, `crates/netloom-cli/tests/symbol_refresh_cli.rs`, and `crates/netloom-cli/tests/plugin_bundle.rs` (Modify)

*   **Type / Scope:** CLI, Stdio MCP, and Plugin Bundle Integration Tests
*   **Rationale:** Verify all 14 tools, `serverInfo.version` parity with `netloom --version`, pure-MCP `init` + `symbol_refresh` flows (both orders), and plugin bundle consistency.
*   **Proposed Changes:**
    *   In `mcp_stdio.rs`:
        *   Add `"init"` to `EXPECTED_TOOLS`, update module doc comments (`mcp_stdio.rs:5–6`), and assert `tools.len() == EXPECTED_TOOLS.len()` (14).
        *   Assert `format!("netloom {server_version}") == cli_version_stdout.trim()` where `server_version` is `initialize` response `serverInfo.version`.
        *   Add E2E tests for CUJ 1 (`init` -> `symbol_refresh` -> `describe`), CUJ 2 (`symbol_refresh` before `init` -> `describe` succeeds; failing `symbol_refresh` creates neither file), and CUJ 3 (`init` sibling conflict with MCP `adopt: true` hint -> retry `init(adopt=true)` succeeds).
    *   In `symbol_refresh_cli.rs`:
        *   Add regression test invoking `netloom --circuit <new_path> symbol refresh ...` (two-token subcommand matching `cli.rs`) on a new stem and asserting both `.symbols.kicad_sym` and `.circuit.yaml` exist and `describe` succeeds.
        *   Add failure-path test asserting a failing `netloom --circuit <new_path> symbol refresh ...` leaves neither `.circuit.yaml` nor `.symbols.kicad_sym` on disk.
    *   In `plugin_bundle.rs`:
        *   Add `"init"` to `EXPECTED_TOOLS`, update `assert_eq!(tools.len(), 13);` (line 842) to `assert_eq!(tools.len(), EXPECTED_TOOLS.len());`, and update doc comments referencing 13 tools.

#### 7. `plugins/netloom/skills/netloom/SKILL.md`, `plugins/netloom/README.md`, `TUTORIAL.md`, `README.md`, `crates/README.md`, `crates/netloom-cli/README.md`, and `crates/netloom-cli/src/README.md` (Modify)

*   **Type / Scope:** Agent Skill Instructions & Repository Documentation
*   **Rationale:** Document the pure-MCP bootstrap workflow, new `netloom-build-info` crate, four-crate workspace layout, and accurate MCP tool surface across all repository docs.
*   **Proposed Changes:**
    *   In `plugins/netloom/skills/netloom/SKILL.md`:
        *   Add a concise bootstrap step (preserving the numbered-step + `**Done when:**` structure) documenting MCP `init` (recommending absolute `circuit` paths, `adopt: true`, and noting `symbol_refresh` auto-initializes `.circuit.yaml` if called first).
        *   Add `init` to the `Reference: Canonical Terminology & Tool Surface` table.
    *   In `TUTORIAL.md` (lines 69–78): update Option B to mention MCP `init` and remove the outdated note stating that `symbol_refresh` writes only `main.symbols.kicad_sym` and requires `netloom init --adopt`.
    *   In `plugins/netloom/README.md`: replace `"all 13 dual-mode tools"` with `"the Netloom MCP tools"` (avoiding static count drift and the inaccurate blanket `"dual-mode"` qualifier).
    *   In `README.md` (lines 7, 22, 30), `crates/README.md` (lines 5, 10), and `crates/netloom-cli/README.md` (line 9): update three-crate workspace references to four crates (adding `crates/netloom-build-info`) and update `"13-tool stdio MCP server"` to `"stdio MCP server"`.
    *   In `crates/netloom-cli/src/README.md`: document shared `dispatch::execute_init`, `netloom_build_info` wiring, and the `init` MCP tool.

*   **Phase 2 Verification:** `cargo build --workspace`, verify `netloom --version` and `netloom-gui --version` print the same `<version> (<short_sha>)` suffix, run `cargo nextest run --workspace` (including `init_cli`, `symbol_refresh_cli`, `mcp_stdio`, `plugin_bundle`), and `cargo clippy --workspace --all-targets -- -D warnings`.

---

### Phase 3 (Gated on `#99`): Active Stale-Binary Detection (`BinaryWatcher`) & Unified Finalizer

#### 8. `crates/netloom-cli/src/mcp.rs`, `plugins/netloom/skills/netloom/SKILL.md`, and `crates/netloom-cli/src/README.md` (Modify — Phase 3 Scope)

*   **Type / Scope:** `BinaryWatcher`, `NetloomMcpServer::finalize_tool_result`, Startup Telemetry, Skill Rule, and Unit Tests
*   **Rationale:** Detect when the installed `netloom` binary on disk changes or disappears while `netloom mcp` is running, and surface a one-line warning on every MCP tool response while stale.
*   **Proposed Changes:**
    *   Precondition: Resolve [domesticmouse/netloom#99](https://github.com/domesticmouse/netloom/issues/99) to lock the single stale-warning channel (`content[1]` if Antigravity forwards it; otherwise the `content[0]` fallback below).
    *   Add private `BinaryIdentity` and `BinaryWatcher` structs directly inside `crates/netloom-cli/src/mcp.rs`:
        *   `BinaryWatcher::from_current_exe() -> Option<Self>` capturing `std::env::current_exe()` and initial `BinaryIdentity` (`#[cfg(unix)]` safe `MetadataExt`: `(dev, ino, mtime, mtime_nsec, size)`; `#[cfg(not(unix))]`: `(modified, len)`). Returns `None` (logged at `tracing::debug!`) if `current_exe()` or initial `metadata()` fails.
        *   `pub(crate) fn from_path(path: PathBuf) -> io::Result<Self>` for deterministic tests.
        *   `fn is_stale(&self) -> bool` returning `true` when `std::fs::metadata(&self.path)` differs from startup `BinaryIdentity` or returns `ErrorKind::NotFound`, and `false` otherwise (fail-open on non-`NotFound` I/O errors with `tracing::debug!`). Uses an `AtomicBool` (`warned.swap(true, Ordering::Relaxed)`) to emit `tracing::warn!` on `stderr` once on first stale detection.
    *   Store `binary_watcher: Option<Arc<BinaryWatcher>>` on `NetloomMcpServer`, initialized in `NetloomMcpServer::new(...)` via `BinaryWatcher::from_current_exe()`, plus a `pub(crate) fn with_binary_watcher(...)` constructor for tests.
    *   Add `NetloomMcpServer::finalize_tool_result(&self, response: &Response) -> CallToolResult`:
        *   Calls `response_to_call_tool_result(response)` (keeping `structuredContent` and `output_schema` unchanged).
        *   If `self.binary_watcher.as_deref().is_some_and(BinaryWatcher::is_stale)`:
            *   Warning string: `"Warning: netloom mcp is running a stale build (<display_version>); the binary on disk changed. Refresh or restart the MCP server."`
            *   Primary (`#99` passes): push `ContentBlock::text(warning)` as `content[1]`.
            *   Fallback (`#99` fails): trim trailing `\n` from `content[0]` text and append `"\n\n{warning}"` (or `warning` alone if `content[0]` is empty).
        *   Route `dispatch()`, `init()`, `parts_search()`, and `parts_datasheet()` through `self.finalize_tool_result(&response)`.
    *   In `run_mcp_server`: construct `let server = NetloomMcpServer::new(default_circuit, dispatch_options);` before emitting the existing `tracing::info!(..., "starting netloom stdio MCP server")` log (preserving the exact message asserted at `mcp_stdio.rs:955`), reading `server.default_circuit.display()`, `server.dispatch_options.force_headless`, `version = netloom_build_info::DISPLAY_VERSION`, and `exe_path = ?server.binary_watcher.as_ref().map(|w| &w.path)`.
    *   In `plugins/netloom/skills/netloom/SKILL.md`: add a one-line rule instructing agents that when a tool response warns `netloom mcp` is running a stale build, they should ask the human to refresh or restart the MCP server in their host rather than attempting to restart it via shell.
    *   Add unit tests in `mcp.rs` covering:
        *   `BinaryWatcher` fresh -> modified (overwrite/atomic rename) -> missing (`ENOENT` unlink) transitions against a temp file.
        *   `finalize_tool_result` fresh (`content.len() == 1`, `content[0]` unchanged) vs. stale (matching the locked `#99` channel: `content.len() == 2` with `content[0]` unchanged for `content[1]`, or `content.len() == 1` ending with `"\n\nWarning: ..."` for the `content[0]` fallback) across `dispatch`, `init`, `parts_search`, `parts_datasheet`, and error responses.
    *   Update `crates/netloom-cli/src/README.md` to document `BinaryWatcher` and `finalize_tool_result`.

*   **Phase 3 Verification:**
    *   `cargo nextest run --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` (checks active host target; non-Unix `#[cfg(not(unix))]` branch verified via CI or cross-check).
    *   Targeted `cargo mutants` on `BinaryWatcher::is_stale` and `CircuitStore::transact_with_symbols` auto-init branches to confirm zero surviving mutants on `NotFound`, error, and failure-path guards.
    *   Manual E2E check: start `netloom mcp` in Antigravity, verify `init` + `symbol_refresh` + `describe` on a fresh path without bash, run `cargo install --path crates/netloom-cli` while the server is running, and confirm the next MCP tool call surfaces the stale-server warning.

--------------------------------------------------------------------------------

*Drafted with EGM*
