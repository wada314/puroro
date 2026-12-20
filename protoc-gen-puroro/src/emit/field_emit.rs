//! Field facts quoted by the message and oneof renderers.
//!
//! [`emit_member`] turns a [`crate::field_kind::MessageMember`] into owned
//! `quote!` inputs. Rendering those inputs into items lives in
//! [`super::message`].

use super::context::MessageEmitContext;
use super::defaults;
use super::docs;
use super::oneof::{OneofEmit, OneofVariantEmit};
use super::type_path::{fqn_to_enum_root_path, fqn_to_message_root_path};
use crate::default_value::CustomDefault;
use crate::descriptor::features::EnumType;
use crate::error::{Error, Result};
use crate::field_kind::{
    FieldKind, MessageMember, PlannedField, PlannedLayout, PlannedOneof, PlannedPresence,
    RepeatedEncodingKind, ResolvedChildParse, StringCatalogMarker, WireTypeKind,
};
use crate::proto_ident::{ProtoIdent, RustIdentKind};
use ::proc_macro2::{Ident, TokenStream};
use ::quote::{format_ident, quote};
use ::syn::{Attribute, Item, Lifetime, Type, parse_quote};

pub(super) enum FieldEmit {
    Singular(Box<ScalarEmit>),
    Repeated(Box<RepeatedEmit>),
    Map(Box<MapEmit>),
    Oneof(Box<OneofEmit>),
}

/// Owned per-field facts needed for `quote!` (avoids borrowing `MessageFieldPlan`).
pub(super) struct ScalarEmit {
    /// Struct / accessor ident — `title`, `r#type`.
    pub(super) name: Ident,
    /// Protobuf field identity — `"title"` (for `title_mut`, `clear_title`, visit keys).
    pub(super) proto_name: ProtoIdent,
    /// Proto comments as `#[doc = …]` (`None` when absent).
    pub(super) doc: Option<Attribute>,
    /// Companion const ident — `FIELD_TITLE`.
    pub(super) field_const: Ident,
    /// Proto field number — `1`.
    pub(super) number: u32,
    /// `T` type arg — `::puroro_rt::ProtoInt32`, `ProtoString`, `ProtoEnum<Status, Open>`.
    pub(super) marker: Type,
    /// `P` type arg — `Implicit`, `Explicit<{ task::BIT_TITLE }>`, `Message`.
    pub(super) presence_ty: Type,
    /// `L` type arg. `None` omits it (`Inline` default). `Some(Inline)` when a
    /// custom `D` must follow. Also `BitPacked<{ task::BIT_DONE_VALUE }>`,
    /// `InlineOrHeap<{ task::BIT_TITLE_SSO }>`.
    pub(super) layout_ty: Option<Type>,
    /// Presence-bit const and index — `Some((BIT_TITLE, 0))`; `None` if Implicit / Message.
    pub(super) presence_bit: Option<(Ident, usize)>,
    /// Value / SSO-heap bit — `Some((BIT_DONE_VALUE, 1))`, `Some((BIT_TITLE_SSO, 2))`;
    /// `None` if the payload is a normal `Inline` field.
    pub(super) value_bit: Option<(Ident, usize)>,
    /// `validate_required` — `LegacyRequired` scalars and inlined required messages.
    pub(super) required: bool,
    /// Non-type-zero `[default = …]` (`MaxRetriesDefault` + `HasDefault` items).
    pub(super) custom_default: Option<(CustomDefault, Vec<Item>)>,
    /// Variant-specific accessor and nested-validation facts.
    pub(super) kind: SingularKind,
}

pub(super) struct RepeatedEmit {
    /// Struct / accessor ident — `tag_ids`, `labels`.
    pub(super) name: Ident,
    /// Protobuf field identity — `"tag_ids"`.
    pub(super) proto_name: ProtoIdent,
    /// Proto comments as `#[doc = …]` (`None` when absent).
    pub(super) doc: Option<Attribute>,
    /// Companion const ident — `FIELD_TAG_IDS`.
    pub(super) field_const: Ident,
    /// Proto field number — `6`.
    pub(super) number: u32,
    /// Element marker — `::puroro_rt::ProtoInt32`, `ProtoString`, `ProtoMessage<Address<A>>`.
    pub(super) marker: Type,
    /// Encoding param — `::puroro_rt::Packed` or `Expanded`.
    pub(super) encoding_ty: Type,
    /// Slice vs `RepeatedStringMut` / `RepeatedBytesMut`.
    pub(super) style: RepeatedAccessorStyle,
    /// `as_slice` element — `i32`, `Address<A>`, `impl Deref<Target = str>`.
    pub(super) slice_elem_ty: Type,
    /// Whether elements are nested messages that may contain `LEGACY_REQUIRED` fields.
    pub(super) validate_nested: bool,
}

