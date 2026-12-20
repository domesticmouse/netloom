//! Multi-source Symbol Definition resolver and deterministic `<circuit>.symbols.kicad_sym`
//! lockfile refresher (KiCad 10 library directories, project-local `.kicad_sym` files,
//! and inline pin-only custom Symbol Definitions).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::model::Circuit;
use crate::symbol::custom::{CustomSymbolSpec, materialize_custom_symbol};
use crate::symbol::{PartialSymbolLibrary, SymbolDefinition, SymbolDiagnosticKind, SymbolLibrary};

/// Canonical KiCad 10 symbol ID for synthetic power-rail ERC flags.
pub const PWR_FLAG_SYMBOL_ID: &str = "power:PWR_FLAG";

/// Configuration for `refresh_lockfile` specifying external library sources and inline customs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SymbolRefreshOptions {
    /// KiCad 10 symbol library directories containing `<LibName>.kicad_sym` files.
    #[serde(default)]
    pub kicad_lib_dirs: Vec<PathBuf>,
    /// Project-local `.kicad_sym` files (e.g., LCSC/EasyEDA-generated symbols).
    #[serde(default)]
    pub local_sym_files: Vec<PathBuf>,
    /// Inline pin-only custom Symbol Definitions to materialize directly into the lockfile.
    #[serde(default)]
    pub custom_symbols: Vec<CustomSymbolSpec>,
    /// Additional `symbol_id`s to ingest into the lockfile beyond those already used by `Circuit`.
    #[serde(default)]
    pub requested_symbols: Vec<String>,
    /// Opt-in partial loading for external `.kicad_sym` libraries: skip unrelated malformed
    /// `(symbol ...)` entries and record diagnostics instead of aborting the whole file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_malformed: bool,
}

/// Non-fatal diagnostic recorded while partially loading an external `.kicad_sym` file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct SymbolRefreshDiagnostic {
    /// Filesystem path of the external `.kicad_sym` file that produced this diagnostic.
    pub source_file: String,
    /// Canonical symbol ID (or `"<unnamed #N>"` for an unnamed top-level `(symbol)`).
    pub symbol_id: String,
    /// Diagnostic category (`skipped_malformed` or `duplicate_symbol`).
    pub kind: SymbolDiagnosticKind,
    /// Human-readable validation or duplicate-name explanation.
    pub message: String,
}

/// Summary of what `refresh_lockfile` updated, materialized, or preserved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SymbolRefreshReport {
    /// Symbol IDs refreshed from KiCad library directories or project-local `.kicad_sym` files.
    pub refreshed: Vec<String>,
    /// Symbol IDs materialized from inline pin-only custom definitions.
    pub materialized_custom: Vec<String>,
    /// Symbol IDs preserved from the existing lockfile (no external source override).
    pub preserved: Vec<String>,
    /// Total number of flattened Symbol Definitions now present in the lockfile.
    pub total_locked: usize,
    /// Deterministic non-fatal diagnostics collected from external `.kicad_sym` files when
    /// `skip_malformed` is enabled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<SymbolRefreshDiagnostic>,
}

struct LocalLibEntry {
    path: PathBuf,
    stem: Option<String>,
    partial: PartialSymbolLibrary,
}

#[derive(Debug)]
enum SymbolLookup {
    Found {
        def: SymbolDefinition,
        from_existing: bool,
        source_label: String,
    },
    Malformed {
        source_file: String,
        symbol_id: String,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceStep {
    LocalPass1(usize),
    LocalPass2(usize),
    KicadDir(usize),
    Existing,
    Done,
}

struct ResolutionCursor<'a> {
    symbol_id: &'a str,
    req_lib: Option<&'a str>,
    req_name: &'a str,
    step: SourceStep,
    include_existing: bool,
}

impl<'a> ResolutionCursor<'a> {
    fn new(symbol_id: &'a str, include_existing: bool) -> Self {
        let (req_lib, req_name) = match symbol_id.split_once(':') {
            Some((lib, name)) => (Some(lib), name),
            None => (None, symbol_id),
        };
        Self {
            symbol_id,
            req_lib,
            req_name,
            step: SourceStep::LocalPass1(0),
            include_existing,
        }
    }

