//! Three-file Circuit persistence (`<circuit>.circuit.yaml`, `<circuit>.symbols.kicad_sym`,
//! optional `<circuit>.layout.yaml`) with sibling `.lock` advisory locking and atomic durable writes.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

use crate::error::CoreError;
use crate::model::{Circuit, SheetLayout};
use crate::symbol::SymbolLibrary;

/// Minimal valid KiCad 10 symbol library lockfile header for newly initialized Circuits.
pub const EMPTY_SYMBOL_LIB: &str = "(kicad_symbol_lib\n\t(version 20241209)\n\t(generator \"netloom\")\n\t(generator_version \"0.1\")\n)\n";

/// Canonical sibling file paths for a single Circuit workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CircuitPaths {
    /// Canonical layout-free Circuit file (`<circuit>.circuit.yaml`).
    pub circuit_yaml: PathBuf,
    /// Flattened KiCad 10 Symbol Definition lockfile (`<circuit>.symbols.kicad_sym`).
    pub symbols_kicad_sym: PathBuf,
    /// Optional 2D Sheet Layout sidecar (`<circuit>.layout.yaml`).
    pub layout_yaml: PathBuf,
    /// Persistent sibling advisory lockfile (`<circuit>.circuit.yaml.lock`).
    ///
    /// Never unlinked or renamed, avoiding POSIX `flock(2)` + `rename(2)` inode-replacement races.
    pub lock_file: PathBuf,
}

impl CircuitPaths {
    /// Resolves all sibling Circuit paths from either a stem (`/path/to/main`)
    /// or any of its sibling file paths (`/path/to/main.circuit.yaml`, `.layout.yaml`, `.symbols.kicad_sym`).
    pub fn from_path(path: impl AsRef<Path>) -> Self {
        let raw = path.as_ref();
        let stem = strip_circuit_suffix(raw);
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

    /// Returns the Circuit's short filename stem (e.g., `"env_follower"`).
    pub fn circuit_name(&self) -> String {
        let stem = strip_circuit_suffix(&self.circuit_yaml);
        stem.file_name().map_or_else(
            || "circuit".to_owned(),
            |s| s.to_string_lossy().into_owned(),
        )
    }
}

fn strip_circuit_suffix(path: &Path) -> PathBuf {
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

/// Locked, crash-safe persistence handle for a three-file Circuit workspace.
#[derive(Debug, Clone)]
pub struct CircuitStore {
    paths: CircuitPaths,
}

impl CircuitStore {
    /// Creates a `CircuitStore` from a Circuit stem or any sibling file path.
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            paths: CircuitPaths::from_path(path),
        }
    }