pub(super) struct MapEmit {
    /// Struct / accessor ident — `attrs`.
    pub(super) name: Ident,
    /// Protobuf field identity — `"attrs"`.
    pub(super) proto_name: ProtoIdent,
    /// Proto comments as `#[doc = …]` (`None` when absent).
    pub(super) doc: Option<Attribute>,
    /// Companion const ident — `FIELD_ATTRS`.
    pub(super) field_const: Ident,
    /// Proto field number — `10`.
    pub(super) number: u32,
    /// Key marker — `::puroro_rt::ProtoString`, `ProtoInt32`.
    pub(super) key_marker: Type,
    /// Value marker — `::puroro_rt::ProtoInt32`, `ProtoMessage<Address<A>>`.
    pub(super) value_marker: Type,
    /// `MapRef` / `MapMut` key — `str`, `i32`, `bool`.
    pub(super) key_view: Type,
    /// `MapRef` value view — `i32`, `str`, `Address<A>`.
    pub(super) value_view: Type,
    /// Pin `MutTarget` for string / bytes values — `::puroro::String<A>`, `Vec<u8, A>`.
    pub(super) mut_target: Option<Type>,
    /// Whether map values are nested messages that may contain `LEGACY_REQUIRED` fields.
    pub(super) validate_nested: bool,
}

#[derive(Clone, Copy)]
pub(super) enum RepeatedAccessorStyle {
    /// `&[T]` + `values_mut()` → `Vec<T, A>`.
    Slice,
    /// `repeated string` — `RepeatedStringMut`.
    String,
    /// `repeated bytes` — `RepeatedBytesMut`.
    Bytes,
}

/// How a singular (non-message) `_mut` accessor is typed in generated code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SingularMutStyle {
    /// `impl DerefMut<Target = …>` using [`SingularKind`] / variant `mut_target`.
    DerefMut,
    /// `impl ::puroro::StringMut<A>` (SSO layout; hides `puroro-rt` mutator).
    SsoString,
    /// `impl ::puroro::BytesMut<A>` (SSO layout; hides `puroro-rt` mutator).
    SsoBytes,
}

impl SingularMutStyle {
    pub(super) fn from_layout(wire: &WireTypeKind<'_>, layout: &PlannedLayout) -> Self {
        match (wire, layout) {
            (WireTypeKind::String { utf8 }, PlannedLayout::InlineOrHeap { .. }) => {
                match StringCatalogMarker::from_utf8(*utf8) {
                    StringCatalogMarker::ProtoString => Self::SsoString,
                    StringCatalogMarker::ProtoStringUnchecked => Self::SsoBytes,
                }
            }
            (WireTypeKind::Bytes { .. }, PlannedLayout::InlineOrHeap { .. }) => Self::SsoBytes,
            _ => Self::DerefMut,
        }
    }