    fn check_local_pass1(&self, entry: &LocalLibEntry) -> Option<SymbolLookup> {
        let source_file = entry.path.display().to_string();
        if let Some(def) = entry.partial.library.get(self.symbol_id) {
            return Some(SymbolLookup::Found {
                def: def.clone(),
                from_existing: false,
                source_label: source_file,
            });
        }
        if let Some(reason) = entry.partial.failure_reason(self.symbol_id) {
            return Some(SymbolLookup::Malformed {
                source_file,
                symbol_id: self.symbol_id.to_owned(),
                message: reason.to_owned(),
            });
        }
        if let (Some(want_lib), Some(file_stem)) = (self.req_lib, entry.stem.as_deref())
            && want_lib == file_stem
        {
            if let Some(def) = entry.partial.library.get(self.req_name) {
                let mut qualified = def.clone();
                self.symbol_id.clone_into(&mut qualified.symbol_id);
                return Some(SymbolLookup::Found {
                    def: qualified,
                    from_existing: false,
                    source_label: source_file,
                });
            }
            if let Some(reason) = entry.partial.failure_reason(self.req_name) {
                return Some(SymbolLookup::Malformed {
                    source_file,
                    symbol_id: self.symbol_id.to_owned(),
                    message: reason.to_owned(),
                });
            }
        }
        None
    }

    fn check_local_pass2(&self, entry: &LocalLibEntry) -> Option<SymbolLookup> {
        let source_file = entry.path.display().to_string();
        if let Some(def) = entry.partial.library.get(self.req_name) {
            let mut qualified = def.clone();
            self.symbol_id.clone_into(&mut qualified.symbol_id);
            return Some(SymbolLookup::Found {
                def: qualified,
                from_existing: false,
                source_label: source_file,
            });
        }
        if let Some(reason) = entry.partial.failure_reason(self.req_name) {
            return Some(SymbolLookup::Malformed {
                source_file,
                symbol_id: self.symbol_id.to_owned(),
                message: reason.to_owned(),
            });
        }
        None
    }

    fn check_kicad_lib(
        &self,
        candidate: &Path,
        parsed: &PartialSymbolLibrary,
    ) -> Option<SymbolLookup> {
        let source_file = candidate.display().to_string();
        if let Some(def) = parsed.library.get(self.symbol_id) {
            return Some(SymbolLookup::Found {
                def: def.clone(),
                from_existing: false,
                source_label: source_file,
            });
        }
        if let Some(reason) = parsed.failure_reason(self.symbol_id) {
            return Some(SymbolLookup::Malformed {
                source_file,
                symbol_id: self.symbol_id.to_owned(),
                message: reason.to_owned(),
            });
        }
        if let Some(def) = parsed.library.get(self.req_name) {
            let mut qualified = def.clone();
            self.symbol_id.clone_into(&mut qualified.symbol_id);
            return Some(SymbolLookup::Found {
                def: qualified,
                from_existing: false,
                source_label: source_file,
            });
        }
        if let Some(reason) = parsed.failure_reason(self.req_name) {
            return Some(SymbolLookup::Malformed {
                source_file,
                symbol_id: self.symbol_id.to_owned(),
                message: reason.to_owned(),
            });
        }
        None
    }

    fn after_kicad_step(&self) -> SourceStep {
        if self.include_existing {
            SourceStep::Existing
        } else {
            SourceStep::Done
        }
    }

