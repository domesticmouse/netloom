//! Project-local Antigravity (AGY) plugin installer (`netloom agents install`).
//!
//! Embeds the 4 Antigravity-native files from `plugins/netloom/` at compile time
//! and installs or updates them atomically under `<project>/.agents/plugins/netloom/`.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use tempfile::NamedTempFile;

use crate::cli::{OutputFormat, ResolvedPreset};

/// Project-relative directory where Antigravity discovers the workspace Netloom plugin.
pub const PLUGIN_REL_DIR: &str = ".agents/plugins/netloom";

/// Static embedded asset entry from `plugins/netloom/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedAsset {
    /// Forward-slash path relative to `.agents/plugins/netloom/`.
    pub rel_path: &'static str,
    /// Raw file bytes embedded at compile time.
    pub bytes: &'static [u8],
}

/// All 4 Antigravity-native plugin files embedded from `plugins/netloom/`.
pub const EMBEDDED_ASSETS: &[EmbeddedAsset] = &[
    EmbeddedAsset {
        rel_path: "plugin.json",
        bytes: include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../plugins/netloom/plugin.json"
        )),
    },
    EmbeddedAsset {
        rel_path: "mcp_config.json",
        bytes: include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../plugins/netloom/mcp_config.json"
        )),
    },
    EmbeddedAsset {
        rel_path: "assets/logo.svg",
        bytes: include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../plugins/netloom/assets/logo.svg"
        )),
    },
    EmbeddedAsset {
        rel_path: "skills/netloom/SKILL.md",
        bytes: include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../plugins/netloom/skills/netloom/SKILL.md"
        )),
    },
];

/// Managed subdirectories under `.agents/plugins/netloom/` checked during pre-flight.
const MANAGED_SUBDIRS: &[&str] = &["assets", "skills", "skills/netloom"];

/// Per-file outcome produced by `netloom agents install`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    /// Target file did not exist and was created.
    Created,
    /// Target file existed with different bytes (or was a symlink) and was replaced.
    Updated,
    /// Target file already matched embedded bytes; no write was performed.
    Unchanged,
}

impl FileStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
        }
    }
}

/// Installed file status entry in [`AgentsInstallResult`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledFile {
    /// Forward-slash bundle-relative path (e.g., `"skills/netloom/SKILL.md"`).
    pub path: String,
    /// Installation outcome for this file.
    pub status: FileStatus,
}

/// Structured result returned by [`install_agy_plugin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentsInstallResult {
    /// Plugin identifier (`"netloom"`).
    pub plugin_name: &'static str,
    /// Crate/plugin version (`CARGO_PKG_VERSION`).
    pub plugin_version: &'static str,
    /// Resolved absolute path to `<project>/.agents/plugins/netloom`.
    pub install_dir: String,
    /// Per-file outcomes in deterministic order.
    pub files: Vec<InstalledFile>,
    /// Non-fatal warnings (e.g., `netloom` not found on `PATH`).
    pub warnings: Vec<String>,
}

/// Installs or updates the project-local Antigravity plugin bundle in `project_dir`.
pub fn install_agy_plugin(project_dir: &Path) -> Result<AgentsInstallResult> {
    let dir_meta = fs::metadata(project_dir).with_context(|| {
        format!(
            "target project directory '{}' does not exist or is not accessible",
            project_dir.display()
        )
    })?;
    if !dir_meta.is_dir() {
        bail!("target path '{}' is not a directory", project_dir.display());
    }

    let resolved_project_dir = fs::canonicalize(project_dir)
        .or_else(|_| std::env::current_dir().map(|cwd| cwd.join(project_dir)))
        .with_context(|| {
            format!(
                "failed to resolve target project directory '{}'",
                project_dir.display()
            )
        })?;
    let install_dir = resolved_project_dir.join(PLUGIN_REL_DIR);

    preflight_validate(&install_dir)?;

    let mut files = Vec::with_capacity(EMBEDDED_ASSETS.len());
    for asset in EMBEDDED_ASSETS {
        let dest = install_dir.join(asset.rel_path);
        let status = sync_embedded_asset(&dest, asset.bytes)?;
        files.push(InstalledFile {
            path: asset.rel_path.to_owned(),
            status,
        });
    }

    let mut warnings = Vec::new();
    if !is_netloom_on_path(std::env::var_os("PATH").as_deref()) {
        warnings.push(
            "`netloom` executable was not found on PATH; Antigravity requires `netloom` on PATH to launch `mcp_config.json` (`netloom mcp`)."
                .to_owned(),
        );
    }

    Ok(AgentsInstallResult {
        plugin_name: "netloom",
        plugin_version: env!("CARGO_PKG_VERSION"),
        install_dir: install_dir.display().to_string(),
        files,
        warnings,
    })
}

