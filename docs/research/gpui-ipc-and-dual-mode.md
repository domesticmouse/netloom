# GPUI Local IPC, File Watching, and Dual-Mode CLI Ergonomics

> **Historical research note:** Pre-implementation research carried over from `gpui-kit-exploration`. See [`docs/spec.md`](../spec.md) and [`docs/adr/`](../adr/) for the implemented Netloom architecture.

> Research findings for macOS personal-tooling GPUI desktop applications with a companion `--json` CLI and future `stdio` MCP server. Every architectural recommendation is grounded in primary documentation, OS specifications, and crate source behavior.

## Executive Summary

| Decision Area | Recommended Default | Why |
| :--- | :--- | :--- |
| **Local IPC Transport** | Unix domain socket (`AF_UNIX`) via `async-net` (GUI) and `std::os::unix::net` (CLI) | OS-enforced filesystem permissions (`0700` dir / `0600` sock), zero port collisions, no macOS firewall/Local Network prompts, no DNS-rebinding or CORS surface, and native compatibility with GPUI's `smol`/`async-io` ecosystem (no Tokio in the GUI). |
| **Socket Path & Cleanup** | Short path under `~/Library/Application Support/<app>/ipc.sock` (verified `< 104` bytes for macOS `sun_path`) guarded by a sibling `ipc.lock` via `std::fs::File::try_lock()` | Eliminates the macOS 104-byte `sun_path` failure mode and removes the TOCTOU race in naive `connect() -> ECONNREFUSED -> unlink()` stale-socket cleanup. |
| **Multi-Window Routing** | Single per-user GUI socket with explicit `target` (`ActiveWindow` \| `WindowId` \| `DocumentPath`) | Matches Zed's single-instance `open_listener` model; avoids per-window socket proliferation while keeping CLI/agent targeting deterministic. |
| **GPUI Thread Bridge** | `cx.background_executor().spawn` (IPC accept/IO) $\rightarrow$ bounded `async_channel` + `oneshot::Sender` $\rightarrow$ `cx.spawn` (`AsyncApp::update` + `cx.notify()`) | Zero polling (wakes main thread via macOS GCD `dispatch_async_f`), zero Tokio dependency in the GUI, and borrow-checker-enforced UI-thread safety. |
| **Headless Sync & Locking** | Sibling persistent `.lock` file (`std::fs::File::lock()` / `flock(2)`) + `tempfile::NamedTempFile::new_in(parent)` + `sync_all()` (`F_FULLFSYNC`) + `persist()` | Avoids inode-replacement lock bypass on `rename(2)` and guarantees crash-safe durability on macOS APFS. |
| **External File Watching** | `notify` + `notify-debouncer-mini` (macOS FSEvents) with **content-hash (`BLAKE3`/`SHA-256`) self-write filtering** | Immune to FSEvents coalescing delays, APFS `clonefile` metadata touches, and timer-window race conditions. |
| **CLI $\rightarrow$ MCP Evolution** | Shared `<app>-core` `Request`/`Response` enums deriving `Serialize`, `Deserialize`, `schemars::JsonSchema`; thin `<app>-cli mcp` adapter using `rmcp` over `stdio` | Maps 1:1 to MCP `tools/call` (`structuredContent` + `isError`) with zero domain-model churn and keeps `tokio` isolated to the CLI/MCP binary. |

---

## 1. Transport & Discovery on macOS

### 1.1 Unix Domain Sockets vs. Localhost HTTP/JSON-RPC

For a single-user macOS desktop app paired with a local companion CLI (and later an MCP host spawning the CLI), Unix domain sockets (`AF_UNIX`) strictly dominate localhost TCP/HTTP (`127.0.0.1:<port>`):

