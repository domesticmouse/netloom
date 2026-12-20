use std::path::{Component, Path};

use crate::error::CoreError;
use crate::persistence::CIRCUIT_SUFFIXES;

fn is_disallowed_path_char(c: char) -> bool {
    matches!(c, '/' | '\\' | ':') || c.is_control()
}

/// Validates that `value` is a single safe lexical path segment across Unix
/// and Windows path-separator and drive-prefix conventions.
pub(crate) fn validate_path_segment<'a>(value: &'a str, label: &str) -> Result<&'a str, CoreError> {
    if value != value.trim() {
        return Err(CoreError::Validation(format!(
            "invalid {label} {value:?}: must not have leading or trailing whitespace"
        )));
    }
    if value.chars().any(is_disallowed_path_char) {
        return Err(CoreError::Validation(format!(
            "invalid {label} {value:?}: must not contain path separators, ':', or control characters"
        )));
    }
    let mut components = Path::new(value).components();
    if !matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    ) {
        return Err(CoreError::Validation(format!(
            "invalid {label} {value:?}: must be a single path segment"
        )));
    }
    Ok(value)
}

/// Validates a raw Circuit path lexically before sibling suffixes are appended.
///
/// Rejects empty paths, interior NUL bytes anywhere in the path, trailing directory
/// separators, trailing `.` or `..` components, non-UTF-8 filenames, and invalid
/// Circuit stems (via [`validate_path_segment`]).
pub(crate) fn validate_circuit_path_lexical(path: &Path) -> Result<(), CoreError> {
    let raw_bytes = path.as_os_str().as_encoded_bytes();
    if raw_bytes.is_empty() {
        return Err(CoreError::Validation(
            "invalid circuit path: path must not be empty".to_owned(),
        ));
    }
    if raw_bytes.contains(&0) {
        return Err(CoreError::Validation(format!(
            "invalid circuit path '{}': must not contain interior NUL bytes",
            path.display()
        )));
    }
    if raw_bytes.ends_with(b"/") || raw_bytes.ends_with(b"\\") {
        return Err(CoreError::Validation(format!(
            "invalid circuit path '{}': must not end with a directory separator",
            path.display()
        )));
    }
    let last_seg = raw_bytes
        .rsplit(|&b| b == b'/' || b == b'\\')
        .next()
        .unwrap_or(raw_bytes);
    if last_seg == b"." || last_seg == b".." {
        return Err(CoreError::Validation(format!(
            "invalid circuit path '{}': must not end with '.' or '..'",
            path.display()
        )));
    }
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return Err(CoreError::Validation(format!(
            "invalid circuit path '{}': missing valid UTF-8 filename",
            path.display()
        )));
    };
    let stem = CIRCUIT_SUFFIXES
        .iter()
        .find_map(|suffix| file_name.strip_suffix(suffix))
        .unwrap_or(file_name);
    validate_path_segment(stem, "circuit stem")?;
    Ok(())
}

