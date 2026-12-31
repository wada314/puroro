//! Lower [`crate::field_kind::MessageMember`] plans into owned emit IR.

use super::wire::{WireCatalog, wire_catalog};
use super::{
    FieldEmit, MapEmit, OneofEmit, OneofVariantEmit, OneofVariantKind, RepeatedAccessorStyle,
    RepeatedEmit, SingularEmit, SingularKind, SingularMutStyle,
};
use crate::default_value::CustomDefault;
use crate::emit::context::MessageEmitContext;
use crate::emit::{defaults, docs};
use crate::error::{Error, Result};
use crate::field_kind::{
    FieldKind, MessageMember, PlannedField, PlannedLayout, PlannedOneof, PlannedPresence,
    RepeatedEncodingKind, ResolvedChildParse, StringCatalogMarker, WireTypeKind,
};
use crate::proto_ident::RustIdentKind;
use crate::resolved::Message;
use ::proc_macro2::{Ident, TokenStream};
use ::quote::{format_ident, quote};
use ::syn::{Item, Type, parse_quote};

pub(in crate::emit) fn emit_member<'a>(
    member: &MessageMember<'a>,
    ctx: &MessageEmitContext<'_, 'a>,
) -> Result<FieldEmit> {
    match member {
        MessageMember::Oneof(o) => Ok(FieldEmit::Oneof(Box::new(emit_oneof(o, ctx)?))),
        MessageMember::Field(field) => emit_field(field, ctx),
    }
}

fn emit_oneof<'a>(o: &PlannedOneof<'a>, ctx: &MessageEmitContext<'_, 'a>) -> Result<OneofEmit> {
    let name = o.name().to_ident(RustIdentKind::Field)?;
    let mod_name = o.name().to_ident(RustIdentKind::Module)?;
    if o.variants().is_empty() {
        return Err(Error::Codegen(format!(
            "oneof `{}` has no variants",
            o.name()
        )));
    }
    let variants = o
        .variants()
        .iter()
        .enumerate()
        .map(|(i, field)| emit_oneof_variant(field, i, ctx))
        .collect::<Result<Vec<_>>>()?;
    let shape_name = o.name().to_ident(RustIdentKind::Type)?;
    let value_name = o
        .name()
        .with_suffix("Value")
        .to_ident(RustIdentKind::Type)?;
    let case_name = o.name().with_suffix("Case").to_ident(RustIdentKind::Type)?;
    let storage_name = o
        .name()
        .with_suffix("Storage")
        .to_ident(RustIdentKind::Type)?;
    Ok(OneofEmit {
        mod_name,
        name,
        proto_name: o.name().clone(),
        doc: docs::doc_attr(o.comments()),
        shape_name,
        value_name,
        case_name,
        storage_name,
        variants,
    })
}

fn emit_field<'a>(field: &PlannedField<'a>, ctx: &MessageEmitContext<'_, 'a>) -> Result<FieldEmit> {
    Ok(match field.kind() {
        FieldKind::Map { key, value } => {
            FieldEmit::Map(Box::new(emit_map(field, key, value, ctx)?))
        }
        FieldKind::Repeated { wire, encoding } => {
            FieldEmit::Repeated(Box::new(emit_repeated(field, wire, *encoding, ctx)?))
        }
        FieldKind::Singular {
            wire,
            presence,
            layout,
            custom_default,
        } => FieldEmit::Singular(Box::new(emit_singular(
            field,
            wire,
            presence,
            layout,
            custom_default.as_ref(),
            ctx,
        )?)),
    })
}

