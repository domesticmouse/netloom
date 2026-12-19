# Cross-Platform, Safe, Off-UI-Thread HUD Launcher (Issue #59)

* **Author:** Brett Morgan (domesticmouse)
* **Tracking Issue:** [domesticmouse/netloom#59](https://github.com/domesticmouse/netloom/issues/59)
* **Status:** Proposed
* **Date:** 2026-12-19

--------------------------------------------------------------------------------

## Overview

In `netloom-gui`, the Part Details HUD displays sourcing metadata for the selected component and offers up to three action buttons: `Product Page`, `Open Datasheet`, and `Datasheet URL`. Clicking any of these buttons opens a local datasheet PDF or an external product or datasheet webpage in the user's default OS viewer or browser.

This design replaces the current macOS-only synchronous subprocess calls with a cross-platform, off-UI-thread launcher that validates local datasheet paths and external URLs before invoking the OS opener and reports both validation errors and OS launch failures in the HUD's `status_message`.

## The Problem

Clicking `Product Page`, `Open Datasheet`, or `Datasheet URL` in [overlays.rs](../../crates/netloom-gui/src/overlays.rs) invokes `open_local_datasheet` or `open_external_url` in [hud.rs](../../crates/netloom-gui/src/hud.rs). Both functions call `Command::new("open").arg(...).status()` directly on GPUI's (the Rust GUI framework powering `netloom-gui`) main UI thread.

This causes five user-facing and security problems:

1. **Broken on Linux and Windows:** Calling `Command::new("open")` via `PATH` lookup is macOS-specific; on Linux it either fails or resolves to an unrelated utility such as `openvt`, and on Windows it fails.
2. **UI-thread freeze:** `.status()` blocks GPUI's main UI thread until the OS launcher exits. On slow launches or blocking launchers, the canvas and HUD stop responding to input and repainting.
3. **CLI flag injection and arbitrary file execution:** Passing an unvalidated local `datasheet_path` directly to `open` lets a path starting with `-` be parsed as a CLI flag. In addition, because circuit YAML files can come from shared repositories or external collaborators, a `datasheet_path` pointing to an executable, script, or application bundle (`.app`, `.command`, `.sh`, `.exe`, `.bat`, `.desktop`) or escaping the project directory via `..` or symlinks can execute untrusted code or open arbitrary files outside the project.
4. **Incomplete URL validation:** Checking only `starts_with("http://") || starts_with("https://")` accepts malformed targets such as `"https://"`, `"https://:8080/foo"`, and URLs containing internal whitespace or control characters, while rejecting uppercase schemes like `HTTPS://`.
5. **Hidden `Datasheet URL` fallback and per-frame disk I/O:** `overlays.rs` places `Datasheet URL` in an `else if` branch behind `resolved_datasheet_path`, hiding the web link whenever a local path is configured—even if the local PDF is missing or blocked. Meanwhile, `PartDetailsProjection::for_component` calls `Path::exists()` synchronously during every HUD repaint frame.

## Goals

* **Cross-platform launching:** Opening local datasheets and external URLs is supported and verified on macOS and Linux, and Windows `open::that_detached` (`ShellExecuteW`) dispatch is wired in `launcher.rs` without `cmd.exe` or workspace `unsafe` (pending full `netloom-gui` Windows compilation and `dunce` `\\?\` simplification).
* **Non-blocking UI and worker pools:** Clicking any HUD launch button returns immediately on GPUI's main UI thread and cannot block GPUI's `BackgroundExecutor` pool even when an OS launcher (such as Linux `xdg-open`) stays alive until the viewer closes.
* **Strict local datasheet boundary:** Local datasheet opens only accept relative `.pdf` (ASCII case-insensitive) regular files whose canonical path resolves inside the circuit's project directory (`board_dir`), rejecting circuits without a backing directory (`board_dir: None`), absolute or root/drive-relative paths, `..` traversal, escaping symlinks, and non-PDF or executable file types.
* **Strict external URL validation:** External URL opens parse URLs with the `url` crate, accepting only `http` and `https` schemes with a non-empty host and rejecting Unicode whitespace and control characters, preventing CLI flag and shell injection.
* **Actionable single-line error visibility:** Both upfront validation errors and OS-level launch failures surface asynchronously in the HUD's `status_message` as concise single-line explanations, without overwriting newer unrelated status messages.
* **Always-accessible `Datasheet URL`:** Whenever `datasheet_url` is set on a component, the `Datasheet URL` button is shown alongside `Open Datasheet` if `datasheet_path` is also set.
* **Deterministic testability:** Validation, Unix bounded-wait execution, and status-token race protection are testable in headless unit and mutation tests without opening real desktop applications during `cargo test`.

## Non-Goals

* Porting Unix-only IPC (`crates/netloom-gui/src/ipc.rs`) or other non-launcher parts of `netloom-gui` to Windows (including Windows-only `\\?\` path prefix stripping via `dunce`, which is deferred until `netloom-gui` compiles on Windows).
* Rendering PDFs inside `netloom-gui` (opening in the user's external OS viewer remains the target behavior).
* Supporting non-PDF local datasheet extensions, absolute local datasheet paths, or out-of-project shared datasheet cache directories.
* Preserving the old `hud::open_local_datasheet(&Path)` public signature that omits `board_dir`.
* Eliminating OS-level TOCTOU (time-of-check to time-of-use) races between canonicalization and the external viewer opening the path.

## Open Questions

None.

## Critical User Journeys (CUJs)

### CUJ 1: Opening a Valid Local Datasheet PDF

* **Given:** A circuit loaded from `<project_dir>/main.circuit.yaml` with a component whose `sourcing.datasheet_path` is `datasheets/C2878713.pdf`, and that file exists as a regular PDF inside `<project_dir>`.
* **When:** The user selects the component and clicks `Open Datasheet` in the Part Details HUD.
* **Then:** The HUD immediately shows `"Opening datasheet datasheets/C2878713.pdf"` without freezing canvas pan/zoom. Off the UI thread, the launcher verifies relative path, `.pdf` extension, regular file, and canonical containment inside `<project_dir>`, invokes the OS viewer, and updates `status_message` to `"Opened datasheet datasheets/C2878713.pdf"` once the launcher exits `0` or remains running past the 1.5s grace window.

### CUJ 2: Opening an External Product or Datasheet URL

* **Given:** A selected component with `sourcing.product_url` and/or `sourcing.datasheet_url` set to a valid `http://` or `https://` URL (even if `datasheet_path` is also set).
* **When:** The user clicks `Product Page` or `Datasheet URL` in the Part Details HUD.
* **Then:** Both `Open Datasheet` and `Datasheet URL` are visible when both fields are populated. Clicking a URL button immediately sets `"Opening <url>"`, validates the URL off the UI thread, launches the OS default browser, and updates `status_message` to `"Opened <url>"` on success.

### CUJ 3: Blocked Unsafe or Out-of-Project Local Datasheet

* **Given:** A circuit whose component sets `sourcing.datasheet_path` to an absolute or rooted path (`/etc/passwd.pdf`, or `\evil.pdf` on Windows), an existing traversal path (`../secret.pdf`), a symlink escaping `<project_dir>`, a non-PDF file (`scripts/run.command`), a directory, a missing file (including a non-existent `../missing.pdf`), or a caller with `board_dir: None`.
* **When:** The user clicks `Open Datasheet`.
* **Then:** No OS launcher process is spawned. `status_message` updates with a concise single-line explanation of the exact rejection reason (for example, absolute path rejected, escapes project directory, unsupported extension, or file not found).

### CUJ 4: OS Launcher Failure Visibility

* **Given:** A valid local `.pdf` inside `<project_dir>` or a valid `https://` URL on a system where the OS opener fails to spawn or exits non-zero within the 1.5s grace window (for example, no configured browser or PDF handler on a headless Linux desktop).
* **When:** The user clicks `Open Datasheet`, `Product Page`, or `Datasheet URL`.
* **Then:** The UI remains responsive, and `status_message` updates asynchronously with a concise single-line error stating why the OS launcher failed (including exit status or OS error).

## Technical Plan (Architecture)

### Architectural Overview

The design separates pure in-memory HUD view-model projection (`hud.rs`) from target validation and cross-platform OS execution (`launcher.rs`), and moves all filesystem checks and subprocess waits off GPUI's main UI thread and off GPUI's shared `BackgroundExecutor` pool.

```text
User clicks HUD button (Product Page / Open Datasheet / Datasheet URL)
  │
  ▼  [GPUI Main UI Thread — overlays.rs / app.rs]
  1. Acquire status token ("Opening ...") via StatusMessageState + repaint
  2. Spawn dedicated OS thread ("netloom-open") with oneshot::Sender<Result<(), LaunchError>>
  3. Detach GPUI async task awaiting oneshot::Receiver
  │
  ▼  [Dedicated OS Thread — launcher.rs]
  4. Validate target off-thread into typed ValidatedLocalDatasheet or ValidatedExternalUrl
  5. Segment OS launch by platform:
       • Windows: open::that_detached(target) (Win32 ShellExecuteW; zero cmd.exe)
       • Unix (macOS / Linux): open::commands(target) with null stdio + 1.5s bounded wait
           - Exits 0 / fails quickly ──► send Result<(), LaunchError>
           - Still running at 1.5s   ──► send Ok(()), then reap child on same thread
  │
  ▼  [GPUI Main UI Thread — async wakeup]
  6. Update StatusMessageState if token is still current + repaint
```

### Key Components & Module Boundaries

#### 1. Validation & Off-Thread Launching (`crates/netloom-gui/src/launcher.rs`)

* **Typed Error (`LaunchError` via `thiserror::Error`):** Covers every validation and launch failure as a concise single-line message (`MissingProjectDir`, `EmptyTarget`, `AbsoluteDatasheetPath`, `DatasheetNotFound`, `PathOutsideProject`, `NotARegularFile`, `UnsupportedExtension`, `InvalidUrl`, `Io`, `LauncherFailed`). Because `Io` wraps `std::io::Error`, `LaunchError` does not derive `PartialEq`; tests match variants with `matches!(...)`.
* **Validated Newtypes:**
  * `ValidatedLocalDatasheet(PathBuf)` — produced only by `validate_local_datasheet`. Enforces a backing `board_dir` (normalizing an empty `parent()` from bare-filename CLI launches to `.`), rejects absolute and root/drive-relative paths, canonicalizes `board_dir` and target, verifies canonical containment inside `board_dir` (returning `DatasheetNotFound` if the target does not exist and `PathOutsideProject` if an existing target escapes `board_dir`), requires a regular file, and requires a `.pdf` extension (ASCII case-insensitive) on the **canonicalized** path (preventing an in-project symlink such as `fake.pdf -> evil.sh`). Canonicalization guarantees the resolved path starts with `/` (Unix) or a drive/UNC prefix (Windows), structurally preventing CLI flag injection even when a legitimate filename inside `board_dir` starts with `-` (such as `-datasheet.pdf`).
  * `ValidatedExternalUrl(String)` — produced only by `validate_external_url`. Trims leading/trailing whitespace, rejects empty input and internal Unicode whitespace or control characters, parses with `url::Url::parse`, requires an `http` or `https` scheme with a non-empty host, and stores the trimmed URL string. Scheme enforcement structurally guarantees the URL starts with `h`/`H`, preventing CLI flag injection.
* **Platform-Segmented Execution (No Public Runner Trait):**
  * Public API stays minimal: `validate_local_datasheet`, `validate_external_url`, `launch_local_datasheet_async`, and `launch_external_url_async` — both async functions return `oneshot::Receiver<Result<(), LaunchError>>`.
  * On Windows (`#[cfg(target_os = "windows")]`), execution calls `open::that_detached(target)` (Win32 `ShellExecuteW` inside `open = "5"`, zero `cmd.exe`, zero workspace `unsafe`), returning immediately with no child process to poll or reap.
  * On Unix (`#[cfg(not(target_os = "windows"))]`), execution delegates to an internal helper `run_commands_with_grace` using `open::commands(target)` with null stdio, candidate fallback (trying the next candidate on spawn failure, `try_wait` error, or non-zero exit within a 1.5s per-candidate grace timeout), and same-thread child reaping after sending `Ok(())`. Unit tests call `run_commands_with_grace` directly with `true`, `false`, and `sleep` to exercise the real wait, fallback, and reaping loop.
  * Each click runs on a dedicated OS thread (`"netloom-open"`), so GPUI's main UI thread and `BackgroundExecutor` pool (shared with IPC and file watching) are never blocked by launcher validation or subprocess waits. Thread-spawn failures send `Err(LaunchError::Io { .. })` over the `oneshot` channel instead of panicking.

#### 2. Pure In-Memory HUD Projection (`crates/netloom-gui/src/hud.rs`)

* Removes `open_local_datasheet`, `open_external_url`, `resolved_datasheet_path`, `datasheet_exists`, and the `board_dir` parameter from `PartDetailsProjection::from_selection` and `for_component`.
* **Intentional UX trade-off:** Dropping `datasheet_exists` removes the pre-click `"Datasheet (missing)"` outline-button label (`overlays.rs:509-522`), shifting missing-file detection from per-frame render time to off-thread click time so HUD repaints perform zero synchronous disk I/O.

#### 3. Status-Race Guard & HUD Wiring (`crates/netloom-gui/src/app.rs` & `crates/netloom-gui/src/overlays.rs`)

* **GPUI-Independent `StatusMessageState` (`app.rs`):** Wraps private `message: Option<String>` and `generation: u64` with `set` (including `set(None)` incrementing `generation`), `update_if_current`, and `as_deref`. Stored privately on the root `SchematicView` so the compiler prevents sibling modules from bypassing the generation counter, and unit-tested directly without GPUI so unit tests can cover every token-guard branch under `cargo mutants`.
* **Part Details HUD (`overlays.rs`):**
  * Renders `Open Datasheet` whenever `SourcingProjection::datasheet_path` (`s.datasheet_path`) is populated, passing the raw path string and the parent directory of the active circuit YAML from `DocumentSession` (the loaded board state) (`board_dir: None` remains a defensive contract for callers without a backing directory).
  * Always renders `Datasheet URL` alongside `Open Datasheet` whenever `s.datasheet_url` is populated (removing the `else if` coupling).
  * On click, records `"Opening ..."` via `StatusMessageState`, awaits the `oneshot::Receiver<Result<(), LaunchError>>` in a detached GPUI async task, and applies the completion, `LaunchError`, or channel-cancellation message only if the status token is still current.

### Dependencies & Workspace Constraints

* Workspace `Cargo.toml` enforces `unsafe_code = "forbid"`, `missing_docs = "warn"`, and `clippy::pedantic = "warn"`.
* Add `open = "5"` and `url = "2"` to workspace dependencies and `crates/netloom-gui/Cargo.toml`.
* Enable existing workspace dependency `thiserror.workspace = true` in `crates/netloom-gui/Cargo.toml`.
* Reuse existing `futures-channel.workspace = true` (`futures_channel::oneshot`) already present in `crates/netloom-gui/Cargo.toml`.

## Alternatives Considered

### Alternative A: Issue #59's Original Proposal (`Command::new("open").arg("--").arg(path).spawn()`)

* **Pros:** Minimal diff inside `hud.rs`; zero new dependencies; avoids blocking GPUI's main UI thread.
* **Cons:** Remains macOS-only; macOS `/usr/bin/open` uses `--args` rather than treating `--` as a general end-of-options delimiter; calling `.spawn()` without awaiting the child drops exit-status error reporting and leaks unreaped zombie processes until `netloom-gui` exits; still allows executing arbitrary local file types (`.app`, `.command`, `.sh`) or paths outside `board_dir`.
* **Reason for Rejection:** Does not work cross-platform, leaves local file execution and directory traversal unmitigated, and hides OS launch failures from `status_message`.

### Alternative B: GPUI's Built-In `cx.open_url(...)`

* **Pros:** Zero new dependencies; delegates directly to GPUI's platform layer (`NSWorkspace` on macOS, `xdg-open` on Linux, `ShellExecute` on Windows) with no shell invocation.
* **Cons:** Fire-and-forget (`()` return type) — OS-level launch failures cannot be reported back to the HUD's `status_message`; does not provide local `.pdf` containment validation.
* **Reason for Rejection:** Silently drops OS-level launch errors, preventing users from understanding why a target failed to open.

### Alternative C: Custom `#[cfg(target_os)]` `Command` Wrappers (Without `open` Crate)

* **Pros:** Avoids adding `open = "5"` to `Cargo.toml`; full manual control over spawned arguments.
* **Cons:** On Windows, `cmd /C start` introduces shell metacharacter injection (`&`, `|`, `%VAR%`, `^`), while workspace `unsafe_code = "forbid"` blocks calling Win32 `ShellExecuteW` directly via FFI; requires maintaining platform-specific fallback lists (for example Linux `xdg-open` / `gio open` / `kde-open`) by hand.
* **Reason for Rejection:** Reintroduces Windows `cmd.exe` shell injection or requires violating workspace `unsafe_code = "forbid"`, while increasing cross-platform maintenance burden.

### Alternative D: Blocking `.status()` Inside `cx.background_executor().spawn(...)`

* **Pros:** Uses GPUI's existing background thread pool without spawning dedicated OS threads.
* **Cons:** On Linux, `xdg-open` can stay alive until the user closes the PDF viewer or browser, pinning a `BackgroundExecutor` worker thread shared with IPC and the file watcher and delaying `"Opened ..."` until the viewer exits.
* **Reason for Rejection:** Violates the non-blocking worker-pool goal and delays HUD status updates until the external viewer exits.

### Alternative E: Relaxed Local Path Policy (Trusted Input, Extension-Only, or Absolute Paths Inside `board_dir`)

* **Pros:** Supports shared out-of-tree datasheet caches, arbitrary file types, or absolute local paths pointing into the project folder without rejecting them.
* **Cons:** Opening a cloned or shared circuit YAML could execute scripts/bundles or read files outside the project directory; allowing absolute paths or non-PDF extensions reduces circuit file portability across machines.
* **Reason for Rejection:** Leaves untrusted or shared circuit repositories able to execute local scripts/bundles or break portability across machines.

### Alternative F: Keep `Datasheet URL` Hidden When `datasheet_path` Is Set

* **Pros:** Keeps one fewer button in the Part Details HUD when both `datasheet_path` and `datasheet_url` are populated.
* **Cons:** Hides the working web link whenever a local `datasheet_path` is missing, moved, or rejected by policy.
* **Reason for Rejection:** Violates the always-accessible `Datasheet URL` goal when a component defines both a local path and a web URL.

### Alternative G: Public `LaunchRunner` Trait & Hand-Rolled URL Authority Parsing

* **Pros:** Allows mocking launch calls outside `launcher.rs` and avoids adding the `url` crate.
* **Cons:** A single-implementation public trait (`LaunchRunner`) expands public API surface while letting mocks bypass the real bounded-wait and reaping loop; hand-rolling `userinfo@`/`:port`/IPv6 authority checks reinvents RFC 3986 parsing with subtle edge-case bugs.
* **Reason for Rejection:** Direct unit testing of the internal Unix `run_commands_with_grace` helper tests the real concurrency path with less API surface, and `url = "2"` provides standard RFC 3986 validation without bespoke string parsing.

## Risks & Mitigations

* **Windows `cmd.exe` injection via `open::commands`:** `open::commands(...)` constructs `cmd.exe /C start` on Windows, which splits URLs containing `&`. *Mitigation:* Segment `#[cfg(target_os = "windows")]` to call `open::that_detached` (Win32 `ShellExecuteW`), reserving `open::commands` for Unix only.
* **Long-lived reaper threads on blocking Unix launchers:** On Linux systems where `xdg-open` stays alive until the PDF viewer or browser closes, the `"netloom-open"` OS thread remains parked in `child.wait()` for the lifetime of that viewer. *Mitigation:* Launches are only triggered by explicit single-user HUD button clicks, keeping thread count bounded by open user-launched viewers; thread-spawn failures return `LaunchError::Io` instead of panicking.
* **OS-level TOCTOU on local PDFs:** A validated path could be replaced on disk between `fs::canonicalize` and the external viewer opening it. *Mitigation:* Accepted as inherent residual risk of path-based OS launchers.
* **Stale-token suppression of delayed launch errors:** If a user triggers another status update (save, undo, IPC) during the 1.5s grace window, an asynchronous launch failure for the earlier click is discarded when `StatusMessageState::update_if_current` sees `generation != token`. *Accepted trade-off:* Prevents stale async completions from clobbering newer status messages.
* **Removal of pre-click `"Datasheet (missing)"` indicator:** Shifting existence checks out of `PartDetailsProjection::for_component` eliminates per-frame disk I/O at the cost of reporting missing local PDFs on click rather than during HUD render. *Mitigation:* `Datasheet URL` remains visible alongside `Open Datasheet`, and clicking `Open Datasheet` reports `DatasheetNotFound` immediately in the status bar.
* **Deferred Windows `\\?\` prefix stripping:** `std::fs::canonicalize` on Windows returns extended-length `\\?\` paths that some PDF viewers reject. *Mitigation:* Deferred to `Future Improvements` until `netloom-gui` compiles on Windows.

## Non-Functional Requirements

* **Security & Privacy:**
  * Local datasheet paths are restricted to relative `.pdf` regular files canonically contained inside `board_dir`, rejecting root/drive-relative paths, `..` traversal, escaping symlinks, and executable/bundle targets.
  * External URLs are parsed by `url = "2"`, restricting to `http`/`https` with a non-empty host and rejecting Unicode whitespace and control characters, with zero `cmd.exe` invocation.
* **Performance & Latency:**
  * Zero synchronous filesystem I/O (`Path::exists()`, `fs::canonicalize()`) and zero subprocess waits on GPUI's main UI thread or inside `PartDetailsProjection::for_component`.
  * One dedicated OS thread (`"netloom-open"`) per user click, which exits once the OS launcher process terminates; no `BackgroundExecutor` pool threads are pinned by long-lived viewers.
  * `Stdio::null()` on stdin/stdout/stderr prevents pipe-inheritance deadlocks when GUI viewers outlive the launcher.
* **Compatibility & Rollback:**
  * Public API change is internal to the workspace (`netloom-gui::hud::open_*` moved to `netloom-gui::launcher::*` and `PartDetailsProjection` signatures updated); no circuit YAML schema or IPC protocol changes.
  * Rollback is a revert of the changes to `Cargo.toml`, `Cargo.lock`, `crates/netloom-gui/Cargo.toml`, `crates/netloom-gui/src/lib.rs`, `crates/netloom-gui/src/launcher.rs`, `crates/netloom-gui/src/hud.rs`, `crates/netloom-gui/src/app.rs`, `crates/netloom-gui/src/overlays.rs`, `crates/netloom-gui/tests/hud_palette_drawers.rs`, and `crates/netloom-gui/src/README.md`.

## Future Improvements

* **Windows `\\?\` canonical path simplification:** When `netloom-gui` (including `ipc.rs`) is ported to Windows, add `dunce = "1"` under `[target.'cfg(windows)'.dependencies]` and simplify canonical local datasheet paths before passing them to `open::that_detached`.

--------------------------------------------------------------------------------

## Detailed Implementation Plan

The implementation is partitioned into three incremental phases, each leaving the workspace buildable and testable.

### Phase 1: Dependencies and Standalone `launcher.rs`

#### 1. `Cargo.toml` (Modify)

* **Type / Scope:** Workspace dependency manifest.
* **Proposed Changes:** Add `open = "5"` and `url = "2"` under `[workspace.dependencies]`.

#### 2. `crates/netloom-gui/Cargo.toml` (Modify)

* **Type / Scope:** Crate dependency manifest.
* **Proposed Changes:** Add `open.workspace = true`, `url.workspace = true`, and `thiserror.workspace = true` under `[dependencies]`. Reuse existing `futures-channel.workspace = true`.

#### 3. `Cargo.lock` (Modify)

* **Type / Scope:** Workspace lockfile.
* **Proposed Changes:** Regenerated when Cargo resolves `open = "5"` and `url = "2"`.

#### 4. `crates/netloom-gui/src/lib.rs` (Modify)

* **Type / Scope:** Library module root.
* **Proposed Changes:** Export `pub mod launcher;` alongside existing modules.

#### 5. `crates/netloom-gui/src/launcher.rs` (Create)

* **Type / Scope:** Cross-platform validation and off-UI-thread OS launcher module (all `pub` items and variants documented to satisfy workspace `missing_docs = "warn"`).
* **Proposed Changes:**
  * Define `pub enum LaunchError` deriving `Debug, thiserror::Error` with concise single-line `#[error(...)]` messages (no `PartialEq` due to `std::io::Error`):
    * `MissingProjectDir`
    * `EmptyTarget`
    * `AbsoluteDatasheetPath { raw: String }`
    * `DatasheetNotFound { path: String }`
    * `PathOutsideProject { path: String }`
    * `NotARegularFile { path: String }`
    * `UnsupportedExtension { path: String }`
    * `InvalidUrl { url: String, reason: &'static str }`
    * `Io { context: String, source: std::io::Error }`
    * `LauncherFailed { target: String, status: String }`
  * Define validated newtypes `pub struct ValidatedLocalDatasheet(PathBuf)` (`pub fn as_path(&self) -> &Path`) and `pub struct ValidatedExternalUrl(String)` (`pub fn as_str(&self) -> &str`).
  * Implement `pub fn validate_local_datasheet(raw_path: &str, board_dir: Option<&Path>) -> Result<ValidatedLocalDatasheet, LaunchError>`:
    1. Trim `raw_path`; reject empty strings (`EmptyTarget`).
    2. Require `board_dir: Some(dir)`, normalizing `dir.as_os_str().is_empty()` to `Path::new(".")`; return `MissingProjectDir` when `None`.
    3. Reject any path whose `Path::components()` contains `Component::Prefix(_)` or `Component::RootDir` (`AbsoluteDatasheetPath`).
    4. Canonicalize `board_dir`, mapping errors to `Io { context: "project directory", source }`.
    5. Join `canonical_board_dir.join(trimmed)` and canonicalize, mapping `ErrorKind::NotFound` to `DatasheetNotFound` and other I/O errors to `Io`.
    6. Reject if `!canonical_target.starts_with(&canonical_board_dir)` (`PathOutsideProject`).
    7. Check `fs::metadata(&canonical_target)` (mapping `std::io::Error` into `LaunchError::Io { context, source }` via `.map_err(...)`) and require `.is_file()`; reject non-regular files (`NotARegularFile`).
    8. Check `canonical_target.extension().and_then(OsStr::to_str).is_some_and(|e| e.eq_ignore_ascii_case("pdf"))`; reject others (`UnsupportedExtension`).
  * Implement `pub fn validate_external_url(raw_url: &str) -> Result<ValidatedExternalUrl, LaunchError>`:
    1. Trim outer whitespace; reject empty strings (`EmptyTarget`).
    2. Reject any character where `char::is_whitespace()` or `char::is_control()` (`InvalidUrl`).
    3. Parse with `url::Url::parse(trimmed)`, mapping parse errors to `InvalidUrl`.
    4. Require `matches!(parsed.scheme(), "http" | "https")` and `parsed.has_host()`, otherwise `InvalidUrl`.
    5. Return `ValidatedExternalUrl(trimmed.to_owned())`.
  * Implement platform-segmented OS launch execution:
    * `#[cfg(target_os = "windows")]`: call `open::that_detached(target)` and map `io::Error` to `LaunchError::Io`, sending the result directly on `oneshot::Sender<Result<(), LaunchError>>`.
    * `#[cfg(not(target_os = "windows"))]`: implement internal helper `fn run_commands_with_grace(commands: Vec<Command>, grace: Duration, target_label: &str, tx: oneshot::Sender<Result<(), LaunchError>>)`:
      * If `commands` is empty, send `Err(LaunchError::LauncherFailed { target, status: "no OS opener commands available" })`.
      * For each candidate `Command`, set `stdin`, `stdout`, and `stderr` to `Stdio::null()`, spawn it, and poll `child.try_wait()` every 25ms up to `grace` (`1500ms` per candidate in production).
      * If `try_wait()` returns `Ok(Some(status))` with `status.success()`, send `Ok(())` and return.
      * If spawn fails, `try_wait()` returns `Err(source)`, or `status` is non-zero, record the error (preferring `LauncherFailed` over `Io` if any candidate spawned and exited non-zero) and continue to the next candidate; if all candidates fail, send the recorded error.
      * If the child is still running at `grace`, send `Ok(())` on `tx` first, then call `let _ = child.wait()` on the same OS thread before returning so no zombie process remains.
  * Implement `pub fn launch_local_datasheet_async(raw_path: String, board_dir: Option<PathBuf>) -> oneshot::Receiver<Result<(), LaunchError>>` and `pub fn launch_external_url_async(raw_url: String) -> oneshot::Receiver<Result<(), LaunchError>>`. Each creates a `oneshot::channel()` and spawns a dedicated OS thread named `"netloom-open"`; if `std::thread::Builder::spawn` returns `Err(source)`, send `Err(LaunchError::Io { context: "launch worker thread", source })` on `tx` immediately instead of panicking.
  * Add unit tests (using `matches!(...)`) covering all 10 `LaunchError` variants, relative `-weird.pdf` inside `board_dir`, uppercase `.PDF` and `HTTPS://`, bare `""` `board_dir` normalization, in-project vs. escaping symlinks, malformed URLs (`https://:8080`, `https://user@`, Unicode control/whitespace chars), and direct tests of `run_commands_with_grace` with `true`, `false`, and `sleep` verifying immediate success, candidate fallback, non-zero failure, and grace-timeout reaping.

* **Phase 1 Checkpoint:** `cargo test -p netloom-gui --lib launcher`

### Phase 2: Status Guard, Pure `hud.rs`, and HUD Wiring

#### 6. `crates/netloom-gui/src/app.rs` (Modify)

* **Type / Scope:** Root `SchematicView` status state management.
* **Proposed Changes:**
  * Define a pure-Rust `pub(crate) struct StatusMessageState` with private `message: Option<String>` and `generation: u64`, plus `pub(crate) fn set(&mut self, msg: Option<String>) -> u64` (wrapping increment), `pub(crate) fn update_if_current(&mut self, token: u64, msg: String) -> bool`, and `pub(crate) fn as_deref(&self) -> Option<&str>`.
  * Replace `pub(crate) status_message: Option<String>` on `SchematicView` with private `status: StatusMessageState` (and `pub(crate) fn set_status_message` / `pub(crate) fn update_status_if_current` delegates).
  * Route all existing `status_message` assignments in `app.rs` (including the IPC startup callback in `run_app_with_socket` at `app.rs:1582`) through `set_status_message`, and update the read site in `SchematicView::render_top_hud` (`app.rs:1111`) to read `self.status.as_deref()`.
  * Add unit tests for `StatusMessageState` covering token monotonicity, matching update, stale-token rejection, and clearing to `None`, targeting zero surviving mutants on `StatusMessageState` under `cargo mutants`.

#### 7. `crates/netloom-gui/src/hud.rs` (Modify)

* **Type / Scope:** Pure in-memory Part Details HUD view-model projection.
* **Proposed Changes:**
  * Update the module doc comment (`hud.rs:1`) to remove `"and external link/datasheet launcher"`.
  * Remove `open_local_datasheet`, `open_external_url`, and unused `std::path`/`std::process`/`anyhow` imports.
  * Remove `resolved_datasheet_path` and `datasheet_exists` fields from `SourcingProjection` (retaining `datasheet_path: Option<String>`).
  * Remove `board_dir: Option<&Path>` from `PartDetailsProjection::from_selection` and `PartDetailsProjection::for_component`.

#### 8. `crates/netloom-gui/src/overlays.rs` (Modify)

* **Type / Scope:** Part Details HUD rendering and button click handlers.
* **Proposed Changes:**
  * Import `std::path::{Path, PathBuf}` and `crate::launcher::{launch_external_url_async, launch_local_datasheet_async}`; remove `open_external_url` / `open_local_datasheet` imports from `hud`.
  * In `render_part_details_hud`, call `PartDetailsProjection::from_selection(&self.session.circuit, &self.selection)` and pass `board_dir: Option<PathBuf>` (`self.session.store.paths().circuit_yaml.parent().map(Path::to_path_buf)`) to `render_sourcing_section`.
  * In `render_sourcing_section`:
    * Render `Open Datasheet` (primary button, tooltip showing `raw_path`) whenever `s.datasheet_path` is `Some(raw_path)`. On click, set `"Opening datasheet {raw_path}"` via `set_status_message`, start `launch_local_datasheet_async(raw_path, board_dir)`, and detach a GPUI `cx.spawn` task that awaits the `oneshot::Receiver` and calls `cx.notify()` only when `update_status_if_current(token, ...)` returns `true`, using:
      * `Ok(Ok(()))` -> `"Opened datasheet {raw_path}"`
      * `Ok(Err(err))` -> `"Datasheet open failed: {err}"`
      * `Err(_)` (canceled) -> `"Datasheet open failed: launcher worker exited unexpectedly"`
    * Change `else if let Some(ds_url) = s.datasheet_url.clone()` to `if let Some(ds_url) = s.datasheet_url.clone()` so `Datasheet URL` is always shown alongside `Open Datasheet` when populated.
    * Wire `Product Page` and `Datasheet URL` clicks to set `"Opening {url}"` via `set_status_message`, start `launch_external_url_async(url)`, and detach `cx.spawn` calling `cx.notify()` when `update_status_if_current(token, ...)` returns `true` with `"Opened {url}"`, `"Open URL failed: {err}"`, or `"Open URL failed: launcher worker exited unexpectedly"` on `oneshot::Canceled`.

* **Phase 2 Checkpoint:** `cargo build --workspace && cargo test -p netloom-gui --lib`

### Phase 3: Integration Tests, Documentation, and Full Verification

#### 9. `crates/netloom-gui/tests/hud_palette_drawers.rs` (Modify)

* **Type / Scope:** Integration tests for HUD projection and launcher validation.
* **Proposed Changes:**
  * Update `PartDetailsProjection::from_selection` and `for_component` calls to remove the dropped `board_dir` argument and `resolved_datasheet_path`/`datasheet_exists` assertions.
  * Replace `open_local_datasheet` / `open_external_url` checks with `netloom_gui::launcher::{validate_local_datasheet, validate_external_url, LaunchError}` assertions covering valid relative `.pdf`, missing file, absolute/rooted path, `..` traversal, escaping symlink, non-PDF file, `board_dir: None`, and invalid URLs (`javascript:`, `file://`, empty host, `https://:8080`, control characters).

#### 10. `crates/netloom-gui/src/README.md` (Modify)

* **Type / Scope:** Module documentation.
* **Proposed Changes:** Document `launcher.rs` and its invariants (cross-platform `open` + `url` crates, Windows `ShellExecuteW` via `open::that_detached`, Unix bounded-wait `open::commands` with reaping, relative `.pdf` containment inside `board_dir`, `StatusMessageState` race guard), and remove outdated references to `hud.rs:open_local_datasheet`, `hud.rs:open_external_url`, and macOS-only `Command::new("open")`.

### Verification Plan

* **Compilation/Build:** `cargo build --workspace`
* **Static Analysis & Linting:** `cargo clippy --workspace --all-targets -- -D warnings` (enforcing `unsafe_code = "forbid"`, `missing_docs = "warn"`, and `clippy::pedantic = "warn"`)
* **Unit & Integration Tests:** `cargo test --workspace` (including `launcher.rs` and `StatusMessageState` unit tests and updated `hud_palette_drawers.rs` integration tests; zero real desktop viewers spawned during test runs)
* **Mutation Testing:** `cargo mutants --in-diff <diff> -p netloom-gui` (per [docs/agents/testing-and-ipc.md](../../docs/agents/testing-and-ipc.md)) to verify the tests kill mutants in every security check, boundary condition, and status-token guard
* **Manual GUI Verification:** Launch `netloom-gui` on a fixture circuit (both with a full path and with a bare filename from the circuit directory), verify `Open Datasheet`, `Product Page`, and `Datasheet URL` all open without freezing pan/zoom, confirm `Datasheet URL` stays visible alongside `Open Datasheet`, and verify a missing or disallowed `datasheet_path` shows a concise single-line error in the status bar

--------------------------------------------------------------------------------

*Drafted with EGM*
