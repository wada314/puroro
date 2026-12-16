//! Context-carrying protobuf identifier type ([`ProtoIdent`]) and fallible
//! Rust [`Ident`] conversion by target Rust context ([`RustIdentKind`]).
//!
//! Resolved schema nodes ([`crate::resolved`]) store [`ProtoIdent`] values
//! instead of raw `String`s so every codegen boundary declares the target Rust
//! syntactic position ([`RustIdentKind::Type`], [`RustIdentKind::Module`],
//! [`RustIdentKind::Field`], [`RustIdentKind::Method`], [`RustIdentKind::Const`])
//! rather than manually picking case rules or raw spellings.
//!
//! Raw protobuf spellings (for wire names, gRPC paths, `FULL_NAME`, debug
//! labels, or doc comments) stay `&str` via [`ProtoIdent::as_str`] / `Display`
//! and never become raw-cased `syn::Ident`s.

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

/// Target Rust syntactic position for a [`ProtoIdent`] conversion.
///
/// Codegen sites declare *what* Rust item they are emitting; [`ProtoIdent`]
/// applies the idiomatic Rust casing and keyword-escaping rules for that
/// context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RustIdentKind {
    /// Rust type, trait, type alias, or associated type (`UpperCamelCase`).
    ///
    /// Example: `match` → `Match`, `foo_bar` → `FooBar`, `JSType` → `JsType`.
    /// Names whose `UpperCamelCase` form lands on `Self` (`self`, `Self`,
    /// `_self`, `SELF`) are rejected because `Self` cannot be a raw identifier.
    Type,
    /// Rust module name (`snake_case`).
    ///
    /// Example: `Task` → `task`, `Struct` → `r#struct`, `FooBar` → `foo_bar`.
    Module,
    /// Rust struct field name (`snake_case`).
    ///
    /// Example: `type` → `r#type`, `fooBar` → `foo_bar`.
    Field,
    /// Rust function or method name (`snake_case`).
    ///
    /// Example: `SayHello` → `say_hello`, `Match` → `r#match`, `Gen` → `r#gen`.
    Method,
    /// Rust constant or SCREAMING_SNAKE enum value (`UPPER_SNAKE_CASE`).
    ///
    /// Example: `max_retries` → `MAX_RETRIES`, `type` → `TYPE`, `self` → `SELF`.
    Const,
}

