//! Field emit IR definitions quoted by the message and oneof renderers.
//!
//! [`emit_member`] (in `lower`) turns a [`crate::field_kind::MessageMember`]
//! into owned `quote!` inputs using wire-catalog projections from [`wire`].
//! Rendering those inputs into items lives in [`super::message`] and
//! [`super::oneof`].

mod lower;
mod wire;

pub(super) use lower::emit_member;

use crate::default_value::CustomDefault;
use crate::field_kind::{PlannedLayout, StringCatalogMarker, WireTypeKind};
use crate::proto_ident::ProtoIdent;
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
use ::syn::{Attribute, Item, Lifetime, Type, parse_quote};

pub(super) enum FieldEmit {
    Singular(Box<SingularEmit>),
    Repeated(Box<RepeatedEmit>),
    Map(Box<MapEmit>),
    Oneof(Box<OneofEmit>),
}

/// Owned per-field facts needed for `quote!` (avoids borrowing `MessageFieldPlan`).
pub(super) struct SingularEmit {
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

/// Owned facts for one generated oneof group.
pub(super) struct OneofEmit {
    /// Struct / accessor ident — `kind`.
    pub(super) name: Ident,
    /// Protobuf oneof identity — `"kind"` (visit key, `kind_mut`, `clear_kind`).
    pub(super) proto_name: ProtoIdent,
    /// Proto comments as `#[doc = …]` (`None` when absent).
    pub(super) doc: Option<Attribute>,
    /// Companion submodule — `kind` (`mod kind { … }`).
    pub(super) mod_name: Ident,
    /// Shared / mut shape enum — `Kind`.
    pub(super) shape_name: Ident,
    /// Internal value enum — `KindValue`.
    pub(super) value_name: Ident,
    /// Discriminant enum — `KindCase`.
    pub(super) case_name: Ident,
    /// `OneofSlot` storage type — `KindStorage`.
    pub(super) storage_name: Ident,
    /// Proto fields in this oneof, in field-number order.
    pub(super) variants: Vec<OneofVariantEmit>,
}

/// One variant inside a oneof group.
pub(super) struct OneofVariantEmit {
    /// Accessor ident — `email`.
    pub(super) name: Ident,
    /// Protobuf field identity — `"email"` (`email_mut`).
    pub(super) proto_name: ProtoIdent,
    /// Proto comments as `#[doc = …]` (`None` when absent).
    pub(super) doc: Option<Attribute>,
    /// Enum variant ident — `Email` (`Kind::Email`, `KindCase::Email`).
    pub(super) variant_name: Ident,
    /// Shape type parameter — `T0`, `T1`.
    pub(super) type_param: Ident,
    /// `SingularField` alias in the oneof module — `EmailField`.
    pub(super) field_alias: Ident,
    /// Parent companion const — `FIELD_EMAIL`.
    pub(super) field_const: Ident,
    /// Proto field number — `3`.
    pub(super) number: u32,
    /// `T` type arg — `::puroro_rt::ProtoString`, `ProtoInt32`, `ProtoMessage<Address<A>>`.
    pub(super) marker: Type,
    /// `L` type arg. `None` omits it (`Inline` default). `Some(Inline)` when a
    /// custom `D` must follow. Also `BitPacked<{ super::BIT_DONE_VALUE }>`,
    /// `InlineOrHeap<{ super::BIT_EMAIL_SSO }>`.
    pub(super) layout_ty: Option<Type>,
    /// Bool value bit — `Some((BIT_FLAG_VALUE, 4))`; `None` otherwise.
    pub(super) value_bit: Option<(Ident, usize)>,
    /// Bool variant — value lives in a bit, not in the payload word.
    pub(super) is_bool: bool,
    /// Non-type-zero `[default = …]` (`EmailDefault` + `HasDefault` items).
    pub(super) custom_default: Option<(CustomDefault, Vec<Item>)>,
    /// Variant-specific accessor and nested-validation facts.
    pub(super) kind: OneofVariantKind,
}

impl OneofVariantEmit {
    pub(super) fn validate_nested(&self) -> bool {
        matches!(
            self.kind,
            OneofVariantKind::Message {
                validate_nested: true,
                ..
            }
        )
    }
}

/// Variant-specific accessor and nested-validation facts for a [`OneofVariantEmit`].
pub(super) enum OneofVariantKind {
    /// Non-message variant (`.optional()`, `.value_mut()`).
    Value {
        /// Optional view — `i32`, `&'a str`, `Status`.
        optional_ty: Type,
        /// `_mut` `DerefMut` target — `i32`, `::puroro::String<A>`, `Vec<u8, A>`.
        mut_target: Box<Type>,
        /// `_mut` return: `DerefMut` vs `StringMut` / `BytesMut` (SSO).
        mut_style: SingularMutStyle,
    },
    /// Message / group variant (`.get()`, `.get_mut()`).
    Message {
        /// Concrete child message type — `Address<A>`.
        child_ty: Type,
        /// Whether this variant's message type may contain `LEGACY_REQUIRED` fields.
        validate_nested: bool,
    },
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

/// Variant-specific accessor and nested-validation facts for a [`SingularEmit`].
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
    /// field number; each variant has its own const (see `render_field_consts`).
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
