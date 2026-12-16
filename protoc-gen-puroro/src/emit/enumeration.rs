//! Emit a protobuf enum as a newtype-over-`i32`, or a native Rust `enum`.

use super::docs;
use crate::case::to_upper_snake;
use crate::descriptor::features::EnumType;
use crate::error::{Error, Result};
use crate::proto_ident::{ProtoIdent, RustIdentKind};
use crate::resolved::Enum;
use crate::rust_ident::{is_simple_ident, try_escape_ident};
use ::proc_macro2::{Ident, TokenStream};
use ::quote::{format_ident, quote};
use ::std::collections::{BTreeMap, BTreeSet};
use ::syn::Item;

/// Render an enum into its parent package or message module.
///
/// Defaults / `Default` / `HasDefault` use the **first defined** enumerator
/// (proto2 / proto3 / editions language guides). Open enums additionally require
/// that first value to be `0`.
///
/// `(puroro.enum_repr) = ENUM_REPR_RUST_ENUM` emits a native Rust `enum`.
/// That form rejects duplicate wire numbers.
pub(super) fn render_enum(e: &Enum<'_>) -> Result<Vec<Item>> {
    validate_enum(e)?;
    if e.enum_repr().is_rust_enum() {
        render_rust_enum(e)
    } else {
        render_newtype_enum(e)
    }
}

fn validate_enum(e: &Enum<'_>) -> Result<()> {
    e.name().to_ident(RustIdentKind::Type)?;

    let first = e
        .values()
        .next()
        .ok_or_else(|| Error::Codegen(format!("enum `{}` has no values", e.name())))?;

    for v in e.values() {
        if !is_simple_ident(v.name().as_str()) {
            return Err(Error::Codegen(format!(
                "cannot use enum value `{}` on `{}` as a Rust identifier: not a valid ASCII Rust identifier",
                v.name(),
                e.name()
            )));
        }
    }
    if matches!(e.openness(), EnumType::Open) && first.number() != 0 {
        return Err(Error::Codegen(format!(
            "open enum `{}` must define 0 as its first value (got `{}` = {})",
            e.name(),
            first.name(),
            first.number()
        )));
    }
    Ok(())
}

fn render_newtype_enum(e: &Enum<'_>) -> Result<Vec<Item>> {
    let first = e
        .values()
        .next()
        .expect("validate_enum requires at least one value");

    let name = e.name().to_ident(RustIdentKind::Type)?;
    let enum_doc = docs::doc_attr(e.comments());
    let default_const = variant_const_ident(e.name(), first.name())?;
    let default_self = quote! { Self::#default_const };
    let default_path = quote! { #name::#default_const };
    let variant_consts: Vec<TokenStream> = e
        .values()
        .map(|v| {
            let ident = variant_const_ident(e.name(), v.name())?;
            let number = v.number();
            let doc = docs::doc_attr(v.comments());
            Ok(quote! {
                #doc
                pub const #ident: Self = Self(#number);
            })
        })
        .collect::<Result<_>>()?;

    let known_numbers: Vec<i32> = e
        .values()
        .map(|v| v.number())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let known_pat = known_value_pattern(&known_numbers);

    let convert_impls = match e.openness() {
        EnumType::Open => quote! {
            impl ::core::convert::From<i32> for #name {
                fn from(value: i32) -> Self {
                    Self(value)
                }
            }

            impl ::core::convert::TryFrom<#name> for i32 {
                type Error = i32;

                fn try_from(value: #name) -> ::core::result::Result<Self, Self::Error> {
                    match value.0 {
                        #known_pat => ::core::result::Result::Ok(value.0),
                        other => ::core::result::Result::Err(other),
                    }
                }
            }

            impl ::puroro_rt::OpenEnum for #name {}
        },
        EnumType::Closed => quote! {
            impl ::core::convert::TryFrom<i32> for #name {
                type Error = i32;

                fn try_from(value: i32) -> ::core::result::Result<Self, Self::Error> {
                    match value {
                        #known_pat => ::core::result::Result::Ok(Self(value)),
                        other => ::core::result::Result::Err(other),
                    }
                }
            }

            impl ::core::convert::From<#name> for i32 {
                fn from(value: #name) -> Self {
                    value.0
                }
            }

            impl ::puroro_rt::ClosedEnum for #name {}
        },
    };

    super::parse::parse_items(quote! {
        #enum_doc
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(transparent)]
        pub struct #name(i32);

        impl #name {
            #(#variant_consts)*
        }

        impl ::core::default::Default for #name {
            fn default() -> Self {
                #default_self
            }
        }

        #convert_impls

        impl ::puroro_rt::ProtoEnumStorage for #name {
            fn to_wire(self) -> i32 {
                self.0
            }
        }

        ::puroro_rt::impl_copy_slot_bounds!(#name);

        // `CloneIn` / `DefaultIn` / `DeallocateIn`: `Copy` (+ `Default`) blankets
        // in `unmanaged`.

        impl ::puroro::HasDefault<#name> for ::puroro_rt::ProtoDefault {
            const DEFAULT: #name = #default_path;
        }
    })
}