impl RustIdentKind {
    fn format_base(self, raw: &str) -> String {
        match self {
            Self::Type => to_pascal_case(raw),
            Self::Module | Self::Field | Self::Method => to_snake_case(raw),
            Self::Const => to_upper_snake(raw),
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
/// Use [`ProtoIdent::as_str`] (or `Display`) when emitting the verbatim
/// protobuf text (wire names, gRPC paths, `FULL_NAME`, debug strings, or doc
/// comments).
///
/// # Examples
///
/// ```
/// use protoc_gen_puroro::proto_ident::{IdentKind, ProtoIdent, RustIdentKind};
///
/// let svc = ProtoIdent::new(IdentKind::Service, "match");
/// assert_eq!(svc.as_str(), "match");
/// assert_eq!(svc.to_ident(RustIdentKind::Type).unwrap().to_string(), "Match");
/// assert_eq!(
///     svc.with_suffix("_server")
///         .to_ident(RustIdentKind::Module)
///         .unwrap()
///         .to_string(),
///     "match_server"
/// );
/// assert_eq!(
///     svc.with_suffix("Server")
///         .to_ident(RustIdentKind::Type)
///         .unwrap()
///         .to_string(),
///     "MatchServer"
/// );
///
/// let field = ProtoIdent::new(IdentKind::Field, "type");
/// assert_eq!(field.to_ident(RustIdentKind::Field).unwrap().to_string(), "r#type");
/// assert_eq!(
///     field.with_suffix("_mut").to_ident(RustIdentKind::Method).unwrap().to_string(),
///     "type_mut"
/// );
/// assert_eq!(
///     field.with_prefix("FIELD_").to_ident(RustIdentKind::Const).unwrap().to_string(),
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

    /// Start an [`IdentBuilder`] with `prefix` prepended verbatim after
    /// formatting the base name for the target [`RustIdentKind`].
    ///
    /// `prefix` is **not** case-converted and no `_` separator is inserted
    /// automatically; pass the exact spelling and any separator needed (for
    /// example `"clear_"` or `"FIELD_"`).
    pub const fn with_prefix<'a>(&'a self, prefix: &'a str) -> IdentBuilder<'a> {
        self.ident().with_prefix(prefix)
    }

    /// Start an [`IdentBuilder`] with `suffix` appended verbatim after
    /// formatting the base name for the target [`RustIdentKind`].
    ///
    /// `suffix` is **not** case-converted and no `_` separator is inserted
    /// automatically; pass the exact spelling and any separator needed (for
    /// example `"_mut"` or `"Server"`).
    pub const fn with_suffix<'a>(&'a self, suffix: &'a str) -> IdentBuilder<'a> {
        self.ident().with_suffix(suffix)
    }

    /// Start an [`IdentBuilder`] with a custom [`Span`] attached to the
    /// resulting [`Ident`].
    pub const fn with_span(&self, span: Span) -> IdentBuilder<'_> {
        self.ident().with_span(span)
    }

    /// Convert this protobuf name into a Rust [`Ident`] for `target`.
    pub fn to_ident(&self, target: RustIdentKind) -> Result<Ident> {
        self.ident().to_ident(target)
    }

    const fn ident(&self) -> IdentBuilder<'_> {
        IdentBuilder {
            proto: self,
            prefix: "",
            suffix: "",
            span: None,
        }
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
/// The target [`RustIdentKind`] formats the base protobuf name first; `prefix`
/// and `suffix` are concatenated directly around the formatted base without
/// case conversion or automatic `_` insertion; finally the combined string is
/// validated and keyword-escaped into a Rust [`Ident`].
#[derive(Debug, Clone, Copy)]
pub struct IdentBuilder<'a> {
    proto: &'a ProtoIdent,
    prefix: &'a str,
    suffix: &'a str,
    span: Option<Span>,
}

impl<'a> IdentBuilder<'a> {
    /// Prepend `prefix` verbatim after target-context casing.
    ///
    /// `prefix` is **not** case-converted and no `_` separator is inserted
    /// automatically; pass the exact spelling and any separator needed (for
    /// example `"clear_"` or `"FIELD_"`).
    pub const fn with_prefix(mut self, prefix: &'a str) -> Self {
        self.prefix = prefix;
        self
    }

    /// Append `suffix` verbatim after target-context casing.
    ///
    /// `suffix` is **not** case-converted and no `_` separator is inserted
    /// automatically; pass the exact spelling and any separator needed (for
    /// example `"_mut"` or `"Server"`).
    pub const fn with_suffix(mut self, suffix: &'a str) -> Self {
        self.suffix = suffix;
        self
    }

    /// Override the [`Span`] attached to the resulting [`Ident`].
    pub const fn with_span(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }

