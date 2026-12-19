//! Cross-platform, off-UI-thread launcher for Part Details HUD datasheets and external URLs.
//!
//! Validates local datasheet paths (relative `.pdf` regular files canonically contained inside
//! the circuit's project directory) and external URLs (`http`/`https` with a non-empty host and
//! no Unicode whitespace or control characters) before invoking the OS opener on a dedicated
//! worker thread (`"netloom-open"`).

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
#[cfg(not(target_os = "windows"))]
use std::process::{Command, Stdio};
use std::thread;
#[cfg(not(target_os = "windows"))]
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use thiserror::Error;
use url::Url;

/// Grace period for polling Unix OS launcher exit status before reporting success and
/// continuing to reap the child process on the worker thread.
#[cfg(not(target_os = "windows"))]
const LAUNCH_GRACE_TIMEOUT: Duration = Duration::from_millis(1500);

/// Polling interval while waiting for a Unix OS launcher child to exit within the grace window.
#[cfg(not(target_os = "windows"))]
const LAUNCH_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Concise single-line error returned when validating or launching a local datasheet or URL.
#[derive(Debug, Error)]
pub enum LaunchError {
    /// Circuit has no backing project directory on disk (`board_dir` is `None`).
    #[error("local datasheets require a saved circuit with a project directory")]
    MissingProjectDir,
    /// Provided path or URL is empty or whitespace-only.
    #[error("target path or URL is empty")]
    EmptyTarget,
    /// Local datasheet path is absolute or has a root/drive prefix.
    #[error("datasheet path must be relative to the project directory: {raw}")]
    AbsoluteDatasheetPath {
        /// Raw path from the circuit file.
        raw: String,
    },
    /// Local datasheet path does not exist on disk.
    #[error("datasheet not found: {path}")]
    DatasheetNotFound {
        /// Missing datasheet path.
        path: String,
    },
    /// Canonical local datasheet path resolves outside the project directory.
    #[error("datasheet resolves outside project directory: {path}")]
    PathOutsideProject {
        /// Escaping datasheet path.
        path: String,
    },
    /// Canonical local datasheet path points to a directory, bundle, or special file.
    #[error("datasheet target is not a regular file: {path}")]
    NotARegularFile {
        /// Non-regular target path.
        path: String,
    },
    /// Canonical local datasheet path does not have a `.pdf` extension.
    #[error("only .pdf local datasheets are supported: {path}")]
    UnsupportedExtension {
        /// Target path with disallowed extension.
        path: String,
    },
    /// External URL failed validation.
    #[error("invalid URL ({reason}): {url}")]
    InvalidUrl {
        /// Rejected URL string.
        url: String,
        /// Short validation failure reason.
        reason: &'static str,
    },
    /// Filesystem, thread-spawn, or OS launcher I/O error.
    #[error("{context}: {source}")]
    Io {
        /// Operation context describing what failed.
        context: String,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
    /// OS launcher process exited with a non-zero status within the grace window.
    #[error("OS launcher failed for {target} ({status})")]
    LauncherFailed {
        /// Target path or URL passed to the launcher.
        target: String,
        /// Exit status or failure description.
        status: String,
    },
}

/// Validated canonical path to a local `.pdf` datasheet inside the circuit's project directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedLocalDatasheet(PathBuf);

impl ValidatedLocalDatasheet {
    /// Returns the validated canonical filesystem path.
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

/// Validated external `http://` or `https://` URL ready for the OS browser launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedExternalUrl(String);

impl ValidatedExternalUrl {
    /// Returns the validated URL string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Validates a relative local datasheet path against the circuit's project directory (`board_dir`).
///
/// Enforces:
/// 1. Non-empty trimmed path and `Some(board_dir)` (normalizing `""` to `"."`).
/// 2. Relative path only (no `Component::Prefix` or `Component::RootDir`).
/// 3. Canonical containment inside canonicalized `board_dir`.
/// 4. Regular file (`is_file()`) and ASCII case-insensitive `.pdf` extension on the canonical path.
pub fn validate_local_datasheet(
    raw_path: &str,
    board_dir: Option<&Path>,
) -> Result<ValidatedLocalDatasheet, LaunchError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err(LaunchError::EmptyTarget);
    }

