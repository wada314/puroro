//! Re-exports for emit helpers (keeps existing `emit::ident` import paths).

pub use crate::case::to_pascal_case;
use crate::error::{Error, Result};
pub use crate::rust_ident::{is_simple_ident, try_escape_ident};
use ::proc_macro2::Ident;

/// Escape `candidate` as a Rust identifier for a protobuf entity, returning
/// [`Error::Codegen`] naming `kind` and `proto_name` if it cannot be emitted.
///
/// - `kind`: human-readable lowercase noun phrase describing the protobuf
///   entity, interpolated directly into `"cannot use {kind} `{proto_name}` as
///   a Rust identifier…"`. Examples: `"message name"`, `"enum name"`,
///   `"field name"`, `"oneof name"`, `"oneof variant name"`, `"service name"`,
///   `"method name"`.
/// - `proto_name`: original protobuf spelling reported in the error message.
/// - `candidate`: Rust identifier string to validate and escape (either
///   `proto_name` itself or a case-converted / suffixed name derived from it).
pub fn ident_for(kind: &str, proto_name: &str, candidate: &str) -> Result<Ident> {
    try_escape_ident(candidate).map_err(|reason| {
        if candidate == proto_name {
            Error::Codegen(format!(
                "cannot use {kind} `{proto_name}` as a Rust identifier: {reason}"
            ))
        } else {
            Error::Codegen(format!(
                "cannot use {kind} `{proto_name}` as a Rust identifier (derived `{candidate}`: {reason})"
            ))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pascal_case_reexport() {
        assert_eq!(to_pascal_case("email_address"), "EmailAddress");
    }
}
