//! Pure-Rust local `AF_UNIX` IPC path resolution and Circuit-path canonicalization helpers.
//!
//! Enforces the macOS `sun_path[104]` byte limit without `unsafe` code or network I/O.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::CoreError;
use crate::persistence::CircuitPaths;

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
    let explicit = env::var(IPC_SOCKET_ENV).ok();
    let xdg = env::var("XDG_RUNTIME_DIR").ok();
    let home = env::var("HOME").ok();
    let user = env::var("USER").ok();
    resolve_ipc_socket_path_from(
        explicit.as_deref(),
        xdg.as_deref(),
        home.as_deref(),
        user.as_deref(),
        cfg!(target_os = "macos"),
    )
}

fn resolve_ipc_socket_path_from(
    explicit: Option<&str>,
    xdg: Option<&str>,
    home: Option<&str>,
    user: Option<&str>,
    is_macos: bool,
) -> PathBuf {
    if let Some(raw) = explicit {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    if let Some(dir) = xdg {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed).join("netloom").join("ipc.sock");
            if fits_unix_sun_path(&candidate) {
                return candidate;
            }
        }
    }

    if let Some(dir) = home {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            let candidate = default_home_socket_path(Path::new(trimmed), is_macos);
            if fits_unix_sun_path(&candidate) {
                return candidate;
            }
        }
    }

    short_tmp_socket_path(home, user)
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

/// Validates that `sock_path` contains no interior NUL bytes and fits within
/// [`MAX_UNIX_SOCKET_PATH_BYTES`] (including trailing NUL).
pub fn validate_socket_path_len(sock_path: &Path) -> Result<(), CoreError> {
    let bytes = sock_path.as_os_str().as_encoded_bytes();
    if bytes.contains(&0) {
        return Err(CoreError::Validation(format!(
            "IPC socket path '{}' contains an interior NUL byte",
            sock_path.display()
        )));
    }
    let len = bytes.len();
    if len >= MAX_UNIX_SOCKET_PATH_BYTES {
        return Err(CoreError::Validation(format!(
            "IPC socket path '{}' is {len} bytes, exceeding macOS sun_path limit of {} bytes",
            sock_path.display(),
            MAX_UNIX_SOCKET_PATH_BYTES - 1
        )));
    }
    Ok(())
}

