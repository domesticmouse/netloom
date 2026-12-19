# Harden `netloom-gui` `AF_UNIX` IPC Server (Issue #58)

*   **Author:** Brett Morgan (`@domesticmouse`)
*   **Status:** Proposed
*   **Date:** 2026-12-19

--------------------------------------------------------------------------------

## Overview

`netloom-gui` exposes a single-instance local `AF_UNIX` NDJSON IPC server (`crates/netloom-gui/src/ipc.rs`) so local tools (`netloom-cli` and `netloom mcp`) can query and edit the open circuit live. This design hardens that server against accidental client bugs, filesystem permission side effects, lifecycle leaks, and obscured bind errors for a single-user desktop environment.

## The Problem

Four reliability and safety defects exist in `crates/netloom-gui/src/ipc.rs` (tracked in [domesticmouse/netloom#58](https://github.com/domesticmouse/netloom/issues/58)):

1.  **Unbounded line reads risk OOM:** `handle_ipc_connection` calls `BufReader::read_line` with no byte limit. A buggy or corrupt local client streaming bytes without a trailing `\n` can grow the line buffer until `netloom-gui` runs out of memory.
2.  **Existing parent directories have their permissions overwritten to `0o700`:** `bind_single_instance_listener` calls `let _ = fs::set_permissions(parent, 0o700)` on every bind, even when `parent` already exists. Passing `--ipc-socket ~/ipc.sock` or `--ipc-socket /tmp/ipc.sock` silently changes the permissions of the user's home directory or `/tmp` and hides permission errors. Nearby stale-socket cleanup (`let _ = fs::remove_file(&sock_path)`) also discards non-`NotFound` filesystem errors.
3.  **Detached accept and connection loops leak fds and die on transient errors:** `start_gpui_ipc_server` detaches the `UnixListener::accept` loop instead of owning it in `IpcRuntime`, keeping the listening fd open after `IpcRuntime` drops. Active or idle client connection tasks are also detached with no shutdown signal, and any transient `accept()` error (such as `ECONNABORTED` or `EMFILE`) exits the `while let Ok(...)` loop permanently, leaving `netloom-gui` unable to accept IPC connections for the rest of the session.
4.  **Error source chain is lost:** `IpcBindError` has an empty `impl std::error::Error` block, hiding the underlying `std::io::Error` from `Error::source()` and error-reporting chains such as `anyhow`.

## Goals

*   **Bound per-line memory:** Reject NDJSON lines exceeding `MAX_IPC_LINE_BYTES` (16 MiB, counting raw wire bytes including `\n`) and invalid UTF-8 lines without buffering bytes past the cap, attempting to write a best-effort `ErrorCode::Validation` response before closing the connection.
*   **Preserve existing directory permissions:** Create missing socket parent directories with mode `0o700` and leave already-existing parent directories (`~`, `/tmp`, `~/Library/Application Support`) untouched. Surface directory creation errors and non-`NotFound` stale-socket removal errors via `IpcBindError::Io`.
*   **Deterministic server and connection teardown:** Dropping `IpcRuntime` synchronously closes the shutdown broadcast channel (signaling all idle client tasks to wake and exit asynchronously), cancels the accept loop and foreground dispatcher tasks, and then unlinks `ipc.sock` and releases `ipc.lock`.
*   **Recover from transient `accept()` errors:** Continue serving after transient errors (`ECONNABORTED`, `EINTR`, `WouldBlock`, `ConnectionReset`) and retry fd-exhaustion or unrecognized errors with capped exponential backoff and rate-limited `stderr` logging, while exiting on fatal listener errors.
*   **Preserve error chains:** Expose the wrapped `std::io::Error` from `IpcBindError::source()`.
*   **Deterministic test coverage:** Verify exact byte-cap boundaries, unterminated overflow, invalid UTF-8 handling, existing parent directory permission preservation, `IpcBindError::source()`, `accept()` error classification, and shutdown-channel / lockfile teardown via sandbox-safe unit tests and live `AF_UNIX` integration tests.

## Non-Goals

*   **Adversarial multi-user local peer security:** No `SO_PEERCRED`/`LOCAL_PEERCRED` peer checks, `/tmp` symlink-race defenses, or `ipc.lock` `0o600` tightening. The threat model is accidental bugs from the user's own local `netloom-cli` and `netloom mcp` processes.
*   **Client-side response size caps or async duplex clients:** `netloom-cli` and `netloom mcp` response-line reading and synchronous `write_all`-then-`read_line` behavior are out of scope.
*   **Concurrent connection limits, write timeouts, or idle timeouts:** No global max-connection cap, per-write timeout, or per-connection inactivity timer.
*   **Persistent-connection buffer shrinking:** `netloom-cli` opens a fresh `UnixStream` per command and closes it immediately, so per-connection buffer-capacity shrinking is omitted as unnecessary complexity.
*   **New runtime or logging dependencies:** No `tokio`, `async-io`, `libc`, `tracing`, or `log` dependencies added to `netloom-gui` (only `thiserror.workspace = true`, which is already in the workspace).

## Open Questions

None. All architectural and behavioral decisions were resolved during brainstorming and review.

## Critical User Journeys (CUJs)

### CUJ 1: Buggy Local Client Sends an Oversized or Unterminated Line

*   **Given:** `netloom-gui` is running with its `AF_UNIX` IPC server bound and accepting requests.
*   **When:** A buggy `netloom-cli` or `netloom mcp` client streams more than 16 MiB without a newline (or sends a line containing invalid UTF-8).
*   **Then:** The server stops reading once the 16 MiB byte limit is exceeded, does not buffer bytes past the cap, attempts to write a best-effort `ErrorCode::Validation` NDJSON response, and closes that client's socket. Subsequent valid clients continue to be served normally.

### CUJ 2: User Launches `netloom-gui` with `--ipc-socket` Inside an Existing Directory

*   **Given:** A user runs `netloom-gui --ipc-socket ~/ipc.sock` or `--ipc-socket /tmp/ipc.sock`, where the parent directory already exists with its own permissions (e.g., `0o755` or `0o1777`).
*   **When:** `bind_single_instance_listener` initializes the socket path.
*   **Then:** `ipc.sock` is created with `0o600` permissions, and the existing parent directory's permissions are unchanged. If the socket path instead points into a non-existent subdirectory, the newly created directory gets mode `0o700`.

### CUJ 3: Transient `accept()` Error Occurs During a Session

*   **Given:** `netloom-gui` is serving live IPC requests when the OS briefly returns a transient error from `accept()` (e.g., `ECONNABORTED` or temporary `EMFILE` fd exhaustion).
*   **When:** The accept loop handles the error.
*   **Then:** The loop does not terminate. On immediate-retry errors it retries immediately; on fd-exhaustion errors it backs off starting at `50 ms` (doubling up to `2 s`, resetting on the next accepted connection) and logs a rate-limited message to `stderr`. Once the transient condition clears, new `netloom-cli` and `netloom mcp` connections succeed without restarting `netloom-gui`.

### CUJ 4: `IpcRuntime` Is Dropped

*   **Given:** An active `IpcRuntime` is accepting connections and one or more clients hold open idle sockets.
*   **When:** `IpcRuntime` is dropped (on application exit or in an integration test).
*   **Then:** `IpcRuntime::drop` synchronously closes the shutdown channel (waking idle client tasks to close their sockets asynchronously), cancels the accept loop and foreground dispatcher tasks, and then unlinks `ipc.sock` and releases `ipc.lock`. Idle connected clients observe EOF without sending any bytes.

### CUJ 5: Socket Bind Fails with an I/O Error

*   **Given:** Binding the IPC socket fails due to an OS I/O error (e.g., read-only directory or permission denied on stale socket removal).
*   **When:** Callers inspect the returned `IpcBindError` through `std::error::Error::source()` or `anyhow::Error::chain()`.
*   **Then:** The underlying `std::io::Error` is exposed in the error source chain.

## Technical Plan (Architecture)

All production changes live in `crates/netloom-gui/src/ipc.rs` and `crates/netloom-gui/Cargo.toml` (adding `thiserror.workspace = true`). No new third-party crates are added to the workspace.

### Architecture & Shutdown Flow

```text
IpcRuntime (GPUI Global) — fields dropped in strict declaration order:
  1. _shutdown_tx: async_channel::Sender<()>  ──drop (sync)──▶ closes channel; detached client tasks wake & close sockets async
  2. _accept_task: Task<()>                   ──drop (sync)──▶ cancels listener.accept(), closes listening fd
  3. _dispatcher_task: Task<()>               ──drop (sync)──▶ drops rx<IpcCommand>, stops foreground dispatcher loop
  4. lock: IpcSocketLock                      ──drop (sync)──▶ unlinks ipc.sock, releases ipc.lock fd

Connection Lifecycle (per accepted UnixStream):
  shutdown_rx.recv()  ──┐ (FIRST arg — takes priority under left-biased or)
                        ├── futures_lite::future::or ──▶ on shutdown: break & drop stream
  read_bounded_line() ──┘
        │
        ├─ Err(_)             ──▶ break & drop stream
        ├─ LineRead::Eof      ──▶ break & drop stream
        ├─ LineRead::TooLong  ──▶ write best-effort ErrorCode::Validation, flush, break (no drain)
        └─ LineRead::Line     ──▶ str::from_utf8
                                    ├─ Err ──▶ write best-effort ErrorCode::Validation, flush, break
                                    └─ Ok  ──▶ trim
                                                 ├─ empty ──▶ continue
                                                 └─ serde_json::from_str::<WireRequest>
                                                      ├─ Err ──▶ write ErrorCode::Validation, continue
                                                      └─ Ok  ──▶ tx.send(IpcCommand) -> reply_rx.await
                                                                   ├─ dispatcher closed ──▶ write ErrorCode::Ipc, flush, break
                                                                   └─ Ok(resp)          ──▶ write resp, flush, continue
```

### 1. Bounded NDJSON Line Reader

*   Replace `BufReader::read_line(&mut String)` with a byte-based async helper (`read_bounded_line`) that reads chunks via `AsyncBufReadExt::fill_buf()` / `consume()` (retrying `io::ErrorKind::Interrupted`), scans for `b'\n'`, and enforces `MAX_IPC_LINE_BYTES` (16 MiB raw wire bytes including `\n`).
*   Return a three-way outcome (`Eof`, `Line`, `TooLong`) so UTF-8 decoding runs only on complete lines `<= MAX_IPC_LINE_BYTES` and multi-byte UTF-8 characters straddling the cap are reported as `TooLong` rather than `InvalidData`.
*   On `TooLong` or invalid UTF-8, attempt to write a best-effort `ErrorCode::Validation` response, flush, and immediately close the connection without draining unread bytes from the socket.
*   Preserve existing behavior for blank/whitespace-only valid UTF-8 lines (`continue`) and transport `Err(_)` (`break`).

### 2. Non-Destructive Parent Directory Creation & Stale Socket Cleanup

*   Remove the unconditional post-hoc `fs::set_permissions(parent, 0o700)` call from `bind_single_instance_listener`, relying on `DirBuilder::new().recursive(true).mode(0o700).create(parent)` so only newly created directories receive `0o700` while existing directories (`~`, `/tmp`, `~/Library/Application Support`) are untouched.
*   Propagate any `fs::remove_file(&sock_path)` error whose `kind()` is not `io::ErrorKind::NotFound` via `IpcBindError::Io`.

### 3. Deterministic `IpcRuntime` Shutdown & Connection Lifecycle

*   Declare `IpcRuntime` fields in strict teardown order: `_shutdown_tx`, `_accept_task`, `_dispatcher_task`, then `lock: IpcSocketLock`. Because `Drop::drop` runs synchronously in declaration order, `_shutdown_tx` closes first (waking detached client tasks to close their streams asynchronously), `_accept_task` and `_dispatcher_task` cancel next, and `lock` unlinks `ipc.sock` and releases `ipc.lock` last.
*   Update `handle_ipc_connection`'s signature (`pub` within the `publish = false` crate) to accept `shutdown: async_channel::Receiver<()>`.
*   Because `futures_lite::future::or(f1, f2)` is strictly left-biased, pass `shutdown.recv()` as the **first** argument at every race site (connection read, `listener.accept()`, and backoff timer) so continuous reads or incoming connections cannot starve shutdown.
*   Do not race `shutdown` against response `write_all`/`flush`, so in-flight responses are not torn mid-line.
*   Break immediately after writing the best-effort `ErrorCode::Ipc` response when the dispatcher channel closes, fixing the existing loop-back bug.

### 4. Transient vs. Fatal `accept()` Error Recovery

*   Extract a pure `classify_accept_error(err: &io::Error) -> AcceptErrorAction` helper (`Continue`, `Backoff`, `Fatal`) that defaults unrecognized errors to `Backoff`, avoiding a `libc` dependency:
    *   `Continue`: `Interrupted`, `WouldBlock`, `ConnectionAborted`, `ConnectionReset`.
    *   `Fatal`: `InvalidInput`, `Unsupported`, `BrokenPipe`, or Unix raw `EBADF` (`9` on macOS/Linux).
    *   `Backoff`: all other errors (covering `EMFILE`, `ENFILE`, `ENOMEM`, `ENOBUFS`).
*   Keep the accept loop directly on GPUI's `BackgroundExecutor` (using cloned executor handles for spawning connection tasks and awaiting timers). Race `shutdown.recv()` first against `listener.accept()`. On `Fatal`, log once to `stderr` and exit; on `Backoff`, log rate-limited to `stderr` and sleep with inline capped exponential backoff (`50 ms` doubling up to `2 s`, resetting to `50 ms` on the next `Ok` accept), racing `shutdown.recv()` first against the timer.

### 5. `IpcBindError` via `thiserror::Error`

*   Add `thiserror.workspace = true` to `crates/netloom-gui/Cargo.toml` and derive `thiserror::Error` on `IpcBindError` with `#[source]` (not `#[from]`) on `Io(io::Error)`, preserving existing `Display` formatting while exposing `io::Error` from `Error::source()`.

## Risks & Mitigations

*   **Aggregate memory across concurrent connections (`N × 16+ MiB`):** Because Non-Goals exclude a global connection limit, multiple buggy local clients could each buffer up to 16 MiB simultaneously. *Mitigation:* Accepted under the single-user desktop threat model where only local `netloom-cli` and `netloom mcp` processes connect.
*   **`Vec<u8>` growth overhead:** Growing the line buffer up to 16 MiB can temporarily allocate above the payload length during resizing. *Mitigation:* Capping buffered bytes at 16 MiB bounds peak allocation per connection; no custom reservation logic is needed.
*   **Stalled client reader during `write_all`/`flush` on shutdown:** Because response writes are not raced against `shutdown` and have no write timeout, a wedged local client that stops reading its socket buffer can keep its detached connection task alive until the process exits. *Mitigation:* Accepted edge case to avoid tearing valid in-flight NDJSON frames; normal and idle clients exit asynchronously once `_shutdown_tx` drops.
*   **Synchronous client `BrokenPipe` on huge overflows:** `netloom-cli` (`crates/netloom-cli/src/dispatch.rs:108-130`) runs `write_all` + `flush` before `read_line`. A client sending far more than `16 MiB + macOS AF_UNIX kernel socket buffer` will see `BrokenPipe`/`ConnectionReset` while still writing before reading the server's `ErrorCode::Validation` reply. *Mitigation:* The server still attempts a best-effort `ErrorCode::Validation` write and flush before closing without draining, delivering structured errors for overflows near the cap and for async clients.
*   **`umask` and Unix `EBADF` assumptions:** `DirBuilder::mode(0o700)` is masked by process `umask` (benign for typical `0o022`/`0o077`), and `const EBADF: i32 = 9` assumes Unix (`macOS`/`Linux`) ABI, which matches `ipc.rs`'s Unix-only `AF_UNIX` scope.

## Alternatives Considered

### Alternative A: Harden Against Adversarial Multi-User Local Peers

*   **Pros:** Protects against malicious local OS users sharing `/tmp` via peer-credential checks (`LOCAL_PEERCRED`/`SO_PEERCRED`), `0o600` lockfiles, and symlink-safe directory creation.
*   **Cons:** Adds platform-specific `unsafe` or `libc` code, extra OS checks on every bind/connect, and test complexity that does not match single-user desktop usage.
*   **Reason for Rejection:** Out of scope for the single-user desktop threat model, which targets accidental bugs from the user's own local `netloom-cli` and `netloom mcp` processes and avoiding permission changes on existing directories like `~`.

### Alternative B: Cancel Accept Loop and Dispatcher Only on `IpcRuntime` Drop

*   **Pros:** Minimal diff (only adding `_accept_task: Task<()>` to `IpcRuntime`) with no shutdown channel or `future::or` plumbing inside `handle_ipc_connection`.
*   **Cons:** If `IpcRuntime` is dropped while the process remains alive (for example, in integration tests or future in-process restarts), idle client tasks stay parked in `read_bounded_line` and hold open fds until the client disconnects or sends a byte.
*   **Reason for Rejection:** Deterministic teardown of idle client connections on `IpcRuntime` drop avoids leaked client fds and parked tasks whenever `IpcRuntime` is dropped in-process.

### Alternative C: Cap Line Reads with `AsyncReadExt::take(MAX + 1)` and `BufReader::read_line()`

*   **Pros:** Reuses `read_line()` directly without writing a custom `fill_buf()`/`consume()` loop.
*   **Cons:** Truncating a UTF-8 stream at an arbitrary byte cap splits multi-byte UTF-8 characters straddling the 16 MiB boundary, causing `read_line()` to return `io::ErrorKind::InvalidData` (invalid UTF-8) instead of a distinct line-overflow error. It also requires re-wrapping `&mut reader` in `Take` on every iteration and complicates exact boundary testing.
*   **Reason for Rejection:** Byte-based `read_bounded_line` using `fill_buf()`/`consume()` avoids UTF-8 boundary misdiagnosis, explicitly separates overflow from invalid UTF-8, and is directly unit-testable in memory with `Cursor`.

### Alternative D: Guard `DirBuilder` and `set_permissions` with `if !parent.exists()`

*   **Pros:** Explicitly expresses the intent to only chmod newly created directories.
*   **Cons:** Introduces a TOCTOU race between `parent.exists()` and `create(parent)` with no benefit, because `DirBuilder::new().recursive(true).mode(0o700).create(parent)` already sets `0o700` only on directories it creates and leaves existing directories untouched.
*   **Reason for Rejection:** Deleting the unconditional post-hoc `fs::set_permissions` call is simpler and avoids the TOCTOU check.

### Alternative E: Track Per-Connection `Task<()>` Handles in `Mutex<Vec<Task<()>>>`

*   **Pros:** Drops every connection `Task<()>` directly when `IpcRuntime` drops, even if a connection is mid-handler.
*   **Cons:** Requires shared mutex synchronization on every connect and disconnect plus periodic pruning of completed tasks so the vector does not grow without bound over a long GUI session.
*   **Reason for Rejection:** Dropping a single `async_channel::Sender<()>` owned by `IpcRuntime` broadcasts shutdown to all cloned `Receiver<()>` handles with zero shared mutable state and zero dead-task cleanup.

### Alternative F: Manual `impl std::error::Error::source` on `IpcBindError`

*   **Pros:** Zero `Cargo.toml` changes (~6 lines of plain Rust) and preserves the hand-written `Display` impl verbatim.
*   **Cons:** Easy to forget to update `match self` in `source()` when adding future variants that wrap inner errors (the exact bug reported in issue #58).
*   **Reason for Rejection:** `thiserror = "2"` is already in the workspace `Cargo.toml`, and `#[derive(thiserror::Error)]` with `#[source]` eliminates boilerplate while keeping error sources co-located with their enum variants.

## Non-Functional Requirements

*   **Memory Footprint:** Per-connection line reads are capped at `16 MiB` (`MAX_IPC_LINE_BYTES`).
*   **CPU & Log Safety Under Faults:** Transient fd-exhaustion or unrecognized `accept()` errors back off exponentially from `50 ms` up to `2 s` via `BackgroundExecutor::timer` (resetting to `50 ms` on the next `Ok` accept) and rate-limit `stderr` output to at most once every `5 s`, preventing CPU spin and log floods.
*   **Backward Compatibility:** `handle_ipc_connection` is `pub` within a `publish = false` crate and changes signature to accept `shutdown: async_channel::Receiver<()>`. The wire protocol (`WireRequest`/`Response` NDJSON framing) is unchanged for all valid requests `<= 16 MiB`; on oversized or invalid-UTF-8 lines, the server attempts to write a best-effort `ErrorCode::Validation` response before closing the socket.

## Additional Resources

*   GitHub Issue: [domesticmouse/netloom#58](https://github.com/domesticmouse/netloom/issues/58)
*   Workspace testing & IPC notes: [docs/agents/testing-and-ipc.md](../agents/testing-and-ipc.md)
*   Sibling core hardening design: [docs/designs/issue57_core_input_hardening.md](./issue57_core_input_hardening.md)

## Future Improvements

*   **Client-side response size cap (`netloom-cli` / `netloom mcp`):** If large circuit snapshots ever risk exhausting client memory, mirror `read_bounded_line` in `crates/netloom-cli/src/dispatch.rs`.
*   **Structured logging in `netloom-gui`:** If `netloom-gui` adopts `tracing` later, replace the `eprintln!("netloom-gui: ...")` calls in `ipc.rs` and `app.rs` together.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

### Execution Phases & Checkpoints

Work is partitioned into three incremental phases; each phase leaves the workspace buildable and passes its checkpoint before moving on:

1.  **Phase 1 — Error Chain & Filesystem Safety:** Update `crates/netloom-gui/Cargo.toml`, `IpcBindError`, and `bind_single_instance_listener` in `crates/netloom-gui/src/ipc.rs`, plus unit tests for `IpcBindError::source()`, existing parent directory preservation, and stale-socket removal errors.
    *   *Checkpoint:* `cargo test -p netloom-gui --lib ipc::tests`
2.  **Phase 2 — Bounded Line Reader & Accept Error Classifier:** Add `MAX_IPC_LINE_BYTES`, `read_bounded_line`, `classify_accept_error`, and their unit tests in `crates/netloom-gui/src/ipc.rs`.
    *   *Checkpoint:* `cargo test -p netloom-gui --lib ipc::tests`
3.  **Phase 3 — Connection & Runtime Lifecycle, Integration Harnesses, and Docs:** Update `handle_ipc_connection`, `IpcRuntime`, and `start_gpui_ipc_server` in `crates/netloom-gui/src/ipc.rs`; update all four integration test suites (`live_ipc_roundtrip.rs`, `viewport_steering.rs`, `phase3_agy_gate.rs`, `phase4_envelope_follower_gui_gate.rs`); add new live `AF_UNIX` tests; and update `crates/netloom-gui/src/README.md`.
    *   *Checkpoint:* Full Verification Plan (`cargo check`, `--lib`, `--tests`, `clippy`, `fmt`).

### Target Files to Modify

#### 1. `crates/netloom-gui/Cargo.toml` (Modify — Phase 1)

*   **Type / Scope**: Crate Manifest / Build Configuration
*   **Rationale & Proposed Changes**: Add `thiserror.workspace = true` under `[dependencies]` (alphabetically ordered) so `crates/netloom-gui/src/ipc.rs` can derive `thiserror::Error` on `IpcBindError` using the workspace's existing `thiserror = "2"` dependency without introducing any new crate to `Cargo.lock`.

#### 2. `crates/netloom-gui/src/ipc.rs` (Modify — Phases 1, 2, 3)

*   **Type / Scope**: Core IPC Server Implementation & Sandbox-Safe Unit Tests
*   **Rationale & Proposed Changes**:
    1.  **Constants (Phases 2 & 3)**:
        *   Phase 2: Add `pub const MAX_IPC_LINE_BYTES: usize = 16 * 1024 * 1024;` with a `///` doc comment (required by workspace `missing_docs = "warn"` + `-D warnings`), and private `const EBADF: i32 = 9;` (with an inline comment noting Unix macOS/Linux ABI scope).
        *   Phase 3: Add private constants `ACCEPT_BACKOFF_INITIAL: Duration = Duration::from_millis(50);`, `ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(2);`, and `ACCEPT_LOG_INTERVAL: Duration = Duration::from_secs(5);` alongside their accept-loop caller so Phase 2 stays free of `dead_code` warnings.
    2.  **`IpcBindError` (Phase 1)**:
        *   Replace the manual `Display` and empty `std::error::Error` impls with `#[derive(Debug, thiserror::Error)]`:
            *   `#[error("another netloom-gui instance already holds IPC lock '{}'", lock_path.display())] AlreadyRunning { lock_path: PathBuf }`
            *   `#[error("{0}")] PathTooLong(String)`
            *   `#[error("IPC socket bind failed: {0}")] Io(#[source] io::Error)` (explicitly `#[source]`, not `#[from]`).
    3.  **`bind_single_instance_listener` (Phase 1)**:
        *   Delete `let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));`, relying solely on `fs::DirBuilder::new().recursive(true).mode(0o700).create(parent).map_err(IpcBindError::Io)?;`.
        *   Match the result of `fs::remove_file(&sock_path)` and return `Err(IpcBindError::Io(err))` for any error whose `kind()` is not `io::ErrorKind::NotFound`.
    4.  **Bounded NDJSON reader (`read_bounded_line`) (Phase 2)**:
        *   Add private `enum LineRead { Eof, Line, TooLong }` and `async fn read_bounded_line<R: AsyncBufRead + Unpin>(reader: &mut R, buf: &mut Vec<u8>, max_bytes: usize) -> io::Result<LineRead>`.
        *   Clear `buf`, loop calling `reader.fill_buf().await` (retrying `Err(err) if err.kind() == io::ErrorKind::Interrupted`), return `Eof` on empty slice when `buf.is_empty()` or `Line` on trailing unterminated line `<= max_bytes`, scan for `b'\n'`; if `\n` is found at `pos`, copy `&chunk[..=pos]` and call `reader.consume(pos + 1)` when `buf.len() + pos + 1 <= max_bytes` (else return `TooLong`); if `\n` is absent, return `TooLong` when `buf.len() + chunk.len() > max_bytes`, otherwise extend `buf` with `chunk` and call `reader.consume(chunk.len())`.
    5.  **`handle_ipc_connection` (Phase 3)**:
        *   Update signature directly to `pub async fn handle_ipc_connection(stream: UnixStream, tx: async_channel::Sender<IpcCommand>, shutdown: async_channel::Receiver<()>)` (no separate `*_with_cap` helper).
        *   Replace `String` line buffer with `Vec<u8>`.
        *   Race `shutdown.recv()` (**first** argument) against `read_bounded_line(&mut reader, &mut buf, MAX_IPC_LINE_BYTES)` using `futures_lite::future::or`; break immediately on shutdown, `Err(_)`, or `LineRead::Eof`.
        *   Track `close_after_write: bool`.
        *   On `LineRead::TooLong`, build an `ErrorCode::Validation` response naming `MAX_IPC_LINE_BYTES`, set `close_after_write = true`, write/flush, and `break` without draining.
        *   On `LineRead::Line`, validate `std::str::from_utf8(&buf)`. On invalid UTF-8, build an `ErrorCode::Validation` response, set `close_after_write = true`, write/flush, and `break`.
        *   For valid UTF-8, trim whitespace; if `trimmed.is_empty()`, `continue` without writing a response.
        *   On `tx.send(cmd)` failure or `reply_rx.await` failure, set `close_after_write = true` so the loop breaks after writing the `ErrorCode::Ipc` error instead of continuing.
    6.  **Accept-loop error classification & recovery (Phases 2 & 3)**:
        *   Phase 2: Add private `enum AcceptErrorAction { Continue, Backoff, Fatal }` and pure `fn classify_accept_error(err: &io::Error) -> AcceptErrorAction` (`Continue` on `Interrupted`/`WouldBlock`/`ConnectionAborted`/`ConnectionReset`; `Fatal` on `InvalidInput`/`Unsupported`/`BrokenPipe`/`err.raw_os_error() == Some(EBADF)`; `Backoff` on all other errors).
        *   Phase 3: Keep the accept loop directly on `gpui_kit::BackgroundExecutor` (`bg` for timers and spawning the accept loop, cloned to `conn_bg` for spawning connection tasks) — no generic DI hook.
        *   In the loop, track local `backoff = ACCEPT_BACKOFF_INITIAL` and `last_backoff_log: Option<std::time::Instant>`. Race `shutdown.recv()` (**first** argument) against `listener.accept()`. On `Ok((stream, _addr))`, reset `backoff = ACCEPT_BACKOFF_INITIAL` and spawn `handle_ipc_connection(stream, tx.clone(), shutdown.clone())` on `conn_bg`.
        *   On `Err(err)`: `Continue` retries immediately; `Fatal` logs `eprintln!("netloom-gui: fatal IPC accept error, stopping listener: {err}")` and breaks; `Backoff` logs `eprintln!("netloom-gui: transient IPC accept error (retrying): {err}")` at most once per `ACCEPT_LOG_INTERVAL`, awaits `futures_lite::future::or(shutdown.recv(), bg.timer(backoff))` (breaking if shutdown fires), and doubles `backoff = (backoff * 2).min(ACCEPT_BACKOFF_MAX)`.
    7.  **`IpcRuntime` & `start_gpui_ipc_server` (Phase 3)**:
        *   Create `(shutdown_tx, shutdown_rx) = async_channel::bounded::<()>(1)`.
        *   Store `_accept_task: Task<()>` from `bg.spawn(...)` instead of calling `.detach()`.
        *   Declare `IpcRuntime` fields in strict drop order: `_shutdown_tx`, `_accept_task`, `_dispatcher_task`, then `lock: IpcSocketLock`, with an inline doc comment explaining the drop-order invariant.
    8.  **Unit tests (`#[cfg(test)] mod tests`)**:
        *   Phase 1:
            *   Existing parent directory test: create a subdir inside `/tmp`, explicitly call `fs::set_permissions(&parent, fs::Permissions::from_mode(0o755))`, assert `0o755` before binding (since `tempdir_in("/tmp")` defaults to `0o700`), bind a socket inside it, and assert the parent dir remains `0o755` while `ipc.sock` is `0o600`.
            *   Non-`NotFound` stale-socket removal failure test (e.g., `sock_path` is an existing non-empty directory) returning `Err(IpcBindError::Io(_))` with `Error::source().is_some()`.
            *   `IpcBindError::source()` test verifying `Io` exposes the inner `io::Error` and `AlreadyRunning` / `PathTooLong` return `None`.
        *   Phase 2:
            *   `read_bounded_line` exact boundary tests using `Cursor` (`max_bytes - 1`, exact `max_bytes` with `\n`, exact `max_bytes` at EOF without `\n`, `max_bytes + 1` with and without `\n`, multi-byte UTF-8 straddling the cap returning `TooLong` rather than `InvalidData`, multi-line stream, and `EINTR` retry via a mock `AsyncBufRead`).
            *   `classify_accept_error` unit test covering every `Continue`, `Fatal` (including `io::Error::from_raw_os_error(9)`), and `Backoff` (including synthetic `EMFILE`/`Other`) arm.

#### 3. `crates/netloom-gui/tests/live_ipc_roundtrip.rs` (Modify — Phase 3)

*   **Type / Scope**: Integration Test Suite
*   **Rationale & Proposed Changes**:
    *   `LiveTestGuiServer` already creates `(shutdown_tx, shutdown_rx)` (line 94) and stores `_shutdown_tx` (line 86). Reorder `_shutdown_tx` before `_lock` in `LiveTestGuiServer` to match `IpcRuntime`'s drop order, and pass `shutdown_rx.clone()` into `handle_ipc_connection(stream, tx, shutdown_rx.clone())` at line 114.
    *   Add live `AF_UNIX` integration tests verifying (noting that `IpcRuntime` itself requires a GPUI `App`/`WindowServer`, so teardown is verified via `shutdown_tx` + `IpcSocketLock` drop):
        1.  Sending `MAX_IPC_LINE_BYTES + 1` bytes (1 byte over the cap, fitting within the kernel socket buffer so synchronous `write_all` completes) returns `ErrorCode::Validation` and closes the client socket (EOF), while a subsequent valid client request succeeds.
        2.  Sending an invalid UTF-8 line (`<= MAX_IPC_LINE_BYTES`) returns `ErrorCode::Validation` and closes the client socket.
        3.  Dropping the server harness (`_shutdown_tx`) unblocks and closes an idle connected client socket without waiting for client input (client reads EOF without sending any bytes).

#### 4. `crates/netloom-gui/tests/viewport_steering.rs` (Modify — Phase 3)

*   **Type / Scope**: Integration Test Suite
*   **Rationale & Proposed Changes**: `LiveViewportTestServer` already creates `(shutdown_tx, shutdown_rx)` (line 110) and stores `_shutdown_tx` (line 101). Reorder `_shutdown_tx` before `_lock` and pass `shutdown_rx.clone()` to `handle_ipc_connection` at line 129 so the connection handler exits when the harness drops.

#### 5. `crates/netloom-gui/tests/phase3_agy_gate.rs` (Modify — Phase 3)

*   **Type / Scope**: Integration Test Suite
*   **Rationale & Proposed Changes**: `LiveGuiGateServer` already creates `(shutdown_tx, shutdown_rx)` (line 94) and stores `_shutdown_tx` (line 85). Reorder `_shutdown_tx` before `_lock` and pass `shutdown_rx.clone()` to `handle_ipc_connection` at line 113 so the connection handler exits when the harness drops.

#### 6. `crates/netloom-gui/tests/phase4_envelope_follower_gui_gate.rs` (Modify — Phase 3)

*   **Type / Scope**: Integration Test Suite
*   **Rationale & Proposed Changes**: `LiveGuiServer` already creates `(shutdown_tx, shutdown_rx)` (line 82) and stores `_shutdown_tx` (line 75). Reorder `_shutdown_tx` before `_lock` and pass `shutdown_rx.clone()` to `handle_ipc_connection` at line 101 so the connection handler exits when the harness drops.

#### 7. `crates/netloom-gui/src/README.md` (Modify — Phase 3)

*   **Type / Scope**: Module Documentation
*   **Rationale & Proposed Changes**: Update line 40 to add `[ipc.rs:MAX_IPC_LINE_BYTES]` to the public export list, and update lines 66 and 78 to reflect that `bind_single_instance_listener` only applies `0o700` to newly created parent directories (never modifying existing parent directories) and that `start_gpui_ipc_server` owns `_shutdown_tx` and `_accept_task` inside `IpcRuntime` rather than detaching the accept loop.

### Verification Plan

*   **Compilation/Build**: `cargo check --workspace --all-targets`
*   **Unit Tests (sandbox-safe)**: `cargo test -p netloom-gui --lib ipc::tests`
*   **Integration Tests (live `AF_UNIX`, requires unsandboxed `connect(2)` on macOS per [docs/agents/testing-and-ipc.md](../agents/testing-and-ipc.md))**: `cargo test -p netloom-gui --tests`
*   **Static Analysis & Linting**: `cargo clippy --workspace --all-targets -- -D warnings`
*   **Formatting**: `cargo fmt --all -- --check`

--------------------------------------------------------------------------------

<!-- Provenance: Indicates initial structural drafting via EGM. -->

*Drafted with EGM*