/// Pre-flight checks managed directories and all 4 destination paths before writing.
fn preflight_validate(install_dir: &Path) -> Result<()> {
    validate_managed_dir(install_dir)?;
    for rel_subdir in MANAGED_SUBDIRS {
        validate_managed_dir(&install_dir.join(rel_subdir))?;
    }

    for asset in EMBEDDED_ASSETS {
        let dest = install_dir.join(asset.rel_path);
        match fs::symlink_metadata(&dest) {
            Ok(meta) => {
                let ft = meta.file_type();
                if ft.is_dir() {
                    bail!(
                        "cannot overwrite directory at plugin file path '{}'",
                        dest.display()
                    );
                }
                if !ft.is_file() && !ft.is_symlink() {
                    bail!(
                        "unsupported special file type at plugin file path '{}'",
                        dest.display()
                    );
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to inspect plugin destination '{}'", dest.display())
                });
            }
        }
    }

    Ok(())
}

/// Ensures an existing managed directory path is neither a symlink nor a non-directory.
fn validate_managed_dir(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() {
                bail!(
                    "refusing to write through symlinked plugin directory '{}'",
                    dir.display()
                );
            }
            if !ft.is_dir() {
                bail!(
                    "expected directory at plugin path '{}', found non-directory entry",
                    dir.display()
                );
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err)
            .with_context(|| format!("failed to inspect plugin directory '{}'", dir.display())),
    }
}

/// Writes or skips a single embedded asset atomically.
fn sync_embedded_asset(dest: &Path, bytes: &[u8]) -> Result<FileStatus> {
    match fs::symlink_metadata(dest) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            write_file_atomic(dest, bytes)?;
            Ok(FileStatus::Created)
        }
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_file() {
                let existing = fs::read(dest)
                    .with_context(|| format!("failed to read existing '{}'", dest.display()))?;
                if existing == bytes {
                    return Ok(FileStatus::Unchanged);
                }
                write_file_atomic(dest, bytes)?;
                Ok(FileStatus::Updated)
            } else if ft.is_symlink() {
                // NamedTempFile::persist replaces the symlink entry itself without following it.
                write_file_atomic(dest, bytes)?;
                Ok(FileStatus::Updated)
            } else if ft.is_dir() {
                bail!(
                    "cannot overwrite directory at plugin file path '{}'",
                    dest.display()
                );
            } else {
                bail!(
                    "unsupported special file type at plugin file path '{}'",
                    dest.display()
                );
            }
        }
        Err(err) => Err(err)
            .with_context(|| format!("failed to inspect plugin destination '{}'", dest.display())),
    }
}

/// Atomically writes `bytes` to `dest` with mode `0o644` on Unix.
fn write_file_atomic(dest: &Path, bytes: &[u8]) -> Result<()> {
    let parent = dest.parent().ok_or_else(|| {
        anyhow::anyhow!("destination '{}' has no parent directory", dest.display())
    })?;
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory '{}'", parent.display()))?;

    let mut tmp = NamedTempFile::new_in(parent)
        .with_context(|| format!("failed to create temporary file in '{}'", parent.display()))?;
    tmp.write_all(bytes)
        .with_context(|| format!("failed to write temporary file for '{}'", dest.display()))?;
    tmp.flush()
        .with_context(|| format!("failed to flush temporary file for '{}'", dest.display()))?;
    tmp.as_file()
        .sync_all()
        .with_context(|| format!("failed to sync temporary file for '{}'", dest.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))
            .with_context(|| {
                format!(
                    "failed to set permissions on temporary file for '{}'",
                    dest.display()
                )
            })?;
    }

    tmp.persist(dest)
        .map_err(|e| e.error)
        .with_context(|| format!("failed to persist plugin file '{}'", dest.display()))?;
    Ok(())
}

/// Checks whether an executable `netloom` regular file exists in `path_env`.
pub fn is_netloom_on_path(path_env: Option<&OsStr>) -> bool {
    let Some(path_env) = path_env else {
        return false;
    };
    let bin_name = if cfg!(windows) {
        "netloom.exe"
    } else {
        "netloom"
    };

    std::env::split_paths(path_env).any(|dir| {
        if dir.as_os_str().is_empty() {
            return false;
        }
        let candidate = dir.join(bin_name);
        fs::metadata(&candidate).is_ok_and(|meta| meta.is_file() && is_executable(&meta))
    })
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    true
}

/// Formats an [`AgentsInstallResult`] for `text`, `json`, or `jsonl` output.
pub fn format_install_result(
    result: &AgentsInstallResult,
    preset: ResolvedPreset,
    format: OutputFormat,
) -> Result<String> {
    match format {
        OutputFormat::Json => match preset {
            ResolvedPreset::Human => Ok(serde_json::to_string_pretty(result)?),
            ResolvedPreset::Agent => Ok(serde_json::to_string(result)?),
        },
        OutputFormat::Jsonl => Ok(serde_json::to_string(result)?),
        OutputFormat::Text => Ok(format_text(result)),
    }
}