fn render_rust_enum(e: &Enum<'_>) -> Result<Vec<Item>> {
    reject_duplicate_numbers(e)?;

    let first = e
        .values()
        .next()
        .expect("validate_enum requires at least one value");

    let name = e.name().to_ident(RustIdentKind::Type)?;
    let enum_doc = docs::doc_attr(e.comments());
    let unknown_ident = format_ident!("_Unknown");
    let mut variant_idents = Vec::new();
    let mut variant_numbers = Vec::new();
    let mut variant_docs = Vec::new();
    for v in e.values() {
        let ident = variant_const_ident(e.name(), v.name())?;
        if ident == unknown_ident {
            return Err(Error::Codegen(format!(
                "cannot generate a Rust enum for `{}`: value `{}` collides with the \
                 generated unknown-value variant `_Unknown`",
                e.name(),
                v.name()
            )));
        }
        variant_idents.push(ident);
        variant_numbers.push(v.number());
        variant_docs.push(docs::doc_attr(v.comments()));
    }
    let default_ident = variant_const_ident(e.name(), first.name())?;
    let default_self = quote! { Self::#default_ident };
    let default_path = quote! { #name::#default_ident };

    let variants = match e.openness() {
        EnumType::Open => quote! {
            #(#variant_docs #variant_idents,)*
            #unknown_ident(i32),
        },
        EnumType::Closed => quote! {
            #(#variant_docs #variant_idents,)*
        },
    };

    let to_wire = match e.openness() {
        EnumType::Open => quote! {
            match self {
                #(Self::#variant_idents => #variant_numbers,)*
                Self::#unknown_ident(n) => n,
            }
        },
        EnumType::Closed => quote! {
            match self {
                #(Self::#variant_idents => #variant_numbers,)*
            }
        },
    };

    let convert_impls = match e.openness() {
        EnumType::Open => quote! {
            impl ::core::convert::From<i32> for #name {
                fn from(value: i32) -> Self {
                    match value {
                        #(#variant_numbers => Self::#variant_idents,)*
                        other => Self::#unknown_ident(other),
                    }
                }
            }

            impl ::core::convert::TryFrom<#name> for i32 {
                type Error = i32;

                fn try_from(value: #name) -> ::core::result::Result<Self, Self::Error> {
                    match value {
                        #(#name::#variant_idents => ::core::result::Result::Ok(#variant_numbers),)*
                        #name::#unknown_ident(other) => ::core::result::Result::Err(other),
                    }
                }
            }

            impl ::core::cmp::PartialEq for #name {
                fn eq(&self, other: &Self) -> bool {
                    ::puroro_rt::ProtoEnumStorage::to_wire(*self)
                        == ::puroro_rt::ProtoEnumStorage::to_wire(*other)
                }
            }

            impl ::core::cmp::Eq for #name {}

            impl ::core::hash::Hash for #name {
                fn hash<H: ::core::hash::Hasher>(&self, state: &mut H) {
                    ::core::hash::Hash::hash(
                        &::puroro_rt::ProtoEnumStorage::to_wire(*self),
                        state,
                    );
                }
            }

            impl ::puroro_rt::OpenEnum for #name {}
        },
        EnumType::Closed => quote! {
            impl ::core::convert::TryFrom<i32> for #name {
                type Error = i32;

                fn try_from(value: i32) -> ::core::result::Result<Self, Self::Error> {
                    match value {
                        #(#variant_numbers => ::core::result::Result::Ok(Self::#variant_idents),)*
                        other => ::core::result::Result::Err(other),
                    }
                }
            }

            impl ::core::convert::From<#name> for i32 {
                fn from(value: #name) -> Self {
                    match value {
                        #(#name::#variant_idents => #variant_numbers,)*
                    }
                }
            }

            impl ::puroro_rt::ClosedEnum for #name {}
        },
    };

    let derives = match e.openness() {
        EnumType::Open => quote! {
            #[derive(Clone, Copy, Debug)]
        },
        EnumType::Closed => quote! {
            #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        },
    };

    super::parse::parse_items(quote! {
        #enum_doc
        #derives
        #[allow(non_camel_case_types)]
        pub enum #name {
            #variants
        }

        impl ::core::default::Default for #name {
            fn default() -> Self {
                #default_self
            }
        }

        #convert_impls

        impl ::puroro_rt::ProtoEnumStorage for #name {
            fn to_wire(self) -> i32 {
                #to_wire
            }
        }

        ::puroro_rt::impl_copy_slot_bounds!(#name);

        impl ::puroro::HasDefault<#name> for ::puroro_rt::ProtoDefault {
            const DEFAULT: #name = #default_path;
        }
    })
}

fn reject_duplicate_numbers(e: &Enum<'_>) -> Result<()> {
    let mut seen = BTreeMap::new();
    for v in e.values() {
        if let Some(prev) = seen.insert(v.number(), v.name()) {
            return Err(Error::Codegen(format!(
                "cannot generate a Rust enum for `{}`: `{}` and `{}` both use number {}; \
                 drop `(puroro.enum_repr) = ENUM_REPR_RUST_ENUM` or remove the alias",
                e.name(),
                prev,
                v.name(),
                v.number()
            )));
        }
    }
    Ok(())
}

