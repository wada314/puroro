//! Re-exports for emit helpers (keeps existing `emit::ident` import paths).

pub use crate::case::to_pascal_case;
use crate::error::{Error, Result};
pub use crate::rust_ident::{is_simple_ident, try_escape_ident};
use ::proc_macro2::Ident;

/// Escape `candidate` as a Rust identifier for a protobuf entity, returning
/// [`Error::Codegen`] naming `kind` and `proto_name` if it cannot be emitted.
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