| Dimension | Unix Domain Socket (`AF_UNIX`) | Localhost HTTP / JSON-RPC (`127.0.0.1:<port>`) |
| :--- | :--- | :--- |
| **Access Control & Security** | Enforced by the kernel via filesystem permissions (`0700` parent directory, `0600` socket). Optionally inspectable via macOS `getsockopt(fd, SOL_LOCAL, LOCAL_PEERCRED \| LOCAL_PEERPID)` (`<sys/un.h>`). Immune to browser CSRF and DNS rebinding. | Any local process (including other local users or sandboxed apps with network access) can connect to `127.0.0.1`. Requires bearer-token auth, `Host` header checks (against DNS rebinding), and strict CORS rules to block malicious web pages. |
| **Discovery** | Deterministic well-known path (no port scanning or ephemeral port files). | Requires either a hardcoded port (collision risk) or binding `:0` and writing a discovery file (e.g., `port.json` + auth token) with stale-file cleanup anyway. |
| **macOS OS Friction** | Pure local filesystem IPC; never triggers macOS Application Firewall or macOS Sequoia Local Network privacy prompts. | Binding TCP sockets can trigger macOS firewall prompts depending on code-signing and bind address. |
| **Framing & Overhead** | Newline-delimited JSON (NDJSON) or length-prefixed JSON over `UnixStream`; sub-millisecond kernel copy, zero TCP/HTTP header overhead. | Requires HTTP parser/server crate (`hyper`/`axum`/`tiny_http`), increasing binary size and pulling in `tokio` if using `axum`/`hyper`. |
| **Debugging** | `nc -U /path/to/ipc.sock` or `socat - UNIX-CONNECT:/path/to/ipc.sock`. | `curl http://127.0.0.1:<port>/...`. |