    fn next_match(
        &mut self,
        local_libs: &[LocalLibEntry],
        kicad_lib_dirs: &[PathBuf],
        existing: &SymbolLibrary,
        kicad_cache: &mut HashMap<PathBuf, PartialSymbolLibrary>,
        skip_malformed: bool,
        best_effort: bool,
    ) -> Result<Option<SymbolLookup>, CoreError> {
        loop {
            match self.step {
                SourceStep::LocalPass1(idx) => {
                    if idx >= local_libs.len() {
                        self.step = SourceStep::LocalPass2(0);
                        continue;
                    }
                    self.step = SourceStep::LocalPass1(idx + 1);
                    if let Some(found) = self.check_local_pass1(&local_libs[idx]) {
                        return Ok(Some(found));
                    }
                }
                SourceStep::LocalPass2(idx) => {
                    if idx >= local_libs.len() {
                        self.step = SourceStep::KicadDir(0);
                        continue;
                    }
                    self.step = SourceStep::LocalPass2(idx + 1);
                    if let Some(found) = self.check_local_pass2(&local_libs[idx]) {
                        return Ok(Some(found));
                    }
                }
                SourceStep::KicadDir(idx) => {
                    let Some(lib_name) = self.req_lib else {
                        self.step = self.after_kicad_step();
                        continue;
                    };
                    if idx == 0
                        && let Err(err) = crate::path_safety::validate_path_segment(
                            lib_name,
                            "symbol library name",
                        )
                    {
                        if best_effort {
                            self.step = self.after_kicad_step();
                            continue;
                        }
                        return Err(err);
                    }
                    if idx >= kicad_lib_dirs.len() {
                        self.step = self.after_kicad_step();
                        continue;
                    }
                    self.step = SourceStep::KicadDir(idx + 1);

                    let candidate = kicad_lib_dirs[idx].join(format!("{lib_name}.kicad_sym"));
                    if !candidate.is_file() {
                        continue;
                    }
                    let parsed = match load_cached_kicad_lib(
                        &candidate,
                        lib_name,
                        kicad_cache,
                        skip_malformed,
                    ) {
                        Ok(parsed) => parsed,
                        Err(err) => {
                            if best_effort {
                                continue;
                            }
                            return Err(err);
                        }
                    };
                    if let Some(found) = self.check_kicad_lib(&candidate, parsed) {
                        return Ok(Some(found));
                    }
                }
                SourceStep::Existing => {
                    self.step = SourceStep::Done;
                    if let Some(def) = existing.get(self.symbol_id) {
                        return Ok(Some(SymbolLookup::Found {
                            def: def.clone(),
                            from_existing: true,
                            source_label: "the existing Circuit lockfile".to_owned(),
                        }));
                    }
                }
                SourceStep::Done => return Ok(None),
            }
        }
    }
}

/// Resolves all required and existing Symbol Definitions into a deterministic, flattened
/// `SymbolLibrary` lockfile.
///
/// Resolution precedence for each `symbol_id`:
/// 1. Inline `options.custom_symbols`
/// 2. Project-local `options.local_sym_files`
/// 3. KiCad 10 `options.kicad_lib_dirs` (`<dir>/<LibName>.kicad_sym`)
/// 4. Existing `existing` lockfile entry (so offline refresh with no external sources is lossless)
///
/// # Errors
///
/// Returns [`CoreError::Validation`] if a symbol ID or custom symbol spec is invalid or a
/// `.kicad_sym` file is malformed, [`CoreError::NotFound`] if a required symbol cannot be
/// resolved, or [`CoreError::Io`] if reading a local or KiCad symbol library file fails.
pub fn refresh_lockfile(
    existing: &SymbolLibrary,
    circuit: &Circuit,
    options: &SymbolRefreshOptions,
) -> Result<(SymbolLibrary, SymbolRefreshReport), CoreError> {
    // 1. Pre-materialize inline custom symbols.
    let mut custom_map: BTreeMap<String, SymbolDefinition> = BTreeMap::new();
    for spec in &options.custom_symbols {
        let def = materialize_custom_symbol(spec)?;
        custom_map.insert(def.symbol_id.clone(), def);
    }

    // 2. Pre-parse explicit project-local .kicad_sym files.
    let local_libs = load_local_libs(&options.local_sym_files, options.skip_malformed)?;

    // 3. Collect the deterministic union of all target symbol IDs.
    let mut target_ids: BTreeSet<String> = BTreeSet::new();
    for sym_id in existing.symbols.keys() {
        target_ids.insert(sym_id.clone());
    }
    for comp in &circuit.components {
        target_ids.insert(comp.symbol_id.clone());
    }
    for sym_id in &options.requested_symbols {
        target_ids.insert(sym_id.clone());
    }
    for sym_id in custom_map.keys() {
        target_ids.insert(sym_id.clone());
    }

    // Cache parsed KiCad library files by path during this refresh run.
    let mut kicad_cache: HashMap<PathBuf, PartialSymbolLibrary> = HashMap::new();

    let mut next_lib = SymbolLibrary::new();
    let mut report = SymbolRefreshReport::default();

    for sym_id in target_ids {
        if let Some(custom_def) = custom_map.get(&sym_id) {
            next_lib.insert(custom_def.clone());
            report.materialized_custom.push(sym_id);
            continue;
        }

        let mut cursor = ResolutionCursor::new(&sym_id, true);
        match cursor.next_match(
            &local_libs,
            &options.kicad_lib_dirs,
            existing,
            &mut kicad_cache,
            options.skip_malformed,
            false,
        )? {
            Some(SymbolLookup::Found {
                def, from_existing, ..
            }) => {
                next_lib.insert(def);
                if from_existing {
                    report.preserved.push(sym_id);
                } else {
                    report.refreshed.push(sym_id);
                }
            }
            Some(SymbolLookup::Malformed {
                source_file,
                symbol_id,
                message,
            }) => {
                return Err(build_malformed_target_error(
                    &mut cursor,
                    &local_libs,
                    &options.kicad_lib_dirs,
                    existing,
                    &mut kicad_cache,
                    options.skip_malformed,
                    &source_file,
                    &symbol_id,
                    &message,
                ));
            }
            None => {
                return Err(CoreError::NotFound {
                    kind: "symbol",
                    target: sym_id,
                });
            }
        }
    }

    // Best-effort optional resolution of `power:PWR_FLAG` whenever a local or KiCad power library
    // is available, without failing offline runs or corrupt/missing global libraries.
    if !next_lib.symbols.contains_key(PWR_FLAG_SYMBOL_ID) {
        let mut cursor = ResolutionCursor::new(PWR_FLAG_SYMBOL_ID, false);
        while let Ok(Some(step)) = cursor.next_match(
            &local_libs,
            &options.kicad_lib_dirs,
            existing,
            &mut kicad_cache,
            options.skip_malformed,
            true,
        ) {
            if let SymbolLookup::Found { def, .. } = step {
                next_lib.insert(def);
                report.refreshed.push(PWR_FLAG_SYMBOL_ID.to_owned());
                report.refreshed.sort();
                break;
            }
        }
    }

    if options.skip_malformed {
        report.diagnostics = collect_refresh_diagnostics(&local_libs, &kicad_cache);
    }

    report.total_locked = next_lib.symbols.len();
    Ok((next_lib, report))
}

fn load_local_libs(
    local_sym_files: &[PathBuf],
    skip_malformed: bool,
) -> Result<Vec<LocalLibEntry>, CoreError> {
    let mut local_libs = Vec::with_capacity(local_sym_files.len());
    for path in local_sym_files {
        let content = fs::read_to_string(path)?;
        let stem = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned);
        let partial = if skip_malformed {
            SymbolLibrary::parse_partial(&content)?
        } else {
            PartialSymbolLibrary::from_strict(SymbolLibrary::parse(&content)?)
        };
        local_libs.push(LocalLibEntry {
            path: path.clone(),
            stem,
            partial,
        });
    }
    Ok(local_libs)
}

