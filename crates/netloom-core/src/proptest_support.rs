//! Shared `proptest` configuration, 2 MiB thread-stack runner, and bounded
//! adversarial string combinators for `netloom-core` unit tests.

use std::panic;
use std::thread;

use proptest::prelude::*;

/// Fixed 2 MiB thread stack used by deterministic deep-nesting stack-overflow tests.
pub(crate) const STRESS_STACK_BYTES: usize = 2 * 1024 * 1024;

/// Default `proptest` case count when `PROPTEST_CASES` is unset.
const DEFAULT_CASES: u32 = 128;

/// Maximum character length for shared adversarial string generators.
const MAX_STRING_CHARS: usize = 256;

/// Returns a `ProptestConfig` with `failure_persistence: None` (so `cargo-mutants`
/// never writes `proptest-regressions/` files) and `cases = 128` unless overridden
/// by `PROPTEST_CASES`.
pub(crate) fn proptest_config() -> ProptestConfig {
    let mut cfg = ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    if std::env::var_os("PROPTEST_CASES").is_none() {
        cfg.cases = DEFAULT_CASES;
    }
    cfg
}

/// Runs `f` on a fresh thread with a fixed 2 MiB stack and propagates any panic.
pub(crate) fn run_with_2mib_stack<F>(f: F)
where
    F: FnOnce() + Send + 'static,
{
    let handle = thread::Builder::new()
        .stack_size(STRESS_STACK_BYTES)
        .spawn(f)
        .expect("spawn 2 MiB stack stress thread");
    if let Err(payload) = handle.join() {
        panic::resume_unwind(payload);
    }
}

/// Generates arbitrary valid UTF-8 strings (`0..=256` chars) without `string_regex`.
pub(crate) fn arb_utf8_string() -> impl Strategy<Value = String> {
    prop::collection::vec(any::<char>(), 0..=MAX_STRING_CHARS)
        .prop_map(|chars| chars.into_iter().collect())
}

/// Generates adversarial path and identifier strings (`<= 256` chars) mixing ASCII
/// segments, path separators, colons, dot segments, NUL/control bytes, ASCII and
/// Unicode whitespace, and multibyte UTF-8.
pub(crate) fn adversarial_path_string() -> impl Strategy<Value = String> {
    let token = prop_oneof![
        4 => prop::sample::select(vec![
            "a", "R1", "Device", "board", "main.circuit.yaml", ".layout.yaml",
            ".symbols.kicad_sym", ".circuit.yaml.lock", " ", "\t", "\n", "\r",
            "\u{00A0}", "\u{2003}", "/", "\\", ":", ".", "..", "...", "_", "-",
            "\0", "\x01", "\x1f", "\x7f", "C:", "../", "..\\", "é", "Ω", "电路",
        ])
        .prop_map(str::to_owned),
        1 => any::<char>().prop_map(|c| c.to_string()),
    ];

    prop::collection::vec(token, 0..=24).prop_map(|parts| {
        let mut s = String::new();
        for part in parts {
            if s.chars().count() + part.chars().count() > MAX_STRING_CHARS {
                break;
            }
            s.push_str(&part);
        }
        s
    })
}

/// Generates adversarial S-expression strings (`<= 256` chars) mixing parentheses,
/// quotes, backslash escapes, `#`/`;` comments, whitespace, NULs, numbers, and UTF-8.
pub(crate) fn adversarial_sexpr_string() -> impl Strategy<Value = String> {
    let token = prop_oneof![
        5 => prop::sample::select(vec![
            "(", ")", "\"", "\\", "\\\"", "\\\\", "\\n", "\\t", "\\r",
            "#", ";", "\n", "\r", "\t", " ", "\0", "symbol", "kicad_symbol_lib",
            "property", "pin", "text", "extends", "0", "-1.5", "NaN", "inf",
            "-inf", "1e309", "foo_0_0", "___", "Ω", "é",
        ])
        .prop_map(str::to_owned),
        1 => any::<char>().prop_map(|c| c.to_string()),
    ];

    prop::collection::vec(token, 0..=48).prop_map(|parts| {
        let mut s = String::new();
        for part in parts {
            if s.chars().count() + part.chars().count() > MAX_STRING_CHARS {
                break;
            }
            s.push_str(&part);
        }
        s
    })
}
