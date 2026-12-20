//! Zero-Tokio macOS `FSEvents` external-edit file watcher with `BLAKE3` content-hash
//! self-write suppression for `netloom-gui`.
//!
//! Watches the open board's parent directory via `notify-debouncer-mini` (`FSEvents` on macOS)
//! so atomic `rename(2)` replacements by `git checkout`, text editors, or headless CLI runs
//! remain tracked across inode changes. Events are bridged to GPUI's foreground main thread
//! over a bounded `async_channel`, while locked disk reads and `BLAKE3` hashing execute on
//! `BackgroundExecutor` to avoid blocking UI rendering.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use gpui_kit::{App, AsyncApp, Global, Task, WeakEntity};
use netloom_core::model::{Circuit, SheetLayout};
use netloom_core::persistence::CircuitPaths;
use netloom_core::symbol::SymbolLibrary;
use notify_debouncer_mini::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{DebounceEventResult, DebouncedEventBatch, Debouncer, new_debouncer};

use crate::app::SchematicView;

/// Default debounce window for coalescing `FSEvents` bursts before hashing watched board files.
pub const DEFAULT_DEBOUNCE_MS: u64 = 150;

/// Bounded notification channel capacity between the `FSEvents` callback and the foreground task.
const WATCH_CHANNEL_CAPACITY: usize = 8;

/// One of the three sibling board files watched for external disk edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WatchedFileKind {
    /// `<board>.circuit.yaml`
    Circuit,
    /// `<board>.symbols.kicad_sym`
    Symbols,
    /// `<board>.layout.yaml`
    Layout,
}

impl WatchedFileKind {
    /// Returns the concrete sibling filename for this file kind on `paths`.
    pub fn file_name(self, paths: &CircuitPaths) -> String {
        let path = match self {
            Self::Circuit => &paths.circuit_yaml,
            Self::Symbols => &paths.symbols_kicad_sym,
            Self::Layout => &paths.layout_yaml,
        };
        path.file_name().map_or_else(
            || self.fallback_name().to_owned(),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    const fn fallback_name(self) -> &'static str {
        match self {
            Self::Circuit => "circuit.yaml",
            Self::Symbols => "symbols.kicad_sym",
            Self::Layout => "layout.yaml",
        }
    }
}

/// `BLAKE3` content digests of the three sibling board files last loaded from or written to disk.
///
/// `None` indicates the file did not exist on disk at the time of the snapshot (for example,
/// `<board>.layout.yaml` is optional).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CircuitFileHashes {
    /// `BLAKE3` digest of `<board>.circuit.yaml`, or `None` if absent.
    pub circuit: Option<[u8; 32]>,
    /// `BLAKE3` digest of `<board>.symbols.kicad_sym`, or `None` if absent.
    pub symbols: Option<[u8; 32]>,
    /// `BLAKE3` digest of `<board>.layout.yaml`, or `None` if absent.
    pub layout: Option<[u8; 32]>,
}

impl CircuitFileHashes {
    /// Computes the `BLAKE3` content hash of raw file bytes.
    pub fn hash_bytes(bytes: &[u8]) -> [u8; 32] {
        *blake3::hash(bytes).as_bytes()
    }

    /// Reads and hashes all three sibling board files from disk under a shared advisory lock
    /// on `<board>.circuit.yaml.lock`.
    pub fn read_from_disk(paths: &CircuitPaths) -> Result<Self, io::Error> {
        let _lock = acquire_shared_lock_if_possible(paths)?;
        let circuit = read_optional_bytes(&paths.circuit_yaml)?.map(|b| Self::hash_bytes(&b));
        let symbols = read_optional_bytes(&paths.symbols_kicad_sym)?.map(|b| Self::hash_bytes(&b));
        let layout = read_optional_bytes(&paths.layout_yaml)?.map(|b| Self::hash_bytes(&b));
        Ok(Self {
            circuit,
            symbols,
            layout,
        })
    }

    /// Returns the ordered list of sibling file kinds whose `BLAKE3` digest differs from `disk`.
    pub fn diff(&self, disk: &Self) -> Vec<WatchedFileKind> {
        let mut changed = Vec::new();
        if self.circuit != disk.circuit {
            changed.push(WatchedFileKind::Circuit);
        }
        if self.symbols != disk.symbols {
            changed.push(WatchedFileKind::Symbols);
        }
        if self.layout != disk.layout {
            changed.push(WatchedFileKind::Layout);
        }
        changed
    }

    /// Returns `true` if any watched sibling file digest differs from `disk`.
    pub fn is_changed(&self, disk: &Self) -> bool {
        self != disk
    }
}