/// Sorted unique numbers → `lo..=hi` runs and singleton `n`, joined by `|`.
fn known_value_pattern(numbers: &[i32]) -> TokenStream {
    let parts: Vec<TokenStream> = numbers
        .chunk_by(|a, b| a.checked_add(1) == Some(*b))
        .map(|chunk| match chunk {
            [n] => quote! { #n },
            [lo, .., hi] => quote! { #lo..=#hi },
            [] => unreachable!("chunk_by yields nonempty chunks"),
        })
        .collect();
    quote! { #(#parts)|* }
}

/// Associated const for a protobuf enumerator, with the enum-name prefix stripped.
///
/// Classic C++ (and the protobuf C++ generator) put enumerators in the enclosing
/// namespace, not inside the enum type. Schemas therefore prefix each value with
/// the enum name so `STATUS_UNSPECIFIED` does not collide with another enum's
/// `UNSPECIFIED`. In generated Rust the const lives on the enum type
/// (`Status::UNSPECIFIED`), so that prefix is redundant and we drop it when the
/// remainder is still a simple identifier. If stripping would leave a non-ident
/// (`EDITION_2023` → `2023`), keep the full value name. Both forms are emitted
/// in `UPPER_SNAKE_CASE` ([`RustIdentKind::Const`]).
pub(super) fn variant_const_ident(
    enum_name: &ProtoIdent,
    value_name: &ProtoIdent,
) -> Result<Ident> {
    let raw = value_name.as_str();
    if !is_simple_ident(raw) {
        return value_name.to_ident(RustIdentKind::Const);
    }
    let prefix = format!("{}_", to_upper_snake(enum_name.as_str()));
    let upper = to_upper_snake(raw);
    if let Some(rest) = upper.strip_prefix(&prefix)
        && let Ok(ident) = try_escape_ident(rest)
    {
        return Ok(ident);
    }
    value_name.to_ident(RustIdentKind::Const)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto_ident::IdentKind;
    use ::quote::ToTokens;

    fn enum_id(name: &str) -> ProtoIdent {
        ProtoIdent::new(IdentKind::Enum, name)
    }

    fn val_id(name: &str) -> ProtoIdent {
        ProtoIdent::new(IdentKind::EnumValue, name)
    }

    #[test]
    fn known_value_pattern_groups_runs() {
        let pat = |nums: &[i32]| known_value_pattern(nums).to_token_stream().to_string();
        assert_eq!(pat(&[]), "");
        assert_eq!(pat(&[7]), "7i32");
        assert_eq!(pat(&[0, 1, 2]), "0i32 ..= 2i32");
        assert_eq!(
            pat(&[0, 1, 2, 5, 10, 11]),
            "0i32 ..= 2i32 | 5i32 | 10i32 ..= 11i32"
        );
        assert_eq!(
            pat(&[i32::MAX - 1, i32::MAX]),
            format!("{}i32 ..= {}i32", i32::MAX - 1, i32::MAX)
        );
    }

    #[test]
    fn strips_enum_name_prefix() {
        let ident = variant_const_ident(&enum_id("Status"), &val_id("STATUS_UNSPECIFIED")).unwrap();
        assert_eq!(ident.to_string(), "UNSPECIFIED");
        let ident = variant_const_ident(&enum_id("Priority"), &val_id("PRIORITY_HIGH")).unwrap();
        assert_eq!(ident.to_string(), "HIGH");
        let ident = variant_const_ident(&enum_id("Kind"), &val_id("KIND_type")).unwrap();
        assert_eq!(ident.to_string(), "TYPE");
        let ident = variant_const_ident(&enum_id("Kind"), &val_id("KIND_self")).unwrap();
        assert_eq!(ident.to_string(), "SELF");
    }

    #[test]
    fn keeps_full_name_when_strip_starts_with_digit() {
        let ident = variant_const_ident(&enum_id("Edition"), &val_id("EDITION_2023")).unwrap();
        assert_eq!(ident.to_string(), "EDITION_2023");
        let ident = variant_const_ident(&enum_id("Edition"), &val_id("EDITION_PROTO2")).unwrap();
        assert_eq!(ident.to_string(), "PROTO2");
    }

    #[test]
    fn prefix_uses_upper_snake_of_the_enum_name() {
        let ident =
            variant_const_ident(&enum_id("XmlParser"), &val_id("XML_PARSER_READY")).unwrap();
        assert_eq!(ident.to_string(), "READY");
        let ident = variant_const_ident(&enum_id("XmlParser"), &val_id("XMLPARSER_READY")).unwrap();
        assert_eq!(ident.to_string(), "XMLPARSER_READY");
        let ident = variant_const_ident(&enum_id("Http2"), &val_id("HTTP2_OK")).unwrap();
        assert_eq!(ident.to_string(), "OK");
    }
}
