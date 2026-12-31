//! Projection from [`WireTypeKind`] to `puroro_rt` markers and on-demand Rust signature types.

use crate::descriptor::features::{EnumType, Utf8Validation};
use crate::emit::type_path::{fqn_to_enum_root_path, fqn_to_message_root_path};
use crate::error::Result;
use crate::field_kind::{StringCatalogMarker, WireTypeKind};
use crate::resolved::{Enum, Message};
use ::syn::{Type, parse_quote};

/// Catalog marker plus an on-demand view projector for generated signatures.
///
/// One arm owns both so a new [`WireTypeKind`] cannot update the marker and
/// leave the signature types behind (or the other way around). Copyable
/// scalars share [`WireViews::Copy`] via [`copy_catalog`].
pub(super) struct WireCatalog {
    pub(super) marker: Type,
    pub(super) views: WireViews,
}

/// Exclusive view categories projected from a [`WireTypeKind`] on demand.
///
/// Callers ask only for the signature position they emit (avoiding unused
/// `parse_quote!` calls and dummy `()` placeholders for messages).
pub(super) enum WireViews {
    /// Copyable scalar (`i32`, `bool`, …) or enum (`#path`).
    Copy(Type),
    /// UTF-8 verified `string` (`ProtoString`).
    String,
    /// `bytes` or unchecked `string` (`ProtoBytes`, `ProtoStringUnchecked`).
    Bytes,
    /// Nested message or group (`#path<A>`).
    Message(Type),
}

impl WireViews {
    /// Implicit-presence getter return type (`i32`, `&str`, `&[u8]`); `None` for messages.
    pub(super) fn implicit_ty(&self) -> Option<Type> {
        match self {
            Self::Copy(ty) => Some(ty.clone()),
            Self::String => Some(parse_quote! { &str }),
            Self::Bytes => Some(parse_quote! { &[u8] }),
            Self::Message(_) => None,
        }
    }