#[allow(clippy::too_many_arguments)]
fn build_malformed_target_error(
    cursor: &mut ResolutionCursor<'_>,
    local_libs: &[LocalLibEntry],
    kicad_lib_dirs: &[PathBuf],
    existing: &SymbolLibrary,
    kicad_cache: &mut HashMap<PathBuf, PartialSymbolLibrary>,
    skip_malformed: bool,
    source_file: &str,
    symbol_id: &str,
    message: &str,
) -> CoreError {
    let mut fallback_label: Option<String> = None;
    while let Ok(Some(step)) = cursor.next_match(
        local_libs,
        kicad_lib_dirs,
        existing,
        kicad_cache,
        skip_malformed,
        true,
    ) {
        if let SymbolLookup::Found { source_label, .. } = step {
            fallback_label = Some(source_label);
            break;
        }
    }
    let err_msg = match fallback_label {
        Some(fallback) => format!(
            "requested symbol '{symbol_id}' is malformed in '{source_file}': {message}; a valid fallback is available in {fallback}"
        ),
        None => {
            format!("requested symbol '{symbol_id}' is malformed in '{source_file}': {message}")
        }
    };
    CoreError::Validation(err_msg)
}

fn collect_refresh_diagnostics(
    local_libs: &[LocalLibEntry],
    kicad_cache: &HashMap<PathBuf, PartialSymbolLibrary>,
) -> Vec<SymbolRefreshDiagnostic> {
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let mut diagnostics = Vec::new();
    for entry in local_libs {
        if seen_paths.insert(entry.path.clone()) {
            let source_file = entry.path.display().to_string();
            for diag in &entry.partial.diagnostics {
                diagnostics.push(SymbolRefreshDiagnostic {
                    source_file: source_file.clone(),
                    symbol_id: diag.symbol_id.clone(),
                    kind: diag.kind,
                    message: diag.message.clone(),
                });
            }
        }
    }
    for (path, parsed) in kicad_cache {
        if seen_paths.insert(path.clone()) {
            let source_file = path.display().to_string();
            for diag in &parsed.diagnostics {
                diagnostics.push(SymbolRefreshDiagnostic {
                    source_file: source_file.clone(),
                    symbol_id: diag.symbol_id.clone(),
                    kind: diag.kind,
                    message: diag.message.clone(),
                });
            }
        }
    }
    diagnostics.sort();
    diagnostics
}