**Verdict:** Use **Unix domain sockets** carrying **newline-delimited JSON (NDJSON)** envelopes (matching MCP `stdio`'s newline-delimited framing).

### 1.2 Crate Choice: `async-net` + `std::os::unix::net` vs. `interprocess`

- **GUI server (`async-net`):** `async_net::unix::UnixListener` (from the `smol-rs` ecosystem) is built on `async-io`, which spawns a single lightweight `kqueue` reactor thread on macOS on first use. Because GPUI does not ship a Tokio runtime (see Section 2), `async-net` works directly on `gpui::BackgroundExecutor` with zero runtime friction.
- **CLI client (`std::os::unix::net::UnixStream`):** For a short-lived `--json` CLI command, synchronous `std::os::unix::net::UnixStream` with `BufReader` / `BufWriter` and `set_read_timeout` / `set_write_timeout` starts in < 1 ms without initializing any async runtime.
- **Cross-platform future (`interprocess`):** If Windows support (Named Pipes) is ever needed, `interprocess::local_socket` (`GenericFilePath` / `ToFsName`) abstracts Unix domain sockets and Windows Named Pipes behind one API. For a macOS-first app, `async-net` + `std::os::unix::net` avoids an extra abstraction layer while remaining trivially replaceable behind a 30-line `IpcTransport` trait.

### 1.3 Socket Path & the macOS 104-Byte `sun_path` Limit

On Darwin/macOS, `struct sockaddr_un` in `<sys/un.h>` defines `char sun_path[104]` (103 usable bytes + NUL terminator), shorter than Linux's 108 bytes. Deeply nested paths (especially inside project trees or `$TMPDIR` with long app names) fail `bind()` with `ENAMETOOLONG` (`InvalidInput`).

**Recommended path strategy on macOS:**
1. Prefer `$XDG_RUNTIME_DIR/<app>/ipc.sock` if set by the user/environment.
2. Otherwise use `~/Library/Application Support/<short-app-id>/ipc.sock` (typically ~55–65 bytes).
3. Assert at startup that `socket_path.as_os_str().as_encoded_bytes().len() < 104`; if a user has an unusually long home directory, fall back to `/tmp/<short-app-id>-<uid>/ipc.sock` (created with `0700` permissions, verified owned by `geteuid()`).
4. Create the parent directory with mode `0o700` (`DirBuilderExt::mode(0o700)`), ensuring no other local user can traverse into the socket directory.

For defense-in-depth peer verification on macOS (note: macOS does **not** support Linux's `SO_PEERCRED`), `getsockopt(fd, SOL_LOCAL, LOCAL_PEERCRED, &xucred, ...)` returns the peer's effective UID/GID (`struct xucred`) and `LOCAL_PEERPID` returns the peer's PID.

### 1.4 Race-Free Stale Socket Detection & Cleanup

A common bug is doing:
```text
if connect(sock) == ECONNREFUSED { unlink(sock); }
bind(sock); // RACE: two instances launching simultaneously can unlink each other's live socket!
```

**Canonical race-free pattern (using Rust 1.89+ `std::fs::File::try_lock()`):**
1. Open/create a sibling lockfile `ipc.lock` in the same `0700` directory.
2. Call `lock_file.try_lock()` (non-blocking exclusive `flock(2)` on macOS).
   - If `Err(TryLockError::WouldBlock)`: another GUI instance is already running and owns `ipc.sock`. Either forward the open request to it (single-instance behavior) or exit cleanly.
   - If `Ok(())`: this process is the sole owner. Safely `let _ = std::fs::remove_file(&sock_path);`, then `UnixListener::bind(&sock_path)` and set mode `0o600`.
3. Keep `lock_file` alive in GPUI app state until process exit. Because `flock(2)` locks are tied to the kernel open file description, the OS automatically releases `ipc.lock` even if the GUI crashes with `SIGKILL` — guaranteeing that the next launch can immediately reclaim a stale `ipc.sock`.

### 1.5 Multi-Window & Multi-Document Routing

Following Zed's single-instance `crates/zed/src/zed/open_listener.rs` architecture, run **one** IPC listener per GUI process rather than one socket per window:
- The GUI maintains a registry mapping `WindowId` and canonical `PathBuf` (`std::fs::canonicalize`) to the open `Entity<WorkspaceState>` / `WindowHandle`.
- Every IPC request includes an optional `target` selector:
  ```rust
  #[derive(Serialize, Deserialize, JsonSchema)]
  #[serde(tag = "kind", rename_all = "snake_case")]
  pub enum Target {
      /// Route to the currently focused window (default when omitted).
      ActiveWindow,
      /// Route to a specific window ID discovered via `app.list_windows`.
      Window { window_id: u64 },
      /// Route to whichever open window owns this canonical file path
      /// (or open/load it if permitted).
      Document { path: PathBuf },
  }
  ```
- Provide a `workspace.list` / `window.list` query returning `{ window_id, active, document_path, dirty }` so CLI scripts and AI agents can inspect open documents and target the right one without ambiguity.

---

## 2. Bridging Background IPC into GPUI's UI Thread

### 2.1 GPUI's Async Architecture (No Tokio by Default)

GPUI does **not** run on Tokio. Its concurrency model (see `crates/gpui/Cargo.toml` and `crates/gpui/src/platform/mac/dispatcher.rs` in `zed-industries/zed`) is built directly on:
- **`async-task`**: Wraps spawned futures into `async_task::Runnable` + `Task<R>`. **Crucial semantics:** dropping a `Task<R>` cancels the underlying future; long-lived loops must either be stored on an entity/global or explicitly `.detach()`ed.
- **`PlatformDispatcher` (`MacDispatcher` on macOS)**:
  - **`ForegroundExecutor` (`cx.spawn`)**: Dispatches `Runnable`s onto macOS's main thread via Grand Central Dispatch (`dispatch_async_f` on `dispatch_get_main_queue()`). Futures here are `!Send` and receive an owned `AsyncApp` (or `WeakEntity<T>` + `AsyncApp`) that can safely cross `.await` points.
  - **`BackgroundExecutor` (`cx.background_executor().spawn`)**: Runs `Send + 'static` futures on a background thread pool. It cannot touch `App` or `Entity<T>` directly.
- **`App` / `Context<T>`**: Strictly main-thread (`!Send`). Mutations happen synchronously inside `async_app.update(|cx: &mut App| ...)` or `entity.update(cx, |state, cx| { ...; cx.notify(); })`.

Because `async-net` relies only on `async-io` (a single self-starting `kqueue` reactor thread) and standard `Future` traits, it runs natively on `gpui::BackgroundExecutor` with **zero Tokio runtime** in the desktop binary.

### 2.2 Zero-Polling Request/Response Bridge Pattern

Use a **bounded `async_channel`** for backpressure (background $\rightarrow$ foreground) paired with a per-request **`futures_channel::oneshot`** (foreground $\rightarrow$ background) for structured JSON replies:

```text
CLI (UnixStream)
   │  NDJSON Request
   ▼
[BackgroundExecutor] accept loop + per-connection task (async-net)
   │  creates (reply_tx, reply_rx) = oneshot::channel()
   │  sends IpcEnvelope { req, reply_tx } into bounded async_channel (cap = 64)
   │  awaits reply_rx.await  (non-blocking)
   ▼
[ForegroundExecutor / Main Thread] cx.spawn(|mut cx: AsyncApp| async move { ... })
   │  awaits rx.recv().await  (sleeps until woken via GCD dispatch_async_f; ZERO polling)
   │  calls cx.update(|app| dispatch_command(app, req))
   │    └─ mutates Entity<Document>, calls cx.notify() to schedule next frame redraw
   │  calls let _ = reply_tx.send(response)
   ▼
[BackgroundExecutor] serializes Response as NDJSON + '\n', flushes UnixStream
```

**Concrete GPUI wiring sketch:**

```rust
pub struct IpcCommand {
    pub request: Request,
    pub reply: futures_channel::oneshot::Sender<Response>,
}

pub fn start_ipc_server(sock_path: PathBuf, cx: &mut App) -> anyhow::Result<Task<()>> {
    let (tx, rx) = async_channel::bounded::<IpcCommand>(64);

    // 1. Background IPC listener (runs on GPUI's BackgroundExecutor + async-io kqueue reactor)
    let bg = cx.background_executor().clone();
    bg.spawn(async move {
        let listener = match async_net::unix::UnixListener::bind(&sock_path) {
            Ok(l) => l,
            Err(err) => {
                tracing::error!(?err, "failed to bind IPC socket");
                return;
            }
        };
        while let Ok((stream, _addr)) = listener.accept().await {
            let tx = tx.clone();
            // Handle each client concurrently so a slow reader never stalls other CLI calls.
            smol::spawn(handle_connection(stream, tx)).detach();
            // (Or spawn on a cloned BackgroundExecutor handle instead of smol::spawn)
        }
    })
    .detach();

    // 2. Foreground dispatcher (runs on macOS main queue via GCD; zero polling)
    let dispatcher_task = cx.spawn(async move |mut cx: AsyncApp| {
        while let Ok(cmd) = rx.recv().await {
            let response = match cx.update(|app| execute_in_app(app, cmd.request)) {
                Ok(resp) => resp,
                Err(_) => Response::error("APP_SHUTTING_DOWN", "GUI context is no longer active"),
            };
            let _ = cmd.reply.send(response);
        }
    });

    Ok(dispatcher_task) // Store in a GPUI Global or detach; dropping cancels the dispatcher.
}
```

### 2.3 Deadlock & Re-Entrancy Guardrails

1. **Never block on the foreground thread:** Do not call `recv_blocking()`, `std::fs::File::lock()`, or synchronous socket/disk I/O inside `cx.update(...)`. If a command requires disk I/O (e.g., saving to disk after mutating in-memory state), snapshot the serialized bytes inside `cx.update(...)`, then offload the lock + atomic write to `cx.background_executor().spawn(...)` before sending on `reply_tx`.
2. **Never use `async_channel::send_blocking` from the foreground thread** into a channel drained by the foreground thread (instant self-deadlock).
3. **Never drop `reply_tx` silently:** Always send a structured error response if `cx.update(...)` returns `Err` (e.g., target window closed mid-flight) so the CLI receives a deterministic JSON error instead of an unexpected EOF.
4. **Preventing `Entity` re-entrancy panics:** GPUI panics if an entity is mutably updated while already borrowed on the call stack. Because the foreground dispatcher processes one `IpcCommand` per `cx.update(...)` turn from the top-level `AsyncApp` loop, no entity is borrowed when dispatch starts.
5. **Preserve the `Task` handle:** Keep the foreground dispatcher `Task<()>` inside a GPUI `Global` (e.g., `IpcRuntime { _lock_file: File, _task: Task<()> }`) so it lives for the entire app lifetime and cancels cleanly on shutdown.

---

## 3. Headless Fallback & File Synchronization

### 3.1 Dual-Mode CLI Dispatch

When the user or an AI agent invokes `<app>-cli <subcommand> --json`:
1. Resolve the socket path (same logic as Section 1.3).
2. Attempt `UnixStream::connect(&sock_path)` (unless `--headless` is explicitly forced).
   - **Connected (Live GUI Mode):** Send the NDJSON `Request`, read one NDJSON `Response` line, print to `stdout`, and exit with code `0` (`ok: true`) or non-zero (`ok: false`). The GUI mutates its in-memory `Entity`, triggers `cx.notify()`, and persists/marks dirty according to command semantics.
   - **`ErrorKind::NotFound` or `ErrorKind::ConnectionRefused` (Headless Mode):** If `--gui-only` was passed, return a structured `GUI_NOT_RUNNING` error. Otherwise, execute the **exact same `<app>-core` command handler** directly against the target file on disk using the locking and atomic-write protocol below, tagging `meta.mode = "headless"`.

### 3.2 Safe File Locking + Atomic Writes (The `flock` + `rename` Trap)

As of **Rust 1.89** (August 2025), `std::fs::File` provides stabilized cross-platform advisory locking (`lock`, `lock_shared`, `try_lock`, `try_lock_shared`, `unlock`), backed by `flock(2)` on macOS and Linux. (Use `fs4` or `fs2` only if targeting MSRV < 1.89.)

> **Critical POSIX/macOS Pitfall:** Never acquire `flock(2)` on the *target document file* itself if you write atomically via `rename(2)`. Because `rename(tmp, target)` replaces the directory entry with a **new inode**, a second process opening `target` after the rename acquires a lock on the new inode while the first process still holds a lock on the old unlinked inode — breaking mutual exclusion!

**Canonical lock + atomic-write protocol:**
1. **Persistent sibling lockfile:** Open/create `.<filename>.lock` (or a per-workspace `.app.lock`) in the same directory. **Never unlink or rename this lockfile.**
2. **Acquire advisory lock:**
   - Readers (headless queries, GUI reload): `lock_file.lock_shared()?`
   - Writers (headless mutations, GUI save): `lock_file.lock()?`
3. **Atomic durable write (macOS APFS):**
   - Create temp file in the **same parent directory** (`tempfile::NamedTempFile::new_in(parent_dir)?`) so `rename(2)` never crosses mount points (`EXDEV` / `ErrorKind::CrossesDevices`).
   - Write full payload + `flush()`.
   - Call `temp_file.as_file().sync_all()?` — on macOS, Rust's `std::fs::File::sync_all()` issues `fcntl(fd, F_FULLFSYNC)`, which flushes the drive's volatile write cache to non-volatile storage (unlike plain `fsync(2)` on macOS).
   - Call `temp_file.persist(&target_path)?` to atomically replace `target_path` via `rename(2)`.
   - Drop `lock_file` to release `flock(2)`.

### 3.3 External File Watching on macOS (`notify` + FSEvents)

On macOS, `notify` (and `notify-debouncer-mini`) defaults to the `macos_fsevent` feature, backed by Apple's **FSEvents** API (`FSEventStreamCreate`).

**Important FSEvents behaviors to design around:**
- **Coalescing & `latency`:** FSEvents batches rapid filesystem writes over a configurable `latency` window before invoking the callback. Setting `kFSEventStreamCreateFlagNoDefer` delivers the *first* event after an idle period immediately while still coalescing bursts.
- **Rescan events:** Under heavy I/O or buffer overflow, FSEvents can drop granular events and emit a rescan signal (`DebouncedEventBatch::Rescan` / `EventFlag::MustScanSubDirs`). The GUI must treat this by re-checking all open documents.
- **APFS `clonefile` quirk:** Operations like `std::fs::copy` on APFS use copy-on-write cloning (`clonefile`), which updates metadata on the *source* file and can emit unexpected modification events for untouched source files.
- **Unowned files:** FSEvents may omit events for files not owned by the current user (`FileSystemEventSecurity`); personal tooling operating on user-owned workspace files is unaffected, though `PollWatcher` is the documented fallback if needed.
- **Watch the parent directory, not just the file:** Because atomic saves (`rename(2)`) replace the file's inode, watching the parent directory ensures the watcher stays valid across atomic replacements by `git checkout`, text editors, or headless CLI runs.

### 3.4 Defeating Self-Write Feedback Loops

**Do not** suppress self-writes with a naive "ignore the next event" counter or a fixed 500 ms timer — FSEvents coalescing latency makes event arrival timing non-deterministic, causing either missed external edits (if the window is too wide) or spurious reload loops (if the window is too narrow).

**Robust pattern: Content-Hash Verification (`BLAKE3` / `SHA-256`)**
1. Each open `Entity<Document>` stores `last_synced_hash: [u8; 32]` (the hash of the exact bytes last loaded from or written to disk).
2. Before the GUI writes to disk, it computes `new_hash = blake3::hash(&bytes)`, updates `doc.last_synced_hash = new_hash`, and executes the locked atomic write on `BackgroundExecutor`.
3. When `notify-debouncer-mini` (e.g., 150–250 ms debounce) delivers an event batch on its background thread, it sends the affected paths over an `async_channel` to the GPUI foreground task (same zero-polling bridge as Section 2).
4. On `BackgroundExecutor`, for each matching open document path:
   - Acquire `lock_shared()` on the sibling `.lock` file.
   - Read the file bytes and compute `disk_hash = blake3::hash(&bytes)`.
   - Compare with `doc.last_synced_hash`:
     - **`disk_hash == doc.last_synced_hash`:** Self-write or metadata-only touch (e.g., APFS `clonefile` or `touch`) $\rightarrow$ **ignore completely**.
     - **`disk_hash != doc.last_synced_hash`:** Genuine external edit (e.g., `git checkout` or headless CLI):
       - If the GUI document has no unsaved edits (`!doc.dirty`), seamlessly swap in the parsed model, update `last_synced_hash = disk_hash`, and call `cx.notify()`.
       - If `doc.dirty`, keep in-memory state intact and surface a non-destructive external-change banner/conflict state so user edits are never clobbered.

---

## 4. CLI-First $\rightarrow$ MCP Evolution

### 4.1 Uniform Core Command/Query Enum & JSON Envelope

Design the workspace around three clean crate boundaries so the domain model is written **once**:

```text
crates/
├── <app>-core/   # Pure domain model, Command/Query enums, Response/Error envelope,
│                 # file lock + atomic persistence. ZERO gpui, ZERO tokio, ZERO rmcp.
├── <app>-gui/    # GPUI desktop app + async-net UDS server + notify watcher.
│                 # Uses smol/async-io on GPUI's BackgroundExecutor. ZERO tokio.
└── <app>-cli/    # Companion CLI (`--json` mode) + `<app>-cli mcp` stdio server.
                  # Calls UDS IPC (if GUI running) or <app>-core directly (headless).
                  # Isolates `rmcp` + `tokio` strictly to the `mcp` subcommand.
```

Define the core protocol types with both `serde` and `schemars::JsonSchema`:

```rust
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Request {
    pub version: u32,                // Schema version (1)
    pub id: Option<String>,          // Correlation ID
    #[serde(default)]
    pub target: Target,              // ActiveWindow | Window { .. } | Document { .. }
    pub action: Action,              // Tagged Command / Query enum
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Action {
    // Queries (read-only)
    WorkspaceList,
    DocumentInspect { include_nets: bool },
    // Mutations
    ComponentAdd { kind: String, name: String, x: f64, y: f64 },
    ComponentMove { id: String, x: f64, y: f64 },
    DocumentSave,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Response {
    pub version: u32,
    pub id: Option<String>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorPayload>,
    pub meta: ResponseMeta,          // { mode: "ipc" | "headless", revision: u64 }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ErrorPayload {
    pub code: String,                // Stable machine code, e.g. "NOT_FOUND", "CONFLICT"
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}
```

### 4.2 Mapping to `<app>-cli mcp` (MCP `stdio` Transport) with Zero Churn

Per the official **Model Context Protocol (MCP) specification** for `stdio` transport and `tools/call`:
1. **Framing:** Clients spawn `<app>-cli mcp` as a local subprocess and exchange **newline-delimited JSON-RPC 2.0** messages (UTF-8, no embedded newlines) over `stdin` and `stdout`.
2. **Strict `stdout` purity:** Nothing except valid MCP JSON-RPC frames may ever be written to `stdout`. All logging (`tracing_subscriber`) MUST be configured with `.with_writer(std::io::stderr)`.
3. **Structured tool outputs:** MCP `tools/call` responses (`CallToolResult`) support:
   - `content`: human/LLM-readable text array (e.g., compact JSON string or summary).
   - `structuredContent`: machine-validated JSON object matching the tool's `outputSchema` (generated automatically via `schemars`).
   - `isError`: `true` when the domain operation fails (`!response.ok`), keeping protocol-level JSON-RPC errors distinct from domain/validation errors.

Using the official Rust MCP SDK (`rmcp` from `modelcontextprotocol/rust-sdk` with features `["server", "macros", "transport-io"]`), adding `<app>-cli mcp` is a thin adapter layer:
- Each `Action` variant's parameter struct (already deriving `Deserialize + JsonSchema` in `<app>-core`) plugs directly into `#[tool]` handlers via `rmcp::handler::server::wrapper::Parameters<T>`.
- Each handler delegates to the **same `dispatch_dual_mode(Request) -> Response` function** used by the `--json` CLI subcommands (automatically routing to the running GPUI window via Unix domain socket, or falling back to locked headless file execution if the GUI is closed).
- The adapter translates `Response` $\rightarrow$ `CallToolResult`:
  - `ok: true` $\rightarrow$ `is_error: false`, `structured_content: response.data`, `content: [Text(summary_or_json)]`.
  - `ok: false` $\rightarrow$ `is_error: true`, `structured_content: response.error`, `content: [Text(error.message)]`.
- Read-only queries (such as current document state or open window list) can additionally be exposed via MCP `resources/list` and `resources/read` without altering any `<app>-core` types.

---

## Primary Sources & References

1. **GPUI / Zed Architecture & Executors:**
   - Zed Industries, `zed-industries/zed` (`crates/gpui/src/platform/mac/dispatcher.rs`, `crates/gpui/Cargo.toml`, `crates/zed/src/zed/open_listener.rs`, `crates/cli`): https://github.com/zed-industries/zed
   - `gpui` API docs (`AsyncApp`, `BackgroundExecutor`, `ForegroundExecutor`, `Task`): https://docs.rs/gpui/
2. **Async I/O & Local Sockets (`smol` Ecosystem & `interprocess`):**
   - `async-io` reactor thread documentation: https://docs.rs/async-io/
   - `async-net` (`unix::UnixListener`, `unix::UnixStream`): https://docs.rs/async-net/
   - `interprocess` (`local_socket::GenericFilePath`): https://docs.rs/interprocess/
3. **macOS Unix Domain Sockets, File Locking & Durability:**
   - Darwin `<sys/un.h>` (`sun_path[104]`, `LOCAL_PEERCRED`, `LOCAL_PEERPID`) and `unix(4)` / `flock(2)` manuals.
   - Rust 1.89.0 release notes & `std::fs::File::lock` / `lock_shared` / `try_lock` / `sync_all` (`F_FULLFSYNC` on Apple platforms): https://doc.rust-lang.org/std/fs/struct.File.html
   - `tempfile::NamedTempFile::new_in` & `persist` atomicity/same-filesystem requirements: https://docs.rs/tempfile/
4. **macOS FSEvents & File Watching:**
   - Apple Developer Documentation, `FSEventStreamCreate` (`latency`, `kFSEventStreamCreateFlagFileEvents`, `kFSEventStreamCreateFlagNoDefer`): https://developer.apple.com/documentation/coreservices/1443980-fseventstreamcreate
   - `notify` & `notify-debouncer-mini` crates (`macos_fsevent`, `Rescan`, APFS `clonefile` caveats): https://docs.rs/notify/ and https://docs.rs/notify-debouncer-mini/
5. **Model Context Protocol (`stdio` Transport & Rust SDK):**
   - MCP Specification — Transports (`stdio`) and Tools (`tools/call`, `structuredContent`, `isError`): https://modelcontextprotocol.io/specification/
   - Official Rust MCP SDK (`modelcontextprotocol/rust-sdk` / `rmcp` crate): https://github.com/modelcontextprotocol/rust-sdk