    let raw_board_dir = board_dir.ok_or(LaunchError::MissingProjectDir)?;
    let normalized_board_dir = if raw_board_dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        raw_board_dir
    };

    let rel = Path::new(trimmed);
    if rel
        .components()
        .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
    {
        return Err(LaunchError::AbsoluteDatasheetPath {
            raw: trimmed.to_owned(),
        });
    }

    let canonical_board_dir =
        fs::canonicalize(normalized_board_dir).map_err(|source| LaunchError::Io {
            context: format!("project directory {}", normalized_board_dir.display()),
            source,
        })?;

    let candidate = canonical_board_dir.join(rel);
    let canonical_target = fs::canonicalize(&candidate).map_err(|source| {
        if source.kind() == io::ErrorKind::NotFound {
            LaunchError::DatasheetNotFound {
                path: trimmed.to_owned(),
            }
        } else {
            LaunchError::Io {
                context: format!("datasheet {trimmed}"),
                source,
            }
        }
    })?;

    if !canonical_target.starts_with(&canonical_board_dir) {
        return Err(LaunchError::PathOutsideProject {
            path: trimmed.to_owned(),
        });
    }

    let metadata = fs::metadata(&canonical_target).map_err(|source| LaunchError::Io {
        context: format!("datasheet metadata for {trimmed}"),
        source,
    })?;
    if !metadata.is_file() {
        return Err(LaunchError::NotARegularFile {
            path: trimmed.to_owned(),
        });
    }

    let is_pdf = canonical_target
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
    if !is_pdf {
        return Err(LaunchError::UnsupportedExtension {
            path: trimmed.to_owned(),
        });
    }

    Ok(ValidatedLocalDatasheet(canonical_target))
}

/// Validates an external URL for opening in the OS default web browser.
///
/// Trims outer whitespace, rejects empty strings and any remaining Unicode whitespace or control
/// characters, parses with [`url::Url::parse`], and requires an `http` or `https` scheme with a
/// non-empty host.
pub fn validate_external_url(raw_url: &str) -> Result<ValidatedExternalUrl, LaunchError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(LaunchError::EmptyTarget);
    }

    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(LaunchError::InvalidUrl {
            url: trimmed.to_owned(),
            reason: "contains whitespace or control characters",
        });
    }

    let parsed = Url::parse(trimmed).map_err(|_| LaunchError::InvalidUrl {
        url: trimmed.to_owned(),
        reason: "malformed URL",
    })?;

    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(LaunchError::InvalidUrl {
            url: trimmed.to_owned(),
            reason: "only http and https URLs are allowed",
        });
    }

    if !parsed.has_host() {
        return Err(LaunchError::InvalidUrl {
            url: trimmed.to_owned(),
            reason: "missing host",
        });
    }

    Ok(ValidatedExternalUrl(trimmed.to_owned()))
}

/// Launches a local datasheet PDF on a dedicated `"netloom-open"` OS thread.
///
/// Performs all filesystem validation and OS opener execution off GPUI's main UI thread and off
/// GPUI's `BackgroundExecutor` pool, returning a [`oneshot::Receiver`] that resolves to `Ok(())`
/// or a single-line [`LaunchError`].
pub fn launch_local_datasheet_async(
    raw_path: String,
    board_dir: Option<PathBuf>,
) -> oneshot::Receiver<Result<(), LaunchError>> {
    let (tx, rx) = oneshot::channel();
    spawn_launch_worker(tx, move |tx| {
        match validate_local_datasheet(&raw_path, board_dir.as_deref()) {
            Ok(validated) => open_target(validated.as_path(), &raw_path, tx),
            Err(err) => {
                let _ = tx.send(Err(err));
            }
        }
    });
    rx
}

/// Launches an external HTTP(S) URL on a dedicated `"netloom-open"` OS thread.
///
/// Performs URL validation and OS browser launching off GPUI's main UI thread and off GPUI's
/// `BackgroundExecutor` pool, returning a [`oneshot::Receiver`] that resolves to `Ok(())` or a
/// single-line [`LaunchError`].
pub fn launch_external_url_async(raw_url: String) -> oneshot::Receiver<Result<(), LaunchError>> {
    let (tx, rx) = oneshot::channel();
    spawn_launch_worker(tx, move |tx| match validate_external_url(&raw_url) {
        Ok(validated) => open_target(validated.as_str(), validated.as_str(), tx),
        Err(err) => {
            let _ = tx.send(Err(err));
        }
    });
    rx
}

