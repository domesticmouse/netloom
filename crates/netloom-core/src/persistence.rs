//! Three-file Circuit persistence (`<circuit>.circuit.yaml`, `<circuit>.symbols.kicad_sym`,
//! optional `<circuit>.layout.yaml`) with sibling `.lock` advisory locking and atomic durable writes.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;
use thiserror::Error;

use crate::error::{CoreError, YamlError};
use crate::model::{Circuit, SheetLayout};
use crate::path_safety::validate_circuit_path_lexical;
use crate::symbol::SymbolLibrary;

/// Default circuit filename shared across `netloom` CLI, `netloom mcp`, and `netloom-gui`.
pub const DEFAULT_CIRCUIT_FILE: &str = "main.circuit.yaml";

/// Recognized sibling file suffixes stripped when resolving a Circuit stem.
pub(crate) const CIRCUIT_SUFFIXES: &[&str] = &[
    ".circuit.yaml.lock",
    ".circuit.yaml",
    ".symbols.kicad_sym",
    ".layout.yaml",
];

/// Minimal valid KiCad 10 symbol library lockfile header for newly initialized Circuits.
pub const EMPTY_SYMBOL_LIB: &str = "(kicad_symbol_lib\n\t(version 20241209)\n\t(generator \"netloom\")\n\t(generator_version \"0.1\")\n)\n";

/// Persistence flags returned by [`CircuitStore::transact_with_symbols`] closures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PersistCircuit {
    /// Persist `<circuit>.circuit.yaml` (and initialize `<circuit>.symbols.kicad_sym` if absent).
    pub circuit: bool,
    /// Persist `<circuit>.symbols.kicad_sym`.
    pub symbols: bool,
}

/// Persistence decision returned by [`CircuitStore::transact_circuit`] closures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistAction {
    /// Persist the mutated `<circuit>.circuit.yaml` atomically.
    Save,
    /// Leave `<circuit>.circuit.yaml` untouched on disk.
    Discard,
}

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
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return path.to_path_buf();
    };

    for suffix in CIRCUIT_SUFFIXES {
        if let Some(stripped) = file_name.strip_suffix(suffix) {
            return match path.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.join(stripped),
                _ => PathBuf::from(stripped),
            };
        }
    }

    path.to_path_buf()
}

/// Outcome of initializing a new Circuit workspace via [`CircuitStore::create_circuit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedCircuit {
    /// Newly initialized revision-0 Circuit.
    pub circuit: Circuit,
    /// Sibling files that already existed and were preserved (`adopt_siblings == true`).
    pub adopted_siblings: Vec<PathBuf>,
    /// Whether `<circuit>.symbols.kicad_sym` was newly written (`false` if an existing lockfile was adopted).
    pub created_symbols: bool,
}

