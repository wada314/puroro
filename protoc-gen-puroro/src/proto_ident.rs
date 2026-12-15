//! Context-carrying protobuf identifier type ([`ProtoIdent`]) and fallible
//! Rust [`Ident`] conversion.
//!
//! Resolved schema nodes ([`crate::resolved`]) store [`ProtoIdent`] values
//! instead of raw `String`s so every codegen boundary converts protobuf names
//! into Rust identifiers with consistent case conversion, prefix/suffix
//! attachment, keyword escaping, and error diagnostics.

use crate::case::{to_pascal_case, to_snake_case, to_upper_snake};
use crate::error::{Error, Result};
use crate::rust_ident::{is_simple_ident, try_escape_ident};
use ::proc_macro2::Span;
use ::std::borrow::Cow;
use ::std::fmt;
use ::syn::Ident;

/// Protobuf entity kind carried by a [`ProtoIdent`] for diagnostics when
/// converting a protobuf name into a Rust [`Ident`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentKind {
    PackageSegment,
    Message,
    Enum,
    EnumValue,
    Field,
    Oneof,
    OneofVariant,
    Service,
    Method,
}

impl IdentKind {
    /// Human-readable entity label used in [`Error::Codegen`] messages.
    pub const fn label(self) -> &'static str {
        match self {
            Self::PackageSegment => "package segment",
            Self::Message => "message name",
            Self::Enum => "enum name",
            Self::EnumValue => "enum value",
            Self::Field => "field name",
            Self::Oneof => "oneof name",
            Self::OneofVariant => "oneof variant name",
            Self::Service => "service name",
            Self::Method => "method name",
        }
    }
}

/// Target casing applied to a [`ProtoIdent`]'s base protobuf spelling before
/// optional prefix/suffix attachment and Rust keyword escaping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentCase {
    /// Keep the original protobuf spelling verbatim (`Match` → `Match`, `type` → `r#type`).
    Raw,
    /// Convert to `snake_case` (`SayHello` → `say_hello`, `Match` → `r#match`).
    Snake,
    /// Convert to `PascalCase` (`email_address` → `EmailAddress`).
    Pascal,
    /// Convert to `UPPER_SNAKE_CASE` (`max_retries` → `MAX_RETRIES`).
    UpperSnake,
}

impl IdentCase {
    fn apply(self, raw: &str) -> Cow<'_, str> {
        match self {
            Self::Raw => Cow::Borrowed(raw),
            Self::Snake => Cow::Owned(to_snake_case(raw)),
            Self::Pascal => Cow::Owned(to_pascal_case(raw)),
            Self::UpperSnake => Cow::Owned(to_upper_snake(raw)),
        }
    }
}

/// A protobuf identifier paired with its schema context ([`IdentKind`]).
///
/// Construction is intentionally infallible so dependency `.proto` files that
/// are not selected in `file_to_generate` do not fail schema resolution.
/// Validation and Rust keyword escaping happen lazily when converting to a
/// [`syn::Ident`] via [`ProtoIdent::to_ident`] or [`IdentBuilder::to_ident`].
///
/// # Examples
///
/// ```
/// use protoc_gen_puroro::proto_ident::{IdentCase, IdentKind, ProtoIdent};
///
/// let svc = ProtoIdent::new(IdentKind::Service, "Match");
/// assert_eq!(svc.to_ident(IdentCase::Raw).unwrap().to_string(), "Match");
/// assert_eq!(
///     svc.with_suffix("_server").to_ident(IdentCase::Snake).unwrap().to_string(),
///     "match_server"
/// );
/// assert_eq!(
///     svc.with_suffix("Server").to_ident(IdentCase::Raw).unwrap().to_string(),
///     "MatchServer"
/// );
///
/// let field = ProtoIdent::new(IdentKind::Field, "type");
/// assert_eq!(field.to_ident(IdentCase::Raw).unwrap().to_string(), "r#type");
/// assert_eq!(
///     field.with_prefix("FIELD_").to_ident(IdentCase::UpperSnake).unwrap().to_string(),
///     "FIELD_TYPE"
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProtoIdent {
    name: String,
    kind: IdentKind,
}