    /// Format the base protobuf name for `target`, attach any prefix/suffix,
    /// and validate/escape the result into a Rust [`Ident`].
    pub fn to_ident(self, target: RustIdentKind) -> Result<Ident> {
        let raw = self.proto.as_str();
        let kind = self.proto.kind.label();
        if !is_simple_ident(raw) {
            return Err(Error::Codegen(format!(
                "cannot use {kind} `{raw}` as a Rust identifier: not a valid ASCII Rust identifier"
            )));
        }

        let cased = target.format_base(raw);
        if cased.is_empty() {
            return Err(Error::Codegen(format!(
                "cannot use {kind} `{raw}` as a Rust identifier: produces an empty name after case conversion"
            )));
        }

        let derived: Cow<'_, str> = if self.prefix.is_empty() && self.suffix.is_empty() {
            Cow::Owned(cased)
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
    fn converts_by_rust_target_context_and_escapes_keywords() {
        let svc = ProtoIdent::new(IdentKind::Service, "match");
        assert_eq!(
            svc.to_ident(RustIdentKind::Type).unwrap().to_string(),
            "Match"
        );
        assert_eq!(
            svc.with_suffix("Server")
                .to_ident(RustIdentKind::Type)
                .unwrap()
                .to_string(),
            "MatchServer"
        );
        assert_eq!(
            svc.with_suffix("_server")
                .to_ident(RustIdentKind::Module)
                .unwrap()
                .to_string(),
            "match_server"
        );

        let method = ProtoIdent::new(IdentKind::Method, "Match");
        assert_eq!(
            method.to_ident(RustIdentKind::Method).unwrap().to_string(),
            "r#match"
        );

        let camel_field = ProtoIdent::new(IdentKind::Field, "fooBar");
        assert_eq!(
            camel_field
                .to_ident(RustIdentKind::Field)
                .unwrap()
                .to_string(),
            "foo_bar"
        );
        assert_eq!(
            camel_field
                .with_suffix("_mut")
                .to_ident(RustIdentKind::Method)
                .unwrap()
                .to_string(),
            "foo_bar_mut"
        );
        assert_eq!(
            camel_field
                .with_prefix("clear_")
                .to_ident(RustIdentKind::Method)
                .unwrap()
                .to_string(),
            "clear_foo_bar"
        );
        assert_eq!(
            camel_field
                .with_prefix("BIT_")
                .with_suffix("_SSO")
                .to_ident(RustIdentKind::Const)
                .unwrap()
                .to_string(),
            "BIT_FOO_BAR_SSO"
        );

        let kw_field = ProtoIdent::new(IdentKind::Field, "type");
        assert_eq!(
            kw_field.to_ident(RustIdentKind::Field).unwrap().to_string(),
            "r#type"
        );
        assert_eq!(
            kw_field
                .with_suffix("_mut")
                .to_ident(RustIdentKind::Method)
                .unwrap()
                .to_string(),
            "type_mut"
        );
        assert_eq!(
            kw_field
                .with_prefix("clear_")
                .to_ident(RustIdentKind::Method)
                .unwrap()
                .to_string(),
            "clear_type"
        );

        let pkg = ProtoIdent::new(IdentKind::PackageSegment, "FooBar");
        assert_eq!(
            pkg.to_ident(RustIdentKind::Module).unwrap().to_string(),
            "foo_bar"
        );

        let acronym = ProtoIdent::new(IdentKind::Enum, "JSType");
        assert_eq!(
            acronym.to_ident(RustIdentKind::Type).unwrap().to_string(),
            "JsType"
        );

        // `SELF` is a valid uppercase constant in Rust (only `self` / `Self` are keywords).
        let self_val = ProtoIdent::new(IdentKind::EnumValue, "self");
        assert_eq!(
            self_val.to_ident(RustIdentKind::Const).unwrap().to_string(),
            "SELF"
        );
    }

    #[test]
    fn formats_direct_derived_and_invalid_errors() {
        let direct = ProtoIdent::new(IdentKind::Message, "Self")
            .to_ident(RustIdentKind::Type)
            .unwrap_err();
        assert_eq!(
            direct.to_string(),
            "codegen error: cannot use message name `Self` as a Rust identifier: cannot be a raw identifier in Rust"
        );

        let derived_type = ProtoIdent::new(IdentKind::Message, "self")
            .to_ident(RustIdentKind::Type)
            .unwrap_err();
        assert_eq!(
            derived_type.to_string(),
            "codegen error: cannot use message name `self` as a Rust identifier (derived `Self`: cannot be a raw identifier in Rust)"
        );

        let derived_method = ProtoIdent::new(IdentKind::Method, "Self")
            .to_ident(RustIdentKind::Method)
            .unwrap_err();
        assert_eq!(
            derived_method.to_string(),
            "codegen error: cannot use method name `Self` as a Rust identifier (derived `self`: cannot be a raw identifier in Rust)"
        );

        let malformed = ProtoIdent::new(IdentKind::Method, "bad-Method")
            .to_ident(RustIdentKind::Method)
            .unwrap_err();
        assert_eq!(
            malformed.to_string(),
            "codegen error: cannot use method name `bad-Method` as a Rust identifier: not a valid ASCII Rust identifier"
        );

        let empty_cased = ProtoIdent::new(IdentKind::Field, "__")
            .with_prefix("FIELD_")
            .to_ident(RustIdentKind::Const)
            .unwrap_err();
        assert!(empty_cased.to_string().contains("field name `__`"));
        assert!(empty_cased.to_string().contains("empty name"));

        let leading_digit = ProtoIdent::new(IdentKind::Field, "_2foo")
            .with_suffix("Default")
            .to_ident(RustIdentKind::Type)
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
