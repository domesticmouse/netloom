//! Multi-source Symbol Definition resolver and deterministic `<board>.symbols.kicad_sym`
//! lockfile refresher (KiCad 10 library directories, project-local `.kicad_sym` files,
//! and inline pin-only custom Symbol Definitions).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::model::Circuit;
use crate::symbol::custom::{CustomSymbolSpec, materialize_custom_symbol};
use crate::symbol::{SymbolDefinition, SymbolLibrary};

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
    let mut local_libs: Vec<(Option<String>, SymbolLibrary)> =
        Vec::with_capacity(options.local_sym_files.len());
    for path in &options.local_sym_files {
        let content = fs::read_to_string(path)?;
        let stem = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned);
        let parsed = SymbolLibrary::parse(&content)?;
        local_libs.push((stem, parsed));
    }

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
    let mut kicad_cache: HashMap<PathBuf, SymbolLibrary> = HashMap::new();

    let mut next_lib = SymbolLibrary::new();
    let mut report = SymbolRefreshReport::default();

    for sym_id in target_ids {
        if let Some(custom_def) = custom_map.get(&sym_id) {
            next_lib.insert(custom_def.clone());
            report.materialized_custom.push(sym_id);
            continue;
        }

        if let Some(local_def) = lookup_in_local_libs(&sym_id, &local_libs) {
            next_lib.insert(local_def);
            report.refreshed.push(sym_id);
            continue;
        }

        if let Some(kicad_def) =
            lookup_in_kicad_dirs(&sym_id, &options.kicad_lib_dirs, &mut kicad_cache)?
        {
            next_lib.insert(kicad_def);
            report.refreshed.push(sym_id);
            continue;
        }

        if let Some(existing_def) = existing.get(&sym_id) {
            next_lib.insert(existing_def.clone());
            report.preserved.push(sym_id);
            continue;
        }

        return Err(CoreError::NotFound {
            kind: "symbol",
            target: sym_id,
        });
    }

    // Best-effort optional resolution of `power:PWR_FLAG` whenever a local or KiCad power library
    // is available, without failing offline runs or corrupt/missing global libraries.
    if !next_lib.symbols.contains_key(PWR_FLAG_SYMBOL_ID) {
        let pwr_flag_def = lookup_in_local_libs(PWR_FLAG_SYMBOL_ID, &local_libs).or_else(|| {
            lookup_in_kicad_dirs(
                PWR_FLAG_SYMBOL_ID,
                &options.kicad_lib_dirs,
                &mut kicad_cache,
            )
            .ok()
            .flatten()
        });
        if let Some(def) = pwr_flag_def {
            next_lib.insert(def);
            report.refreshed.push(PWR_FLAG_SYMBOL_ID.to_owned());
            report.refreshed.sort();
        }
    }

    report.total_locked = next_lib.symbols.len();
    Ok((next_lib, report))
}

fn lookup_in_local_libs(
    symbol_id: &str,
    local_libs: &[(Option<String>, SymbolLibrary)],
) -> Option<SymbolDefinition> {
    let (req_lib, req_name) = match symbol_id.split_once(':') {
        Some((lib, name)) => (Some(lib), name),
        None => (None, symbol_id),
    };

    // First pass: exact symbol_id match or matching file stem + bare symbol name.
    for (stem, lib) in local_libs {
        if let Some(def) = lib.get(symbol_id) {
            return Some(def.clone());
        }
        if let (Some(want_lib), Some(file_stem)) = (req_lib, stem.as_deref())
            && want_lib == file_stem
            && let Some(def) = lib.get(req_name)
        {
            let mut qualified = def.clone();
            symbol_id.clone_into(&mut qualified.symbol_id);
            return Some(qualified);
        }
    }

    // Second pass: bare symbol name match inside any supplied local .kicad_sym file.
    for (_, lib) in local_libs {
        if let Some(def) = lib.get(req_name) {
            let mut qualified = def.clone();
            symbol_id.clone_into(&mut qualified.symbol_id);
            return Some(qualified);
        }
    }

    None
}

fn lookup_in_kicad_dirs(
    symbol_id: &str,
    kicad_lib_dirs: &[PathBuf],
    cache: &mut HashMap<PathBuf, SymbolLibrary>,
) -> Result<Option<SymbolDefinition>, CoreError> {
    let Some((lib_name, sym_name)) = symbol_id.split_once(':') else {
        return Ok(None);
    };
    crate::path_safety::validate_path_segment(lib_name, "symbol library name")?;

    let filename = format!("{lib_name}.kicad_sym");
    for dir in kicad_lib_dirs {
        let candidate = dir.join(&filename);
        if !candidate.is_file() {
            continue;
        }
        let parsed = load_cached_kicad_lib(&candidate, lib_name, cache)?;
        if let Some(def) = parsed.get(symbol_id) {
            return Ok(Some(def.clone()));
        }
        if let Some(def) = parsed.get(sym_name) {
            let mut qualified = def.clone();
            symbol_id.clone_into(&mut qualified.symbol_id);
            return Ok(Some(qualified));
        }
    }

    Ok(None)
}

fn load_cached_kicad_lib<'a>(
    path: &Path,
    lib_name: &str,
    cache: &'a mut HashMap<PathBuf, SymbolLibrary>,
) -> Result<&'a SymbolLibrary, CoreError> {
    if !cache.contains_key(path) {
        let content = fs::read_to_string(path)?;
        let parsed = SymbolLibrary::parse_with_lib_prefix(&content, lib_name)?;
        cache.insert(path.to_path_buf(), parsed);
    }
    // Safe because we just inserted if absent.
    Ok(&cache[path])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_in_local_libs_prefers_matching_file_stem_over_earlier_library() {
        let lib_a = SymbolLibrary::parse(
            r#"(kicad_symbol_lib (version 20241209) (generator "test")
                (symbol "SharedPart"
                  (property "Value" "FROM_A" (at 0 0 0))
                  (symbol "SharedPart_1_1" (pin passive line (at 0 0 0) (length 2.54) (name "A") (number "1")))
                ))"#,
        )
        .unwrap();
        let lib_b = SymbolLibrary::parse(
            r#"(kicad_symbol_lib (version 20241209) (generator "test")
                (symbol "SharedPart"
                  (property "Value" "FROM_B" (at 0 0 0))
                  (symbol "SharedPart_1_1" (pin passive line (at 0 0 0) (length 2.54) (name "B") (number "1")))
                ))"#,
        )
        .unwrap();

        let local_libs = vec![
            (Some("LibA".to_owned()), lib_a),
            (Some("LibB".to_owned()), lib_b),
        ];
        let found = lookup_in_local_libs("LibB:SharedPart", &local_libs).unwrap();
        assert_eq!(found.symbol_id, "LibB:SharedPart");
        assert_eq!(found.property_value("Value"), Some("FROM_B"));
    }

    #[test]
    fn lookup_in_kicad_dirs_rejects_unsafe_library_names() {
        let mut cache = HashMap::new();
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
            let err = lookup_in_kicad_dirs(bad, &[], &mut cache)
                .expect_err(&format!("expected {bad:?} to be rejected"));
            assert!(
                matches!(err, CoreError::Validation(_)),
                "expected Validation error for {bad:?}, got {err:?}"
            );
        }
    }
}
