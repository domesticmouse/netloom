//! Three-file board persistence (`<board>.circuit.yaml`, `<board>.symbols.kicad_sym`,
//! optional `<board>.layout.yaml`) with sibling `.lock` advisory locking and atomic durable writes.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

use crate::error::CoreError;
use crate::model::{Circuit, SheetLayout};
use crate::symbol::SymbolLibrary;

/// Minimal valid KiCad 10 symbol library lockfile header for newly initialized boards.
pub const EMPTY_SYMBOL_LIB: &str = "(kicad_symbol_lib\n\t(version 20241209)\n\t(generator \"netloom\")\n\t(generator_version \"0.1\")\n)\n";

/// Canonical sibling file paths for a single board workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardPaths {
    /// Canonical layout-free Circuit file (`<board>.circuit.yaml`).
    pub circuit_yaml: PathBuf,
    /// Flattened KiCad 10 Symbol Definition lockfile (`<board>.symbols.kicad_sym`).
    pub symbols_kicad_sym: PathBuf,
    /// Optional 2D Sheet Layout sidecar (`<board>.layout.yaml`).
    pub layout_yaml: PathBuf,
    /// Persistent sibling advisory lockfile (`<board>.circuit.yaml.lock`).
    ///
    /// Never unlinked or renamed, avoiding POSIX `flock(2)` + `rename(2)` inode-replacement races.
    pub lock_file: PathBuf,
}

impl BoardPaths {
    /// Resolves all sibling board paths from either a board stem (`/path/to/board`)
    /// or any of its sibling file paths (`/path/to/board.circuit.yaml`, `.layout.yaml`, `.symbols.kicad_sym`).
    pub fn from_path(path: impl AsRef<Path>) -> Self {
        let raw = path.as_ref();
        let stem = strip_board_suffix(raw);
        let stem_str = stem.as_os_str();

        let with_suffix = |suffix: &str| {
            let mut os = stem_str.to_os_string();
            os.push(suffix);
            PathBuf::from(os)
        };

        Self {
            circuit_yaml: with_suffix(".circuit.yaml"),
            symbols_kicad_sym: with_suffix(".symbols.kicad_sym"),
            layout_yaml: with_suffix(".layout.yaml"),
            lock_file: with_suffix(".circuit.yaml.lock"),
        }
    }

    /// Returns the board's short filename stem (e.g., `"env_follower"`).
    pub fn board_name(&self) -> String {
        let stem = strip_board_suffix(&self.circuit_yaml);
        stem.file_name().map_or_else(
            || "circuit".to_owned(),
            |s| s.to_string_lossy().into_owned(),
        )
    }
}

fn strip_board_suffix(path: &Path) -> PathBuf {
    const SUFFIXES: &[&str] = &[
        ".circuit.yaml.lock",
        ".circuit.yaml",
        ".symbols.kicad_sym",
        ".layout.yaml",
    ];

    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return path.to_path_buf();
    };

    for suffix in SUFFIXES {
        if let Some(stripped) = file_name.strip_suffix(suffix) {
            return match path.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.join(stripped),
                _ => PathBuf::from(stripped),
            };
        }
    }

    path.to_path_buf()
}

/// Locked, crash-safe persistence handle for a three-file board workspace.
#[derive(Debug, Clone)]
pub struct BoardStore {
    paths: BoardPaths,
}

