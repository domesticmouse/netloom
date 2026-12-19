# Testing, Mutation Gates, and Live `AF_UNIX` IPC

Lessons for `netloom-core`, `netloom-cli`, and `netloom-gui` development and CI.

## Passing Mutation Testing (`cargo-mutants`)

CI runs a daily / manual-dispatch `cargo mutants` sweep on `netloom-core` and `netloom-cli` (`.github/workflows/mutants.yml`); mutation testing is not a PR gate, and can also be run locally on demand with `cargo mutants`.

- **Extract pure helpers for environment and platform branches**: pass `Option<&str>` / `bool` inputs (e.g., env vars, `cfg!(target_os = "macos")`) into a private helper so unit tests deterministically cover every precedence branch, empty-after-`trim()` fallback, character-sanitization predicate, and exact boundary (`103` vs `104` bytes for `sun_path`).
- **Avoid dead `#[cfg(not(unix))]` stub functions**: `cargo-mutants` mutates them as missed on Linux CI; gate the `#[cfg(unix)]` branch inline inside the caller instead.
- **Test both arms of fallback guards**:
  - Verify non-fallback `UnixStream::connect` errors (e.g., an overlong `>104`-byte socket path returning `InvalidInput`) surface `ErrorCode::Ipc` instead of falling back to headless.
  - Verify non-`BoardMismatch` domain errors over live IPC (e.g., `ErrorCode::Conflict` on a stale `--expected-revision`) return over IPC without falling back to headless.

## Testing Live `AF_UNIX` IPC & `!Send` GUI Sessions

- **Keep `!Send` sessions on a dedicated foreground thread**: `DocumentSession` owns `Rc<SceneCache>` (`!Send`), matching GPUI's main-thread ownership. Construct `DocumentSession` inside the spawned foreground dispatcher thread and send `Snapshot` / `Undo` / `Redo` messages over `async_channel` + `oneshot` rather than wrapping it in `Arc<Mutex<_>>`.
- **Use short `/tmp` paths for test sockets**: create socket tempdirs via `tempfile::Builder::new().tempdir_in("/tmp")` so paths stay under macOS's 104-byte `sockaddr_un.sun_path` limit.
- **macOS sandbox & `AF_UNIX` `connect(2)`**: the default command sandbox rejects `UnixStream::connect` with `PermissionDenied` (`Operation not permitted`); run `AF_UNIX` integration tests with `BypassSandbox: true`.

## Incremental Scene & Wire Re-Routing on Live Circuit Edits

- **`SceneCache` unit diffing**: `diff_changed_units` must compare `placement`, `pins`, and `body_bounds` (not only `placement`) so live IPC `batch` pin/net mutations and `symbol refresh` updates trigger incremental A* wire re-routing even when no Unit moved.