fn format_text(result: &AgentsInstallResult) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Installed Antigravity plugin {} v{} -> {}",
        result.plugin_name, result.plugin_version, result.install_dir
    );
    for file in &result.files {
        let _ = writeln!(out, "  {:9} {}", file.status.as_str(), file.path);
    }
    for warning in &result.warnings {
        let _ = writeln!(out, "warning: {warning}");
    }
    let _ = write!(
        out,
        "Reload or reopen this workspace in Antigravity if it is already open."
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_result() -> AgentsInstallResult {
        AgentsInstallResult {
            plugin_name: "netloom",
            plugin_version: env!("CARGO_PKG_VERSION"),
            install_dir: "/tmp/demo/.agents/plugins/netloom".to_owned(),
            files: vec![
                InstalledFile {
                    path: "plugin.json".to_owned(),
                    status: FileStatus::Created,
                },
                InstalledFile {
                    path: "mcp_config.json".to_owned(),
                    status: FileStatus::Unchanged,
                },
            ],
            warnings: vec!["netloom not found on PATH".to_owned()],
        }
    }

    #[test]
    fn is_netloom_on_path_handles_missing_and_directory_and_executable() {
        assert!(!is_netloom_on_path(None));
        assert!(!is_netloom_on_path(Some(OsStr::new(""))));

        let dir = TempDir::new().expect("tempdir");
        let bin_name = if cfg!(windows) {
            "netloom.exe"
        } else {
            "netloom"
        };

        // Directory named `netloom` must not count as an executable.
        let fake_dir = dir.path().join(bin_name);
        fs::create_dir(&fake_dir).expect("create fake dir");
        assert!(!is_netloom_on_path(Some(dir.path().as_os_str())));
        fs::remove_dir(&fake_dir).expect("remove fake dir");

        // Regular file with execute bit on Unix (or any regular file on Windows).
        let bin_path = dir.path().join(bin_name);
        fs::write(&bin_path, b"#!/bin/sh\n").expect("write bin");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // Non-executable file must be ignored.
            fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o644)).expect("chmod 644");
            assert!(!is_netloom_on_path(Some(dir.path().as_os_str())));

            // Executable file must be recognized.
            fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).expect("chmod 755");
            assert!(is_netloom_on_path(Some(dir.path().as_os_str())));
        }
        #[cfg(not(unix))]
        {
            assert!(is_netloom_on_path(Some(dir.path().as_os_str())));
        }
    }

    #[test]
    fn format_install_result_covers_text_json_and_jsonl() {
        let res = sample_result();

        let text_human = format_install_result(&res, ResolvedPreset::Human, OutputFormat::Text)
            .expect("format text human");
        let text_agent = format_install_result(&res, ResolvedPreset::Agent, OutputFormat::Text)
            .expect("format text agent");
        assert_eq!(text_human, text_agent);
        assert!(text_human.contains("/tmp/demo/.agents/plugins/netloom"));
        assert!(text_human.contains("created"));
        assert!(text_human.contains("plugin.json"));
        assert!(text_human.contains("warning: netloom not found on PATH"));
        assert!(text_human.contains("Reload or reopen"));

        let json_human = format_install_result(&res, ResolvedPreset::Human, OutputFormat::Json)
            .expect("format json human");
        assert!(json_human.contains('\n'));
        let parsed: serde_json::Value = serde_json::from_str(&json_human).expect("valid json");
        assert_eq!(parsed["plugin_name"], "netloom");
        assert_eq!(parsed["files"][0]["status"], "created");

        let json_agent = format_install_result(&res, ResolvedPreset::Agent, OutputFormat::Json)
            .expect("format json agent");
        assert!(!json_agent.contains('\n'));

        let jsonl = format_install_result(&res, ResolvedPreset::Human, OutputFormat::Jsonl)
            .expect("format jsonl");
        assert_eq!(jsonl, json_agent);
    }

    #[test]
    fn install_rejects_directory_conflict_before_writing_other_files() {
        let dir = TempDir::new().expect("tempdir");
        let conflict = dir
            .path()
            .join(PLUGIN_REL_DIR)
            .join("skills/netloom/SKILL.md");
        fs::create_dir_all(&conflict).expect("create conflicting dir");

        let err = install_agy_plugin(dir.path()).unwrap_err();
        assert!(
            err.to_string().contains("cannot overwrite directory"),
            "unexpected error: {err:#}"
        );
        // Pre-flight must have rejected before writing plugin.json.
        assert!(
            !dir.path().join(PLUGIN_REL_DIR).join("plugin.json").exists(),
            "plugin.json should not be created when pre-flight fails"
        );
    }

    #[cfg(unix)]
    #[test]
    fn install_rejects_symlinked_managed_plugin_root() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().expect("tempdir");
        let external = TempDir::new().expect("external dir");
        let plugins_parent = dir.path().join(".agents/plugins");
        fs::create_dir_all(&plugins_parent).expect("create .agents/plugins");
        symlink(external.path(), plugins_parent.join("netloom")).expect("create root symlink");

        let err = install_agy_plugin(dir.path()).unwrap_err();
        assert!(
            err.to_string().contains("symlinked plugin directory"),
            "unexpected error: {err:#}"
        );
        assert!(
            !external.path().join("plugin.json").exists(),
            "must not write through symlinked plugin root"
        );
    }
}