impl ProtoIdent {
    /// Pair a raw protobuf identifier spelling with its entity `kind`.
    pub fn new(kind: IdentKind, name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind,
        }
    }

    /// Original protobuf spelling as declared in the descriptor.
    pub fn as_str(&self) -> &str {
        &self.name
    }

    /// Schema entity kind reported in diagnostics.
    pub const fn kind(&self) -> IdentKind {
        self.kind
    }

    /// Start an [`IdentBuilder`] to attach a prefix, suffix, or custom span
    /// before converting to a Rust [`Ident`].
    pub const fn ident(&self) -> IdentBuilder<'_> {
        IdentBuilder {
            proto: self,
            prefix: "",
            suffix: "",
            span: None,
        }
    }

    /// Start an [`IdentBuilder`] with `prefix` prepended verbatim after case
    /// conversion.
    pub const fn with_prefix<'a>(&'a self, prefix: &'a str) -> IdentBuilder<'a> {
        self.ident().with_prefix(prefix)
    }

    /// Start an [`IdentBuilder`] with `suffix` appended verbatim after case
    /// conversion.
    pub const fn with_suffix<'a>(&'a self, suffix: &'a str) -> IdentBuilder<'a> {
        self.ident().with_suffix(suffix)
    }

    /// Convert this protobuf name to a Rust [`Ident`] in `case`.
    pub fn to_ident(&self, case: IdentCase) -> Result<Ident> {
        self.ident().to_ident(case)
    }
}

impl AsRef<str> for ProtoIdent {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ProtoIdent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

impl PartialEq<str> for ProtoIdent {
    fn eq(&self, other: &str) -> bool {
        self.name == other
    }
}

impl PartialEq<&str> for ProtoIdent {
    fn eq(&self, other: &&str) -> bool {
        self.name == *other
    }
}

impl PartialEq<String> for ProtoIdent {
    fn eq(&self, other: &String) -> bool {
        self.name == *other
    }
}

/// Builder for deriving a Rust [`Ident`] from a [`ProtoIdent`].
///
/// Case conversion ([`IdentCase`]) applies to the base protobuf name first;
/// `prefix` and `suffix` are concatenated verbatim around the cased name;
/// finally the combined string is validated and keyword-escaped into a Rust
/// [`Ident`].
#[derive(Debug, Clone, Copy)]
pub struct IdentBuilder<'a> {
    proto: &'a ProtoIdent,
    prefix: &'a str,
    suffix: &'a str,
    span: Option<Span>,
}

impl<'a> IdentBuilder<'a> {
    /// Prepend `prefix` verbatim after case conversion.
    pub const fn with_prefix(mut self, prefix: &'a str) -> Self {
        self.prefix = prefix;
        self
    }

    /// Append `suffix` verbatim after case conversion.
    pub const fn with_suffix(mut self, suffix: &'a str) -> Self {
        self.suffix = suffix;
        self
    }

    /// Override the [`Span`] attached to the resulting [`Ident`].
    pub const fn with_span(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }

    /// Apply `case` to the base protobuf name, attach any prefix/suffix, and
    /// validate/escape the result into a Rust [`Ident`].
    pub fn to_ident(self, case: IdentCase) -> Result<Ident> {
        let raw = self.proto.as_str();
        let kind = self.proto.kind.label();
        if !is_simple_ident(raw) {
            return Err(Error::Codegen(format!(
                "cannot use {kind} `{raw}` as a Rust identifier: not a valid ASCII Rust identifier"
            )));
        }

        let cased = case.apply(raw);
        if cased.is_empty() {
            return Err(Error::Codegen(format!(
                "cannot use {kind} `{raw}` as a Rust identifier: produces an empty name after case conversion"
            )));
        }

        let derived: Cow<'_, str> = if self.prefix.is_empty() && self.suffix.is_empty() {
            cased
        } else {
            Cow::Owned(format!("{}{}{}", self.prefix, cased, self.suffix))
        };