/// Consistent parsed snapshot of all three sibling board files read under a single shared lock.
#[derive(Debug, Clone)]
pub struct ExternalDiskSnapshot {
    /// `BLAKE3` digests of the exact raw bytes parsed into this snapshot.
    pub hashes: CircuitFileHashes,
    /// Which sibling file kinds changed relative to the previously synced hashes.
    pub changed_files: Vec<WatchedFileKind>,
    /// Parsed `<board>.circuit.yaml`.
    pub circuit: Circuit,
    /// Parsed `<board>.symbols.kicad_sym` (or empty `SymbolLibrary` if absent).
    pub symbols: SymbolLibrary,
    /// Parsed `<board>.layout.yaml` (or `None` if absent).
    pub layout: Option<SheetLayout>,
}

/// Result of inspecting the watched board files on disk against `last_synced` `BLAKE3` hashes.
#[derive(Debug, Clone)]
pub enum DiskCheckOutcome {
    /// On-disk bytes match `last_synced` identically (self-write or metadata-only touch).
    Unchanged,
    /// Genuine external disk modification detected and parsed cleanly.
    ExternalChange(Box<ExternalDiskSnapshot>),
    /// Watched files changed or could not be parsed cleanly (e.g., external editor mid-save).
    ReadError(String),
}

/// Non-destructive conflict metadata surfaced when an external disk edit arrives while the
/// in-memory GUI document has unsaved changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalConflict {
    /// Sibling file kinds that changed on disk.
    pub changed_files: Vec<WatchedFileKind>,
    /// Human-readable filenames of the changed sibling files.
    pub changed_file_names: Vec<String>,
    /// Disk `BLAKE3` digests observed for this conflict.
    pub disk_hashes: CircuitFileHashes,
}

impl ExternalConflict {
    /// Builds conflict metadata from `changed_files`, `disk_hashes`, and `paths`.
    pub fn new(
        changed_files: Vec<WatchedFileKind>,
        disk_hashes: CircuitFileHashes,
        paths: &CircuitPaths,
    ) -> Self {
        let changed_file_names = changed_files
            .iter()
            .map(|kind| kind.file_name(paths))
            .collect();
        Self {
            changed_files,
            changed_file_names,
            disk_hashes,
        }
    }

    /// Returns a concise summary string listing the externally modified files.
    pub fn summary(&self) -> String {
        if self.changed_file_names.is_empty() {
            "Circuit files changed on disk".to_owned()
        } else {
            format!("{} changed on disk", self.changed_file_names.join(", "))
        }
    }
}

/// Acquires a shared advisory lock on `<board>.circuit.yaml.lock`, reads the raw bytes of all
/// three sibling files, computes their `BLAKE3` hashes, and parses the board only when the
/// content hashes actually differ from `last_synced`.
pub fn inspect_disk_changes(
    paths: &CircuitPaths,
    last_synced: &CircuitFileHashes,
) -> DiskCheckOutcome {
    let _lock = match acquire_shared_lock_if_possible(paths) {
        Ok(guard) => guard,
        Err(err) => {
            return DiskCheckOutcome::ReadError(format!(
                "failed to lock {}: {err}",
                paths.lock_file.display()
            ));
        }
    };

    let circuit_bytes = match read_optional_bytes(&paths.circuit_yaml) {
        Ok(bytes) => bytes,
        Err(err) => {
            return DiskCheckOutcome::ReadError(format!(
                "failed to read {}: {err}",
                paths.circuit_yaml.display()
            ));
        }
    };
    let symbols_bytes = match read_optional_bytes(&paths.symbols_kicad_sym) {
        Ok(bytes) => bytes,
        Err(err) => {
            return DiskCheckOutcome::ReadError(format!(
                "failed to read {}: {err}",
                paths.symbols_kicad_sym.display()
            ));
        }
    };
    let layout_bytes = match read_optional_bytes(&paths.layout_yaml) {
        Ok(bytes) => bytes,
        Err(err) => {
            return DiskCheckOutcome::ReadError(format!(
                "failed to read {}: {err}",
                paths.layout_yaml.display()
            ));
        }
    };

    let disk_hashes = CircuitFileHashes {
        circuit: circuit_bytes.as_deref().map(CircuitFileHashes::hash_bytes),
        symbols: symbols_bytes.as_deref().map(CircuitFileHashes::hash_bytes),
        layout: layout_bytes.as_deref().map(CircuitFileHashes::hash_bytes),
    };

    if !last_synced.is_changed(&disk_hashes) {
        return DiskCheckOutcome::Unchanged;
    }

    let changed_files = last_synced.diff(&disk_hashes);
    match parse_external_snapshot(
        paths,
        disk_hashes,
        changed_files,
        circuit_bytes.as_deref(),
        symbols_bytes.as_deref(),
        layout_bytes.as_deref(),
    ) {
        Ok(snapshot) => DiskCheckOutcome::ExternalChange(Box::new(snapshot)),
        Err(err) => DiskCheckOutcome::ReadError(err),
    }
}

