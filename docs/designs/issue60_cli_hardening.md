# CLI Correctness, Single-RTT Batch Save, and JLCPCB Envelope Hardening (Issue #60)

*   **Author:** Brett Morgan (`domesticmouse`)
*   **Status:** Proposed
*   **Date:** 2026-12-19

--------------------------------------------------------------------------------

## Overview

This design resolves four correctness and protocol-reliability defects reported in [domesticmouse/netloom#60](https://github.com/domesticmouse/netloom/issues/60) across `crates/netloom-cli`, `crates/netloom-core`, and `crates/netloom-gui`. Together, these fixes prevent CLI crashes and misaligned tables on Unicode or ragged query results, eliminate a disconnect race during `batch --save` against a live `netloom-gui` session, stop JLCPCB HTTP-200 error envelopes from silently masking catalog search failures, and close four CLI/MCP reliability gaps (`BrokenPipe` panics, non-finite price strings, repeated HTTP/TLS client construction in `netloom mcp`, and dropped IPC serialization errors).

The changes are grouped into three independent workstreams:

1.  **Workstream A — Protocol & GUI:** Single-round-trip `batch --save`, fail-fast version-skew detection, and explicit partial-failure handling with revision-driven GUI synchronization.
2.  **Workstream B — Parts Client Hardening & Lifecycle:** JLCPCB envelope-structure validation with `tracing::warn!` failover logging, finite-number price filtering, and lazy `PartsClient` reuse in `netloom mcp`.
3.  **Workstream C — CLI Output & Diagnostics:** Display-width table formatting with control-character sanitization, non-panicking `BrokenPipe` handling that preserves command exit status, and full error reporting on IPC envelope serialization failure.

## The Problem

Four separate failure modes affect daily CLI users, shell pipelines, and MCP agents driving Netloom:

1.  **Query table panics and Unicode drift:** `format_query_human` computes column widths with `String::len` (UTF-8 byte length) and indexes `widths[idx]` directly when rendering rows. A row with more cells than `query.columns` panics at runtime, values containing SI units (`Ω`, `µ`) or wide CJK characters misalign columns, and text cells containing newlines, tabs, or other control characters break table rows.
2.  **`batch --save` false-clean race on GUI disconnect:** Both `netloom batch --save` and the MCP `batch` tool send `Request::Batch` and then send a separate `Request::Save` through `dispatch_dual_mode`. If `netloom-gui` closes or switches circuits between the two requests, the second call falls back to headless mode and returns `ok: true, dirty: false`, telling the caller the edits were saved when they were actually lost. Moving `save` into `Request::Batch` removes that second round-trip, but also exposes a GUI partial-failure case: if the batch commits in memory and disk persistence then fails, returning `!resp.ok` currently skips GUI selection pruning and ERC drawer refresh while leaving callers uncertain whether the mutation applied.
3.  **Silent JLCPCB HTTP-200 error envelopes:** `parse_jlcpcb_response` ignores the JSON `"code"` field and defaults missing `data.componentPageInfo.list` to an empty slice. Rate-limit or gateway error responses delivered with HTTP status 200 are treated as valid zero-match searches, preventing `query_with_fallback` from falling back to `jlcsearch`.
4.  **CLI and MCP reliability defects:** Piping CLI output (such as `netloom describe | head -n 5`) panics via `println!` on `BrokenPipe`; `value_as_f64` accepts `"NaN"` and `"Infinity"` strings from external catalog JSON; `NetloomMcpServer` constructs a new `PartsClient` and `ureq::Agent` on every `parts_search` and `parts_datasheet` call; and `try_dispatch_ipc` discards the `serde_json` error when request serialization fails.

## Goals

*   Eliminate index-out-of-bounds panics in `format_query_human` on ragged rows, align Unicode and CJK columns accurately using terminal display width, and escape control characters so every cell renders on a single line.
*   Execute `batch --save` against a live `netloom-gui` session in a single IPC round-trip via `Request::Batch { save: bool }`, removing duplicated follow-up `Request::Save` orchestration from CLI and MCP and failing fast if an older GUI leaves `meta.dirty == true`.
*   Guarantee explicit partial-failure reporting, synchronized GUI selection and ERC drawers, and HUD status feedback when an in-memory batch succeeds in `netloom-gui` and disk saving fails.
*   Detect JLCPCB HTTP-200 non-200 codes and missing `data.componentPageInfo` objects in `parse_jlcpcb_response` so `search()` falls back to `jlcsearch` and emits a `tracing::warn!` event (surfaced on `stderr` when a `stderr` tracing subscriber is configured, as in `netloom mcp`).
*   Handle `BrokenPipe` on CLI stdout without panicking or writing to `stderr` while preserving the command's normal exit status (`exit_ok`: whether `response.ok` and, for `check`, ERC passed).
*   Reject non-finite `f64` strings in `parts.rs::value_as_f64`, lazily reuse a single `PartsClient` across MCP tool calls without eager TLS setup on offline sessions, and include the underlying `{err}` in IPC envelope serialization failures.

## Non-Goals

*   Adding `unicode-width` or HTTP/network dependencies to `netloom-core`.
*   Refactoring unrelated human-text formatters or `format_cell_agent` in `crates/netloom-cli/src/format.rs`.
*   Initializing a global `tracing` subscriber in standalone non-MCP CLI commands.
*   Redesigning `parse_jlcsearch_response` or adding new catalog providers.
*   Making `save_to_disk()` transactional across `circuit.yaml` and `layout.yaml`, adding new `ErrorCode` variants, or rolling back in-memory GUI edits when disk persistence fails.
*   Supporting a second-RTT `Request::Save` fallback for older `netloom-gui` binaries (replaced by a fail-fast post-condition check).
*   Changing CLI subcommand/flag names or MCP tool names.

## Open Questions

None.

## Critical User Journeys (CUJs)

### CUJ 1: Querying a Circuit with Unicode, CJK, Multi-Line Text, or Ragged Rows

*   **Given**: A circuit whose derived in-memory SQLite read projection (`SQLite projection`) contains component values with `Ω`/`µ`, CJK part descriptions, persisted annotation threads (`Review Pin` notes) with newlines/tabs or control characters, or a `QueryResult` whose row length differs from `query.columns.len()`.
*   **When**: A user runs `netloom query "SELECT ..."` in human output mode.
*   **Then**: The CLI renders an aligned single-line-per-row table using terminal display width without panicking, escaping control characters in cells and padding short or extra columns with empty placeholders.

### CUJ 2: Single-Round-Trip `batch --save` Against Live `netloom-gui`

*   **Given**: `netloom-gui` is open on a circuit and listening on its `AF_UNIX` IPC socket.
*   **When**: A user runs `netloom batch --file ops.json --save` or an MCP agent calls `batch` with `save: true`.
*   **Then**: The client sends a single `Request::Batch { ..., save: true }`. If the batch succeeds and disk save succeeds, `netloom-gui` returns `ok: true, meta.dirty: false` and updates the HUD status to indicate the save. If the batch fails validation or optimistic concurrency, `save_to_disk()` does not run. If the batch commits in memory and `save_to_disk()` fails, `netloom-gui` keeps the in-memory commit, refreshes selection, ERC drawers, and HUD status for the new revision, and returns `ok: false` with the new `meta.revision`, `meta.dirty: true`, and an error message stating that the batch applied in memory while disk persistence failed. If an older `netloom-gui` silently ignores `save: true` and returns `ok: true, meta.dirty: true`, the client fails fast with `ErrorCode::Ipc`.

### CUJ 3: Catalog Search Fallback When JLCPCB Returns an HTTP-200 Error Envelope

*   **Given**: The JLCPCB endpoint returns HTTP 200 with `{"code": 429, "message": "too many requests"}` or an envelope missing `data.componentPageInfo`, and `jlcsearch` is reachable.
*   **When**: A user runs `netloom parts search ...` or an MCP agent calls `parts_search`.
*   **Then**: `parse_jlcpcb_response` returns `PartsError::RateLimited` (for `429`) or `PartsError::Network` (for other non-200 codes or missing `componentPageInfo`), `query_with_fallback` emits a `tracing::warn!` event (visible on `stderr` in `netloom mcp`) and falls back to `jlcsearch`, and valid zero-match JLCPCB responses with `list: null`, `list: []`, or omitted `list` still return `Ok(vec![])` without triggering fallback.

### CUJ 4: Piping CLI Output and Reusing `PartsClient` in `netloom mcp`

*   **Given**: A user pipes `netloom describe | head -n 5` or `netloom check | head -n 1`, or runs an MCP session that makes multiple `parts_search` / `parts_datasheet` calls (or no parts calls at all).
*   **When**: `head` closes stdout early, or MCP handles tool requests.
*   **Then**: On `BrokenPipe` (surfaced because Rust ignores `SIGPIPE` by default), `netloom` exits without panicking or printing to `stderr`, returning `0` for `describe` and preserving non-zero exit status if `check` failed ERC. In `netloom mcp`, offline sessions never initialize `PartsClient`/TLS roots, while online sessions initialize `PartsClient` once on first parts call and reuse its connection pool thereafter.

## Technical Plan (Architecture)

### Workstream A: Single-RTT `Request::Batch { save }` and Partial-Failure Contract

1.  **Protocol Schema (`netloom-core`)**:
    *   Extend `Request::Batch` with an optional boolean `save` field (defaulting to `false` on deserialization and omitted on serialization when `false`).
    *   Headless execution ignores `save` because headless batches already persist atomically under `.lock` (`meta.dirty = false`).
2.  **CLI and MCP Callers (`netloom-cli`)**:
    *   Both CLI `netloom batch --save` and MCP `batch` pass `save` inside `Request::Batch` and remove their duplicated post-batch `Request::Save` orchestration.
    *   `try_dispatch_ipc` already distinguishes a closed/mismatched GUI (`NotFound`, `ConnectionRefused`, `CircuitMismatch` -> fall back to `dispatch_headless`) from a mid-request socket drop after `accept()` (EOF / I/O error -> `ErrorCode::Ipc`).
    *   In `dispatch_dual_mode`, add a fail-fast post-condition guard: if `Request::Batch { save: true, .. }` returns `ok: true` in `ExecutionMode::Ipc` with `meta.dirty == true` (version skew against an older `netloom-gui` that ignored `save`), convert the response into an `ErrorCode::Ipc` failure so silent false-clean data loss cannot occur.
3.  **Live GUI Execution & Revision-Driven UI Sync (`netloom-gui`)**:
    *   When `DocumentSession::handle_ipc_request` handles `Request::Batch { save: true, .. }`, it runs the in-memory batch mutation first. If the batch fails, `save_to_disk()` is skipped.
    *   If the batch succeeds and `save` is `true`, `save_to_disk()` runs. On success, `resp.meta.dirty` is cleared (`false`) and the HUD status indicates the save.
    *   If `save_to_disk()` fails after the in-memory commit, `netloom-gui` keeps the commit intact (`revision` incremented, `dirty: true`, undo snapshot preserved), returns `ok: false` with the new `meta.revision`, `meta.dirty: true`, the save error's `ErrorCode`, and a message stating the batch applied in memory while disk persistence failed.
    *   Automated callers can distinguish post-commit save failure from pre-commit batch failure programmatically by checking `!resp.ok && resp.meta.revision > prior_revision && resp.meta.dirty` (retry `save`, not `batch`).
    *   Both selection pruning (`viewport.rs`) and ERC drawer refresh (`app.rs`) trigger whenever `session.circuit.revision` advances—not only on `resp.ok`—and `app.rs` updates the HUD status message on partial failure so the GUI user sees that edits are unsaved.

```mermaid
sequenceDiagram
    participant Caller as CLI / MCP
    participant Dispatch as dispatch_dual_mode
    participant GUI as netloom-gui (DocumentSession)
    participant Disk as CircuitStore (circuit.yaml + layout.yaml)

    Caller->>Dispatch: Request::Batch { expected_revision, ops, save: true }
    alt GUI closed or circuit mismatch (NotFound / ConnectionRefused / CircuitMismatch)
        Dispatch->>Disk: dispatch_headless (atomic transact_with_symbols)
        Disk-->>Caller: ok=true, meta.mode=headless, meta.dirty=false
    else netloom-gui listening on AF_UNIX
        Dispatch->>GUI: Single IPC round-trip (IpcEnvelope)
        alt Socket drops mid-request (EOF / I/O error)
            Dispatch-->>Caller: ok=false, ErrorCode::Ipc
        else GUI processes request
            GUI->>GUI: apply_live_circuit_mutation (rev++, undo, dirty=true)
            alt Batch mutation failed
                GUI-->>Caller: ok=false (save_to_disk skipped)
            else Batch succeeded & save=true
                GUI->>Disk: save_to_disk()
                alt Save succeeded
                    GUI->>GUI: prune selection, refresh ERC, HUD "saved"
                    GUI-->>Dispatch: ok=true, meta.dirty=false
                    Dispatch-->>Caller: ok=true, meta.dirty=false
                else Save failed
                    GUI->>GUI: revision advanced -> prune selection, refresh ERC, HUD "save failed"
                    GUI-->>Caller: ok=false, meta.revision=new_rev, meta.dirty=true
                end
            end
            opt Older GUI ignored save=true (ok=true, meta.dirty=true)
                Dispatch-->>Caller: ok=false, ErrorCode::Ipc (version mismatch)
            end
        end
    end
```

### Workstream B: Parts Client Hardening & Lazy Lifecycle

1.  **JLCPCB Envelope-Structure Validation (`crates/netloom-cli/src/parts.rs`)**:
    Split `parse_jlcpcb_response` into envelope validation followed by item decoding:
    *   Require the top-level JSON payload to be an object; otherwise return `PartsError::Network`.
    *   If `"code"` is present, accept integer `200` or trimmed numeric string `"200"`. Map `429` / `"429"` to `PartsError::RateLimited` (including any non-empty `"message"` or `"msg"` text). Map any other integer, non-numeric string, `null`, or unexpected JSON type to `PartsError::Network` with any `"message"` / `"msg"` text.
    *   Require `data` and `data.componentPageInfo` to be JSON objects; otherwise return `PartsError::Network` naming the unexpected schema.
    *   Inside `componentPageInfo`, accept `list` as an array (decode items), `null`, or omitted (valid zero-match result); reject any other JSON type as `PartsError::Network`.
    *   In `query_with_fallback`, emit a `tracing::warn!` event before falling back to `jlcsearch` so failovers surface on `stderr` when a `stderr` subscriber is configured (as in `netloom mcp`).
2.  **Finite `f64` Filtering (`crates/netloom-cli/src/parts.rs`)**:
    Filter the result of `value_as_f64` to finite numbers so `"NaN"`, `"inf"`, `"-inf"`, and `"Infinity"` from external catalog JSON decode to `None`.
3.  **Lazy Shared `PartsClient` (`crates/netloom-cli/src/mcp.rs`)**:
    Store a shared, lazily initialized `PartsClient` (`Arc<OnceLock<PartsClient>>`) on `NetloomMcpServer` (lock-free after initialization because `ureq::Agent` is `Send + Sync`). Offline MCP sessions and tests that never invoke `parts_*` pay zero OS TLS verifier cost and do not snapshot endpoint env vars early.

```text
JLCPCB HTTP 200 body
   |
   v
parse_jlcpcb_response()
   |-- top-level not Object ---------------> Err(Network) ----+
   |-- "code" present & == 429 / "429" ----> Err(RateLimited) +--> tracing::warn! --> query_jlcsearch()
   |-- "code" present & != 200 / "200" ----> Err(Network) ----+
   |-- data.componentPageInfo not Object --> Err(Network) ----+
   |-- list is Null or absent -------------> Ok(vec![])
   |-- list is Array ----------------------> Ok(decoded items, finite f64 prices)
   +-- list is other type -----------------> Err(Network) ----> tracing::warn! --> query_jlcsearch()
```

### Workstream C: CLI Output & Diagnostics

1.  **Display-Width Query Table Formatting (`crates/netloom-cli`)**:
    *   Add `unicode-width` to `crates/netloom-cli/Cargo.toml` only (keeping `netloom-core` free of display dependencies).
    *   In `format_cell_human`, sanitize all control characters (`\t` -> space, `\n` -> `\n` escaped, `\r` -> `\r` escaped, any other `char::is_control()` via `escape_default()`) so every cell renders on a single line and ANSI escape sequences (`\x1b`) are neutralized. `format_cell_agent` remains unchanged per Non-Goals.
    *   In `format_query_human`, compute column count as `max(columns.len(), max_row_len)`, treat `col_count == 0` as empty (`"(0 rows)"`), measure display widths with `unicode-width`, and pad every header and cell manually with saturating ASCII spaces across `0..col_count`.
2.  **`BrokenPipe` Stdout Handling (`crates/netloom-cli/src/main.rs`)**:
    *   All CLI subcommand output routes through the single `println!("{rendered}")` call site in `run()`. Replace it with a locked `writeln!` helper that ignores `io::ErrorKind::BrokenPipe` without writing to `stderr` and falls through to the existing `exit_ok` evaluation.
3.  **IPC Envelope Serialization Error (`crates/netloom-cli/src/dispatch.rs`)**:
    *   Preserve and include the `serde_json` error message in `IpcAttempt::TransportError` when serializing `IpcEnvelope` fails.

## Alternatives Considered

### Alternative A: Two-Step `Batch` + IPC-Only `Save` Helper in `dispatch.rs`

*   **Pros**: Confines all changes to `crates/netloom-cli` with no wire-format changes in `netloom-core` or `netloom-gui`.
*   **Cons**: Leaves the two-RTT disconnect window open; if `netloom-gui` closes or switches circuits between `Batch` and `Save`, the caller receives `ErrorCode::Ipc` without knowing whether the batch was applied or persisted.
*   **Reason for Rejection**: Changing the wire format is acceptable, and single-RTT `Request::Batch { save: bool }` eliminates the disconnect race directly.

### Alternative B: Place `save: bool` on `IpcEnvelope` Instead of `Request::Batch`

*   **Pros**: Keeps `netloom_core::protocol::Request` persistence-agnostic, avoids updating `Request::Batch` struct literals in tests, and applies uniformly to any mutating IPC request (`Batch`, `ReviewPin`).
*   **Cons**: Splits save intent away from `Request::Batch` onto the transport envelope and requires threading a `save` option through `dispatch_dual_mode`.
*   **Reason for Rejection**: Putting `save: bool` on `Request::Batch` mirrors CLI `netloom batch --save` and MCP `BatchParams::save` directly without changing `dispatch_dual_mode`'s signature.

### Alternative C: Keep a Second-RTT `Request::Save` Fallback or Add `deny_unknown_fields` for Mixed-Version GUIs

*   **Pros**: A second-RTT fallback saves against older GUIs; `#[serde(deny_unknown_fields)]` rejects unknown fields at the parser.
*   **Cons**: A second-RTT fallback retains the legacy two-step orchestration path; `deny_unknown_fields` breaks wire forward-compatibility for every future optional protocol field.
*   **Reason for Rejection**: A 4-line fail-fast post-condition check in `dispatch_dual_mode` (`if save && resp.ok && resp.meta.dirty`) prevents silent data loss with zero extra round-trips while keeping `Request` open to future optional fields.

### Alternative D: Roll Back In-Memory GUI State on `save_to_disk()` Failure

*   **Pros**: Makes common disk errors (permissions, read-only path, lock error) all-or-nothing and directly retryable when `circuit.yaml` has not yet been written.
*   **Cons**: Adds rollback state-management complexity in `session.rs` and still requires a partial-failure path whenever `circuit.yaml` writes successfully and `layout.yaml` subsequently fails.
*   **Reason for Rejection**: Keeping the in-memory commit with explicit partial-failure reporting and revision-driven GUI sync matches interactive `Cmd+S` behavior without two-file rollback logic that cannot undo partial `circuit.yaml`/`layout.yaml` writes.

### Alternative E: Dependency-Free `chars().count()` in `format_query_human`

*   **Pros**: Fixes single-column multi-byte symbols (`Ω`, `µ`, `±`) with zero new crate dependencies and keeps `{cell:<width$}`.
*   **Cons**: Still misaligns double-width CJK characters (common in JLCPCB/LCSC part descriptions) and combining marks.
*   **Reason for Rejection**: Accurate terminal column alignment for CJK and combining characters justifies adding `unicode-width` to `crates/netloom-cli`.

### Alternative F: Leave `format_cell_human` Control Characters Verbatim

*   **Pros**: Smaller diff; leaves existing cell text rendering unchanged.
*   **Cons**: `unicode-width` measures control characters as width `0`, so multi-line SQLite text cells (such as Review Pin notes) and ANSI escape sequences break table alignment or inject terminal controls.
*   **Reason for Rejection**: Escaping control characters inline keeps human tables single-line, aligned, and safe from terminal escape injection without adding dependencies.

### Alternative G: Code-Only or Strict-Schema Validation in `parse_jlcpcb_response`

*   **Pros**: Code-only never triggers fallback on unusual `200` shapes; strict-schema rejects any missing `"code"` or `null` list.
*   **Cons**: Code-only still swallows WAF/proxy JSON bodies lacking `"code"` or schema-drifted `200` payloads; strict-schema triggers false fallbacks on legitimate `list: null` zero-match responses and breaks minimal test fixtures that omit `"code"`.
*   **Reason for Rejection**: Envelope-structure validation catches both non-200 codes and missing `data.componentPageInfo` while preserving valid `list: null`, `list: []`, and omitted `list` zero-match results.

### Alternative H: Always Exit `0` (`ExitCode::SUCCESS`) on `BrokenPipe`

*   **Pros**: Guarantees exit `0` whenever a downstream pipeline command closes stdout early.
*   **Cons**: Masks non-zero ERC failures or error responses when commands like `netloom check` are piped to `head`.
*   **Reason for Rejection**: Ignoring `BrokenPipe` on stdout write and falling through to `exit_ok` exits `0` for passing commands while preserving failure codes in scripts and CI.

--------------------------------------------------------------------------------

## Risks & Mitigations

*   **Partial-failure retry hazard (`batch --save`):** If `save_to_disk()` fails after the in-memory commit, a caller that retries `batch` without `expected_revision` could duplicate non-idempotent operations.
    *   *Mitigation:* Return the incremented `meta.revision`, `meta.dirty = true`, and an explicit message stating the batch applied in memory; document the programmatic check (`!resp.ok && resp.meta.revision > prior_revision && resp.meta.dirty` -> retry `save`).
*   **Non-atomic two-file disk write (`circuit.yaml` + `layout.yaml`):** `save_to_disk()` writes `circuit.yaml` then `layout.yaml` sequentially.
    *   *Mitigation:* Keep the in-memory commit intact on save failure so memory never diverges backward from an already-written `circuit.yaml`.
*   **Mixed-version CLI -> older `netloom-gui`:** An older GUI silently ignores `"save": true` and returns `ok: true, meta.dirty: true`.
    *   *Mitigation:* Fail-fast post-condition check in `dispatch_dual_mode` returns `ErrorCode::Ipc` whenever `Request::Batch { save: true, .. }` succeeds in IPC mode with `meta.dirty == true`.
*   **Terminal injection / alignment drift in `format_query_human`:** External catalog descriptions or Review Pin notes may contain ANSI escapes (`\x1b`) or control characters.
    *   *Mitigation:* Escape all `char::is_control()` characters inline in `format_cell_human` before measuring display width.
*   **`OnceLock<PartsClient>` lifetime in long-running `netloom mcp` processes:** `PartsConfig::from_env()` and OS TLS trust roots are initialized once per MCP server process and block concurrent first-call threads on Tokio's blocking pool during initial setup.
    *   *Mitigation:* Acceptable for stdio MCP sessions (env vars do not change mid-process, and initialization runs once per session); keep initialization inside `spawn_blocking` so async I/O threads are never blocked.
*   **Asymmetric `jlcsearch` error handling:** If JLCPCB fails over to `jlcsearch` and `jlcsearch` itself returns an HTTP-200 error object, `parse_jlcsearch_response` still treats it as 0 matches.
    *   *Mitigation:* Documented as a tracked follow-up in Future Improvements to keep Issue #60 bounded.

## Non-Functional Requirements

*   **Performance & Latency:** Lazy `Arc<OnceLock<PartsClient>>` initialization in `NetloomMcpServer` eliminates OS TLS trust-root loading on offline MCP sessions while reusing the `ureq::Agent` connection pool across `parts_search` and `parts_datasheet` calls.
*   **Observability:** `query_with_fallback` emits a `tracing::warn!` event on JLCPCB failover (surfaced on `stderr` when a `stderr` tracing subscriber is configured, as in `netloom mcp`), without writing to `stdout` JSON-RPC frames.
*   **Wire & Crate Boundaries:** `Request::Batch::save` uses `#[serde(default, skip_serializing_if = "std::ops::Not::not")]` to omit `"save"` when `false`. `unicode-width` is added only to `crates/netloom-cli` so `netloom-core` stays free of display dependencies.

## Future Improvements

*   **Symmetric `jlcsearch` envelope check:** Apply minimal error-envelope detection to `parse_jlcsearch_response` (`crates/netloom-cli/src/parts.rs`) so HTTP-200 error objects from `jlcsearch` do not silently decode as 0 matches.
*   **GUI IPC response serialization logging:** Log `serde_json::to_string(&response)` errors in `crates/netloom-gui/src/ipc.rs` rather than silently breaking the connection.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

The implementation is partitioned into three incremental phases matching Workstreams A, B, and C. Each phase leaves the workspace buildable and testable.

### Phase 1: Single-RTT `Request::Batch { save }` & GUI Partial-Failure Sync (Workstream A)

#### 1. `crates/netloom-core/src/protocol.rs` (Modify)

*   **Type / Scope**: Core Protocol Schema
*   **Proposed Changes**: Add `#[serde(default, skip_serializing_if = "std::ops::Not::not")] save: bool` to `Request::Batch` with a doc comment explaining that `save: true` persists the circuit to disk in the same IPC request after applying the batch in Live GUI IPC mode (and is a no-op in headless mode, which always persists).

#### 2. `crates/netloom-core/src/engine.rs` (Modify)

*   **Type / Scope**: Core Protocol Engine & Unit Tests
*   **Proposed Changes**: Update the `Request::Batch { expected_revision, ops, .. }` match arm in `execute_with_symbols` to ignore `save`. Add `save: false` to any `Request::Batch` test literal in `engine.rs`.

#### 3. `crates/netloom-core/src/viewport.rs` (Modify)

*   **Type / Scope**: Core Viewport Unit Tests
*   **Proposed Changes**: Add `save: false` to the `Request::Batch` literal in unit tests.

#### 4. `crates/netloom-gui/src/session.rs` (Modify)

*   **Type / Scope**: Live GUI Document Session & Unit Tests
*   **Proposed Changes**:
    *   In `DocumentSession::handle_ipc_request`, match `request @ Request::Batch { save, .. }` (using an `@`-binding so `request` can still be moved) and execute `apply_live_circuit_mutation(request, "batch edit")`.
    *   When `resp.ok && save`, call `self.save_to_disk()`:
        *   On `Ok(_)`: update `resp.meta.dirty = self.is_dirty()` (`false`) and return `resp`.
        *   On `Err(err)`: keep the in-memory commit intact (`revision` incremented, `dirty: true`, undo snapshot retained) and return `Response::failure_payload` with `ResponseMeta { mode: ExecutionMode::Ipc, revision: self.circuit.revision, dirty: self.is_dirty() }`, the save error's `ErrorCode`, and message `"batch applied in memory (rev {rev}), but saving to disk failed: {err}"`.
    *   Add unit tests covering:
        1.  `Request::Batch { save: true }` success clearing `dirty` and writing disk files.
        2.  `Request::Batch { save: true }` failing validation without calling `save_to_disk()`.
        3.  `Request::Batch { save: true }` succeeding in memory while `save_to_disk()` fails (using a portable, root-safe fault injection such as replacing `store.paths().circuit_yaml` with a directory), verifying incremented `revision`, `dirty: true`, and the partial-failure message.

#### 5. `crates/netloom-gui/src/viewport.rs` (Modify)

*   **Type / Scope**: Live GUI IPC Viewport Dispatcher & Unit Tests
*   **Proposed Changes**:
    *   In `handle_live_ipc_wire_request`, record `before_revision = session.circuit.revision` before calling `session.handle_ipc_request(other)` and run `selection.prune_for_circuit(&session.circuit)` whenever `resp.ok || session.circuit.revision != before_revision`.
    *   Add a unit test selecting a component/unit, issuing `Request::Batch { save: true }` that removes it while `save_to_disk()` fails, and asserting `!resp.ok`, `session.circuit.revision > before_revision`, and pruned selection.

#### 6. `crates/netloom-gui/src/app.rs` (Modify)

*   **Type / Scope**: GPUI Main View IPC Handler
*   **Proposed Changes**:
    *   In `SchematicView::handle_ipc_wire_request`, record `before_revision = self.session.circuit.revision` before calling `handle_live_ipc_wire_request` and call `self.drawers.refresh_erc(&self.session.circuit)` whenever `self.session.circuit.revision != before_revision` (removing the duplicate `refresh_erc` call inside `Some(ResponseData::Batch(..))`).
    *   When `resp.ok` and `ResponseData::Batch(batch)` has `!resp.meta.dirty`, set `self.status_message` to `"Live IPC batch ({n} op{s}, rev {rev}, saved) — Cmd+Z to undo"`.
    *   When `!resp.ok && self.session.circuit.revision != before_revision`, set `self.status_message` to `"Live IPC batch applied in memory (rev {rev}), save failed"`.

#### 7. `crates/netloom-gui/src/drawers.rs` (Modify)

*   **Type / Scope**: GUI Drawer Actions
*   **Proposed Changes**: Add `save: false` to the `Request::Batch` literal constructed by drawer mutation actions.

#### 8. `crates/netloom-cli/src/dispatch.rs` (Modify — Workstream A Guard)

*   **Type / Scope**: Dual-Mode IPC/Headless Dispatcher & Unit Tests
*   **Proposed Changes**:
    *   In `dispatch_dual_mode`, track `let save_requested = matches!(request, Request::Batch { save: true, .. });`. When `try_dispatch_ipc` returns `IpcAttempt::Responded(resp)` with `save_requested && resp.ok && resp.meta.mode == ExecutionMode::Ipc && resp.meta.dirty`, return `Response::failure_payload(resp.meta, ErrorPayload { code: ErrorCode::Ipc, message: "batch applied in memory, but target netloom-gui did not save (version mismatch); restart netloom-gui or run netloom save".to_owned(), expected_revision: None, actual_revision: None })`.
    *   Add a unit/integration test verifying the fail-fast `ErrorCode::Ipc` response when a mock GUI returns `ok: true, dirty: true` for `Request::Batch { save: true }`.

#### 9. `crates/netloom-cli/src/main.rs` and `crates/netloom-cli/src/mcp.rs` (Modify — Workstream A Callers)

*   **Type / Scope**: CLI Entrypoint & MCP Server
*   **Proposed Changes**:
    *   In `crates/netloom-cli/src/main.rs`: set `save: args.save` inside `parse_batch_request` (`main.rs:189`), delete the duplicated post-batch `Request::Save` block, and remove the unused `ExecutionMode` import.
    *   In `crates/netloom-cli/src/mcp.rs`: in `NetloomMcpServer::batch`, construct `Request::Batch { expected_revision, ops, save: params.save }` and delegate directly to `self.dispatch(params.circuit.as_deref(), request)`, removing the duplicated `spawn_blocking` and follow-up `Request::Save` block.

#### 10. Existing Core, GUI, and CLI Integration Tests & Docs for Workstream A (Modify)

*   **Files**:
    *   `crates/netloom-core/tests/protocol_engine.rs`, `sqlite_projection.rs`, `erc_and_review_pins.rs`, `symbol_lockfile.rs`
    *   `crates/netloom-gui/tests/hud_palette_drawers.rs`, `fsevents_watcher.rs`, `phase3_agy_gate.rs`, `live_ipc_roundtrip.rs`
    *   `crates/netloom-cli/tests/dual_mode_ipc_cli.rs`, `mcp_stdio.rs`
    *   `crates/netloom-cli/src/README.md`, `crates/netloom-gui/src/README.md`
*   **Type / Scope**: Integration Tests & Directory Documentation
*   **Proposed Changes**:
    *   Add `save: false` to existing `Request::Batch` literals across core and GUI tests.
    *   In `protocol_engine.rs`, add a serialization test verifying `save: false` omits `"save"` and omitted `"save"` deserializes as `false`.
    *   In `live_ipc_roundtrip.rs`, add a single-RTT `Request::Batch { save: true }` test verifying disk persistence and `meta.dirty == false` in one IPC call.
    *   In `dual_mode_ipc_cli.rs` and `mcp_stdio.rs`, update mock IPC servers to handle `Request::Batch { save: true, .. }` in one round-trip, assert `batch --save` sends only one IPC request, verify that dropping the IPC socket mid-request (EOF after `accept()`) returns `ErrorCode::Ipc` without headless fallback, and update `MockLiveGui::handle` (`mcp_stdio.rs:378-390`, test at `:964`) to honor `self.fail_next_save` inside `Request::Batch { save: true, .. }` returning the partial-failure `ErrorCode::Io` response (incremented revision, `dirty: true`).
    *   Update `crates/netloom-cli/src/README.md` and `crates/netloom-gui/src/README.md` to document single-RTT `Request::Batch { save: true }` and revision-driven GUI sync.

*   **Phase 1 Checkpoint**: `cargo build --workspace --all-targets && cargo nextest run --workspace`

---

### Phase 2: Parts Client Hardening & Lazy Lifecycle (Workstream B)

#### 11. `crates/netloom-cli/src/parts.rs` (Modify)

*   **Type / Scope**: JLCPCB/LCSC Parts Client & Unit Tests
*   **Proposed Changes**:
    *   In `parse_jlcpcb_response`:
        1.  Require top-level JSON to be `Value::Object`; otherwise return `PartsError::Network`.
        2.  If `"code"` is present, accept integer `200` or trimmed numeric string `"200"`. Extract optional non-empty `"message"` or `"msg"` text. Map `429`/`"429"` to `PartsError::RateLimited`, and all other codes or non-integer/non-numeric-string/null values to `PartsError::Network`.
        3.  Require `data` and `data.componentPageInfo` to be JSON objects; otherwise return `PartsError::Network`.
        4.  Accept `componentPageInfo.list` as `Value::Array` (decode items), `Value::Null`, or absent (`Ok(vec![])`), and reject other types as `PartsError::Network`.
    *   In `query_with_fallback`, emit `tracing::warn!(%primary_err, "jlcpcb catalog query failed; falling back to jlcsearch")` before calling `query_jlcsearch`.
    *   In `value_as_f64`, apply a single `.filter(|v| v.is_finite())` to the result of the `match` expression (avoiding an untestable branch on `Value::Number` under `cargo-mutants`).
    *   Add unit tests for HTTP-200 `"code": 429`, `"code": "429"`, `"code": 500`, non-numeric `"code"`, missing `data.componentPageInfo`, `list: null`, invalid `list` type, and `"NaN"`/`"Infinity"`/`"-inf"` in `value_as_f64`.

#### 12. `crates/netloom-cli/src/mcp.rs` (Modify — Workstream B Lifecycle)

*   **Type / Scope**: MCP Stdio Server & Unit Tests
*   **Proposed Changes**:
    *   Add `parts_client: Arc<OnceLock<PartsClient>>` to `NetloomMcpServer` (initialized as `Arc::new(OnceLock::new())` in `NetloomMcpServer::new`).
    *   In `parts_search` and `parts_datasheet`, clone `self.parts_client` into `spawn_blocking` and resolve via `parts_client.get_or_init(|| PartsClient::new(PartsConfig::from_env()))`.
    *   Add a unit test verifying `server.parts_client.get().is_none()` immediately after `NetloomMcpServer::new(...)` and after non-parts calls, and `is_some()` (reusing the same instance) after `parts_search` / `parts_datasheet`.

#### 13. `crates/netloom-cli/tests/parts_cli.rs` (Modify)

*   **Type / Scope**: Parts CLI Integration Tests
*   **Proposed Changes**: Add an integration test confirming JLCPCB HTTP-200 error envelopes (`{"code": 429, ...}` and missing `componentPageInfo`) trigger `jlcsearch` fallback.

*   **Phase 2 Checkpoint**: `cargo nextest run -p netloom-cli`

---

### Phase 3: CLI Output & Diagnostics (Workstream C)

#### 14. `crates/netloom-cli/Cargo.toml` and `Cargo.lock` (Modify)

*   **Type / Scope**: Crate Dependencies & Lockfile
*   **Proposed Changes**: Add `unicode-width = "0.2"` under `[dependencies]` in `crates/netloom-cli/Cargo.toml` and update `Cargo.lock`.

#### 15. `crates/netloom-cli/src/format.rs` (Modify)

*   **Type / Scope**: CLI Human Output Formatter & Unit Tests
*   **Proposed Changes**:
    *   In `format_cell_human`, escape all control characters in `QueryValue::Text`: `\t` -> `" "`, `\n` -> `"\\n"`, `\r` -> `"\\r"`, and any other `c.is_control()` via `c.escape_default()`. Leave `format_cell_agent` unchanged.
    *   Add a `push_padded_cell(out: &mut String, text: &str, col_width: usize)` helper that writes `text` followed by `col_width.saturating_sub(UnicodeWidthStr::width(text))` ASCII spaces.
    *   In `format_query_human`, compute `col_count = query.columns.len().max(max_row_len)`, update the early return from `if query.columns.is_empty()` to `if col_count == 0`, compute display widths with `UnicodeWidthStr::width`, and render header, `-+-` separator, and every data row across `0..col_count` (using `""` for missing headers or short trailing cells) via `push_padded_cell`.
    *   Add unit tests covering `Ω`/`µ`, double-width CJK strings, combining marks, `\n`/`\r`/`\t`/ANSI ESC (`\x1b`) in text cells, ragged rows wider than `query.columns`, ragged rows shorter than `query.columns`, and empty `columns` with non-empty `rows`.

#### 16. `crates/netloom-cli/src/main.rs` and `crates/netloom-cli/src/dispatch.rs` (Modify — Workstream C)

*   **Type / Scope**: CLI Stdout & IPC Error Diagnostics
*   **Proposed Changes**:
    *   In `crates/netloom-cli/src/main.rs`: import `std::io::Write`, extract `write_stdout_line(writer: &mut impl Write, line: &str) -> io::Result<()>` mapping `io::ErrorKind::BrokenPipe` to `Ok(())`, replace `println!("{rendered}")` with `write_stdout_line(&mut io::stdout().lock(), &rendered)?` (falling through to `exit_ok`), and add unit tests verifying `BrokenPipe` returns `Ok(())` while other I/O errors propagate.
    *   In `crates/netloom-cli/src/dispatch.rs`: replace `let Ok(mut payload) = serde_json::to_string(&envelope) else` with `match serde_json::to_string(&envelope)` so the `Err(err)` arm returns `IpcAttempt::TransportError(format!("failed to serialize IPC request envelope: {err}"))`.

*   **Phase 3 Checkpoint**: `cargo nextest run -p netloom-cli`

### Verification Plan

*   **Compilation/Build**: `cargo build --workspace --all-targets`
*   **Unit & Integration Tests**: `cargo nextest run --workspace` (or `cargo test --workspace`) covering all new unit and integration tests in `format.rs`, `parts.rs`, `main.rs`, `mcp.rs`, `dispatch.rs`, `session.rs`, `viewport.rs`, `protocol_engine.rs`, `live_ipc_roundtrip.rs`, `dual_mode_ipc_cli.rs`, `mcp_stdio.rs`, and `parts_cli.rs`.
*   **Static Analysis & Linting**: `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all -- --check` (ensuring `unsafe_code = "forbid"`, `missing_docs = "warn"`, and pedantic lints pass).
*   **Manual / Pipeline Verification**: Verify `netloom describe | head -n 1` exits `0` with empty `stderr`, and `netloom check | head -n 1` on a circuit with ERC errors exits non-zero with empty `stderr`.

--------------------------------------------------------------------------------

*Drafted with EGM*
