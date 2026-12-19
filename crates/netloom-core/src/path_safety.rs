use std::path::{Component, Path};

use crate::error::CoreError;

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
}
