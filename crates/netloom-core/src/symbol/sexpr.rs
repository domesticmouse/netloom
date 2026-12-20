//! Zero-dependency KiCad S-expression parser and deterministic formatter.

use std::fmt::Write as _;

use crate::error::CoreError;

/// Maximum allowed parenthesized nesting depth for S-expression parsing.
pub const MAX_SEXPR_DEPTH: usize = 256;

/// A single KiCad S-expression node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SExpr {
    /// Unquoted identifier or numeric token (e.g., `symbol`, `20241209`, `-5.08`).
    Atom(String),
    /// Double-quoted string literal (with escapes decoded).
    Quoted(String),
    /// Parenthesized list `(head arg1 arg2 ...)`.
    List(Vec<Self>),
}

impl SExpr {
    /// Returns the string value if this node is an `Atom` or `Quoted` string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Atom(s) | Self::Quoted(s) => Some(s.as_str()),
            Self::List(_) => None,
        }
    }

    /// Returns the slice of children if this node is a `List`.
    pub fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(items) => Some(items.as_slice()),
            Self::Atom(_) | Self::Quoted(_) => None,
        }
    }

    /// Returns the tag (first atom) of a `List` node.
    pub fn tag(&self) -> Option<&str> {
        self.as_list()?.first()?.as_str()
    }

    /// Parses a single top-level S-expression from `input`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Validation`] if `input` is empty, contains syntax errors or trailing
    /// tokens, or exceeds [`MAX_SEXPR_DEPTH`].
    pub fn parse(input: &str) -> Result<Self, CoreError> {
        let mut parser = Parser::new(input);
        parser.skip_ws_and_comments();
        let expr = parser.parse_expr()?;
        parser.skip_ws_and_comments();
        if !parser.is_eof() {
            return Err(CoreError::Validation(format!(
                "unexpected trailing input in S-expression at byte {}",
                parser.pos
            )));
        }
        Ok(expr)
    }

    /// Formats this S-expression deterministically in KiCad 10 tab-indented style with a trailing newline.
    pub fn to_kicad_string(&self) -> String {
        format!("{self}\n")
    }

    fn fmt_indented(&self, out: &mut std::fmt::Formatter<'_>, depth: usize) -> std::fmt::Result {
        match self {
            Self::Atom(s) => out.write_str(s),
            Self::Quoted(s) => {
                out.write_str("\"")?;
                for ch in s.chars() {
                    match ch {
                        '\\' => out.write_str("\\\\")?,
                        '"' => out.write_str("\\\"")?,
                        '\n' => out.write_str("\\n")?,
                        '\r' => out.write_str("\\r")?,
                        '\t' => out.write_str("\\t")?,
                        other => write!(out, "{other}")?,
                    }
                }
                out.write_str("\"")
            }
            Self::List(items) => {
                if items.is_empty() {
                    return out.write_str("()");
                }
                let has_nested_list = items.iter().skip(1).any(|child| {
                    matches!(child, Self::List(grand) if grand.iter().any(|g| matches!(g, Self::List(_))))
                });
                let multiline = has_nested_list
                    || matches!(
                        items.first().and_then(Self::as_str),
                        Some(
                            "kicad_symbol_lib"
                                | "kicad_sch"
                                | "lib_symbols"
                                | "sheet_instances"
                                | "instances"
                                | "wire"
                                | "label"
                                | "global_label"
                                | "no_connect"
                                | "symbol"
                                | "property"
                                | "pin"
                                | "polyline"
                                | "rectangle"
                                | "circle"
                                | "arc"
                                | "bezier"
                                | "text"
                                | "export"
                                | "design"
                                | "components"
                                | "comp"
                                | "fields"
                                | "libparts"
                                | "libpart"
                                | "pins"
                                | "nets"
                                | "net"
                        )
                    );

                if !multiline {
                    out.write_str("(")?;
                    for (idx, item) in items.iter().enumerate() {
                        if idx > 0 {
                            out.write_str(" ")?;
                        }
                        item.fmt_indented(out, depth)?;
                    }
                    return out.write_str(")");
                }

                out.write_str("(")?;
                // Print head and any immediate scalar arguments on the opening line.
                let mut idx = 0;
                while idx < items.len() {
                    if idx > 0 && matches!(items[idx], Self::List(_)) {
                        break;
                    }
                    if idx > 0 {
                        out.write_str(" ")?;
                    }
                    items[idx].fmt_indented(out, depth)?;
                    idx += 1;
                }

                for child in &items[idx..] {
                    out.write_str("\n")?;
                    for _ in 0..=depth {
                        out.write_str("\t")?;
                    }
                    child.fmt_indented(out, depth + 1)?;
                }

                if idx < items.len() {
                    out.write_str("\n")?;
                    for _ in 0..depth {
                        out.write_str("\t")?;
                    }
                }
                out.write_str(")")
            }
        }
    }
}

