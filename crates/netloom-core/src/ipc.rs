//! Pure-Rust local `AF_UNIX` IPC path resolution and Circuit-path canonicalization helpers.
//!
//! Enforces the macOS `sun_path[104]` byte limit without `unsafe` code or network I/O.

use std::env;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::error::CoreError;
use crate::path_safety::validate_circuit_path_lexical;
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
///
/// # Errors
///
/// Returns [`CoreError::Validation`] if `sock_path` contains an interior NUL byte or its encoded
/// byte length is `>= MAX_UNIX_SOCKET_PATH_BYTES`.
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
/// `<circuit>.circuit.yaml` and intermediate parent directories have not yet been created on disk
/// by walking `abs.ancestors()` on `io::ErrorKind::NotFound` until an existing ancestor
/// canonicalizes. Collapses `.` in the non-existent suffix and rejects `..` in the non-existent
/// suffix (as well as empty, NUL-containing, or lexically invalid Circuit paths) with
/// [`CoreError::Validation`]. Propagates `env::current_dir()` and non-`NotFound` filesystem errors
/// as [`CoreError::Io`].
///
/// # Errors
///
/// Returns [`CoreError::Validation`] if `path` is lexically invalid or contains `..` in its
/// non-existent suffix, or [`CoreError::Io`] if resolving the working directory or canonicalizing
/// an existing ancestor fails.
pub fn canonicalize_circuit_path(path: &Path) -> Result<PathBuf, CoreError> {
    validate_circuit_path_lexical(path)?;

    let circuit_path = CircuitPaths::from_path(path).circuit_yaml;
    let abs = if circuit_path.is_absolute() {
        circuit_path
    } else {
        env::current_dir()?.join(circuit_path)
    };

    for ancestor in abs.ancestors() {
        match fs::canonicalize(ancestor) {
            Ok(mut canon_prefix) => {
                let suffix = abs.strip_prefix(ancestor).map_err(|_| {
                    CoreError::Validation(format!(
                        "failed to compute suffix for circuit path '{}'",
                        abs.display()
                    ))
                })?;
                for comp in suffix.components() {
                    match comp {
                        Component::CurDir => {}
                        Component::Normal(seg) => canon_prefix.push(seg),
                        Component::ParentDir => {
                            return Err(CoreError::Validation(format!(
                                "invalid circuit path '{}': '..' is not allowed inside a non-existent directory suffix",
                                path.display()
                            )));
                        }
                        Component::RootDir | Component::Prefix(_) => {
                            return Err(CoreError::Validation(format!(
                                "invalid circuit path '{}': unexpected root/prefix in non-existent suffix",
                                path.display()
                            )));
                        }
                    }
                }
                return Ok(canon_prefix);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(CoreError::Io(err)),
        }
    }

    Err(CoreError::Validation(format!(
        "invalid circuit path '{}': no existing ancestor directory could be canonicalized",
        path.display()
    )))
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
        let canon_pending = canonicalize_circuit_path(&pending_stem).expect("canon pending");
        assert!(canon_pending.is_absolute());
        assert_eq!(
            canon_pending.file_name().and_then(|n| n.to_str()),
            Some("my_circuit.circuit.yaml")
        );

        fs::write(&canon_pending, "name: my_circuit\n").expect("write circuit file");
        let canon_existing = canonicalize_circuit_path(&dir.path().join("my_circuit.layout.yaml"))
            .expect("canon existing");
        assert_eq!(canon_existing, canon_pending);
    }

    #[test]
    fn canonicalize_circuit_path_walks_nested_nonexistent_ancestors_and_collapses_curdir() {
        let dir = TempDir::new().expect("temp dir");
        let canon_dir = fs::canonicalize(dir.path()).expect("canon dir");

        let nested = dir
            .path()
            .join("new_sub")
            .join(".")
            .join("deeper")
            .join("my_circuit");
        let canon = canonicalize_circuit_path(&nested).expect("canon nested");
        assert_eq!(
            canon,
            canon_dir
                .join("new_sub")
                .join("deeper")
                .join("my_circuit.circuit.yaml")
        );

        // Existing prefix with `..` resolves via OS fs::canonicalize.
        let existing_sub = dir.path().join("existing_sub");
        fs::create_dir(&existing_sub).expect("create existing_sub");
        let via_parent = existing_sub.join("..").join("my_circuit");
        let canon_via_parent = canonicalize_circuit_path(&via_parent).expect("canon via ..");
        assert_eq!(canon_via_parent, canon_dir.join("my_circuit.circuit.yaml"));

        #[cfg(target_os = "macos")]
        {
            let tmp_nested = PathBuf::from("/tmp/netloom_nonexistent_issue63_sub/board");
            let canon_tmp = canonicalize_circuit_path(&tmp_nested).expect("macos /tmp canon");
            assert_eq!(
                canon_tmp,
                PathBuf::from("/private/tmp/netloom_nonexistent_issue63_sub/board.circuit.yaml")
            );
        }
    }

    #[test]
    fn canonicalize_circuit_path_rejects_invalid_paths_and_parent_in_nonexistent_suffix() {
        let dir = TempDir::new().expect("temp dir");

        // `..` inside a non-existent suffix is rejected.
        let bad_parent = dir.path().join("missing_sub").join("..").join("my_circuit");
        assert!(matches!(
            canonicalize_circuit_path(&bad_parent),
            Err(CoreError::Validation(_))
        ));

        // Trailing `..`, `.`, `/`, empty, and interior NUL are rejected before suffixing.
        for bad in [
            PathBuf::from(""),
            dir.path().join("missing_sub").join(".."),
            dir.path().join("."),
            PathBuf::from(format!("{}/", dir.path().display())),
            PathBuf::from(format!("{}/bad\0dir/my_circuit", dir.path().display())),
        ] {
            assert!(
                matches!(
                    canonicalize_circuit_path(&bad),
                    Err(CoreError::Validation(_))
                ),
                "expected Validation error for {}",
                bad.display()
            );
        }

        // Non-NotFound OS error (regular file used as parent directory -> NotADirectory) surfaces as Io.
        let file_as_dir = dir.path().join("not_a_dir");
        fs::write(&file_as_dir, "hello").expect("write regular file");
        let under_file = file_as_dir.join("sub").join("my_circuit");
        assert!(matches!(
            canonicalize_circuit_path(&under_file),
            Err(CoreError::Io(_))
        ));
    }
}