fn emit_oneof_variant<'a>(
    field: &PlannedField<'a>,
    index: usize,
    ctx: &MessageEmitContext<'_, 'a>,
) -> Result<OneofVariantEmit> {
    let name = field.name().to_ident(RustIdentKind::Method)?;
    let FieldKind::Singular {
        wire,
        presence: PlannedPresence::Oneof,
        layout,
        custom_default,
    } = field.kind()
    else {
        return Err(Error::internal(format!(
            "oneof variant `{}` is not a oneof singular",
            field.name()
        )));
    };

    let common =
        resolve_singular_common(wire, layout, custom_default.as_ref(), SingularSite::Oneof)?;
    let kind = match wire {
        WireTypeKind::Message(child) | WireTypeKind::Group(child) => {
            let child_ty = common.catalog.views.into_message_ty().ok_or_else(|| {
                Error::internal(format!(
                    "oneof message variant `{}` has no message type",
                    field.name()
                ))
            })?;
            OneofVariantKind::Message {
                child_ty,
                validate_nested: ctx.global.required.may_have_required(child),
            }
        }
        _ => {
            let borrows_self = common.catalog.views.borrows_self();
            let ref_ty = common.catalog.views.optional_ty().ok_or_else(|| {
                Error::internal(format!(
                    "oneof value variant `{}` has no ref type",
                    field.name()
                ))
            })?;
            let option_ty = common.catalog.views.implicit_ty().ok_or_else(|| {
                Error::internal(format!(
                    "oneof value variant `{}` has no option type",
                    field.name()
                ))
            })?;
            let mut_target = common.catalog.views.into_mut_target().ok_or_else(|| {
                Error::internal(format!(
                    "oneof value variant `{}` has no mut target type",
                    field.name()
                ))
            })?;
            OneofVariantKind::Value {
                ref_ty,
                option_ty: Box::new(option_ty),
                borrows_self,
                mut_target: Box::new(mut_target),
                mut_style: common.mut_style,
            }
        }
    };
    let variant_name = field.name().to_ident(RustIdentKind::Type)?;
    let field_alias = field
        .name()
        .with_suffix("Field")
        .to_ident(RustIdentKind::Type)?;
    Ok(OneofVariantEmit {
        name,
        proto_name: field.name().clone(),
        doc: docs::doc_attr(field.field().comments()),
        variant_name,
        type_param: format_ident!("T{index}"),
        field_alias,
        field_const: field.field_const().clone(),
        number: field.number() as u32,
        marker: common.catalog.marker,
        layout_ty: common.layout_ty,
        value_bit: common.value_bit,
        is_bool: matches!(wire, WireTypeKind::Bool),
        custom_default: common.custom_default,
        kind,
    })
}

fn emit_repeated<'a>(
    field: &PlannedField<'a>,
    wire: &WireTypeKind<'a>,
    encoding: RepeatedEncodingKind,
    ctx: &MessageEmitContext<'_, 'a>,
) -> Result<RepeatedEmit> {
    let name_ident = field.name().to_ident(RustIdentKind::Field)?;
    let encoding_ty: Type = match encoding {
        RepeatedEncodingKind::Packed => parse_quote! { ::puroro_rt::Packed },
        RepeatedEncodingKind::Expanded => parse_quote! { ::puroro_rt::Expanded },
    };
    let catalog = wire_catalog(wire)?;
    let style = repeated_accessor_style(wire);
    let validate_nested = needs_nested_validate(wire, ctx);

    Ok(RepeatedEmit {
        name: name_ident,
        proto_name: field.name().clone(),
        doc: docs::doc_attr(field.field().comments()),
        field_const: field.field_const().clone(),
        number: field.number() as u32,
        marker: catalog.marker,
        encoding_ty,
        style,
        slice_elem_ty: catalog.views.into_slice_elem(),
        validate_nested,
    })
}

fn repeated_accessor_style(wire: &WireTypeKind<'_>) -> RepeatedAccessorStyle {
    match wire {
        WireTypeKind::String { utf8 } => match StringCatalogMarker::from_utf8(*utf8) {
            StringCatalogMarker::ProtoString => RepeatedAccessorStyle::String,
            StringCatalogMarker::ProtoStringUnchecked => RepeatedAccessorStyle::Bytes,
        },
        WireTypeKind::Bytes { .. } => RepeatedAccessorStyle::Bytes,
        _ => RepeatedAccessorStyle::Slice,
    }
}

