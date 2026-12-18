//! Pure-Rust local `AF_UNIX` IPC path resolution and board-path canonicalization helpers.
//!
//! Enforces the macOS `sun_path[104]` byte limit without `unsafe` code or network I/O.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::CoreError;
use crate::persistence::BoardPaths;

/// Maximum byte length of `sockaddr_un.sun_path` on Darwin/macOS (103 usable bytes + NUL).
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 104;

/// Environment variable overriding the default `AF_UNIX` IPC socket path (primarily for tests
/// and multi-session isolation).
pub const IPC_SOCKET_ENV: &str = "NETLOOM_IPC_SOCKET";

/// Resolves the canonical per-user `AF_UNIX` IPC socket path:
/// 1. `$NETLOOM_IPC_SOCKET` if set and non-empty.
/// 2. `$XDG_RUNTIME_DIR/netloom/ipc.sock` if set and `< 104` bytes.
/// 3. On macOS: `~/Library/Application Support/netloom/ipc.sock` if `< 104` bytes.
///    On other Unix: `~/.cache/netloom/ipc.sock` if `< 104` bytes.
/// 4. Short fallback: `/tmp/netloom-<uid_or_user>/ipc.sock`.
pub fn resolve_ipc_socket_path() -> PathBuf {
    if let Ok(explicit) = env::var(IPC_SOCKET_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    if let Ok(xdg) = env::var("XDG_RUNTIME_DIR")
        && !xdg.trim().is_empty()
    {
        let candidate = PathBuf::from(xdg).join("netloom").join("ipc.sock");
        if fits_unix_sun_path(&candidate) {
            return candidate;
        }
    }

    if let Ok(home) = env::var("HOME")
        && !home.trim().is_empty()
    {
        let candidate = default_home_socket_path(Path::new(&home));
        if fits_unix_sun_path(&candidate) {
            return candidate;
        }
    }

    short_tmp_socket_path()
}

/// Returns the sibling single-instance advisory lockfile path for `sock_path`
/// (e.g., `.../ipc.sock` -> `.../ipc.lock`).
pub fn ipc_lock_path(sock_path: &Path) -> PathBuf {
    let mut lock = sock_path.to_path_buf();
    if lock.extension().is_some() {
        lock.set_extension("lock");
    } else {
        let mut os = lock.into_os_string();
        os.push(".lock");
        lock = PathBuf::from(os);
    }
    lock
}

/// Returns `true` if `path` fits within macOS's 104-byte `sockaddr_un.sun_path` buffer
/// (strictly `< 104` bytes so the trailing NUL terminator fits).
pub fn fits_unix_sun_path(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().len() < MAX_UNIX_SOCKET_PATH_BYTES
}

/// Validates that `sock_path` fits within [`MAX_UNIX_SOCKET_PATH_BYTES`] (including NUL).
pub fn validate_socket_path_len(sock_path: &Path) -> Result<(), CoreError> {
    let len = sock_path.as_os_str().as_encoded_bytes().len();
    if len >= MAX_UNIX_SOCKET_PATH_BYTES {
        return Err(CoreError::Validation(format!(
            "IPC socket path '{}' is {len} bytes, exceeding macOS sun_path limit of {} bytes",
            sock_path.display(),
            MAX_UNIX_SOCKET_PATH_BYTES - 1
        )));
    }
    Ok(())
}

/// Resolves `path` (a board stem or any sibling file) to a canonicalized `<board>.circuit.yaml`
/// path suitable for matching CLI targets against the board currently open in `netloom-gui`.
///
/// Handles macOS symlinks (e.g., `/tmp` -> `/private/tmp`, `/var` -> `/private/var`) even when
/// `<board>.circuit.yaml` has not yet been created on disk by canonicalizing the nearest existing
/// ancestor directory.
pub fn canonicalize_board_circuit_path(path: &Path) -> PathBuf {
    let circuit_path = BoardPaths::from_path(path).circuit_yaml;
    let abs = if circuit_path.is_absolute() {
        circuit_path
    } else if let Ok(cwd) = env::current_dir() {
        cwd.join(circuit_path)
    } else {
        circuit_path
    };

    if let Ok(canon) = fs::canonicalize(&abs) {
        return canon;
    }

    if let (Some(parent), Some(file_name)) = (abs.parent(), abs.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return canon_parent.join(file_name);
    }

    abs
}

#[cfg(target_os = "macos")]
fn default_home_socket_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join("netloom")
        .join("ipc.sock")
}

#[cfg(not(target_os = "macos"))]
fn default_home_socket_path(home: &Path) -> PathBuf {
    home.join(".cache").join("netloom").join("ipc.sock")
}

fn short_tmp_socket_path() -> PathBuf {
    let suffix = current_user_tag();
    PathBuf::from(format!("/tmp/netloom-{suffix}/ipc.sock"))
}

fn current_user_tag() -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let Ok(home) = env::var("HOME")
            && let Ok(meta) = fs::metadata(&home)
        {
            return meta.uid().to_string();
        }
    }

    if let Ok(user) = env::var("USER") {
        let sanitized: String = user
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(16)
            .collect();
        if !sanitized.is_empty() {
            return sanitized;
        }
    }

    "user".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_lock_path_replaces_sock_extension() {
        let sock = Path::new("/tmp/netloom-501/ipc.sock");
        assert_eq!(
            ipc_lock_path(sock),
            PathBuf::from("/tmp/netloom-501/ipc.lock")
        );

        let no_ext = Path::new("/tmp/netloom-501/socket");
        assert_eq!(
            ipc_lock_path(no_ext),
            PathBuf::from("/tmp/netloom-501/socket.lock")
        );
    }

    #[test]
    fn validate_socket_path_enforces_macos_limit() {
        let short = Path::new("/tmp/netloom-501/ipc.sock");
        assert!(fits_unix_sun_path(short));
        assert!(validate_socket_path_len(short).is_ok());

        let too_long = PathBuf::from(format!("/tmp/{}/ipc.sock", "a".repeat(100)));
        assert!(!fits_unix_sun_path(&too_long));
        assert!(validate_socket_path_len(&too_long).is_err());
    }
}