    /// Returns the resolved sibling paths for this Circuit.
    pub const fn paths(&self) -> &CircuitPaths {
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
    /// a single exclusive lock on `<circuit>.circuit.yaml.lock`.
    ///
    /// Returns `(value, save_circuit, save_symbols)`.
    pub fn transact_with_symbols<F, T>(&self, f: F) -> Result<T, CoreError>
    where
        F: FnOnce(&mut Circuit, &mut SymbolLibrary) -> Result<(T, bool, bool), CoreError>,
    {
        let _guard = self.acquire_exclusive_lock()?;
        let mut circuit = match self.load_circuit_unlocked() {
            Ok(c) => c,
            Err(CoreError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                Circuit::new(self.paths.circuit_name())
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

    /// Runs a read-modify-write closure while holding a single exclusive lock on `<circuit>.circuit.yaml.lock`.
    ///
    /// If `<circuit>.circuit.yaml` does not yet exist, initializes an empty `Circuit` named after the stem.
    /// If the closure returns `Ok((value, true))`, the mutated `Circuit` is persisted atomically
    /// (and `<circuit>.symbols.kicad_sym` is initialized if missing).
    pub fn transact_circuit<F, T>(&self, f: F) -> Result<T, CoreError>
    where
        F: FnOnce(&mut Circuit) -> Result<(T, bool), CoreError>,
    {
        let _guard = self.acquire_exclusive_lock()?;
        let mut circuit = match self.load_circuit_unlocked() {
            Ok(c) => c,
            Err(CoreError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                Circuit::new(self.paths.circuit_name())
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
pub(crate) fn atomic_write(target: &Path, bytes: &[u8]) -> Result<(), CoreError> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PinElectricalType;
    use crate::protocol::PinSpec;
    use crate::symbol::custom::{CustomSymbolSpec, CustomUnitSpec, materialize_custom_symbol};

    fn sample_library() -> SymbolLibrary {
        let mut lib = SymbolLibrary::new();
        let def = materialize_custom_symbol(&CustomSymbolSpec {
            symbol_id: "Custom:TestPart".into(),
            reference_prefix: "U".into(),
            value: Some("TestPart".into()),
            footprint: None,
            datasheet: None,
            description: None,
            units: vec![CustomUnitSpec {
                unit_number: 1,
                pins: vec![PinSpec {
                    number: "1".into(),
                    name: "A".into(),
                    electrical_type: PinElectricalType::Passive,
                }],
            }],
        })
        .unwrap();
        lib.insert(def);
        lib
    }

    #[test]
    fn load_layout_and_symbols_distinguish_not_found_from_other_io_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = CircuitStore::new(dir.path().join("main"));

        // Missing files return Ok(None) / empty library
        assert!(store.load_layout().unwrap().is_none());
        assert!(store.load_symbols().unwrap().is_none());
        assert!(store.load_symbol_library().unwrap().symbols.is_empty());

        // Non-NotFound IO errors (directory at file path) must surface CoreError::Io
        fs::create_dir(&store.paths().layout_yaml).unwrap();
        fs::create_dir(&store.paths().symbols_kicad_sym).unwrap();
        assert!(matches!(store.load_layout(), Err(CoreError::Io(_))));
        assert!(matches!(store.load_symbols(), Err(CoreError::Io(_))));
        assert!(matches!(store.load_symbol_library(), Err(CoreError::Io(_))));
    }

    #[test]
    fn save_and_load_symbol_library_roundtrips_and_creates_nested_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let store = CircuitStore::new(dir.path().join("nested/sub/main"));
        let lib = sample_library();

        store.save_symbol_library(&lib).unwrap();
        let loaded = store.load_symbol_library().unwrap();
        assert!(loaded.symbols.contains_key("Custom:TestPart"));
    }

    #[test]
    fn transact_with_symbols_initializes_preserves_symbols_and_propagates_io_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = CircuitStore::new(dir.path().join("nested_tx/main"));

        // 1. Missing circuit initializes empty circuit + EMPTY_SYMBOL_LIB when saving circuit only
        let name = store
            .transact_with_symbols(|circuit, _syms| Ok((circuit.name.clone(), true, false)))
            .unwrap();
        assert_eq!(name, "main");
        assert_eq!(
            store.load_symbols().unwrap().as_deref(),
            Some(EMPTY_SYMBOL_LIB)
        );

        // 2. Save a real symbol library, then transact_with_symbols(save_circuit=true, save_symbols=false)
        //    must NOT clobber the existing symbol library with EMPTY_SYMBOL_LIB.
        store.save_symbol_library(&sample_library()).unwrap();
        store
            .transact_with_symbols(|circuit, _syms| {
                circuit.revision += 1;
                Ok(((), true, false))
            })
            .unwrap();
        assert!(
            store
                .load_symbol_library()
                .unwrap()
                .symbols
                .contains_key("Custom:TestPart")
        );

        // 3. Non-NotFound IO error on circuit_yaml must propagate
        let bad_store = CircuitStore::new(dir.path().join("bad_circuit"));
        fs::create_dir(&bad_store.paths().circuit_yaml).unwrap();
        assert!(matches!(
            bad_store.transact_with_symbols(|_, _| Ok(((), false, false))),
            Err(CoreError::Io(_))
        ));
    }

    #[test]
    fn transact_circuit_initializes_preserves_existing_symbols_and_propagates_io_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = CircuitStore::new(dir.path().join("tx_circuit/main"));

        // Missing circuit initializes circuit + EMPTY_SYMBOL_LIB
        store
            .transact_circuit(|circuit| {
                circuit.revision = 1;
                Ok(((), true))
            })
            .unwrap();
        assert_eq!(
            store.load_symbols().unwrap().as_deref(),
            Some(EMPTY_SYMBOL_LIB)
        );

        // Existing custom symbols must not be overwritten on subsequent transact_circuit
        store.save_symbol_library(&sample_library()).unwrap();
        store
            .transact_circuit(|circuit| {
                circuit.revision = 2;
                Ok(((), true))
            })
            .unwrap();
        assert!(
            store
                .load_symbol_library()
                .unwrap()
                .symbols
                .contains_key("Custom:TestPart")
        );

        // Non-NotFound IO error on circuit_yaml must propagate
        let bad_store = CircuitStore::new(dir.path().join("bad_tx_circuit"));
        fs::create_dir(&bad_store.paths().circuit_yaml).unwrap();
        assert!(matches!(
            bad_store.transact_circuit(|_| Ok(((), false))),
            Err(CoreError::Io(_))
        ));
    }

    #[test]
    fn atomic_write_creates_missing_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("deep/nested/file.yaml");
        atomic_write(&target, b"hello").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"hello");
    }
}