fn emit_map<'a>(
    field: &PlannedField<'a>,
    key: &WireTypeKind<'a>,
    value: &WireTypeKind<'a>,
    ctx: &MessageEmitContext<'_, 'a>,
) -> Result<MapEmit> {
    let name_ident = field.name().to_ident(RustIdentKind::Field)?;
    // `plan_map_field` already rejected illegal keys via `is_legal_map_key()`.
    let key_wire = wire_catalog(key)?;
    let value_wire = wire_catalog(value)?;
    let validate_nested = needs_nested_validate(value, ctx);
    let mut_target = value_wire.views.map_value_mut();

    Ok(MapEmit {
        name: name_ident,
        proto_name: field.name().clone(),
        doc: docs::doc_attr(field.field().comments()),
        field_const: field.field_const().clone(),
        number: field.number() as u32,
        key_marker: key_wire.marker,
        value_marker: value_wire.marker,
        key_view: key_wire.views.into_map_value(),
        value_view: value_wire.views.into_map_value(),
        mut_target,
        validate_nested,
    })
}

fn emit_singular<'a>(
    field: &PlannedField<'a>,
    wire: &WireTypeKind<'a>,
    presence: &PlannedPresence,
    layout: &PlannedLayout,
    custom_default: Option<&CustomDefault>,
    ctx: &MessageEmitContext<'_, 'a>,
) -> Result<SingularEmit> {
    let name_ident = field.name().to_ident(RustIdentKind::Field)?;
    let companion = &ctx.companion;
    let presence_plan = resolve_presence(field, presence, companion)?;
    let common = resolve_singular_common(
        wire,
        layout,
        custom_default,
        SingularSite::Field { companion },
    )?;
    let (marker, kind) = resolve_singular_kind(
        field,
        wire,
        presence,
        common.catalog,
        common.mut_style,
        common.custom_default.is_some(),
        ctx,
    )?;

    Ok(SingularEmit {
        name: name_ident,
        proto_name: field.name().clone(),
        doc: docs::doc_attr(field.field().comments()),
        field_const: field.field_const().clone(),
        number: field.number() as u32,
        marker,
        presence_ty: presence_plan.ty,
        layout_ty: common.layout_ty,
        presence_bit: presence_plan.bit,
        value_bit: common.value_bit,
        required: presence_plan.is_required,
        custom_default: common.custom_default,
        kind,
    })
}

struct PresencePlan {
    ty: Type,
    bit: Option<(Ident, usize)>,
    is_required: bool,
}