    /// Return type of `_mut` for lifetime `lt` (e.g. `'s`) and `mut_target`.
    pub(super) fn return_ty(self, lt: &Lifetime, mut_target: &Type) -> Type {
        match self {
            Self::SsoString => parse_quote! { impl ::puroro::StringMut<A> + #lt },
            Self::SsoBytes => parse_quote! { impl ::puroro::BytesMut<A> + #lt },
            Self::DerefMut => {
                parse_quote! { impl ::core::ops::DerefMut<Target = #mut_target> + #lt }
            }
        }
    }
}

/// Variant-specific accessor and nested-validation facts for a [`ScalarEmit`].
pub(super) enum SingularKind {
    /// Implicit-presence scalar / string / bytes (`.value()`).
    Value {
        /// IMPLICIT `.value()` return — e.g. `i32`, `&str`, `&[u8]`.
        implicit_ty: Type,
        /// `_mut` `DerefMut` target — e.g. `i32`, `::puroro::String<A>`, `Vec<u8, A>`.
        mut_target: Type,
        /// `_mut` return: `DerefMut` vs `StringMut` / `BytesMut` (SSO).
        mut_style: SingularMutStyle,
    },
    /// Explicit / legacy-required scalar / string / bytes, or any enum (`.optional()`).
    Optional {
        /// Payload inside `Optional<…>` — e.g. `i32`, `&'a str`, `MyEnum`.
        optional_ty: Type,
        /// `_mut` `DerefMut` target — e.g. `i32`, `::puroro::String<A>`, `Vec<u8, A>`.
        mut_target: Type,
        /// `_mut` return: `DerefMut` vs `StringMut` / `BytesMut` (SSO).
        mut_style: SingularMutStyle,
    },
    /// Singular nested message / group (`.get()`, `.get_mut()`, `set_*`).
    Message {
        /// Target type `T` in `foo(&self) -> Option<&T>` and `foo_mut(&mut self) -> &mut T` — e.g. `Child<A>` or `::puroro::Lazy<Child<A>>`.
        field_ty: Type,
        /// Concrete child message type accepted by `set_*` — e.g. `Child<A>`.
        child_ty: Type,
        /// Whether `field_ty` is wrapped in `::puroro::Lazy<Child<A>>`.
        is_lazy: bool,
        /// Whether `validate()` must recurse into this child when present.
        validate_nested: bool,
    },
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

impl FieldEmit {
    pub(super) fn name(&self) -> &Ident {
        match self {
            Self::Singular(f) => &f.name,
            Self::Repeated(f) => &f.name,
            Self::Map(f) => &f.name,
            Self::Oneof(o) => &o.name,
        }
    }

    pub(super) fn proto_name(&self) -> &ProtoIdent {
        match self {
            Self::Singular(f) => &f.proto_name,
            Self::Repeated(f) => &f.proto_name,
            Self::Map(f) => &f.proto_name,
            Self::Oneof(o) => &o.proto_name,
        }
    }

    pub(super) fn name_str(&self) -> &str {
        self.proto_name().as_str()
    }

    /// Companion `FIELD_*` ident. `None` for a oneof slot — the slot has no
    /// field number; each variant has its own const (see [`render_field_consts`]).
    pub(super) fn field_const(&self) -> Option<&Ident> {
        match self {
            Self::Singular(f) => Some(&f.field_const),
            Self::Repeated(f) => Some(&f.field_const),
            Self::Map(f) => Some(&f.field_const),
            Self::Oneof(_) => None,
        }
    }

    pub(super) fn new_in_ctor(&self) -> TokenStream {
        match self {
            Self::Singular(_) => quote! { ::puroro_rt::SingularField::new_in },
            Self::Repeated(_) => quote! { ::puroro_rt::RepeatedField::new_in },
            Self::Map(_) => quote! { ::puroro_rt::MapField::new_in },
            Self::Oneof(_) => quote! { ::puroro_rt::OneofSlot::new_in },
        }
    }
}

pub(super) fn emit_member<'a>(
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
        } => FieldEmit::Singular(Box::new(emit_scalar(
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

    let plan = plan_singular(wire, layout, custom_default.as_ref(), SingularSite::Oneof)?;
    let validate_nested = wire
        .as_nested_message()
        .is_some_and(|m| ctx.global.required.may_have_required(m));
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
        marker: plan.marker,
        layout_ty: plan.layout_ty,
        value_bit: plan.value_bit,
        is_bool: matches!(wire, WireTypeKind::Bool),
        mut_style: plan.mut_style,
        mut_target: plan.mut_target,
        optional_ty: plan.optional_ty,
        custom_default: plan.custom_default,
        validate_nested,
        is_message: wire.is_nested_message(),
    })
}

fn emit_repeated<'a>(
    field: &PlannedField<'a>,
    wire: &WireTypeKind<'a>,
    encoding: RepeatedEncodingKind,
    ctx: &MessageEmitContext<'_, 'a>,
) -> Result<RepeatedEmit> {
    let name_ident = field.name().to_ident(RustIdentKind::Field)?;
    let name = field.name();
    let field_const = field.field_const();
    let number = field.number();
    let encoding_ty: Type = match encoding {
        RepeatedEncodingKind::Packed => parse_quote! { ::puroro_rt::Packed },
        RepeatedEncodingKind::Expanded => parse_quote! { ::puroro_rt::Expanded },
    };
    let catalog = wire_catalog(wire)?;
    let style = match wire {
        WireTypeKind::String { utf8 } => match StringCatalogMarker::from_utf8(*utf8) {
            StringCatalogMarker::ProtoString => RepeatedAccessorStyle::String,
            StringCatalogMarker::ProtoStringUnchecked => RepeatedAccessorStyle::Bytes,
        },
        WireTypeKind::Bytes { .. } => RepeatedAccessorStyle::Bytes,
        _ => RepeatedAccessorStyle::Slice,
    };
    let marker = catalog.marker;
    let slice_elem_ty = catalog.views.slice_elem;
    let validate_nested = wire
        .as_nested_message()
        .is_some_and(|m| ctx.global.required.may_have_required(m));

    Ok(RepeatedEmit {
        name: name_ident,
        proto_name: name.clone(),
        doc: docs::doc_attr(field.field().comments()),
        field_const: field_const.clone(),
        number: number as u32,
        marker,
        encoding_ty,
        style,
        slice_elem_ty,
        validate_nested,
    })
}

fn emit_map<'a>(
    field: &PlannedField<'a>,
    key: &WireTypeKind<'a>,
    value: &WireTypeKind<'a>,
    ctx: &MessageEmitContext<'_, 'a>,
) -> Result<MapEmit> {
    let name_ident = field.name().to_ident(RustIdentKind::Field)?;
    let name = field.name();
    let field_const = field.field_const();
    let number = field.number();
    // `plan_map_field` already rejected illegal keys via `is_legal_map_key()`.
    let key_wire = wire_catalog(key)?;
    let key_view = key_wire.views.map_value;
    let key_marker = key_wire.marker;
    let value_wire = wire_catalog(value)?;
    let value_marker = value_wire.marker;
    let value_view = value_wire.views.map_value;
    let validate_nested = value
        .as_nested_message()
        .is_some_and(|m| ctx.global.required.may_have_required(m));
    Ok(MapEmit {
        name: name_ident,
        proto_name: name.clone(),
        doc: docs::doc_attr(field.field().comments()),
        field_const: field_const.clone(),
        number: number as u32,
        key_marker,
        value_marker,
        key_view,
        value_view,
        mut_target: value_wire.views.map_value_mut,
        validate_nested,
    })
}

fn emit_scalar<'a>(
    field: &PlannedField<'a>,
    wire: &WireTypeKind<'a>,
    presence: &PlannedPresence,
    layout: &PlannedLayout,
    custom_default: Option<&CustomDefault>,
    ctx: &MessageEmitContext<'_, 'a>,
) -> Result<ScalarEmit> {
    let name_ident = field.name().to_ident(RustIdentKind::Field)?;
    let companion = &ctx.companion;
    let name = field.name();
    let field_const = field.field_const();
    let number = field.number();
    let is_required = matches!(presence, PlannedPresence::LegacyRequired { .. })
        || (matches!(presence, PlannedPresence::Message) && field.field().is_legacy_required());
    let (presence_ty, presence_bit) = match presence {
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
                "emit_scalar on oneof field `{}`",
                field.name()
            )));
        }
    };

    let plan = plan_singular(
        wire,
        layout,
        custom_default,
        SingularSite::Field { companion },
    )?;

    let (marker, kind) = match (wire, presence) {
        (WireTypeKind::Message(child) | WireTypeKind::Group(child), _) => {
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
            let child_ty = plan.mut_target;
            let (marker, field_ty) = if is_lazy {
                let lazy_ty: Type = parse_quote! { ::puroro::Lazy<#child_ty> };
                let marker: Type = parse_quote! { ::puroro_rt::ProtoMessage<#lazy_ty> };
                (marker, lazy_ty)
            } else {
                (plan.marker, child_ty.clone())
            };
            (
                marker,
                SingularKind::Message {
                    field_ty,
                    child_ty,
                    is_lazy,
                    validate_nested: ctx.global.required.may_have_required(child),
                },
            )
        }
        (_, PlannedPresence::Explicit { .. } | PlannedPresence::LegacyRequired { .. })
        | (WireTypeKind::Enum { .. }, _) => (
            plan.marker,
            SingularKind::Optional {
                optional_ty: plan.optional_ty,
                mut_target: plan.mut_target,
                mut_style: plan.mut_style,
            },
        ),
        (_, PlannedPresence::Implicit) => (
            plan.marker,
            SingularKind::Value {
                implicit_ty: plan.implicit_ty,
                mut_target: plan.mut_target,
                mut_style: plan.mut_style,
            },
        ),
        (_, PlannedPresence::Message | PlannedPresence::Oneof) => {
            return Err(Error::internal(format!(
                "non-message field `{}` has unexpected presence {presence:?}",
                field.name()
            )));
        }
    };

    Ok(ScalarEmit {
        name: name_ident,
        proto_name: name.clone(),
        doc: docs::doc_attr(field.field().comments()),
        field_const: field_const.clone(),
        number: number as u32,
        marker,
        presence_ty,
        layout_ty: plan.layout_ty,
        presence_bit,
        value_bit: plan.value_bit,
        required: is_required,
        custom_default: plan.custom_default,
        kind,
    })
}

/// Message field versus oneof variant. The planning steps match; the module
/// that owns `BIT_*` does not.
#[derive(Clone, Copy)]
enum SingularSite<'a> {
    /// Field on the message impl. Paths are `#companion::BIT_*`.
    Field { companion: &'a Ident },
    /// Variant inside `mod <oneof>`. Paths are `super::BIT_*`.
    Oneof,
}

/// Facts shared by [`emit_scalar`] and [`emit_oneof_variant`] after wire and
/// layout resolution.
struct SingularPlan {
    layout_ty: Option<Type>,
    value_bit: Option<(Ident, usize)>,
    marker: Type,
    mut_target: Type,
    implicit_ty: Type,
    optional_ty: Type,
    custom_default: Option<(CustomDefault, Vec<Item>)>,
    mut_style: SingularMutStyle,
}

fn plan_singular(
    wire: &WireTypeKind<'_>,
    layout: &PlannedLayout,
    custom_default: Option<&CustomDefault>,
    site: SingularSite<'_>,
) -> Result<SingularPlan> {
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

    Ok(SingularPlan {
        layout_ty,
        value_bit,
        marker: catalog.marker,
        mut_target: catalog.views.mut_target,
        implicit_ty: catalog.views.implicit,
        optional_ty: catalog.views.optional,
        custom_default: match custom_default {
            Some(custom) => Some((custom.clone(), defaults::render_marker_item(custom, wire)?)),
            None => None,
        },
        mut_style: SingularMutStyle::from_layout(wire, layout),
    })
}

/// Catalog marker plus the Rust types quoted into generated signatures.
///
/// One arm owns both so a new [`WireTypeKind`] cannot update the marker and
/// leave the signature types behind (or the other way around). Copyable
/// scalars share one Rust type across several markers via [`copy_catalog`].
struct WireCatalog {
    marker: Type,
    views: WireViews,
}

fn copy_catalog(marker: Type, ty: Type) -> WireCatalog {
    WireCatalog {
        marker,
        views: copy_views(ty),
    }
}

fn wire_catalog(wire: &WireTypeKind<'_>) -> Result<WireCatalog> {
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
        WireTypeKind::String { utf8 } => match StringCatalogMarker::from_utf8(*utf8) {
            StringCatalogMarker::ProtoString => WireCatalog {
                marker: parse_quote! { ::puroro_rt::ProtoString },
                views: string_views(),
            },
            StringCatalogMarker::ProtoStringUnchecked => WireCatalog {
                marker: parse_quote! { ::puroro_rt::ProtoStringUnchecked },
                views: len_bytes_views(),
            },
        },
        WireTypeKind::Bytes { .. } => WireCatalog {
            marker: parse_quote! { ::puroro_rt::ProtoBytes },
            views: len_bytes_views(),
        },
        WireTypeKind::Enum { ty, openness } => {
            let path = fqn_to_enum_root_path(ty)?;
            let kind: Type = match openness {
                EnumType::Open => parse_quote! { ::puroro_rt::Open },
                EnumType::Closed => parse_quote! { ::puroro_rt::Closed },
            };
            WireCatalog {
                marker: parse_quote! { ::puroro_rt::ProtoEnum<#path, #kind> },
                views: copy_views(parse_quote! { #path }),
            }
        }
        WireTypeKind::Message(m) | WireTypeKind::Group(m) => {
            let path = fqn_to_message_root_path(m)?;
            let ty: Type = parse_quote! { #path<A> };
            let marker_path: Type = if wire.is_group() {
                parse_quote! { ::puroro_rt::ProtoGroup }
            } else {
                parse_quote! { ::puroro_rt::ProtoMessage }
            };
            WireCatalog {
                marker: parse_quote! { #marker_path<#ty> },
                views: WireViews {
                    implicit: parse_quote! { () },
                    optional: parse_quote! { () },
                    mut_target: ty.clone(),
                    slice_elem: ty.clone(),
                    map_value: ty,
                    map_value_mut: None,
                },
            }
        }
    })
}

/// Rust types projected from a proto wire kind for generated signatures.
struct WireViews {
    implicit: Type,
    optional: Type,
    mut_target: Type,
    /// Repeated `as_slice` element (`i32`, `impl Deref<Target = str>`, …).
    slice_elem: Type,
    /// Map value view (`i32`, `str`, `Address<A>`, …).
    map_value: Type,
    /// `MutTarget` pin for map string / bytes values.
    map_value_mut: Option<Type>,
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