fn parse_external_snapshot(
    paths: &CircuitPaths,
    hashes: CircuitFileHashes,
    changed_files: Vec<WatchedFileKind>,
    circuit_bytes: Option<&[u8]>,
    symbols_bytes: Option<&[u8]>,
    layout_bytes: Option<&[u8]>,
) -> Result<ExternalDiskSnapshot, String> {
    let circuit_raw = circuit_bytes
        .ok_or_else(|| format!("{} is missing on disk", paths.circuit_yaml.display()))?;
    let circuit_str = std::str::from_utf8(circuit_raw)
        .map_err(|err| format!("{} is not valid UTF-8: {err}", paths.circuit_yaml.display()))?;
    let circuit: Circuit = netloom_core::persistence::parse_circuit_yaml(circuit_str)
        .map_err(|err| format!("failed to parse {}: {err}", paths.circuit_yaml.display()))?;

    let symbols = match symbols_bytes {
        Some(raw) => {
            let sym_str = std::str::from_utf8(raw).map_err(|err| {
                format!(
                    "{} is not valid UTF-8: {err}",
                    paths.symbols_kicad_sym.display()
                )
            })?;
            SymbolLibrary::parse(sym_str).map_err(|err| {
                format!(
                    "failed to parse {}: {err}",
                    paths.symbols_kicad_sym.display()
                )
            })?
        }
        None => SymbolLibrary::new(),
    };

    let layout = match layout_bytes {
        Some(raw) => {
            let layout_str = std::str::from_utf8(raw).map_err(|err| {
                format!("{} is not valid UTF-8: {err}", paths.layout_yaml.display())
            })?;
            Some(
                netloom_core::persistence::parse_layout_yaml(layout_str).map_err(|err| {
                    format!("failed to parse {}: {err}", paths.layout_yaml.display())
                })?,
            )
        }
        None => None,
    };

    Ok(ExternalDiskSnapshot {
        hashes,
        changed_files,
        circuit,
        symbols,
        layout,
    })
}

/// Returns `true` if a filesystem event for `event_path` could affect any of the three watched
/// sibling board files (or is a parent-directory rescan event).
pub fn event_touches_watched_circuit(
    paths: &CircuitPaths,
    watched_dir: &Path,
    event_path: &Path,
) -> bool {
    if event_path == watched_dir {
        return true;
    }
    let Some(name) = event_path.file_name() else {
        return false;
    };
    let targets: [Option<&OsStr>; 3] = [
        paths.circuit_yaml.file_name(),
        paths.symbols_kicad_sym.file_name(),
        paths.layout_yaml.file_name(),
    ];
    targets.into_iter().flatten().any(|target| target == name)
}

/// Active `notify-debouncer-mini` `FSEvents` file watcher handle watching a board's parent
/// directory without `tokio`.
///
/// Dropping this handle stops the underlying OS file watcher and closes the notification channel.
pub struct CircuitFileWatcher {
    _debouncer: Debouncer<RecommendedWatcher>,
    watched_dir: PathBuf,
}

impl CircuitFileWatcher {
    /// Starts watching the parent directory of `paths` via `notify-debouncer-mini` (`FSEvents` on
    /// macOS) and returns the watcher guard paired with an `async_channel::Receiver<()>` signaled
    /// whenever any watched sibling file (or rescan event) occurs.
    pub fn start(
        paths: CircuitPaths,
        debounce: Duration,
    ) -> Result<(Self, async_channel::Receiver<()>)> {
        let raw_parent = paths
            .circuit_yaml
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let watched_dir = fs::canonicalize(raw_parent).unwrap_or_else(|_| raw_parent.to_path_buf());

        let (tx, rx) = async_channel::bounded::<()>(WATCH_CHANNEL_CAPACITY);
        let watched_dir_for_cb = watched_dir.clone();

        let mut debouncer = new_debouncer(debounce, move |res: DebounceEventResult| match res {
            Ok(DebouncedEventBatch::Events(events)) => {
                let relevant = events.is_empty()
                    || events.iter().any(|ev| {
                        event_touches_watched_circuit(&paths, &watched_dir_for_cb, &ev.path)
                    });
                if relevant {
                    let _ = tx.try_send(());
                }
            }
            Ok(DebouncedEventBatch::Rescan | _) | Err(_) => {
                // Treat FSEvents rescan signals and watcher errors conservatively by re-checking hashes.
                let _ = tx.try_send(());
            }
        })
        .context("failed to initialize notify-debouncer-mini watcher")?;

        debouncer
            .watcher()
            .watch(&watched_dir, RecursiveMode::NonRecursive)
            .with_context(|| {
                format!("failed to watch board directory {}", watched_dir.display())
            })?;

        Ok((
            Self {
                _debouncer: debouncer,
                watched_dir,
            },
            rx,
        ))
    }