/// Structured errors returned by [`CircuitStore::create_circuit`].
#[derive(Debug, Error)]
pub enum CreateCircuitError {
    /// `<circuit>.circuit.yaml` already exists on disk.
    #[error("circuit already exists: {}", path.display())]
    CircuitAlreadyExists {
        /// Existing `<circuit>.circuit.yaml` path.
        path: PathBuf,
    },
    /// One or more sibling files already exist while `<circuit>.circuit.yaml` is missing.
    #[error("sibling files already exist for {}", circuit_yaml.display())]
    ExistingSiblings {
        /// Target `<circuit>.circuit.yaml` path that was not created.
        circuit_yaml: PathBuf,
        /// Existing sibling files found on disk.
        siblings: Vec<PathBuf>,
    },
    /// Underlying persistence or I/O error.
    #[error(transparent)]
    Core(#[from] CoreError),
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

    /// Validates `path` lexically and against existing directories before constructing a `CircuitStore`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Validation`] if `path` is lexically invalid or resolves to an existing
    /// directory.
    pub fn try_new(path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let raw = path.as_ref();
        validate_circuit_path_lexical(raw)?;

        let paths = CircuitPaths::from_path(raw);
        if fs::metadata(raw).is_ok_and(|m| m.is_dir()) {
            return Err(CoreError::Validation(format!(
                "invalid circuit path '{}': target is a directory",
                raw.display()
            )));
        }
        if fs::metadata(&paths.circuit_yaml).is_ok_and(|m| m.is_dir()) {
            return Err(CoreError::Validation(format!(
                "invalid circuit path '{}': '{}' is a directory",
                raw.display(),
                paths.circuit_yaml.display()
            )));
        }
        Ok(Self { paths })
    }

    /// Returns the resolved sibling paths for this Circuit.
    pub const fn paths(&self) -> &CircuitPaths {
        &self.paths
    }

    /// Loads `<circuit>.circuit.yaml` under a shared advisory lock (`File::lock_shared`).
    ///
    /// Checks existence before acquiring the lock so missing-file reads perform zero disk writes.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Io`] if the file does not exist or cannot be read/locked, or
    /// [`CoreError::Yaml`] if the YAML content is malformed.
    pub fn load_circuit(&self) -> Result<Circuit, CoreError> {
        if !self.paths.circuit_yaml.try_exists()? {
            return Err(CoreError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "circuit file not found: {}",
                    self.paths.circuit_yaml.display()
                ),
            )));
        }
        let _guard = self.acquire_shared_lock()?;
        self.load_circuit_unlocked()
    }

    /// Initializes a new revision-0 `<circuit>.circuit.yaml` and `<circuit>.symbols.kicad_sym`
    /// under an exclusive advisory lock without overwriting an existing circuit.
    ///
    /// Performs a read-only pre-flight check before locking so rejections perform zero disk writes,
    /// then re-checks inside the exclusive lock to prevent TOCTOU races.
    ///
    /// # Errors
    ///
    /// Returns [`CreateCircuitError::CircuitAlreadyExists`] if `<circuit>.circuit.yaml` already
    /// exists, [`CreateCircuitError::ExistingSiblings`] if sibling files exist and `adopt_siblings`
    /// is `false`, or [`CreateCircuitError::Core`] on filesystem or serialization failures.
    pub fn create_circuit(
        &self,
        adopt_siblings: bool,
    ) -> Result<CreatedCircuit, CreateCircuitError> {
        self.check_creation_preconditions(adopt_siblings)?;
        let _guard = self.acquire_exclusive_lock()?;
        let (symbols_exists, adopted_siblings) =
            self.check_creation_preconditions(adopt_siblings)?;

        let created_symbols = !symbols_exists;
        if created_symbols {
            atomic_write(&self.paths.symbols_kicad_sym, EMPTY_SYMBOL_LIB.as_bytes())?;
        }
        let circuit = Circuit::new(self.paths.circuit_name());
        self.save_circuit_unlocked(&circuit)?;

        Ok(CreatedCircuit {
            circuit,
            adopted_siblings,
            created_symbols,
        })
    }

    fn check_creation_preconditions(
        &self,
        adopt_siblings: bool,
    ) -> Result<(bool, Vec<PathBuf>), CreateCircuitError> {
        if self
            .paths
            .circuit_yaml
            .try_exists()
            .map_err(CoreError::Io)?
        {
            return Err(CreateCircuitError::CircuitAlreadyExists {
                path: self.paths.circuit_yaml.clone(),
            });
        }
        let symbols_exists = self
            .paths
            .symbols_kicad_sym
            .try_exists()
            .map_err(CoreError::Io)?;
        let layout_exists = self.paths.layout_yaml.try_exists().map_err(CoreError::Io)?;

        let mut siblings = Vec::new();
        if symbols_exists {
            siblings.push(self.paths.symbols_kicad_sym.clone());
        }
        if layout_exists {
            siblings.push(self.paths.layout_yaml.clone());
        }
        if !siblings.is_empty() && !adopt_siblings {
            return Err(CreateCircuitError::ExistingSiblings {
                circuit_yaml: self.paths.circuit_yaml.clone(),
                siblings,
            });
        }
        Ok((symbols_exists, siblings))
    }

    /// Saves `<circuit>.circuit.yaml` atomically under an exclusive advisory lock (`File::lock`).
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Yaml`] if serialization fails, or [`CoreError::Io`] on lock or
    /// atomic write failures.
    pub fn save_circuit(&self, circuit: &Circuit) -> Result<(), CoreError> {
        let _guard = self.acquire_exclusive_lock()?;
        self.save_circuit_unlocked(circuit)
    }

    /// Loads `<circuit>.layout.yaml` under a shared lock, returning `Ok(None)` if absent.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Io`] on lock or non-`NotFound` read failures, or [`CoreError::Yaml`]
    /// if the layout YAML is malformed.
    pub fn load_layout(&self) -> Result<Option<SheetLayout>, CoreError> {
        let _guard = self.acquire_shared_lock()?;
        match fs::read_to_string(&self.paths.layout_yaml) {
            Ok(content) => Ok(Some(parse_layout_yaml(&content)?)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    /// Saves `<circuit>.layout.yaml` atomically under an exclusive lock without touching `.circuit.yaml`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Yaml`] if serialization fails, or [`CoreError::Io`] on lock or
    /// atomic write failures.
    pub fn save_layout(&self, layout: &SheetLayout) -> Result<(), CoreError> {
        let _guard = self.acquire_exclusive_lock()?;
        let yaml = serde_yaml_ng::to_string(layout).map_err(YamlError::new)?;
        atomic_write(&self.paths.layout_yaml, yaml.as_bytes())
    }

    /// Loads `<circuit>.symbols.kicad_sym` under a shared lock, returning `Ok(None)` if absent.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Io`] on lock or non-`NotFound` read failures.
    pub fn load_symbols(&self) -> Result<Option<String>, CoreError> {
        let _guard = self.acquire_shared_lock()?;
        match fs::read_to_string(&self.paths.symbols_kicad_sym) {
            Ok(content) => Ok(Some(content)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    /// Saves `<circuit>.symbols.kicad_sym` atomically under an exclusive lock.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Io`] on lock or atomic write failures.
    pub fn save_symbols(&self, content: &str) -> Result<(), CoreError> {
        let _guard = self.acquire_exclusive_lock()?;
        atomic_write(&self.paths.symbols_kicad_sym, content.as_bytes())
    }

    /// Loads and parses `<circuit>.symbols.kicad_sym` under a shared lock, returning an empty
    /// `SymbolLibrary` if the lockfile does not yet exist.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Io`] on lock or non-`NotFound` read failures, or
    /// [`CoreError::Validation`] if the lockfile S-expression is malformed.
    pub fn load_symbol_library(&self) -> Result<SymbolLibrary, CoreError> {
        let _guard = self.acquire_shared_lock()?;
        self.load_symbol_library_unlocked()
    }

    /// Serializes and saves `<circuit>.symbols.kicad_sym` atomically under an exclusive lock.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Io`] on lock or atomic write failures.
    pub fn save_symbol_library(&self, library: &SymbolLibrary) -> Result<(), CoreError> {
        let _guard = self.acquire_exclusive_lock()?;
        let content = library.to_kicad_sym();
        atomic_write(&self.paths.symbols_kicad_sym, content.as_bytes())
    }

    /// Runs a read-modify-write closure with both `Circuit` and `SymbolLibrary` while holding
    /// a single exclusive lock on `<circuit>.circuit.yaml.lock`.
    ///
    /// The closure returns `(value, persist)` specifying whether to save the circuit and/or symbols.
    ///
    /// # Errors
    ///
    /// Returns errors from acquiring the lock, loading/parsing existing files, running `f`, or
    /// atomically persisting the updated files.
    pub fn transact_with_symbols<F, T>(&self, f: F) -> Result<T, CoreError>
    where
        F: FnOnce(&mut Circuit, &mut SymbolLibrary) -> Result<(T, PersistCircuit), CoreError>,
    {
        let _guard = self.acquire_exclusive_lock()?;
        let (mut circuit, circuit_was_missing) = match self.load_circuit_unlocked() {
            Ok(c) => (c, false),
            Err(CoreError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                (Circuit::new(self.paths.circuit_name()), true)
            }
            Err(err) => return Err(err),
        };
        let mut symbols = self.load_symbol_library_unlocked()?;

        let (result, persist) = f(&mut circuit, &mut symbols)?;
        if persist.symbols {
            let content = symbols.to_kicad_sym();
            atomic_write(&self.paths.symbols_kicad_sym, content.as_bytes())?;
            if circuit_was_missing && !persist.circuit {
                self.save_circuit_unlocked(&circuit)?;
            }
        }
        if persist.circuit {
            self.save_circuit_unlocked(&circuit)?;
            if !persist.symbols && !self.paths.symbols_kicad_sym.exists() {
                atomic_write(&self.paths.symbols_kicad_sym, EMPTY_SYMBOL_LIB.as_bytes())?;
            }
        }
        Ok(result)
    }

    /// Runs a read-modify-write closure while holding a single exclusive lock on `<circuit>.circuit.yaml.lock`.
    ///
    /// If `<circuit>.circuit.yaml` does not yet exist, initializes an empty `Circuit` named after the stem.
    /// If the closure returns `Ok((value, PersistAction::Save))`, the mutated `Circuit` is persisted atomically
    /// (and `<circuit>.symbols.kicad_sym` is initialized if missing).
    ///
    /// # Errors
    ///
    /// Returns errors from acquiring the lock, loading/parsing `<circuit>.circuit.yaml`, running
    /// `f`, or atomically persisting the updated files.
    pub fn transact_circuit<F, T>(&self, f: F) -> Result<T, CoreError>
    where
        F: FnOnce(&mut Circuit) -> Result<(T, PersistAction), CoreError>,
    {
        let _guard = self.acquire_exclusive_lock()?;
        let mut circuit = match self.load_circuit_unlocked() {
            Ok(c) => c,
            Err(CoreError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                Circuit::new(self.paths.circuit_name())
            }
            Err(err) => return Err(err),
        };

        let (result, action) = f(&mut circuit)?;
        if action == PersistAction::Save {
            self.save_circuit_unlocked(&circuit)?;
            if !self.paths.symbols_kicad_sym.exists() {
                atomic_write(&self.paths.symbols_kicad_sym, EMPTY_SYMBOL_LIB.as_bytes())?;
            }
        }
        Ok(result)
    }

    fn load_circuit_unlocked(&self) -> Result<Circuit, CoreError> {
        let content = fs::read_to_string(&self.paths.circuit_yaml)?;
        parse_circuit_yaml(&content)
    }

    fn load_symbol_library_unlocked(&self) -> Result<SymbolLibrary, CoreError> {
        match fs::read_to_string(&self.paths.symbols_kicad_sym) {
            Ok(content) => SymbolLibrary::parse(&content),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(SymbolLibrary::new()),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    fn save_circuit_unlocked(&self, circuit: &Circuit) -> Result<(), CoreError> {
        let yaml = serde_yaml_ng::to_string(circuit).map_err(YamlError::new)?;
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

/// Parses a serialized `<circuit>.circuit.yaml` string into a [`Circuit`].
///
/// # Errors
///
/// Returns [`CoreError::Yaml`] if `yaml` cannot be deserialized into a [`Circuit`].
pub fn parse_circuit_yaml(yaml: &str) -> Result<Circuit, CoreError> {
    serde_yaml_ng::from_str(yaml).map_err(|err| CoreError::from(YamlError::new(err)))
}

/// Parses a serialized `<circuit>.layout.yaml` string into a [`SheetLayout`].
///
/// # Errors
///
/// Returns [`CoreError::Yaml`] if `yaml` cannot be deserialized into a [`SheetLayout`].
pub fn parse_layout_yaml(yaml: &str) -> Result<SheetLayout, CoreError> {
    serde_yaml_ng::from_str(yaml).map_err(|err| CoreError::from(YamlError::new(err)))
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
            .transact_with_symbols(|circuit, _syms| {
                Ok((
                    circuit.name.clone(),
                    PersistCircuit {
                        circuit: true,
                        ..Default::default()
                    },
                ))
            })
            .unwrap();
        assert_eq!(name, "main");
        assert_eq!(
            store.load_symbols().unwrap().as_deref(),
            Some(EMPTY_SYMBOL_LIB)
        );

        // 2. Save a real symbol library, then transact_with_symbols(circuit=true, symbols=false)
        //    must NOT clobber the existing symbol library with EMPTY_SYMBOL_LIB.
        store.save_symbol_library(&sample_library()).unwrap();
        store
            .transact_with_symbols(|circuit, _syms| {
                circuit.revision += 1;
                Ok((
                    (),
                    PersistCircuit {
                        circuit: true,
                        ..Default::default()
                    },
                ))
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
            bad_store.transact_with_symbols(|_, _| Ok(((), PersistCircuit::default()))),
            Err(CoreError::Io(_))
        ));
    }

    #[test]
    fn transact_with_symbols_auto_inits_missing_circuit_only_when_persisting_symbols() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Failing / non-persisting symbols transaction on a missing circuit writes neither file.
        let noop_store = CircuitStore::new(dir.path().join("noop_tx/envelope"));
        noop_store
            .transact_with_symbols(|_circuit, _syms| Ok(((), PersistCircuit::default())))
            .unwrap();
        assert!(!noop_store.paths().circuit_yaml.exists());
        assert!(!noop_store.paths().symbols_kicad_sym.exists());

        // 2. Persisting symbols on a missing circuit writes both .symbols.kicad_sym and .circuit.yaml.
        let sym_store = CircuitStore::new(dir.path().join("sym_tx/envelope"));
        sym_store
            .transact_with_symbols(|_circuit, syms| {
                *syms = sample_library();
                Ok((
                    (),
                    PersistCircuit {
                        circuit: false,
                        symbols: true,
                    },
                ))
            })
            .unwrap();
        assert!(sym_store.paths().symbols_kicad_sym.exists());
        assert!(sym_store.paths().circuit_yaml.exists());
        let loaded = sym_store.load_circuit().unwrap();
        assert_eq!(loaded.name, "envelope");
        assert_eq!(loaded.revision, 0);
        assert!(
            sym_store
                .load_symbol_library()
                .unwrap()
                .symbols
                .contains_key("Custom:TestPart")
        );

        // 3. When .circuit.yaml already exists, persist.symbols=true with persist.circuit=false
        //    must NOT overwrite .circuit.yaml.
        let original_yaml = fs::read_to_string(&sym_store.paths().circuit_yaml).unwrap();
        sym_store
            .transact_with_symbols(|circuit, syms| {
                circuit.revision = 99;
                *syms = sample_library();
                Ok((
                    (),
                    PersistCircuit {
                        circuit: false,
                        symbols: true,
                    },
                ))
            })
            .unwrap();
        assert_eq!(
            fs::read_to_string(&sym_store.paths().circuit_yaml).unwrap(),
            original_yaml
        );
    }

    #[test]
    fn transact_circuit_initializes_preserves_existing_symbols_and_propagates_io_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = CircuitStore::new(dir.path().join("tx_circuit/main"));

        // Missing circuit initializes circuit + EMPTY_SYMBOL_LIB
        store
            .transact_circuit(|circuit| {
                circuit.revision = 1;
                Ok(((), PersistAction::Save))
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
                Ok(((), PersistAction::Save))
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
            bad_store.transact_circuit(|_| Ok(((), PersistAction::Discard))),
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

    #[test]
    fn try_new_validates_lexical_and_directory_paths() {
        let dir = tempfile::tempdir().unwrap();

        // Valid inputs: bare filename, stem, nested path, sibling suffix, spaces in stem
        for ok_path in [
            PathBuf::from(DEFAULT_CIRCUIT_FILE),
            dir.path().join("vco"),
            dir.path().join("boards/vco.circuit.yaml"),
            dir.path().join("boards/vco.symbols.kicad_sym"),
            dir.path().join("My Board.circuit.yaml"),
        ] {
            assert!(
                CircuitStore::try_new(&ok_path).is_ok(),
                "expected valid path: {}",
                ok_path.display()
            );
        }

        // Invalid lexical inputs
        for bad in [
            "",
            ".",
            "..",
            "foo/.",
            "foo/..",
            "boards/",
            "boards\\",
            ".circuit.yaml",
            "boards/.circuit.yaml",
            "boards/..circuit.yaml",
            "boards/ .circuit.yaml",
            "boards/a:b.circuit.yaml",
        ] {
            let err =
                CircuitStore::try_new(bad).expect_err(&format!("expected {bad:?} to be rejected"));
            assert!(
                matches!(err, CoreError::Validation(_)),
                "expected Validation error for {bad:?}, got {err:?}"
            );
        }

        // Existing directory at raw path
        let sub = dir.path().join("existing_dir");
        fs::create_dir(&sub).unwrap();
        assert!(matches!(
            CircuitStore::try_new(&sub),
            Err(CoreError::Validation(_))
        ));

        // Existing directory at resolved .circuit.yaml path when given stem
        let dir_as_circuit = dir.path().join("tricky.circuit.yaml");
        fs::create_dir(&dir_as_circuit).unwrap();
        assert!(matches!(
            CircuitStore::try_new(dir.path().join("tricky")),
            Err(CoreError::Validation(_))
        ));
    }

    #[test]
    fn load_circuit_missing_file_performs_zero_disk_writes() {
        let dir = tempfile::tempdir().unwrap();
        let nested_dir = dir.path().join("nonexistent_subdir");
        let store = CircuitStore::try_new(nested_dir.join("main.circuit.yaml")).unwrap();

        let err = store.load_circuit().unwrap_err();
        assert!(
            matches!(&err, CoreError::Io(io_err) if io_err.kind() == io::ErrorKind::NotFound),
            "expected NotFound, got {err:?}"
        );
        assert!(
            !nested_dir.exists(),
            "missing-file load_circuit must not create parent directories"
        );
        assert!(
            !store.paths().lock_file.exists(),
            "missing-file load_circuit must not create a .lock file"
        );
    }

    #[test]
    fn create_circuit_initializes_fresh_and_nested_and_guards_collisions_and_siblings() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Fresh creation in nested nonexistent directory
        let nested = dir.path().join("boards/vco.circuit.yaml");
        let store = CircuitStore::try_new(&nested).unwrap();
        let created = store.create_circuit(false).unwrap();
        assert_eq!(created.circuit.name, "vco");
        assert_eq!(created.circuit.revision, 0);
        assert!(created.created_symbols);
        assert_eq!(created.adopted_siblings, Vec::<PathBuf>::new());
        assert_eq!(store.load_circuit().unwrap().name, "vco");
        assert_eq!(
            store.load_symbols().unwrap().as_deref(),
            Some(EMPTY_SYMBOL_LIB)
        );

        // 2. Colliding create_circuit fails with CircuitAlreadyExists without touching disk
        let colliding_dir = dir.path().join("already");
        fs::create_dir(&colliding_dir).unwrap();
        let existing_yaml = colliding_dir.join("main.circuit.yaml");
        let original = "schema_version: 1\nname: keep_me\nrevision: 3\n";
        fs::write(&existing_yaml, original).unwrap();
        let colliding_store = CircuitStore::try_new(&existing_yaml).unwrap();
        let err = colliding_store.create_circuit(false).unwrap_err();
        assert!(matches!(
            err,
            CreateCircuitError::CircuitAlreadyExists { .. }
        ));
        assert_eq!(fs::read_to_string(&existing_yaml).unwrap(), original);
        assert!(
            !colliding_store.paths().lock_file.exists(),
            "pre-flight rejection must not create a .lock file"
        );
        // Even with adopt_siblings = true, existing .circuit.yaml must fail
        assert!(matches!(
            colliding_store.create_circuit(true),
            Err(CreateCircuitError::CircuitAlreadyExists { .. })
        ));

        // 3. Existing sibling files rejected without adopt, zero .lock file created
        let sib_dir = dir.path().join("siblings");
        fs::create_dir(&sib_dir).unwrap();
        let sib_store = CircuitStore::try_new(sib_dir.join("main.circuit.yaml")).unwrap();
        let custom_lib = sample_library().to_kicad_sym();
        fs::write(&sib_store.paths().symbols_kicad_sym, &custom_lib).unwrap();
        let err = sib_store.create_circuit(false).unwrap_err();
        match err {
            CreateCircuitError::ExistingSiblings { siblings, .. } => {
                assert_eq!(siblings, vec![sib_store.paths().symbols_kicad_sym.clone()]);
            }
            other => panic!("expected ExistingSiblings, got {other:?}"),
        }
        assert!(
            !sib_store.paths().lock_file.exists(),
            "ExistingSiblings rejection must not create a .lock file"
        );
        assert!(!sib_store.paths().circuit_yaml.exists());

        // 4. Adopting existing sibling preserves custom symbols and writes .circuit.yaml
        let adopted = sib_store.create_circuit(true).unwrap();
        assert_eq!(adopted.circuit.name, "main");
        assert!(!adopted.created_symbols);
        assert_eq!(
            adopted.adopted_siblings,
            vec![sib_store.paths().symbols_kicad_sym.clone()]
        );
        assert_eq!(
            fs::read_to_string(&sib_store.paths().symbols_kicad_sym).unwrap(),
            custom_lib
        );
        assert!(sib_store.paths().circuit_yaml.exists());

        // 5. Adopting existing .layout.yaml alone still writes EMPTY_SYMBOL_LIB
        let layout_dir = dir.path().join("layout_only");
        fs::create_dir(&layout_dir).unwrap();
        let layout_store = CircuitStore::try_new(layout_dir.join("main.circuit.yaml")).unwrap();
        let layout_content = "schema_version: 1\nunits: {}\n";
        fs::write(&layout_store.paths().layout_yaml, layout_content).unwrap();
        assert!(matches!(
            layout_store.create_circuit(false),
            Err(CreateCircuitError::ExistingSiblings { .. })
        ));
        let adopted_layout = layout_store.create_circuit(true).unwrap();
        assert!(adopted_layout.created_symbols);
        assert_eq!(
            adopted_layout.adopted_siblings,
            vec![layout_store.paths().layout_yaml.clone()]
        );
        assert_eq!(
            layout_store.load_symbols().unwrap().as_deref(),
            Some(EMPTY_SYMBOL_LIB)
        );
        assert_eq!(
            fs::read_to_string(&layout_store.paths().layout_yaml).unwrap(),
            layout_content
        );
    }

    #[test]
    fn yaml_syntax_edge_case_fixtures_never_panic() {
        let fixtures = [
            // Duplicate keys
            "schema_version: 1\nschema_version: 2\nrevision: 0\nname: dup\n",
            // Merge key
            "base: &b\n  schema_version: 1\n<<: *b\n",
            // Explicit YAML tags
            "schema_version: !!str 1\nname: !!binary R0lGODlh\n",
            // Non-finite floats in layout coordinates
            "schema_version: 1\nunits:\n  u1:\n    x: .nan\n    y: .inf\n    rotation_deg: 0\n",
            "schema_version: 1\nunits:\n  u1:\n    x: -.inf\n    y: NaN\n    rotation_deg: 0\n",
            // Empty / null / document markers
            "",
            "---\n...\n",
            "null",
        ];

        for fixture in fixtures {
            let _ = parse_circuit_yaml(fixture);
            let _ = parse_layout_yaml(fixture);
        }
    }

    #[test]
    fn yaml_deep_nesting_and_alias_bombs_do_not_overflow_on_2mib_stack() {
        crate::proptest_support::run_with_2mib_stack(|| {
            for depth in [256usize, 2_000] {
                let flow_seq = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
                assert!(parse_circuit_yaml(&flow_seq).is_err());
                assert!(parse_layout_yaml(&flow_seq).is_err());

                let flow_map = format!("{}{}", "{a: ".repeat(depth), "}".repeat(depth));
                assert!(parse_circuit_yaml(&flow_map).is_err());
                let _ = parse_layout_yaml(&flow_map);
                let layout_flow_map = format!("units: {flow_map}");
                assert!(parse_layout_yaml(&layout_flow_map).is_err());

                let mut block_map = String::with_capacity(depth * 6);
                for level in 0..depth {
                    for _ in 0..level {
                        block_map.push_str("  ");
                    }
                    block_map.push_str("a:\n");
                }
                assert!(parse_circuit_yaml(&block_map).is_err());
                let _ = parse_layout_yaml(&block_map);
            }

            // Self-referential anchor (top-level and inside a known layout key)
            let self_anchor = "a: &a [*a]\n";
            assert!(parse_circuit_yaml(self_anchor).is_err());
            let _ = parse_layout_yaml(self_anchor);
            assert!(parse_layout_yaml("units: &a [*a]\n").is_err());

            // 20-level 2-way exponential anchor chain
            let mut bomb = String::from("a0: &a0 [1, 1]\n");
            for level in 1..20 {
                use std::fmt::Write as _;
                let prev = level - 1;
                let _ = writeln!(bomb, "a{level}: &a{level} [*a{prev}, *a{prev}]");
            }
            assert!(parse_circuit_yaml(&bomb).is_err());
            let _ = parse_layout_yaml(&bomb);

            let mut layout_bomb = bomb;
            layout_bomb.push_str("units: *a19\n");
            assert!(parse_layout_yaml(&layout_bomb).is_err());
        });
    }

    mod proptests {
        use proptest::prelude::*;

        use super::*;
        use crate::proptest_support::{arb_utf8_string, proptest_config};

        const MAX_MUTATED_YAML_BYTES: usize = 2048;

        #[derive(Debug, Clone)]
        enum MutationOp {
            Insert(usize, String),
            Delete(usize, usize),
            DuplicateLine(usize),
        }

        fn mutation_ops() -> impl Strategy<Value = Vec<MutationOp>> {
            let snippet = prop::sample::select(vec![
                ": ",
                "\n  ",
                "[",
                "]",
                "{",
                "}",
                "&a ",
                "*a",
                "<<: ",
                "!!str ",
                "!!binary ",
                ".nan",
                ".inf",
                "-.inf",
                "null",
                "\"",
                "'",
                "#",
                "---\n",
                "\0",
                "\t",
                "18446744073709551615",
            ])
            .prop_map(str::to_owned);

            let op = prop_oneof![
                (0usize..512, snippet).prop_map(|(pos, s)| MutationOp::Insert(pos, s)),
                (0usize..512, 1usize..32).prop_map(|(pos, len)| MutationOp::Delete(pos, len)),
                (0usize..64).prop_map(MutationOp::DuplicateLine),
            ];
            prop::collection::vec(op, 1..=8)
        }

        fn apply_mutations(seed: &str, ops: &[MutationOp]) -> String {
            let mut current = seed.to_owned();
            for op in ops {
                match op {
                    MutationOp::Insert(pos, snippet) => {
                        let idx = clamp_char_boundary(&current, *pos);
                        current.insert_str(idx, snippet);
                    }
                    MutationOp::Delete(pos, len) => {
                        if !current.is_empty() {
                            let start = clamp_char_boundary(&current, *pos);
                            let end = clamp_char_boundary(&current, start.saturating_add(*len));
                            if start < end {
                                current.drain(start..end);
                            }
                        }
                    }
                    MutationOp::DuplicateLine(line_idx) => {
                        let lines: Vec<&str> = current.lines().collect();
                        if !lines.is_empty() {
                            let chosen = lines[*line_idx % lines.len()].to_owned();
                            current.push('\n');
                            current.push_str(&chosen);
                        }
                    }
                }
                if current.len() > MAX_MUTATED_YAML_BYTES {
                    let cut = floor_char_boundary(&current, MAX_MUTATED_YAML_BYTES);
                    current.truncate(cut);
                }
            }
            current
        }

        fn clamp_char_boundary(s: &str, idx: usize) -> usize {
            if s.is_empty() {
                return 0;
            }
            floor_char_boundary(s, idx % (s.len() + 1))
        }

        fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
            if idx >= s.len() {
                return s.len();
            }
            while idx > 0 && !s.is_char_boundary(idx) {
                idx -= 1;
            }
            idx
        }

        proptest! {
            #![proptest_config(proptest_config())]

            #[test]
            fn parse_circuit_yaml_and_layout_yaml_arbitrary_never_panic(input in arb_utf8_string()) {
                let _ = parse_circuit_yaml(&input);
                let _ = parse_layout_yaml(&input);
            }

            #[test]
            fn parse_circuit_yaml_and_layout_yaml_mutated_defaults_never_panic(
                ops in mutation_ops(),
            ) {
                let circuit_seed =
                    serde_yaml_ng::to_string(&Circuit::new("test")).expect("serialize default circuit");
                let layout_seed =
                    serde_yaml_ng::to_string(&SheetLayout::default()).expect("serialize default layout");

                let mutated_circuit = apply_mutations(&circuit_seed, &ops);
                let mutated_layout = apply_mutations(&layout_seed, &ops);

                let _ = parse_circuit_yaml(&mutated_circuit);
                let _ = parse_layout_yaml(&mutated_layout);
            }
        }
    }
}