/// Resolves `path` (a Circuit stem or any sibling file) to a canonicalized `<circuit>.circuit.yaml`
/// path suitable for matching CLI targets against the Circuit currently open in `netloom-gui`.
///
/// Handles macOS symlinks (e.g., `/tmp` -> `/private/tmp`, `/var` -> `/private/var`) even when
/// `<circuit>.circuit.yaml` has not yet been created on disk by canonicalizing the nearest existing
/// ancestor directory.
pub fn canonicalize_circuit_path(path: &Path) -> PathBuf {
    let circuit_path = CircuitPaths::from_path(path).circuit_yaml;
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

fn default_home_socket_path(home: &Path, is_macos: bool) -> PathBuf {
    if is_macos {
        home.join("Library")
            .join("Application Support")
            .join("netloom")
            .join("ipc.sock")
    } else {
        home.join(".cache").join("netloom").join("ipc.sock")
    }
}

fn short_tmp_socket_path(home: Option<&str>, user: Option<&str>) -> PathBuf {
    let suffix = sanitize_user_tag(home, user);
    PathBuf::from(format!("/tmp/netloom-{suffix}/ipc.sock"))
}

fn sanitize_user_tag(home: Option<&str>, user: Option<&str>) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let Some(dir) = home
            && let Ok(meta) = fs::metadata(dir)
        {
            return meta.uid().to_string();
        }
    }

    if let Some(raw) = user {
        let sanitized: String = raw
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
    use tempfile::TempDir;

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
    fn validate_socket_path_enforces_exact_macos_boundary() {
        let exact_ok = PathBuf::from(format!("/{}", "a".repeat(MAX_UNIX_SOCKET_PATH_BYTES - 2)));
        assert_eq!(exact_ok.as_os_str().as_encoded_bytes().len(), 103);
        assert!(fits_unix_sun_path(&exact_ok));
        assert!(validate_socket_path_len(&exact_ok).is_ok());

        let exact_too_long =
            PathBuf::from(format!("/{}", "a".repeat(MAX_UNIX_SOCKET_PATH_BYTES - 1)));
        assert_eq!(exact_too_long.as_os_str().as_encoded_bytes().len(), 104);
        assert!(!fits_unix_sun_path(&exact_too_long));
        assert!(validate_socket_path_len(&exact_too_long).is_err());

        let with_nul = PathBuf::from("/tmp/netloom\0ipc.sock");
        let err = validate_socket_path_len(&with_nul)
            .expect_err("socket path with interior NUL must be rejected");
        assert!(matches!(err, CoreError::Validation(_)));
    }

    #[test]
    fn resolve_ipc_socket_path_precedence_and_fallbacks() {
        // Explicit override wins when non-empty.
        assert_eq!(
            resolve_ipc_socket_path_from(
                Some(" /tmp/explicit.sock "),
                Some("/run/user/1"),
                Some("/Users/alice"),
                Some("alice"),
                true
            ),
            PathBuf::from("/tmp/explicit.sock")
        );

        // Blank explicit falls through to XDG_RUNTIME_DIR.
        assert_eq!(
            resolve_ipc_socket_path_from(
                Some("   "),
                Some("/run/user/1"),
                Some("/Users/alice"),
                Some("alice"),
                true
            ),
            PathBuf::from("/run/user/1/netloom/ipc.sock")
        );

        // Blank XDG falls through to macOS Library/Application Support or Linux .cache.
        assert_eq!(
            resolve_ipc_socket_path_from(
                None,
                Some("  "),
                Some("/Users/alice"),
                Some("alice"),
                true
            ),
            PathBuf::from("/Users/alice/Library/Application Support/netloom/ipc.sock")
        );
        assert_eq!(
            resolve_ipc_socket_path_from(None, None, Some("/home/alice"), Some("alice"), false),
            PathBuf::from("/home/alice/.cache/netloom/ipc.sock")
        );

        // Blank or overlong HOME falls back to /tmp/netloom-<tag>/ipc.sock.
        let long_home = format!("/home/{}", "x".repeat(100));
        assert_eq!(
            resolve_ipc_socket_path_from(None, None, Some(&long_home), Some("a_b-1@!"), false),
            PathBuf::from("/tmp/netloom-a_b-1/ipc.sock")
        );
        assert_eq!(
            resolve_ipc_socket_path_from(None, None, Some("  "), Some("@@@"), false),
            PathBuf::from("/tmp/netloom-user/ipc.sock")
        );
        assert_eq!(
            resolve_ipc_socket_path_from(None, None, None, None, true),
            PathBuf::from("/tmp/netloom-user/ipc.sock")
        );

        // Public entry point returns a non-empty path ending in `ipc.sock` (or explicit env).
        let live = resolve_ipc_socket_path();
        assert!(!live.as_os_str().is_empty());
    }

    #[test]
    fn canonicalize_circuit_path_normalizes_existing_and_pending_files() {
        let dir = TempDir::new().expect("temp dir");
        let pending_stem = dir.path().join("my_circuit");
        let canon_pending = canonicalize_circuit_path(&pending_stem);
        assert!(canon_pending.is_absolute());
        assert_eq!(
            canon_pending.file_name().and_then(|n| n.to_str()),
            Some("my_circuit.circuit.yaml")
        );

        fs::write(&canon_pending, "name: my_circuit\n").expect("write circuit file");
        let canon_existing = canonicalize_circuit_path(&dir.path().join("my_circuit.layout.yaml"));
        assert_eq!(canon_existing, canon_pending);
    }
}
