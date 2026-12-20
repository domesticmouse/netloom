//! Build script for `netloom-build-info`.
//!
//! Resolves the short git commit SHA (with worktree-safe `cargo:rerun-if-changed` directives)
//! and formats `NETLOOM_DISPLAY_VERSION` at compile time (`"<version> (<short_sha>)"` or
//! `"<version>"` outside git). Never scans working-tree dirtiness.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=NETLOOM_GIT_SHA");

    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let git_sha = resolve_git_sha();

    let display_version = match git_sha.as_deref() {
        Some(sha) => format!("{pkg_version} ({sha})"),
        None => pkg_version,
    };
    println!("cargo:rustc-env=NETLOOM_DISPLAY_VERSION={display_version}");
}

fn resolve_git_sha() -> Option<String> {
    if let Ok(override_sha) = env::var("NETLOOM_GIT_SHA") {
        let trimmed = override_sha.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }

    let sha = run_git(&["rev-parse", "--short", "HEAD"])?;
    emit_git_rerun_directives();
    Some(sha)
}

fn emit_git_rerun_directives() {
    if let Some(head_path) = git_path("HEAD") {
        emit_if_exists(&head_path);
        if let Ok(head_contents) = fs::read_to_string(&head_path)
            && let Some(ref_name) = head_contents.trim().strip_prefix("ref:")
        {
            let ref_name = ref_name.trim();
            if !ref_name.is_empty()
                && let Some(ref_path) = git_path(ref_name)
            {
                if ref_path.exists() {
                    emit_if_exists(&ref_path);
                } else if let Some(ancestor) = ref_path.ancestors().skip(1).find(|p| p.exists()) {
                    emit_if_exists(ancestor);
                }
            }
        }
    }

    if let Some(packed_refs) = git_path("packed-refs") {
        emit_if_exists(&packed_refs);
    }
}

fn git_path(rel: &str) -> Option<PathBuf> {
    let raw = run_git(&["rev-parse", "--git-path", rel])?;
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Some(path)
    } else {
        env::current_dir().ok().map(|cwd| cwd.join(path))
    }
}

fn run_git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn emit_if_exists(path: &Path) {
    if path.exists() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}
