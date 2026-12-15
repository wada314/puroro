//! Escape protobuf names into Rust identifiers (raw idents for keywords).

use ::core::result::Result as CoreResult;
use ::proc_macro2::{Ident, Span};

/// Escape `name` as a Rust identifier, using a raw ident (`r#…`) for keywords.
///
/// Panics if `name` is not a valid ASCII identifier or is a keyword that Rust
/// forbids even as a raw identifier (`self`, `Self`, `super`, `crate`). Prefer
/// [`try_escape_ident`] at codegen boundaries so callers can surface a clean
/// error.
pub fn escape_ident(name: &str) -> Ident {
    if is_rust_keyword(name) {
        Ident::new_raw(name, Span::call_site())
    } else {
        Ident::new(name, Span::call_site())
    }
}

/// Fallible version of [`escape_ident`] that returns a human-readable reason
/// instead of panicking when `name` cannot be emitted as a Rust item or method
/// identifier.
///
/// Rejects non-ASCII / malformed names (per [`is_simple_ident`]), the lone
/// wildcard `_`, and the four Rust keywords that cannot be raw-escaped
/// (`self`, `Self`, `super`, `crate`).
pub fn try_escape_ident(name: &str) -> CoreResult<Ident, &'static str> {
    if !is_simple_ident(name) {
        return Err("not a valid ASCII Rust identifier");
    }
    if name == "_" {
        return Err("`_` is reserved in Rust");
    }
    if is_non_raw_rust_keyword(name) {
        return Err("cannot be a raw identifier in Rust");
    }
    Ok(escape_ident(name))
}

/// True if `name` is one of the four Rust keywords forbidden even after `r#`.
pub fn is_non_raw_rust_keyword(name: &str) -> bool {
    matches!(name, "self" | "Self" | "super" | "crate")
}

/// True if `name` is a simple ASCII identifier: starts with `A–Z` / `a–z` / `_`,
/// and the rest is only those plus `0–9`.
///
/// This is a character-class check only. Keywords such as `type` still pass;
/// [`escape_ident`] turns those into raw idents. Empty strings, leading digits,
/// hyphens, dots, and non-ASCII are rejected (`""`, `"2foo"`, `"foo-bar"`,
/// `"pkg.name"`, `"café"`).
pub fn is_simple_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(c) = chars.next() else {
        return false;
    };
    (c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_rust_keyword(name: &str) -> bool {
    matches!(
        name,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "abstract"
            | "become"
            | "box"
            | "do"
            | "final"
            | "macro"
            | "override"
            | "priv"
            | "typeof"
            | "unsized"
            | "virtual"
            | "yield"
            | "try"
            | "gen"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_use_raw_idents() {
        assert_eq!(escape_ident("type").to_string(), "r#type");
        assert_eq!(escape_ident("match").to_string(), "r#match");
        assert_eq!(escape_ident("struct").to_string(), "r#struct");
        // Proto field names that are not Rust keywords stay plain.
        assert_eq!(escape_ident("reserved").to_string(), "reserved");
        assert_eq!(escape_ident("repeated").to_string(), "repeated");
        assert_eq!(escape_ident("street").to_string(), "street");
    }

    #[test]
    fn try_escape_ident_handles_keywords_and_rejects_unusable_names() {
        assert_eq!(try_escape_ident("match").unwrap().to_string(), "r#match");
        assert_eq!(try_escape_ident("type").unwrap().to_string(), "r#type");
        assert_eq!(try_escape_ident("async").unwrap().to_string(), "r#async");
        assert_eq!(
            try_escape_ident("say_hello").unwrap().to_string(),
            "say_hello"
        );

        for bad in ["self", "Self", "super", "crate"] {
            let err = try_escape_ident(bad).expect_err(bad);
            assert!(err.contains("raw identifier"), "{bad}: {err}");
        }
        assert!(try_escape_ident("_").is_err());
        assert!(try_escape_ident("").is_err());
        assert!(try_escape_ident("2foo").is_err());
        assert!(try_escape_ident("bad-name").is_err());
    }
}