fn spawn_launch_worker(
    tx: oneshot::Sender<Result<(), LaunchError>>,
    work: impl FnOnce(oneshot::Sender<Result<(), LaunchError>>) + Send + 'static,
) {
    let tx_slot = std::sync::Arc::new(std::sync::Mutex::new(Some(tx)));
    let worker_tx = std::sync::Arc::clone(&tx_slot);
    let spawn_result = thread::Builder::new()
        .name("netloom-open".to_owned())
        .spawn(move || {
            if let Some(tx) = worker_tx.lock().ok().and_then(|mut guard| guard.take()) {
                work(tx);
            }
        });
    if let Err(source) = spawn_result
        && let Some(tx) = tx_slot.lock().ok().and_then(|mut guard| guard.take())
    {
        let _ = tx.send(Err(LaunchError::Io {
            context: "launch worker thread".to_owned(),
            source,
        }));
    }
}

#[cfg(target_os = "windows")]
fn open_target<T: AsRef<OsStr>>(
    target: T,
    target_label: &str,
    tx: oneshot::Sender<Result<(), LaunchError>>,
) {
    let res = open::that_detached(target).map_err(|source| LaunchError::Io {
        context: format!("OS launcher for {target_label}"),
        source,
    });
    let _ = tx.send(res);
}

#[cfg(not(target_os = "windows"))]
fn open_target<T: AsRef<OsStr>>(
    target: T,
    target_label: &str,
    tx: oneshot::Sender<Result<(), LaunchError>>,
) {
    let commands = open::commands(target);
    run_commands_with_grace(commands, LAUNCH_GRACE_TIMEOUT, target_label, tx);
}

#[cfg(not(target_os = "windows"))]
fn record_io_error(last_error: &mut Option<LaunchError>, context: String, source: io::Error) {
    if !matches!(last_error, Some(LaunchError::LauncherFailed { .. })) {
        *last_error = Some(LaunchError::Io { context, source });
    }
}

