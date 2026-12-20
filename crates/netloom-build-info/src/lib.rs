//! Compile-time build identity shared across `netloom` (`netloom-cli`) and `netloom-gui`.
//!
//! Kept as a zero-dependency leaf workspace crate so `git commit` and branch switches
//! never invalidate `netloom-core`'s build cache.

/// Human-readable version string formatted at compile time (`"<version> (<short_sha>)"`
/// inside a git checkout or with `NETLOOM_GIT_SHA`, falling back to `"<version>"`).
pub const DISPLAY_VERSION: &str = env!("NETLOOM_DISPLAY_VERSION");

#[cfg(test)]
fn format_display_version(pkg_version: &str, git_sha: Option<&str>) -> String {
    match git_sha.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sha) => format!("{pkg_version} ({sha})"),
        None => pkg_version.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{DISPLAY_VERSION, format_display_version};

    #[test]
    fn display_version_starts_with_package_version() {
        assert!(
            DISPLAY_VERSION.starts_with(env!("CARGO_PKG_VERSION")),
            "DISPLAY_VERSION '{DISPLAY_VERSION}' must start with CARGO_PKG_VERSION"
        );
    }

    #[test]
    fn format_display_version_appends_short_sha_when_present() {
        assert_eq!(
            format_display_version("0.1.0", Some("a1b2c3d")),
            "0.1.0 (a1b2c3d)"
        );
        assert_eq!(
            format_display_version("0.1.0", Some("  a1b2c3d \n")),
            "0.1.0 (a1b2c3d)"
        );
    }

    #[test]
    fn format_display_version_omits_parentheses_when_sha_missing_or_blank() {
        assert_eq!(format_display_version("0.1.0", None), "0.1.0");
        assert_eq!(format_display_version("0.1.0", Some("")), "0.1.0");
        assert_eq!(format_display_version("0.1.0", Some("   ")), "0.1.0");
    }
}