        let mut ident = try_escape_ident(&derived).map_err(|reason| {
            if derived.as_ref() == raw {
                Error::Codegen(format!(
                    "cannot use {kind} `{raw}` as a Rust identifier: {reason}"
                ))
            } else {
                Error::Codegen(format!(
                    "cannot use {kind} `{raw}` as a Rust identifier (derived `{derived}`: {reason})"
                ))
            }
        })?;
        if let Some(span) = self.span {
            ident.set_span(span);
        }
        Ok(ident)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_cases_and_escapes_keywords() {
        let method = ProtoIdent::new(IdentKind::Method, "Match");
        assert_eq!(
            method.to_ident(IdentCase::Raw).unwrap().to_string(),
            "Match"
        );
        assert_eq!(
            method.to_ident(IdentCase::Snake).unwrap().to_string(),
            "r#match"
        );
        assert_eq!(
            method.to_ident(IdentCase::UpperSnake).unwrap().to_string(),
            "MATCH"
        );

        let field = ProtoIdent::new(IdentKind::Field, "email_address");
        assert_eq!(
            field.to_ident(IdentCase::Pascal).unwrap().to_string(),
            "EmailAddress"
        );
        assert_eq!(
            field
                .with_prefix("BIT_")
                .with_suffix("_SSO")
                .to_ident(IdentCase::UpperSnake)
                .unwrap()
                .to_string(),
            "BIT_EMAIL_ADDRESS_SSO"
        );

        let kw_field = ProtoIdent::new(IdentKind::Field, "type");
        assert_eq!(
            kw_field.to_ident(IdentCase::Raw).unwrap().to_string(),
            "r#type"
        );
        assert_eq!(
            kw_field
                .with_suffix("_mut")
                .to_ident(IdentCase::Raw)
                .unwrap()
                .to_string(),
            "type_mut"
        );
        assert_eq!(
            kw_field
                .with_prefix("clear_")
                .to_ident(IdentCase::Raw)
                .unwrap()
                .to_string(),
            "clear_type"
        );
    }

    #[test]
    fn formats_direct_derived_and_invalid_errors() {
        let direct = ProtoIdent::new(IdentKind::Message, "self")
            .to_ident(IdentCase::Raw)
            .unwrap_err();
        assert_eq!(
            direct.to_string(),
            "codegen error: cannot use message name `self` as a Rust identifier: cannot be a raw identifier in Rust"
        );

        let derived = ProtoIdent::new(IdentKind::Method, "Self")
            .to_ident(IdentCase::Snake)
            .unwrap_err();
        assert_eq!(
            derived.to_string(),
            "codegen error: cannot use method name `Self` as a Rust identifier (derived `self`: cannot be a raw identifier in Rust)"
        );

        let malformed = ProtoIdent::new(IdentKind::Method, "bad-Method")
            .to_ident(IdentCase::Snake)
            .unwrap_err();
        assert_eq!(
            malformed.to_string(),
            "codegen error: cannot use method name `bad-Method` as a Rust identifier: not a valid ASCII Rust identifier"
        );

        let empty_cased = ProtoIdent::new(IdentKind::Field, "__")
            .with_prefix("FIELD_")
            .to_ident(IdentCase::UpperSnake)
            .unwrap_err();
        assert!(empty_cased.to_string().contains("field name `__`"));
        assert!(empty_cased.to_string().contains("empty name"));

        let leading_digit = ProtoIdent::new(IdentKind::Field, "_2foo")
            .with_suffix("Default")
            .to_ident(IdentCase::Pascal)
            .unwrap_err();
        assert_eq!(
            leading_digit.to_string(),
            "codegen error: cannot use field name `_2foo` as a Rust identifier (derived `2fooDefault`: not a valid ASCII Rust identifier)"
        );
    }

    #[test]
    fn string_comparisons_and_display_match_raw_name() {
        let id = ProtoIdent::new(IdentKind::Message, "Task");
        assert_eq!(id, "Task");
        assert_eq!(&id, "Task");
        assert_eq!(id.as_str(), "Task");
        assert_eq!(id.to_string(), "Task");
        assert_eq!(id.kind(), IdentKind::Message);
    }
}