impl BoardStore {
    /// Creates a `BoardStore` from a board stem or any sibling file path.
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            paths: BoardPaths::from_path(path),
        }
    }

    /// Returns the resolved sibling paths for this board.
    pub const fn paths(&self) -> &BoardPaths {
        &self.paths
    }

    /// Loads `<board>.circuit.yaml` under a shared advisory lock (`File::lock_shared`).
    pub fn load_circuit(&self) -> Result<Circuit, CoreError> {
        let _guard = self.acquire_shared_lock()?;
        self.load_circuit_unlocked()
    }

    /// Saves `<board>.circuit.yaml` atomically under an exclusive advisory lock (`File::lock`).
    pub fn save_circuit(&self, circuit: &Circuit) -> Result<(), CoreError> {
        let _guard = self.acquire_exclusive_lock()?;
        self.save_circuit_unlocked(circuit)
    }

    /// Loads `<board>.layout.yaml` under a shared lock, returning `Ok(None)` if absent.
    pub fn load_layout(&self) -> Result<Option<SheetLayout>, CoreError> {
        let _guard = self.acquire_shared_lock()?;
        match fs::read_to_string(&self.paths.layout_yaml) {
            Ok(content) => Ok(Some(serde_yaml_ng::from_str(&content)?)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    /// Saves `<board>.layout.yaml` atomically under an exclusive lock without touching `.circuit.yaml`.
    pub fn save_layout(&self, layout: &SheetLayout) -> Result<(), CoreError> {
        let _guard = self.acquire_exclusive_lock()?;
        let yaml = serde_yaml_ng::to_string(layout)?;
        atomic_write(&self.paths.layout_yaml, yaml.as_bytes())
    }

    /// Loads `<board>.symbols.kicad_sym` under a shared lock, returning `Ok(None)` if absent.
    pub fn load_symbols(&self) -> Result<Option<String>, CoreError> {
        let _guard = self.acquire_shared_lock()?;
        match fs::read_to_string(&self.paths.symbols_kicad_sym) {
            Ok(content) => Ok(Some(content)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    /// Saves `<board>.symbols.kicad_sym` atomically under an exclusive lock.
    pub fn save_symbols(&self, content: &str) -> Result<(), CoreError> {
        let _guard = self.acquire_exclusive_lock()?;
        atomic_write(&self.paths.symbols_kicad_sym, content.as_bytes())
    }

    /// Loads and parses `<board>.symbols.kicad_sym` under a shared lock, returning an empty
    /// `SymbolLibrary` if the lockfile does not yet exist.
    pub fn load_symbol_library(&self) -> Result<SymbolLibrary, CoreError> {
        let _guard = self.acquire_shared_lock()?;
        self.load_symbol_library_unlocked()
    }

    /// Serializes and saves `<board>.symbols.kicad_sym` atomically under an exclusive lock.
    pub fn save_symbol_library(&self, library: &SymbolLibrary) -> Result<(), CoreError> {
        let _guard = self.acquire_exclusive_lock()?;
        let content = library.to_kicad_sym();
        atomic_write(&self.paths.symbols_kicad_sym, content.as_bytes())
    }

    /// Runs a read-modify-write closure with both `Circuit` and `SymbolLibrary` while holding
    /// a single exclusive lock on `<board>.circuit.yaml.lock`.
    ///
    /// Returns `(value, save_circuit, save_symbols)`.
    pub fn transact_board<F, T>(&self, f: F) -> Result<T, CoreError>
    where
        F: FnOnce(&mut Circuit, &mut SymbolLibrary) -> Result<(T, bool, bool), CoreError>,
    {
        let _guard = self.acquire_exclusive_lock()?;
        let mut circuit = match self.load_circuit_unlocked() {
            Ok(c) => c,
            Err(CoreError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                Circuit::new(self.paths.board_name())
            }
            Err(err) => return Err(err),
        };
        let mut symbols = self.load_symbol_library_unlocked()?;

        let (result, should_save_circuit, should_save_symbols) = f(&mut circuit, &mut symbols)?;
        if should_save_circuit {
            self.save_circuit_unlocked(&circuit)?;
            if !should_save_symbols && !self.paths.symbols_kicad_sym.exists() {
                atomic_write(&self.paths.symbols_kicad_sym, EMPTY_SYMBOL_LIB.as_bytes())?;
            }
        }
        if should_save_symbols {
            let content = symbols.to_kicad_sym();
            atomic_write(&self.paths.symbols_kicad_sym, content.as_bytes())?;
        }
        Ok(result)
    }

    /// Runs a read-modify-write closure while holding a single exclusive lock on `<board>.circuit.yaml.lock`.
    ///
    /// If `<board>.circuit.yaml` does not yet exist, initializes an empty `Circuit` named after the board.
    /// If the closure returns `Ok((value, true))`, the mutated `Circuit` is persisted atomically
    /// (and `<board>.symbols.kicad_sym` is initialized if missing).
    pub fn transact_circuit<F, T>(&self, f: F) -> Result<T, CoreError>
    where
        F: FnOnce(&mut Circuit) -> Result<(T, bool), CoreError>,
    {
        let _guard = self.acquire_exclusive_lock()?;
        let mut circuit = match self.load_circuit_unlocked() {
            Ok(c) => c,
            Err(CoreError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                Circuit::new(self.paths.board_name())
            }
            Err(err) => return Err(err),
        };

        let (result, should_save) = f(&mut circuit)?;
        if should_save {
            self.save_circuit_unlocked(&circuit)?;
            if !self.paths.symbols_kicad_sym.exists() {
                atomic_write(&self.paths.symbols_kicad_sym, EMPTY_SYMBOL_LIB.as_bytes())?;
            }
        }
        Ok(result)
    }

    fn load_circuit_unlocked(&self) -> Result<Circuit, CoreError> {
        let content = fs::read_to_string(&self.paths.circuit_yaml)?;
        Ok(serde_yaml_ng::from_str(&content)?)
    }

    fn load_symbol_library_unlocked(&self) -> Result<SymbolLibrary, CoreError> {
        match fs::read_to_string(&self.paths.symbols_kicad_sym) {
            Ok(content) => SymbolLibrary::parse(&content),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(SymbolLibrary::new()),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    fn save_circuit_unlocked(&self, circuit: &Circuit) -> Result<(), CoreError> {
        let yaml = serde_yaml_ng::to_string(circuit)?;
        atomic_write(&self.paths.circuit_yaml, yaml.as_bytes())
    }

    fn open_lock_file(&self) -> Result<File, CoreError> {
        if let Some(parent) = self.paths.lock_file.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&self.paths.lock_file)?;
        Ok(file)
    }

    fn acquire_shared_lock(&self) -> Result<File, CoreError> {
        let file = self.open_lock_file()?;
        file.lock_shared()?;
        Ok(file)
    }

    fn acquire_exclusive_lock(&self) -> Result<File, CoreError> {
        let file = self.open_lock_file()?;
        file.lock()?;
        Ok(file)
    }
}

/// Writes `bytes` atomically to `target` via `NamedTempFile::new_in` + `sync_all` (`F_FULLFSYNC`
/// on macOS) + `persist`.
fn atomic_write(target: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    // On macOS, std::fs::File::sync_all() issues fcntl(fd, F_FULLFSYNC).
    tmp.as_file().sync_all()?;
    tmp.persist(target)
        .map_err(|err| CoreError::Io(err.error))?;
    Ok(())
}