    /// Payload inside `Optional<…>` (`i32`, `&'a str`, `&'a [u8]`); `None` for messages.
    pub(super) fn optional_ty(&self) -> Option<Type> {
        match self {
            Self::Copy(ty) => Some(ty.clone()),
            Self::String => Some(parse_quote! { &'a str }),
            Self::Bytes => Some(parse_quote! { &'a [u8] }),
            Self::Message(_) => None,
        }
    }

    /// Whether [`Self::optional_ty`] borrows `'a` (`&'a str` / `&'a [u8]`)
    /// rather than being a `'static` `Copy` payload (scalar / enum).
    pub(super) fn borrows_self(&self) -> bool {
        matches!(self, Self::String | Self::Bytes)
    }

    /// `_mut` `DerefMut` target for non-message fields; `None` for messages.
    pub(super) fn into_mut_target(self) -> Option<Type> {
        match self {
            Self::Copy(ty) => Some(ty),
            Self::String => Some(parse_quote! { ::puroro::String<A> }),
            Self::Bytes => Some(parse_quote! { ::allocator_api2::vec::Vec<u8, A> }),
            Self::Message(_) => None,
        }
    }

    /// Concrete child message type (`#path<A>`); `None` for non-messages.
    pub(super) fn into_message_ty(self) -> Option<Type> {
        match self {
            Self::Message(ty) => Some(ty),
            Self::Copy(_) | Self::String | Self::Bytes => None,
        }
    }

    /// Repeated `as_slice` element (`i32`, `impl Deref<Target = str>`, …).
    pub(super) fn into_slice_elem(self) -> Type {
        match self {
            Self::Copy(ty) | Self::Message(ty) => ty,
            Self::String => parse_quote! { impl ::core::ops::Deref<Target = str> },
            Self::Bytes => parse_quote! { impl ::core::ops::Deref<Target = [u8]> },
        }
    }

    /// Map value view (`i32`, `str`, `Address<A>`, …).
    pub(super) fn into_map_value(self) -> Type {
        match self {
            Self::Copy(ty) | Self::Message(ty) => ty,
            Self::String => parse_quote! { str },
            Self::Bytes => parse_quote! { [u8] },
        }
    }

    /// `MutTarget` pin for map string / bytes values.
    pub(super) fn map_value_mut(&self) -> Option<Type> {
        match self {
            Self::Copy(_) | Self::Message(_) => None,
            Self::String => Some(parse_quote! { ::puroro::String<A> }),
            Self::Bytes => Some(parse_quote! { ::allocator_api2::vec::Vec<u8, A> }),
        }
    }
}

pub(super) fn wire_catalog(wire: &WireTypeKind<'_>) -> Result<WireCatalog> {
    Ok(match wire {
        WireTypeKind::Double => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoDouble },
            parse_quote! { f64 },
        ),
        WireTypeKind::Float => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoFloat },
            parse_quote! { f32 },
        ),
        WireTypeKind::Int64 => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoInt64 },
            parse_quote! { i64 },
        ),
        WireTypeKind::SInt64 => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoSInt64 },
            parse_quote! { i64 },
        ),
        WireTypeKind::SFixed64 => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoSFixed64 },
            parse_quote! { i64 },
        ),
        WireTypeKind::UInt64 => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoUInt64 },
            parse_quote! { u64 },
        ),
        WireTypeKind::Fixed64 => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoFixed64 },
            parse_quote! { u64 },
        ),
        WireTypeKind::Int32 => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoInt32 },
            parse_quote! { i32 },
        ),
        WireTypeKind::SInt32 => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoSInt32 },
            parse_quote! { i32 },
        ),
        WireTypeKind::SFixed32 => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoSFixed32 },
            parse_quote! { i32 },
        ),
        WireTypeKind::UInt32 => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoUInt32 },
            parse_quote! { u32 },
        ),
        WireTypeKind::Fixed32 => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoFixed32 },
            parse_quote! { u32 },
        ),
        WireTypeKind::Bool => copy_catalog(
            parse_quote! { ::puroro_rt::ProtoBool },
            parse_quote! { bool },
        ),
        WireTypeKind::String { utf8 } => string_catalog(*utf8),
        WireTypeKind::Bytes { .. } => WireCatalog {
            marker: parse_quote! { ::puroro_rt::ProtoBytes },
            views: WireViews::Bytes,
        },
        WireTypeKind::Enum { ty, openness } => enum_catalog(ty, *openness)?,
        WireTypeKind::Message(m) => message_catalog(m, false)?,
        WireTypeKind::Group(m) => message_catalog(m, true)?,
    })
}

fn string_catalog(utf8: Utf8Validation) -> WireCatalog {
    match StringCatalogMarker::from_utf8(utf8) {
        StringCatalogMarker::ProtoString => WireCatalog {
            marker: parse_quote! { ::puroro_rt::ProtoString },
            views: WireViews::String,
        },
        StringCatalogMarker::ProtoStringUnchecked => WireCatalog {
            marker: parse_quote! { ::puroro_rt::ProtoStringUnchecked },
            views: WireViews::Bytes,
        },
    }
}

fn enum_catalog<'a>(ty: &'a Enum<'a>, openness: EnumType) -> Result<WireCatalog> {
    let path = fqn_to_enum_root_path(ty)?;
    let kind: Type = match openness {
        EnumType::Open => parse_quote! { ::puroro_rt::Open },
        EnumType::Closed => parse_quote! { ::puroro_rt::Closed },
    };
    Ok(WireCatalog {
        marker: parse_quote! { ::puroro_rt::ProtoEnum<#path, #kind> },
        views: WireViews::Copy(parse_quote! { #path }),
    })
}

fn message_catalog<'a>(message: &'a Message<'a>, is_group: bool) -> Result<WireCatalog> {
    let path = fqn_to_message_root_path(message)?;
    let ty: Type = parse_quote! { #path<A> };
    let marker_path: Type = if is_group {
        parse_quote! { ::puroro_rt::ProtoGroup }
    } else {
        parse_quote! { ::puroro_rt::ProtoMessage }
    };
    Ok(WireCatalog {
        marker: parse_quote! { #marker_path<#ty> },
        views: WireViews::Message(ty),
    })
}

fn copy_catalog(marker: Type, ty: Type) -> WireCatalog {
    WireCatalog {
        marker,
        views: WireViews::Copy(ty),
    }
}