fn load_cached_kicad_lib<'a>(
    path: &Path,
    lib_name: &str,
    cache: &'a mut HashMap<PathBuf, PartialSymbolLibrary>,
    skip_malformed: bool,
) -> Result<&'a PartialSymbolLibrary, CoreError> {
    if !cache.contains_key(path) {
        let content = fs::read_to_string(path)?;
        let parsed = if skip_malformed {
            SymbolLibrary::parse_with_lib_prefix_partial(&content, lib_name)?
        } else {
            PartialSymbolLibrary::from_strict(SymbolLibrary::parse_with_lib_prefix(
                &content, lib_name,
            )?)
        };
        cache.insert(path.to_path_buf(), parsed);
    }
    // Safe because we just inserted if absent.
    Ok(&cache[path])
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn lookup_in_local_libs_prefers_matching_file_stem_over_earlier_library() {
        let lib_a = PartialSymbolLibrary::from_strict(
            SymbolLibrary::parse(
                r#"(kicad_symbol_lib (version 20241209) (generator "test")
                    (symbol "SharedPart"
                      (property "Value" "FROM_A" (at 0 0 0))
                      (symbol "SharedPart_1_1" (pin passive line (at 0 0 0) (length 2.54) (name "A") (number "1")))
                    ))"#,
            )
            .unwrap(),
        );
        let lib_b = PartialSymbolLibrary::from_strict(
            SymbolLibrary::parse(
                r#"(kicad_symbol_lib (version 20241209) (generator "test")
                    (symbol "SharedPart"
                      (property "Value" "FROM_B" (at 0 0 0))
                      (symbol "SharedPart_1_1" (pin passive line (at 0 0 0) (length 2.54) (name "B") (number "1")))
                    ))"#,
            )
            .unwrap(),
        );

        let local_libs = vec![
            LocalLibEntry {
                path: PathBuf::from("LibA.kicad_sym"),
                stem: Some("LibA".to_owned()),
                partial: lib_a,
            },
            LocalLibEntry {
                path: PathBuf::from("LibB.kicad_sym"),
                stem: Some("LibB".to_owned()),
                partial: lib_b,
            },
        ];
        let mut cache = HashMap::new();
        let existing = SymbolLibrary::new();
        let mut cursor = ResolutionCursor::new("LibB:SharedPart", false);
        let Some(SymbolLookup::Found { def, .. }) = cursor
            .next_match(&local_libs, &[], &existing, &mut cache, false, false)
            .unwrap()
        else {
            panic!("expected Found");
        };
        assert_eq!(def.symbol_id, "LibB:SharedPart");
        assert_eq!(def.property_value("Value"), Some("FROM_B"));
    }

    #[test]
    fn lookup_in_kicad_dirs_rejects_unsafe_library_names() {
        let mut cache = HashMap::new();
        let existing = SymbolLibrary::new();
        for bad in [
            "../evil:Part",
            "a/b:Part",
            "a\\b:Part",
            "/abs:Part",
            "..:Part",
            ".:Part",
            "a\0b:Part",
            " Device :Part",
        ] {
            let mut cursor = ResolutionCursor::new(bad, false);
            let err = cursor
                .next_match(&[], &[], &existing, &mut cache, false, false)
                .expect_err(&format!("expected {bad:?} to be rejected"));
            assert!(
                matches!(err, CoreError::Validation(_)),
                "expected Validation error for {bad:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn local_pass1_malformed_errors_with_pass2_fallback_guidance() {
        let dir = TempDir::new().unwrap();
        let lib_a_path = dir.path().join("LibA.kicad_sym");
        let lib_b_path = dir.path().join("LibB.kicad_sym");
        fs::write(
            &lib_a_path,
            r#"(kicad_symbol_lib (version 20241209) (symbol "SharedPart" (property "Value" "FROM_A" (at 0 0 0))))"#,
        )
        .unwrap();
        fs::write(
            &lib_b_path,
            r#"(kicad_symbol_lib (version 20241209) (symbol "SharedPart" (property "Value")))"#,
        )
        .unwrap();

        let err = refresh_lockfile(
            &SymbolLibrary::new(),
            &Circuit::new("demo"),
            &SymbolRefreshOptions {
                local_sym_files: vec![lib_a_path.clone(), lib_b_path],
                requested_symbols: vec!["LibB:SharedPart".into()],
                skip_malformed: true,
                ..SymbolRefreshOptions::default()
            },
        )
        .expect_err("Pass 1 malformed match must error");
        let msg = err.to_string();
        assert!(msg.contains("requested symbol 'LibB:SharedPart' is malformed"));
        assert!(
            msg.contains(&format!(
                "a valid fallback is available in {}",
                lib_a_path.display()
            )),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn kicad_dir1_malformed_errors_with_dir2_and_existing_fallback_guidance() {
        let dir = TempDir::new().unwrap();
        let dir1 = dir.path().join("dir1");
        let dir2 = dir.path().join("dir2");
        let dir_broken_syntax = dir.path().join("dir_broken");
        fs::create_dir_all(&dir1).unwrap();
        fs::create_dir_all(&dir2).unwrap();
        fs::create_dir_all(&dir_broken_syntax).unwrap();

        fs::write(
            dir1.join("Device.kicad_sym"),
            r#"(kicad_symbol_lib (version 20241209) (symbol "R" (property "Ref")))"#,
        )
        .unwrap();
        fs::write(
            dir_broken_syntax.join("Device.kicad_sym"),
            r#"(kicad_symbol_lib (symbol "R" (property "Ref" "R"))"#,
        )
        .unwrap();
        let dir2_device = dir2.join("Device.kicad_sym");
        fs::write(
            &dir2_device,
            r#"(kicad_symbol_lib (version 20241209) (symbol "R" (property "Reference" "R" (at 0 0 0))))"#,
        )
        .unwrap();

        // Fallback probe survives syntax-broken intermediate dir and finds dir2.
        let err = refresh_lockfile(
            &SymbolLibrary::new(),
            &Circuit::new("demo"),
            &SymbolRefreshOptions {
                kicad_lib_dirs: vec![dir1.clone(), dir_broken_syntax, dir2],
                requested_symbols: vec!["Device:R".into()],
                skip_malformed: true,
                ..SymbolRefreshOptions::default()
            },
        )
        .expect_err("malformed Device:R in dir1 must error");
        let msg = err.to_string();
        assert!(
            msg.contains(&format!(
                "a valid fallback is available in {}",
                dir2_device.display()
            )),
            "unexpected error: {msg}"
        );

        // Fallback guidance points to existing Circuit lockfile when no dir2 exists.
        let existing = SymbolLibrary::parse_with_lib_prefix(
            r#"(kicad_symbol_lib (version 20241209) (symbol "R" (property "Reference" "R" (at 0 0 0))))"#,
            "Device",
        )
        .unwrap();
        let err = refresh_lockfile(
            &existing,
            &Circuit::new("demo"),
            &SymbolRefreshOptions {
                kicad_lib_dirs: vec![dir1],
                requested_symbols: vec!["Device:R".into()],
                skip_malformed: true,
                ..SymbolRefreshOptions::default()
            },
        )
        .expect_err("malformed Device:R must error even when existing has valid copy");
        assert!(
            err.to_string()
                .contains("a valid fallback is available in the existing Circuit lockfile"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn best_effort_pwr_flag_malformed_is_non_fatal_and_reports_diagnostics() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("Device.kicad_sym"),
            r#"(kicad_symbol_lib (version 20241209) (symbol "R" (property "Reference" "R" (at 0 0 0))))"#,
        )
        .unwrap();
        let power_sym = dir.path().join("power.kicad_sym");
        fs::write(
            &power_sym,
            r#"(kicad_symbol_lib (version 20241209) (symbol "PWR_FLAG" (property "Reference")))"#,
        )
        .unwrap();

        let (lib, report) = refresh_lockfile(
            &SymbolLibrary::new(),
            &Circuit::new("demo"),
            &SymbolRefreshOptions {
                kicad_lib_dirs: vec![dir.path().to_path_buf()],
                requested_symbols: vec!["Device:R".into()],
                skip_malformed: true,
                ..SymbolRefreshOptions::default()
            },
        )
        .expect("unrequested malformed PWR_FLAG must not fail refresh");
        assert!(lib.get("Device:R").is_some());
        assert!(lib.get(PWR_FLAG_SYMBOL_ID).is_none());
        assert_eq!(report.diagnostics.len(), 1);
        assert_eq!(
            report.diagnostics[0].source_file,
            power_sym.display().to_string()
        );
        assert_eq!(report.diagnostics[0].symbol_id, PWR_FLAG_SYMBOL_ID);
        assert_eq!(
            report.diagnostics[0].kind,
            SymbolDiagnosticKind::SkippedMalformed
        );
    }

    #[test]
    fn cross_source_duplicate_file_paths_deduplicate_diagnostics() {
        let dir = TempDir::new().unwrap();
        let device_sym = dir.path().join("Device.kicad_sym");
        fs::write(
            &device_sym,
            r#"(kicad_symbol_lib (version 20241209)
                (symbol "R" (property "Reference" "R" (at 0 0 0)))
                (symbol "Bad" (property "Reference"))
            )"#,
        )
        .unwrap();

        let (_, report) = refresh_lockfile(
            &SymbolLibrary::new(),
            &Circuit::new("demo"),
            &SymbolRefreshOptions {
                local_sym_files: vec![device_sym.clone(), device_sym],
                kicad_lib_dirs: vec![dir.path().to_path_buf()],
                requested_symbols: vec!["Device:R".into()],
                skip_malformed: true,
                ..SymbolRefreshOptions::default()
            },
        )
        .unwrap();
        assert_eq!(report.diagnostics.len(), 1);
    }

    mod proptests {
        use proptest::prelude::*;

        use super::*;
        use crate::proptest_support::{adversarial_path_string, arb_utf8_string, proptest_config};

        fn assert_lookup_invariants(symbol_id: &str) {
            let mut cache = HashMap::new();
            let existing = SymbolLibrary::new();
            let mut cursor = ResolutionCursor::new(symbol_id, false);
            let res = cursor.next_match(&[], &[], &existing, &mut cache, false, false);
            if let Some((lib, _)) = symbol_id.split_once(':') {
                let clearly_unsafe = lib.is_empty()
                    || lib != lib.trim()
                    || lib == "."
                    || lib == ".."
                    || lib
                        .chars()
                        .any(|c| matches!(c, '/' | '\\' | ':') || c.is_control());
                if clearly_unsafe {
                    assert!(
                        matches!(res, Err(CoreError::Validation(_))),
                        "expected Validation error for unsafe symbol_id {symbol_id:?}, got {res:?}"
                    );
                }
            }
            if let Ok(found) = res {
                assert!(found.is_none());
            }
        }

        proptest! {
            #![proptest_config(proptest_config())]

            #[test]
            fn lookup_in_kicad_dirs_arbitrary_invariants(symbol_id in arb_utf8_string()) {
                assert_lookup_invariants(&symbol_id);
            }

            #[test]
            fn lookup_in_kicad_dirs_adversarial_invariants(symbol_id in adversarial_path_string()) {
                assert_lookup_invariants(&symbol_id);
            }

            #[test]
            fn lookup_in_kicad_dirs_qualified_pairs_invariants(
                lib in adversarial_path_string(),
                sym in adversarial_path_string(),
            ) {
                let symbol_id = format!("{lib}:{sym}");
                assert_lookup_invariants(&symbol_id);
            }
        }
    }
}