fn resolve_presence(
    field: &PlannedField<'_>,
    presence: &PlannedPresence,
    companion: &Ident,
) -> Result<PresencePlan> {
    let is_required = matches!(presence, PlannedPresence::LegacyRequired { .. })
        || (matches!(presence, PlannedPresence::Message) && field.field().is_legacy_required());
    let (ty, bit) = match presence {
        PlannedPresence::Implicit => (parse_quote! { ::puroro_rt::Implicit }, None),
        PlannedPresence::Explicit { bit, bit_const } => {
            let ident = bit_const.clone();
            (
                parse_quote! { ::puroro_rt::Explicit<{ #companion::#ident }> },
                Some((ident, *bit)),
            )
        }
        PlannedPresence::LegacyRequired { bit, bit_const } => {
            let ident = bit_const.clone();
            (
                parse_quote! { ::puroro_rt::LegacyRequired<{ #companion::#ident }> },
                Some((ident, *bit)),
            )
        }
        PlannedPresence::Message => (parse_quote! { ::puroro_rt::Message }, None),
        PlannedPresence::Oneof => {
            return Err(Error::internal(format!(
                "emit_singular on oneof field `{}`",
                field.name()
            )));
        }
    };
    Ok(PresencePlan {
        ty,
        bit,
        is_required,
    })
}

fn resolve_singular_kind<'a>(
    field: &PlannedField<'a>,
    wire: &WireTypeKind<'a>,
    presence: &PlannedPresence,
    catalog: WireCatalog,
    mut_style: SingularMutStyle,
    has_custom_default: bool,
    ctx: &MessageEmitContext<'_, 'a>,
) -> Result<(Type, SingularKind)> {
    match (wire, presence) {
        (WireTypeKind::Message(child) | WireTypeKind::Group(child), _) => {
            resolve_singular_message_kind(field, wire, child, catalog, ctx)
        }
        (_, PlannedPresence::Explicit { .. } | PlannedPresence::LegacyRequired { .. }) => {
            if has_custom_default {
                let borrows_self = catalog.views.borrows_self();
                let optional_ty = catalog.views.optional_ty().ok_or_else(|| {
                    Error::internal(format!(
                        "non-message field `{}` has no optional type",
                        field.name()
                    ))
                })?;
                let mut_target = catalog.views.into_mut_target().ok_or_else(|| {
                    Error::internal(format!(
                        "non-message field `{}` has no mut target type",
                        field.name()
                    ))
                })?;
                Ok((
                    catalog.marker,
                    SingularKind::Optional {
                        optional_ty,
                        borrows_self,
                        mut_target,
                        mut_style,
                    },
                ))
            } else {
                let option_ty = catalog.views.implicit_ty().ok_or_else(|| {
                    Error::internal(format!(
                        "non-message field `{}` has no option type",
                        field.name()
                    ))
                })?;
                let mut_target = catalog.views.into_mut_target().ok_or_else(|| {
                    Error::internal(format!(
                        "non-message field `{}` has no mut target type",
                        field.name()
                    ))
                })?;
                Ok((
                    catalog.marker,
                    SingularKind::Option {
                        option_ty,
                        mut_target,
                        mut_style,
                    },
                ))
            }
        }
        (_, PlannedPresence::Implicit) => {
            let implicit_ty = catalog.views.implicit_ty().ok_or_else(|| {
                Error::internal(format!(
                    "non-message field `{}` has no implicit type",
                    field.name()
                ))
            })?;
            let mut_target = catalog.views.into_mut_target().ok_or_else(|| {
                Error::internal(format!(
                    "non-message field `{}` has no mut target type",
                    field.name()
                ))
            })?;
            Ok((
                catalog.marker,
                SingularKind::Value {
                    implicit_ty,
                    mut_target,
                    mut_style,
                },
            ))
        }
        (_, PlannedPresence::Message | PlannedPresence::Oneof) => Err(Error::internal(format!(
            "non-message field `{}` has unexpected presence {presence:?}",
            field.name()
        ))),
    }
}

fn resolve_singular_message_kind<'a>(
    field: &PlannedField<'a>,
    wire: &WireTypeKind<'a>,
    child: &'a Message<'a>,
    catalog: WireCatalog,
    ctx: &MessageEmitContext<'_, 'a>,
) -> Result<(Type, SingularKind)> {
    let is_lazy = match (wire, field.child_parse()) {
        (WireTypeKind::Group(_), ResolvedChildParse::Lazy) => {
            return Err(Error::internal(format!(
                "group field `{}` cannot use Lazy<M>",
                field.name()
            )));
        }
        (WireTypeKind::Message(_), ResolvedChildParse::Lazy) => true,
        _ => false,
    };
    let child_ty = catalog.views.into_message_ty().ok_or_else(|| {
        Error::internal(format!(
            "message field `{}` has no message type",
            field.name()
        ))
    })?;
    let (marker, field_ty) = if is_lazy {
        let lazy_ty: Type = parse_quote! { ::puroro::Lazy<#child_ty> };
        let marker: Type = parse_quote! { ::puroro_rt::ProtoMessage<#lazy_ty> };
        (marker, lazy_ty)
    } else {
        (catalog.marker, child_ty.clone())
    };
    Ok((
        marker,
        SingularKind::Message {
            field_ty,
            child_ty,
            is_lazy,
            validate_nested: ctx.global.required.may_have_required(child),
        },
    ))
}

fn needs_nested_validate<'a>(wire: &WireTypeKind<'a>, ctx: &MessageEmitContext<'_, 'a>) -> bool {
    wire.as_nested_message()
        .is_some_and(|m| ctx.global.required.may_have_required(m))
}

fn singular_mut_style(wire: &WireTypeKind<'_>, layout: &PlannedLayout) -> SingularMutStyle {
    match (wire, layout) {
        (WireTypeKind::String { utf8 }, PlannedLayout::InlineOrHeap { .. }) => {
            match StringCatalogMarker::from_utf8(*utf8) {
                StringCatalogMarker::ProtoString => SingularMutStyle::SsoString,
                StringCatalogMarker::ProtoStringUnchecked => SingularMutStyle::SsoBytes,
            }
        }
        (WireTypeKind::Bytes { .. }, PlannedLayout::InlineOrHeap { .. }) => {
            SingularMutStyle::SsoBytes
        }
        _ => SingularMutStyle::DerefMut,
    }
}

/// Message field versus oneof variant. The resolution steps match; the module
/// that owns `BIT_*` does not.
#[derive(Clone, Copy)]
enum SingularSite<'a> {
    /// Field on the message impl. Paths are `#companion::BIT_*`.
    Field { companion: &'a Ident },
    /// Variant inside `mod <oneof>`. Paths are `super::BIT_*`.
    Oneof,
}

/// Facts shared by [`emit_singular`] and [`emit_oneof_variant`] after wire and
/// layout resolution.
struct SingularCommon {
    layout_ty: Option<Type>,
    value_bit: Option<(Ident, usize)>,
    catalog: WireCatalog,
    custom_default: Option<(CustomDefault, Vec<Item>)>,
    mut_style: SingularMutStyle,
}

fn resolve_singular_common(
    wire: &WireTypeKind<'_>,
    layout: &PlannedLayout,
    custom_default: Option<&CustomDefault>,
    site: SingularSite<'_>,
) -> Result<SingularCommon> {
    let (layout_ty, value_bit) = planned_layout_ty(
        layout,
        |ident| match site {
            // Oneof modules sit under the companion, so bits are `super::`.
            SingularSite::Field { companion } => quote! { #companion::#ident },
            SingularSite::Oneof => quote! { super::#ident },
        },
        custom_default.is_some(),
    );

    let catalog = wire_catalog(wire)?;
    let custom_default = match custom_default {
        Some(custom) => Some((custom.clone(), defaults::render_marker_item(custom, wire)?)),
        None => None,
    };

    Ok(SingularCommon {
        layout_ty,
        value_bit,
        catalog,
        custom_default,
        mut_style: singular_mut_style(wire, layout),
    })
}

/// `L` type argument for a planned layout. `bit_path` is `companion::BIT_*` or `super::BIT_*`.
fn planned_layout_ty(
    layout: &PlannedLayout,
    bit_path: impl Fn(&Ident) -> TokenStream,
    emit_inline: bool,
) -> (Option<Type>, Option<(Ident, usize)>) {
    match layout {
        PlannedLayout::Inline => (
            emit_inline.then(|| parse_quote! { ::puroro_rt::Inline }),
            None,
        ),
        PlannedLayout::Boxed => (Some(parse_quote! { ::puroro_rt::Boxed }), None),
        PlannedLayout::BitPacked {
            value_bit,
            bit_const,
        } => {
            let ident = bit_const.clone();
            let path = bit_path(&ident);
            (
                Some(parse_quote! { ::puroro_rt::BitPacked<{ #path }> }),
                Some((ident, *value_bit)),
            )
        }
        PlannedLayout::InlineOrHeap {
            heap_bit,
            bit_const,
        } => {
            let ident = bit_const.clone();
            let path = bit_path(&ident);
            (
                Some(parse_quote! { ::puroro_rt::InlineOrHeap<{ #path }> }),
                Some((ident, *heap_bit)),
            )
        }
    }
}