    /// Returns the canonicalized parent directory being watched.
    pub fn watched_dir(&self) -> &Path {
        &self.watched_dir
    }
}

/// GPUI `Global` owning the active `FSEvents` [`CircuitFileWatcher`] and foreground GCD dispatcher
/// `Task` so the watcher stays alive for the application lifetime and cancels cleanly on exit.
pub struct WatcherRuntime {
    watcher: CircuitFileWatcher,
    _dispatcher_task: Task<()>,
}

impl Global for WatcherRuntime {}

impl WatcherRuntime {
    /// Returns the parent directory currently watched by `FSEvents`.
    pub fn watched_dir(&self) -> &Path {
        self.watcher.watched_dir()
    }
}

/// Starts the zero-Tokio `FSEvents` watcher for `paths`, bridging debounced filesystem notifications
/// over `async_channel` onto GPUI's foreground main thread while running locked `BLAKE3` hashing
/// and parsing on `BackgroundExecutor`.
pub fn start_gpui_file_watcher(
    paths: CircuitPaths,
    view: WeakEntity<SchematicView>,
    cx: &mut App,
) -> Result<WatcherRuntime> {
    let (watcher, rx) =
        CircuitFileWatcher::start(paths.clone(), Duration::from_millis(DEFAULT_DEBOUNCE_MS))?;

    let dispatcher_task = cx.spawn(async move |cx: &mut AsyncApp| {
        while rx.recv().await.is_ok() {
            // Drain any additional coalesced signals already queued.
            while rx.try_recv().is_ok() {}

            let Ok(last_synced) = view.read_with(cx, |this, _| this.session.last_synced_hashes())
            else {
                break;
            };

            let paths_bg = paths.clone();
            let outcome = cx
                .background_executor()
                .spawn(async move { inspect_disk_changes(&paths_bg, &last_synced) })
                .await;

            if view
                .update(cx, |this, cx| {
                    this.handle_disk_check_outcome(outcome, cx);
                })
                .is_err()
            {
                break;
            }
        }
    });

    Ok(WatcherRuntime {
        watcher,
        _dispatcher_task: dispatcher_task,
    })
}

fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, io::Error> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn acquire_shared_lock_if_possible(paths: &CircuitPaths) -> Result<Option<File>, io::Error> {
    if let Some(parent) = paths.lock_file.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        return Ok(None);
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&paths.lock_file)?;
    file.lock_shared()?;
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn watched_file_kind_fallback_names_match_canonical_defaults() {
        assert_eq!(WatchedFileKind::Circuit.fallback_name(), "circuit.yaml");
        assert_eq!(
            WatchedFileKind::Symbols.fallback_name(),
            "symbols.kicad_sym"
        );
        assert_eq!(WatchedFileKind::Layout.fallback_name(), "layout.yaml");
    }

    #[test]
    fn read_optional_bytes_returns_none_for_missing_and_err_for_directory() {
        let dir = TempDir::new().unwrap();
        assert_eq!(
            read_optional_bytes(&dir.path().join("does_not_exist")).unwrap(),
            None
        );
        // Reading a directory returns an IsADirectory IO error (not NotFound)
        assert!(read_optional_bytes(dir.path()).is_err());
    }

    #[test]
    fn acquire_shared_lock_if_possible_distinguishes_existing_and_missing_parent() {
        let dir = TempDir::new().unwrap();

        // Existing parent directory acquires a shared lock
        let existing_paths = CircuitPaths::from_path(dir.path().join("board"));
        let lock = acquire_shared_lock_if_possible(&existing_paths).unwrap();
        assert!(lock.is_some());

        // Missing parent directory returns Ok(None) without failing
        let missing_paths = CircuitPaths::from_path(dir.path().join("no_such_dir").join("board"));
        let no_lock = acquire_shared_lock_if_possible(&missing_paths).unwrap();
        assert!(no_lock.is_none());
    }
}