/// Normalizes a fallback circuit title into a single valid lexical filename
/// segment suitable for export artifacts.
pub(crate) fn sanitize_fallback_stem(circuit_name: &str) -> String {
    let mut out = String::with_capacity(circuit_name.len());
    let mut prev_underscore = false;
    for ch in circuit_name.chars() {
        if is_disallowed_path_char(ch) || ch == '_' {
            if !prev_underscore {
                out.push('_');
                prev_underscore = true;
            }
        } else {
            out.push(ch);
            prev_underscore = false;
        }
    }
    let cleaned = out.trim_matches(|c: char| c == '_' || c.is_whitespace());
    if cleaned.chars().all(|c| c == '.' || c == '_') {
        "circuit".to_owned()
    } else {
        cleaned.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_path_segment_accepts_single_safe_segments() {
        assert_eq!(
            validate_path_segment("Resistor", "symbol library name").unwrap(),
            "Resistor"
        );
        assert_eq!(
            validate_path_segment("My Board", "board_stem").unwrap(),
            "My Board"
        );
    }

    #[test]
    fn validate_path_segment_rejects_unsafe_segments() {
        for bad in [
            "", "   ", " foo ", ".", "..", "../evil", "a/b", "a/", "a\\b", "/abs", "C:evil",
            "a\0b", "a\nb", "\n", "\t",
        ] {
            let err = validate_path_segment(bad, "board_stem")
                .expect_err(&format!("expected {bad:?} to be rejected"));
            assert!(
                matches!(err, CoreError::Validation(_)),
                "expected Validation error for {bad:?}, got {err:?}"
            );
            let msg = err.to_string();
            assert!(
                msg.contains("board_stem"),
                "error message should include label for {bad:?}: {msg}"
            );
        }
    }

    #[test]
    fn sanitize_fallback_stem_normalizes_titles_into_valid_segments() {
        let cases = [
            ("Audio In/Out", "Audio In_Out"),
            ("Audio In///Out", "Audio In_Out"),
            ("Audio In\\Out", "Audio In_Out"),
            ("Audio In:Out", "Audio In_Out"),
            ("Audio__In", "Audio_In"),
            (" / foo / ", "foo"),
            ("../..", "circuit"),
            ("/../", "circuit"),
            ("///", "circuit"),
            (".", "circuit"),
            ("  /  ", "circuit"),
            ("", "circuit"),
        ];

        for (input, expected) in cases {
            let actual = sanitize_fallback_stem(input);
            assert_eq!(actual, expected, "unexpected stem for {input:?}");
            assert!(
                validate_path_segment(&actual, "board_stem").is_ok(),
                "sanitized stem {actual:?} for {input:?} must pass validate_path_segment"
            );
        }
    }

    mod proptests {
        use std::path::{Component, Path};

        use proptest::prelude::*;

        use super::*;
        use crate::proptest_support::{adversarial_path_string, arb_utf8_string, proptest_config};

        fn assert_safe_segment(input: &str, result: &Result<&str, CoreError>) {
            if let Ok(v) = *result {
                assert_eq!(v, input);
                assert_ne!(v, "");
                assert_eq!(v, v.trim());
                assert!(
                    !v.chars()
                        .any(|c| matches!(c, '/' | '\\' | ':') || c.is_control())
                );
                let mut components = Path::new(v).components();
                assert!(matches!(
                    (components.next(), components.next()),
                    (Some(Component::Normal(_)), None)
                ));
            }
        }

        fn assert_valid_circuit_path(input: &str, result: &Result<(), CoreError>) {
            if result.is_ok() {
                let path = Path::new(input);
                let raw = path.as_os_str().as_encoded_bytes();
                assert_ne!(raw, b"");
                assert!(!raw.contains(&0));
                assert!(!raw.ends_with(b"/") && !raw.ends_with(b"\\"));
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .expect("accepted path must have valid UTF-8 filename");
                let stem = CIRCUIT_SUFFIXES
                    .iter()
                    .find_map(|suffix| file_name.strip_suffix(suffix))
                    .unwrap_or(file_name);
                assert!(validate_path_segment(stem, "circuit stem").is_ok());
            }
        }

        proptest! {
            #![proptest_config(proptest_config())]

            #[test]
            fn validate_path_segment_arbitrary_postconditions(input in arb_utf8_string()) {
                assert_safe_segment(&input, &validate_path_segment(&input, "segment"));
            }

            #[test]
            fn validate_path_segment_adversarial_postconditions(input in adversarial_path_string()) {
                assert_safe_segment(&input, &validate_path_segment(&input, "segment"));
            }

            #[test]
            fn sanitize_fallback_stem_always_valid_arbitrary(input in arb_utf8_string()) {
                let stem = sanitize_fallback_stem(&input);
                prop_assert!(validate_path_segment(&stem, "board_stem").is_ok());
            }

            #[test]
            fn sanitize_fallback_stem_always_valid_adversarial(input in adversarial_path_string()) {
                let stem = sanitize_fallback_stem(&input);
                prop_assert!(validate_path_segment(&stem, "board_stem").is_ok());
            }

            #[test]
            fn validate_circuit_path_lexical_arbitrary_postconditions(input in arb_utf8_string()) {
                assert_valid_circuit_path(&input, &validate_circuit_path_lexical(Path::new(&input)));
            }

            #[test]
            fn validate_circuit_path_lexical_adversarial_postconditions(input in adversarial_path_string()) {
                assert_valid_circuit_path(&input, &validate_circuit_path_lexical(Path::new(&input)));
            }
        }
    }
}
