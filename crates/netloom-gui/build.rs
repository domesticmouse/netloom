//! Build script that embeds the Git commit hash into `NETLOOM_VERSION`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    emit_git_rerun_hints(&manifest_dir);

    let pkg_version = env!("CARGO_PKG_VERSION");
    let full_version = match git_short_sha(&manifest_dir) {
        Some(sha) if git_is_dirty(&manifest_dir) => format!("{pkg_version} ({sha}-dirty)"),
        Some(sha) => format!("{pkg_version} ({sha})"),
        None => pkg_version.to_owned(),
    };

    println!("cargo:rustc-env=NETLOOM_VERSION={full_version}");
}

fn find_repo_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

fn resolve_git_dirs(repo_root: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot_git = repo_root.join(".git");
    if dot_git.is_dir() {
        return Some((dot_git.clone(), dot_git));
    }

    let contents = fs::read_to_string(&dot_git).ok()?;
    let raw_git_dir = contents.trim().strip_prefix("gitdir:")?.trim();
    let git_dir = if Path::new(raw_git_dir).is_absolute() {
        PathBuf::from(raw_git_dir)
    } else {
        repo_root.join(raw_git_dir)
    };

    let common_dir = fs::read_to_string(git_dir.join("commondir")).map_or_else(
        |_| git_dir.clone(),
        |raw| {
            let trimmed = raw.trim();
            if Path::new(trimmed).is_absolute() {
                PathBuf::from(trimmed)
            } else {
                git_dir.join(trimmed)
            }
        },
    );

    Some((git_dir, common_dir))
}

fn emit_git_rerun_hints(manifest_dir: &Path) {
    let Some(repo_root) = find_repo_root(manifest_dir) else {
        return;
    };

    println!(
        "cargo:rerun-if-changed={}",
        repo_root.join(".git").display()
    );

    let Some((git_dir, common_dir)) = resolve_git_dirs(&repo_root) else {
        return;
    };

    let head_path = git_dir.join("HEAD");
    if head_path.exists() {
        println!("cargo:rerun-if-changed={}", head_path.display());
    }

    if let Ok(head) = fs::read_to_string(&head_path)
        && let Some(ref_name) = head.trim().strip_prefix("ref:")
    {
        let ref_path = common_dir.join(ref_name.trim());
        if ref_path.exists() {
            println!("cargo:rerun-if-changed={}", ref_path.display());
        }
        let packed_refs = common_dir.join("packed-refs");
        if packed_refs.exists() {
            println!("cargo:rerun-if-changed={}", packed_refs.display());
        }
    }

    let index_path = git_dir.join("index");
    if index_path.exists() {
        println!("cargo:rerun-if-changed={}", index_path.display());
    }
}

fn git_short_sha(dir: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8(output.stdout).ok()?;
    let trimmed = sha.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn git_is_dirty(dir: &Path) -> bool {
    Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .current_dir(dir)
        .output()
        .is_ok_and(|output| output.status.success() && !output.stdout.is_empty())
}
