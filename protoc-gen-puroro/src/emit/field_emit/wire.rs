//! Projection from [`WireTypeKind`] to `puroro_rt` markers and Rust signature types.

use crate::descriptor::features::{EnumType, Utf8Validation};
use crate::emit::type_path::{fqn_to_enum_root_path, fqn_to_message_root_path};
use crate::error::Result;
use crate::field_kind::{StringCatalogMarker, WireTypeKind};
use crate::resolved::{Enum, Message};
use ::syn::{Type, parse_quote};

/// Catalog marker plus the Rust types quoted into generated signatures.
///
/// One arm owns both so a new [`WireTypeKind`] cannot update the marker and
/// leave the signature types behind (or the other way around). Copyable
/// scalars share one Rust type across several markers via [`copy_catalog`].
pub(super) struct WireCatalog {
    pub(super) marker: Type,
    pub(super) views: WireViews,
}

/// Rust types projected from a proto wire kind for generated signatures.
pub(super) struct WireViews {
    pub(super) implicit: Type,
    pub(super) optional: Type,
    pub(super) mut_target: Type,
    /// Repeated `as_slice` element (`i32`, `impl Deref<Target = str>`, …).
    pub(super) slice_elem: Type,
    /// Map value view (`i32`, `str`, `Address<A>`, …).
    pub(super) map_value: Type,
    /// `MutTarget` pin for map string / bytes values.
    pub(super) map_value_mut: Option<Type>,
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
            views: len_bytes_views(),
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
            views: string_views(),
        },
        StringCatalogMarker::ProtoStringUnchecked => WireCatalog {
            marker: parse_quote! { ::puroro_rt::ProtoStringUnchecked },
            views: len_bytes_views(),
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
        views: copy_views(parse_quote! { #path }),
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
        views: WireViews {
            implicit: parse_quote! { () },
            optional: parse_quote! { () },
            mut_target: ty.clone(),
            slice_elem: ty.clone(),
            map_value: ty,
            map_value_mut: None,
        },
    })
}

fn copy_catalog(marker: Type, ty: Type) -> WireCatalog {
    WireCatalog {
        marker,
        views: copy_views(ty),
    }
}

fn copy_views(ty: Type) -> WireViews {
    WireViews {
        implicit: ty.clone(),
        optional: ty.clone(),
        mut_target: ty.clone(),
        slice_elem: ty.clone(),
        map_value: ty,
        map_value_mut: None,
    }
}

fn string_views() -> WireViews {
    let owned: Type = parse_quote! { ::puroro::String<A> };
    WireViews {
        implicit: parse_quote! { &str },
        optional: parse_quote! { &'a str },
        mut_target: owned.clone(),
        slice_elem: parse_quote! { impl ::core::ops::Deref<Target = str> },
        map_value: parse_quote! { str },
        map_value_mut: Some(owned),
    }
}

fn len_bytes_views() -> WireViews {
    let owned: Type = parse_quote! { ::allocator_api2::vec::Vec<u8, A> };
    WireViews {
        implicit: parse_quote! { &[u8] },
        optional: parse_quote! { &'a [u8] },
        mut_target: owned.clone(),
        slice_elem: parse_quote! { impl ::core::ops::Deref<Target = [u8]> },
        map_value: parse_quote! { [u8] },
        map_value_mut: Some(owned),
    }
}
