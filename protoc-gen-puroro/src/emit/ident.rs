//! Re-exports and typed identifier builders for `emit`.

pub use crate::case::to_pascal_case;
use crate::error::{Error, Result};
pub use crate::rust_ident::{is_simple_ident, try_escape_ident};
use ::proc_macro2::Ident;

/// Protobuf entity kind reported in [`Error::Codegen`] when a name cannot be
/// emitted as a Rust identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentKind {
    Message,
    Enum,
    Field,
    Oneof,
    OneofVariant,
    Service,
    Method,
}

impl IdentKind {
    const fn label(self) -> &'static str {
        match self {
            Self::Message => "message name",
            Self::Enum => "enum name",
            Self::Field => "field name",
            Self::Oneof => "oneof name",
            Self::OneofVariant => "oneof variant name",
            Self::Service => "service name",
            Self::Method => "method name",
        }
    }

    /// Bind `proto_name` with this entity kind so callers can convert either
    /// `proto_name` itself ([`ProtoName::to_ident`]) or a derived name
    /// ([`ProtoName::derive_ident`]) into a Rust [`Ident`].
    pub const fn of(self, proto_name: &str) -> ProtoName<'_> {
        ProtoName {
            kind: self,
            proto_name,
        }
    }
}

/// A protobuf entity's original name paired with its [`IdentKind`] for clear
/// error reporting when converting to Rust [`Ident`]s.
#[derive(Debug, Clone, Copy)]
pub struct ProtoName<'a> {
    kind: IdentKind,
    proto_name: &'a str,
}

impl ProtoName<'_> {
    /// Validate and escape the original protobuf name itself as a Rust [`Ident`].
    pub fn to_ident(self) -> Result<Ident> {
        self.derive_ident(self.proto_name)
    }

    /// Validate and escape `derived` (a case-converted or suffixed name derived
    /// from the original protobuf name) as a Rust [`Ident`].
    pub fn derive_ident(self, derived: &str) -> Result<Ident> {
        let kind = self.kind.label();
        let proto_name = self.proto_name;
        try_escape_ident(derived).map_err(|reason| {
            if derived == proto_name {
                Error::Codegen(format!(
                    "cannot use {kind} `{proto_name}` as a Rust identifier: {reason}"
                ))
            } else {
                Error::Codegen(format!(
                    "cannot use {kind} `{proto_name}` as a Rust identifier (derived `{derived}`: {reason})"
                ))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pascal_case_reexport() {
        assert_eq!(to_pascal_case("email_address"), "EmailAddress");
    }

    #[test]
    fn proto_name_formats_direct_and_derived_errors() {
        assert_eq!(
            IdentKind::Method
                .of("Match")
                .derive_ident("match")
                .unwrap()
                .to_string(),
            "r#match"
        );
        let direct = IdentKind::Message.of("self").to_ident().unwrap_err();
        assert_eq!(
            direct.to_string(),
            "codegen error: cannot use message name `self` as a Rust identifier: cannot be a raw identifier in Rust"
        );
        let derived = IdentKind::Method
            .of("Self")
            .derive_ident("self")
            .unwrap_err();
        assert_eq!(
            derived.to_string(),
            "codegen error: cannot use method name `Self` as a Rust identifier (derived `self`: cannot be a raw identifier in Rust)"
        );
    }
}