impl std::fmt::Display for SExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.fmt_indented(f, 0)
    }
}

/// Helper to format floating-point coordinates deterministically without trailing `.0` noise.
pub fn fmt_f64(v: f64) -> String {
    let normalized = if v == 0.0 { 0.0 } else { v };
    // Round to 6 decimal places to eliminate floating-point representation drift.
    let mut s = String::new();
    let _ = write!(s, "{normalized:.6}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_owned() } else { s }
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    const fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws_and_comments(&mut self) {
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else if b == b'#' || b == b';' {
                while let Some(c) = self.peek() {
                    self.pos += 1;
                    if c == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn parse_expr(&mut self) -> Result<SExpr, CoreError> {
        self.skip_ws_and_comments();
        match self.peek() {
            Some(b'(') => self.parse_list(),
            Some(b'"') => self.parse_quoted(),
            Some(b')') => Err(CoreError::Validation(format!(
                "unexpected ')' in S-expression at byte {}",
                self.pos
            ))),
            Some(_) => Ok(self.parse_atom()),
            None => Err(CoreError::Validation(
                "unexpected end of input in S-expression".into(),
            )),
        }
    }

    fn parse_list(&mut self) -> Result<SExpr, CoreError> {
        if self.depth >= MAX_SEXPR_DEPTH {
            return Err(CoreError::Validation(format!(
                "S-expression nesting depth exceeds limit of {MAX_SEXPR_DEPTH} at byte {}",
                self.pos
            )));
        }
        self.depth += 1;
        self.pos += 1; // consume '('
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek() {
                Some(b')') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(SExpr::List(items));
                }
                Some(_) => items.push(self.parse_expr()?),
                None => {
                    return Err(CoreError::Validation("unclosed '(' in S-expression".into()));
                }
            }
        }
    }

    fn parse_quoted(&mut self) -> Result<SExpr, CoreError> {
        self.pos += 1; // consume opening '"'
        let mut out = String::new();
        while !self.is_eof() {
            let rest = &self.src[self.pos..];
            let Some(ch) = rest.chars().next() else {
                break;
            };
            self.pos += ch.len_utf8();
            match ch {
                '"' => return Ok(SExpr::Quoted(out)),
                '\\' => {
                    let next_rest = &self.src[self.pos..];
                    let Some(escaped) = next_rest.chars().next() else {
                        return Err(CoreError::Validation(
                            "unterminated escape sequence in S-expression string".into(),
                        ));
                    };
                    self.pos += escaped.len_utf8();
                    match escaped {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '\\' => out.push('\\'),
                        '"' => out.push('"'),
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                }
                other => out.push(other),
            }
        }
        Err(CoreError::Validation(
            "unterminated quoted string in S-expression".into(),
        ))
    }

    fn parse_atom(&mut self) -> SExpr {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() || b == b'(' || b == b')' || b == b'"' {
                break;
            }
            self.pos += 1;
        }
        SExpr::Atom(self.src[start..self.pos].to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_kicad_string_formats_single_line_multiline_and_nested_indentation() {
        // Single-line list with multiple items
        let single = SExpr::parse("(at 1 2 0)").unwrap();
        assert_eq!(single.to_string(), "(at 1 2 0)");
        assert_eq!(single.to_kicad_string(), "(at 1 2 0)\n");

        // Multiline keyword with scalar args only (no trailing newline before ')')
        let empty_sym = SExpr::parse("(symbol \"Empty\")").unwrap();
        assert_eq!(empty_sym.to_kicad_string(), "(symbol \"Empty\")\n");

        // Multiline list with scalar args AND nested child lists (checks depth + 1 indentation)
        let nested = SExpr::parse("(symbol \"A\" (pin \"1\" (at 0 0)))").unwrap();
        assert_eq!(
            nested.to_kicad_string(),
            "(symbol \"A\"\n\t(pin \"1\"\n\t\t(at 0 0)\n\t)\n)\n"
        );

        // Non-keyword outer list that is multiline solely because of nested grandchildren
        let custom_nested = SExpr::parse("(outer (mid (leaf 1)))").unwrap();
        assert_eq!(
            custom_nested.to_kicad_string(),
            "(outer\n\t(mid (leaf 1))\n)\n"
        );

        // Multiline list whose first element is itself a list keeps head inline on opening line
        let list_head = SExpr::parse("((head 1) (tail (nested 2)))").unwrap();
        assert_eq!(
            list_head.to_kicad_string(),
            "((head 1)\n\t(tail (nested 2))\n)\n"
        );
    }

    #[test]
    fn fmt_f64_normalizes_zero_negative_zero_and_trailing_zeros() {
        assert_eq!(fmt_f64(0.0), "0");
        assert_eq!(fmt_f64(-0.0), "0");
        assert_eq!(fmt_f64(-1e-9), "0");
        assert_eq!(fmt_f64(2.54), "2.54");
        assert_eq!(fmt_f64(-3.0), "-3");
    }

    #[test]
    fn parse_skips_semicolon_and_hash_comments_and_unescapes_quoted_strings() {
        let parsed =
            SExpr::parse("; semi comment\n# hash comment\n(\"a\\nb\\t\\\\\\\"c\")").unwrap();
        assert_eq!(
            parsed,
            SExpr::List(vec![SExpr::Quoted("a\nb\t\\\"c".into())])
        );
    }

    #[test]
    fn parse_enforces_max_sexpr_depth_and_resets_depth_between_siblings() {
        crate::proptest_support::run_with_2mib_stack(|| {
            let at_limit = format!(
                "{}{}",
                "(".repeat(MAX_SEXPR_DEPTH),
                ")".repeat(MAX_SEXPR_DEPTH)
            );
            let parsed = SExpr::parse(&at_limit).expect("depth at MAX_SEXPR_DEPTH should succeed");
            let formatted = parsed.to_kicad_string();
            assert_ne!(formatted, "");

            let over_limit = format!(
                "{}{}",
                "(".repeat(MAX_SEXPR_DEPTH + 1),
                ")".repeat(MAX_SEXPR_DEPTH + 1)
            );
            let err =
                SExpr::parse(&over_limit).expect_err("depth above MAX_SEXPR_DEPTH should fail");
            assert!(
                matches!(err, CoreError::Validation(_)),
                "expected Validation error, got {err:?}"
            );

            let siblings = format!("({})", "() ".repeat(MAX_SEXPR_DEPTH + 1));
            assert!(
                SExpr::parse(&siblings).is_ok(),
                "shallow sibling lists must not accumulate depth"
            );
        });
    }

    #[test]
    fn parse_rejects_deep_balanced_and_unclosed_nesting_on_2mib_stack() {
        crate::proptest_support::run_with_2mib_stack(|| {
            for depth in [MAX_SEXPR_DEPTH + 1, 1_000, 10_000] {
                let balanced = format!("{}{}", "(".repeat(depth), ")".repeat(depth));
                let err = SExpr::parse(&balanced)
                    .expect_err("balanced nesting above MAX_SEXPR_DEPTH should fail");
                assert!(
                    matches!(err, CoreError::Validation(_)),
                    "expected Validation error at depth {depth}, got {err:?}"
                );

                let unclosed = "(".repeat(depth);
                let err = SExpr::parse(&unclosed)
                    .expect_err("unclosed nesting above MAX_SEXPR_DEPTH should fail");
                assert!(
                    matches!(err, CoreError::Validation(_)),
                    "expected Validation error for unclosed depth {depth}, got {err:?}"
                );
            }
        });
    }

    mod proptests {
        use proptest::prelude::*;

        use super::*;
        use crate::proptest_support::{adversarial_sexpr_string, arb_utf8_string, proptest_config};

        proptest! {
            #![proptest_config(proptest_config())]

            #[test]
            fn sexpr_parse_arbitrary_utf8_never_panics(input in arb_utf8_string()) {
                if let Ok(expr) = SExpr::parse(&input) {
                    let _ = expr.to_kicad_string();
                }
            }

            #[test]
            fn sexpr_parse_adversarial_tokens_never_panics(input in adversarial_sexpr_string()) {
                if let Ok(expr) = SExpr::parse(&input) {
                    let _ = expr.to_kicad_string();
                }
            }
        }
    }
}