/// Runs candidate OS launcher commands with null stdio and a per-candidate grace timeout.
///
/// If a child exits `0` within `grace`, sends `Ok(())`. If a child is still running at `grace`,
/// sends `Ok(())` on `tx` first and then calls `child.wait()` on the current thread to reap it
/// without leaving a zombie process.
#[cfg(not(target_os = "windows"))]
fn run_commands_with_grace(
    commands: Vec<Command>,
    grace: Duration,
    target_label: &str,
    tx: oneshot::Sender<Result<(), LaunchError>>,
) {
    if commands.is_empty() {
        let _ = tx.send(Err(LaunchError::LauncherFailed {
            target: target_label.to_owned(),
            status: "no OS opener commands available".to_owned(),
        }));
        return;
    }

    let mut last_error: Option<LaunchError> = None;

    for mut cmd in commands {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(source) => {
                record_io_error(
                    &mut last_error,
                    format!("launch opener for {target_label}"),
                    source,
                );
                continue;
            }
        };

        let deadline = Instant::now() + grace;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        let _ = tx.send(Ok(()));
                        return;
                    }
                    last_error = Some(LaunchError::LauncherFailed {
                        target: target_label.to_owned(),
                        status: status.to_string(),
                    });
                    break;
                }
                Ok(None) => {
                    let now = Instant::now();
                    if now >= deadline {
                        let _ = tx.send(Ok(()));
                        let _ = child.wait();
                        return;
                    }
                    let remaining = deadline.saturating_duration_since(now);
                    thread::sleep(remaining.min(LAUNCH_POLL_INTERVAL));
                }
                Err(source) => {
                    record_io_error(
                        &mut last_error,
                        format!("poll opener for {target_label}"),
                        source,
                    );
                    break;
                }
            }
        }
    }

    let err = last_error.unwrap_or_else(|| LaunchError::LauncherFailed {
        target: target_label.to_owned(),
        status: "all OS opener candidates failed".to_owned(),
    });
    let _ = tx.send(Err(err));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_relative_pdf_and_uppercase_extension() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ds_dir = tmp.path().join("datasheets");
        fs::create_dir_all(&ds_dir).expect("mkdir");
        let lower = ds_dir.join("C2878713.pdf");
        let upper = ds_dir.join("C99999.PDF");
        let dash = ds_dir.join("-weird.pdf");
        fs::write(&lower, b"%PDF-1.4\n").expect("write lower");
        fs::write(&upper, b"%PDF-1.4\n").expect("write upper");
        fs::write(&dash, b"%PDF-1.4\n").expect("write dash");

        let v_lower = validate_local_datasheet("datasheets/C2878713.pdf", Some(tmp.path()))
            .expect("valid lowercase pdf");
        assert_eq!(v_lower.as_path(), fs::canonicalize(&lower).unwrap());

        let v_upper = validate_local_datasheet("  datasheets/C99999.PDF  ", Some(tmp.path()))
            .expect("valid uppercase pdf");
        assert_eq!(v_upper.as_path(), fs::canonicalize(&upper).unwrap());

        let v_dash = validate_local_datasheet("datasheets/-weird.pdf", Some(tmp.path()))
            .expect("leading dash filename canonicalizes safely");
        assert!(!v_dash.as_path().to_string_lossy().starts_with('-'));
        assert_eq!(v_dash.as_path(), fs::canonicalize(&dash).unwrap());
    }

    #[test]
    fn rejects_invalid_local_datasheet_cases() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ds_dir = tmp.path().join("datasheets");
        fs::create_dir_all(&ds_dir).expect("mkdir");
        let script = ds_dir.join("run.command");
        fs::write(&script, b"#!/bin/sh\n").expect("write script");

        // Empty target
        assert!(matches!(
            validate_local_datasheet("   ", Some(tmp.path())),
            Err(LaunchError::EmptyTarget)
        ));

        // Missing board_dir
        assert!(matches!(
            validate_local_datasheet("datasheets/C1.pdf", None),
            Err(LaunchError::MissingProjectDir)
        ));

        // Absolute path
        assert!(matches!(
            validate_local_datasheet("/etc/passwd.pdf", Some(tmp.path())),
            Err(LaunchError::AbsoluteDatasheetPath { .. })
        ));

        // Missing file (including non-existent traversal)
        assert!(matches!(
            validate_local_datasheet("datasheets/missing.pdf", Some(tmp.path())),
            Err(LaunchError::DatasheetNotFound { .. })
        ));
        assert!(matches!(
            validate_local_datasheet("../does-not-exist.pdf", Some(tmp.path())),
            Err(LaunchError::DatasheetNotFound { .. })
        ));

        // Non-regular file (directory named with .pdf)
        let fake_dir = ds_dir.join("bundle.pdf");
        fs::create_dir_all(&fake_dir).expect("mkdir bundle.pdf");
        assert!(matches!(
            validate_local_datasheet("datasheets/bundle.pdf", Some(tmp.path())),
            Err(LaunchError::NotARegularFile { .. })
        ));

        // Non-PDF extension
        assert!(matches!(
            validate_local_datasheet("datasheets/run.command", Some(tmp.path())),
            Err(LaunchError::UnsupportedExtension { .. })
        ));

        // Existing out-of-project traversal
        let outer = tempfile::tempdir().expect("outer tempdir");
        let board = outer.path().join("project");
        fs::create_dir_all(&board).expect("mkdir project");
        let outside_pdf = outer.path().join("secret.pdf");
        fs::write(&outside_pdf, b"%PDF-1.4\n").expect("write outside");
        assert!(matches!(
            validate_local_datasheet("../secret.pdf", Some(&board)),
            Err(LaunchError::PathOutsideProject { .. })
        ));

        // Non-existent board_dir -> Io
        let missing_board = tmp.path().join("no-such-dir");
        assert!(matches!(
            validate_local_datasheet("datasheets/C1.pdf", Some(&missing_board)),
            Err(LaunchError::Io { .. })
        ));
    }

    #[test]
    fn normalizes_empty_board_dir_to_cwd() {
        // `Path::new("")` comes from `Path::new("main.circuit.yaml").parent()`.
        // Validation should reach `DatasheetNotFound` rather than failing on `canonicalize("")`.
        assert!(matches!(
            validate_local_datasheet(
                "definitely-missing-netloom-test-datasheet.pdf",
                Some(Path::new(""))
            ),
            Err(LaunchError::DatasheetNotFound { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_containment_and_canonical_extension_checks() {
        use std::os::unix::fs::symlink;

        let outer = tempfile::tempdir().expect("outer");
        let board = outer.path().join("project");
        let ds_dir = board.join("datasheets");
        fs::create_dir_all(&ds_dir).expect("mkdir ds");

        let real_pdf = ds_dir.join("real.pdf");
        fs::write(&real_pdf, b"%PDF-1.4\n").expect("write real");
        let in_project_link = ds_dir.join("alias.pdf");
        symlink(&real_pdf, &in_project_link).expect("symlink in project");
        let validated = validate_local_datasheet("datasheets/alias.pdf", Some(&board))
            .expect("in-project symlink allowed");
        assert_eq!(validated.as_path(), fs::canonicalize(&real_pdf).unwrap());

        // Symlink inside board_dir pointing to a non-PDF script must be rejected on canonical path
        let evil_sh = ds_dir.join("evil.sh");
        fs::write(&evil_sh, b"#!/bin/sh\n").expect("write sh");
        let disguised = ds_dir.join("fake.pdf");
        symlink(&evil_sh, &disguised).expect("symlink disguised");
        assert!(matches!(
            validate_local_datasheet("datasheets/fake.pdf", Some(&board)),
            Err(LaunchError::UnsupportedExtension { .. })
        ));

        // Symlink escaping board_dir must be rejected
        let outside_pdf = outer.path().join("outside.pdf");
        fs::write(&outside_pdf, b"%PDF-1.4\n").expect("write outside");
        let escaping = ds_dir.join("escape.pdf");
        symlink(&outside_pdf, &escaping).expect("symlink escaping");
        assert!(matches!(
            validate_local_datasheet("datasheets/escape.pdf", Some(&board)),
            Err(LaunchError::PathOutsideProject { .. })
        ));
    }

    #[test]
    fn validates_external_urls() {
        let https =
            validate_external_url("  https://example.com/part?a=1&b=2  ").expect("valid https url");
        assert_eq!(https.as_str(), "https://example.com/part?a=1&b=2");

        let upper = validate_external_url("HTTPS://EXAMPLE.COM/datasheet.pdf")
            .expect("uppercase scheme accepted");
        assert_eq!(upper.as_str(), "HTTPS://EXAMPLE.COM/datasheet.pdf");

        let http = validate_external_url("http://127.0.0.1:8080/doc").expect("valid http url");
        assert_eq!(http.as_str(), "http://127.0.0.1:8080/doc");

        assert!(matches!(
            validate_external_url("   "),
            Err(LaunchError::EmptyTarget)
        ));
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://",
            "https://:8080/foo",
            "https://user@/foo",
            "https://example.com/has space",
            "https://example.com/has\nnewline",
            "https://example.com/has\u{0000}nul",
            "-https://example.com",
        ] {
            assert!(
                matches!(
                    validate_external_url(bad),
                    Err(LaunchError::InvalidUrl { .. })
                ),
                "expected InvalidUrl for {bad:?}"
            );
        }
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn run_commands_with_grace_covers_success_fallback_failure_and_reap() {
        // Empty candidate list
        let (tx, rx) = oneshot::channel();
        run_commands_with_grace(Vec::new(), Duration::from_millis(50), "target", tx);
        assert!(matches!(
            futures_lite::future::block_on(rx).expect("recv"),
            Err(LaunchError::LauncherFailed { .. })
        ));

        // Immediate success
        let (tx, rx) = oneshot::channel();
        run_commands_with_grace(
            vec![Command::new("true")],
            Duration::from_millis(200),
            "target",
            tx,
        );
        assert!(futures_lite::future::block_on(rx).expect("recv").is_ok());

        // Fallback from non-zero + missing binary to `true`
        let (tx, rx) = oneshot::channel();
        run_commands_with_grace(
            vec![
                Command::new("false"),
                Command::new("/nonexistent-netloom-opener-binary"),
                Command::new("true"),
            ],
            Duration::from_millis(200),
            "target",
            tx,
        );
        assert!(futures_lite::future::block_on(rx).expect("recv").is_ok());

        // All candidates fail -> prefers LauncherFailed over Io
        let (tx, rx) = oneshot::channel();
        run_commands_with_grace(
            vec![
                Command::new("false"),
                Command::new("/nonexistent-netloom-opener-binary"),
            ],
            Duration::from_millis(200),
            "target",
            tx,
        );
        assert!(matches!(
            futures_lite::future::block_on(rx).expect("recv"),
            Err(LaunchError::LauncherFailed { .. })
        ));

        // Only spawn Io error -> returns Io
        let (tx, rx) = oneshot::channel();
        run_commands_with_grace(
            vec![Command::new("/nonexistent-netloom-opener-binary")],
            Duration::from_millis(200),
            "target",
            tx,
        );
        assert!(matches!(
            futures_lite::future::block_on(rx).expect("recv"),
            Err(LaunchError::Io { .. })
        ));

        // Long-running child exceeds grace window -> sends Ok(()) before child exits and reaps
        let (tx, rx) = oneshot::channel();
        let start = Instant::now();
        let mut sleep_cmd = Command::new("sleep");
        sleep_cmd.arg("0.2");
        let handle = thread::spawn(move || {
            run_commands_with_grace(vec![sleep_cmd], Duration::from_millis(40), "target", tx);
        });
        assert!(futures_lite::future::block_on(rx).expect("recv").is_ok());
        assert!(
            start.elapsed() < Duration::from_millis(180),
            "grace window should report Ok(()) before child finishes"
        );
        handle.join().expect("worker thread reaped child cleanly");
    }

    #[test]
    fn spawn_launch_worker_runs_work_on_named_thread_and_async_validation_rejects_empty() {
        let (tx, rx) = oneshot::channel();
        spawn_launch_worker(tx, |tx| {
            let is_named = thread::current().name() == Some("netloom-open");
            if is_named {
                let _ = tx.send(Ok(()));
            } else {
                let _ = tx.send(Err(LaunchError::LauncherFailed {
                    target: "thread".to_owned(),
                    status: "unexpected thread name".to_owned(),
                }));
            }
        });
        assert!(
            futures_lite::future::block_on(rx)
                .expect("worker must send result")
                .is_ok()
        );

        let local_rx = launch_local_datasheet_async("   ".to_owned(), None);
        assert!(matches!(
            futures_lite::future::block_on(local_rx).expect("local recv"),
            Err(LaunchError::EmptyTarget)
        ));

        let url_rx = launch_external_url_async("   ".to_owned());
        assert!(matches!(
            futures_lite::future::block_on(url_rx).expect("url recv"),
            Err(LaunchError::EmptyTarget)
        ));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn open_target_reports_error_for_nonexistent_path_without_launching_app() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing = tmp.path().join("definitely-missing-netloom-datasheet.pdf");
        let (tx, rx) = oneshot::channel();
        open_target(&missing, "missing.pdf", tx);
        let res = futures_lite::future::block_on(rx).expect("open_target must send a result");
        assert!(matches!(
            res,
            Err(LaunchError::LauncherFailed { .. } | LaunchError::Io { .. })
        ));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn record_io_error_preserves_launcher_failed_and_records_io() {
        let mut last_error: Option<LaunchError> = None;
        record_io_error(
            &mut last_error,
            "first io".to_owned(),
            io::Error::new(io::ErrorKind::NotFound, "missing"),
        );
        assert!(matches!(
            last_error,
            Some(LaunchError::Io { ref context, .. }) if context == "first io"
        ));

        record_io_error(
            &mut last_error,
            "second io".to_owned(),
            io::Error::new(io::ErrorKind::PermissionDenied, "denied"),
        );
        assert!(matches!(
            last_error,
            Some(LaunchError::Io { ref context, .. }) if context == "second io"
        ));

        last_error = Some(LaunchError::LauncherFailed {
            target: "target".to_owned(),
            status: "exit status: 1".to_owned(),
        });
        record_io_error(
            &mut last_error,
            "poll opener".to_owned(),
            io::Error::other("poll failed"),
        );
        assert!(matches!(
            last_error,
            Some(LaunchError::LauncherFailed { .. })
        ));
    }
}
