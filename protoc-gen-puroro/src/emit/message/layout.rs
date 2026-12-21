//! Message companion items, slot aliases, struct fields, and `HasField` impls.

use crate::descriptor::UnknownFieldsPolicy;
use crate::emit::context::MessageEmitContext;
use crate::emit::field_emit::{FieldEmit, MapEmit, OneofEmit, RepeatedEmit, SingularEmit};
use crate::emit::oneof;
use crate::error::Result;
use crate::module_tree::nested_root_alias;
use crate::proto_ident::{ProtoIdent, RustIdentKind};
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
use ::syn::{Item, Type, parse_quote};

/// Companion items in emission order: `BIT_*`, `FIELD_*`, `defaults`, oneof modules.
pub(super) fn render_companion_items(
    fields: &[FieldEmit],
    bits_ty: &TokenStream,
    unknown_fields: UnknownFieldsPolicy,
) -> Result<Vec<Item>> {
    let bit_consts = render_bit_consts(fields);
    let field_consts = render_field_consts(fields);
    let defaults_module = render_defaults_module(fields);
    let oneof_modules = render_oneof_modules(fields, bits_ty, unknown_fields)?;

    Ok(bit_consts
        .into_iter()
        .chain(field_consts)
        .chain(defaults_module)
        .chain(oneof_modules)
        .collect())
}

fn render_defaults_module(fields: &[FieldEmit]) -> Option<Item> {
    let mut items: Vec<Item> = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Singular(f) => {
                if let Some((_, marker_items)) = &f.custom_default {
                    items.extend(marker_items.iter().cloned());
                }
            }
            FieldEmit::Oneof(o) => {
                for v in &o.variants {
                    if let Some((_, marker_items)) = &v.custom_default {
                        items.extend(marker_items.iter().cloned());
                    }
                }
            }
            FieldEmit::Repeated(_) | FieldEmit::Map(_) => {}
        }
    }
    if items.is_empty() {
        return None;
    }
    let root_alias = nested_root_alias();
    Some(parse_quote! {
        pub(crate) mod defaults {
            #root_alias
            #(#items)*
        }
    })
}

fn render_bit_consts(fields: &[FieldEmit]) -> Vec<Item> {
    let mut items = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Singular(field) => {
                if let Some((ident, bit)) = &field.presence_bit {
                    items.push(bit_const_item(ident, *bit));
                }
                if let Some((ident, bit)) = &field.value_bit {
                    items.push(bit_const_item(ident, *bit));
                }
            }
            FieldEmit::Oneof(o) => {
                for v in &o.variants {
                    if let Some((ident, bit)) = &v.value_bit {
                        items.push(bit_const_item(ident, *bit));
                    }
                }
            }
            FieldEmit::Repeated(_) | FieldEmit::Map(_) => {}
        }
    }
    items
}

fn bit_const_item(ident: &Ident, bit: usize) -> Item {
    parse_quote! {
        pub const #ident: usize = #bit;
    }
}

/// Companion `FIELD_*` consts (`pub const FIELD_TITLE: u32 = 1`).
///
/// A oneof is one struct member but each variant is its own proto field, so
/// those consts are emitted here (the oneof module names them `super::FIELD_*`).
fn render_field_consts(fields: &[FieldEmit]) -> Vec<Item> {
    let mut items = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Singular(f) => items.push(field_const_item(&f.field_const, f.number)),
            FieldEmit::Repeated(f) => items.push(field_const_item(&f.field_const, f.number)),
            FieldEmit::Map(f) => items.push(field_const_item(&f.field_const, f.number)),
            FieldEmit::Oneof(o) => {
                for v in &o.variants {
                    items.push(field_const_item(&v.field_const, v.number));
                }
            }
        }
    }
    items
}

fn field_const_item(ident: &Ident, number: u32) -> Item {
    parse_quote! {
        pub const #ident: u32 = #number;
    }
}

fn render_oneof_modules(
    fields: &[FieldEmit],
    bits_ty: &TokenStream,
    unknown_fields: UnknownFieldsPolicy,
) -> Result<Vec<Item>> {
    let mut out = Vec::new();
    for field in fields {
        if let FieldEmit::Oneof(o) = field {
            out.extend(oneof::render_module_and_exports(
                o,
                bits_ty,
                unknown_fields,
            )?);
        }
    }
    Ok(out)
}

/// One catalog type per slot. The struct and `HasField` name this alias.
pub(super) fn render_slot_aliases(
    fields: &[FieldEmit],
    ctx: &MessageEmitContext<'_, '_>,
) -> Result<Vec<TokenStream>> {
    let message_type_name = &ctx.type_name_str;
    let companion = &ctx.companion;
    fields
        .iter()
        .map(|field| {
            let alias = slot_alias(message_type_name, field.proto_name())?;
            let ty = field_slot_ty(field, companion);
            Ok(quote! {
                pub(crate) type #alias<A> = #ty;
            })
        })
        .collect()
}

pub(super) fn render_struct_fields(
    fields: &[FieldEmit],
    ctx: &MessageEmitContext<'_, '_>,
) -> Result<Vec<TokenStream>> {
    let message_type_name = &ctx.type_name_str;
    fields
        .iter()
        .map(|field| {
            let name = field.name();
            let applied = slot_applied(message_type_name, field)?;
            Ok(quote! { #name: #applied, })
        })
        .collect()
}

pub(super) fn render_has_slot_impls(
    fields: &[FieldEmit],
    ctx: &MessageEmitContext<'_, '_>,
) -> Result<Vec<TokenStream>> {
    let mut impls = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Oneof(oneof) => impls.extend(render_oneof_has_field_impls(oneof, ctx)),
            other => impls.push(render_direct_has_field_impl(other, ctx)?),
        }
    }
    Ok(impls)
}

fn render_oneof_has_field_impls(
    oneof: &OneofEmit,
    ctx: &MessageEmitContext<'_, '_>,
) -> Vec<TokenStream> {
    let fields_name = &ctx.fields_name;
    let companion = &ctx.companion;
    let name = &oneof.name;
    let storage = &oneof.storage_name;
    oneof
        .variants
        .iter()
        .map(|variant| {
            let field_const = &variant.field_const;
            quote! {
                impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone>
                    ::puroro_rt::HasField<{ #companion::#field_const }> for #fields_name<A>
                {
                    type Ref<'a> = ::puroro_rt::OneofFieldRef<
                        'a,
                        #companion::#storage<A>,
                        { #companion::#field_const },
                    > where Self: 'a;
                    type Mut<'a> = ::puroro_rt::OneofFieldMut<
                        'a,
                        #companion::#storage<A>,
                        { #companion::#field_const },
                    > where Self: 'a;

                    #[inline]
                    fn field<'a>(&'a self) -> Self::Ref<'a> {
                        ::puroro_rt::OneofFieldRef::new(&self.#name)
                    }

                    #[inline]
                    fn field_mut<'a>(&'a mut self) -> Self::Mut<'a> {
                        ::puroro_rt::OneofFieldMut::new(&mut self.#name)
                    }
                }
            }
        })
        .collect()
}

fn render_direct_has_field_impl(
    field: &FieldEmit,
    ctx: &MessageEmitContext<'_, '_>,
) -> Result<TokenStream> {
    let fields_name = &ctx.fields_name;
    let companion = &ctx.companion;
    let field_const = field
        .field_const()
        .expect("non-oneof field has a FIELD_* const");
    let name = field.name();
    let applied = slot_applied(&ctx.type_name_str, field)?;
    Ok(quote! {
        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone>
            ::puroro_rt::HasField<{ #companion::#field_const }> for #fields_name<A>
        {
            type Ref<'a> = &'a #applied where Self: 'a;
            type Mut<'a> = &'a mut #applied where Self: 'a;

            #[inline]
            fn field<'a>(&'a self) -> Self::Ref<'a> {
                &self.#name
            }

            #[inline]
            fn field_mut<'a>(&'a mut self) -> Self::Mut<'a> {
                &mut self.#name
            }
        }
    })
}

fn slot_alias(message_type_name: &str, field_name: &ProtoIdent) -> Result<Ident> {
    field_name
        .with_prefix(message_type_name)
        .with_suffix("Slot")
        .to_ident(RustIdentKind::Type)
}

fn slot_applied(message_type_name: &str, field: &FieldEmit) -> Result<TokenStream> {
    let alias = slot_alias(message_type_name, field.proto_name())?;
    Ok(quote! { #alias<A> })
}

fn field_slot_ty(field: &FieldEmit, companion: &Ident) -> TokenStream {
    match field {
        FieldEmit::Singular(field) => singular_slot_ty(field, companion),
        FieldEmit::Repeated(field) => repeated_slot_ty(field, companion),
        FieldEmit::Map(field) => map_slot_ty(field, companion),
        FieldEmit::Oneof(field) => oneof_slot_ty(field, companion),
    }
}

fn singular_slot_ty(field: &SingularEmit, companion: &Ident) -> TokenStream {
    let marker = &field.marker;
    let presence_ty = &field.presence_ty;
    let field_const = &field.field_const;
    let layout_ty = field.layout_ty.iter();
    let default_ty: Option<Type> = field.custom_default.as_ref().map(|(c, _)| {
        let marker = &c.marker_name;
        parse_quote! { #companion::defaults::#marker }
    });
    let default_ty = default_ty.iter();
    quote! {
        ::puroro_rt::SingularField<#marker, #presence_ty, { #companion::#field_const }, A #(, #layout_ty)* #(, #default_ty)*>
    }
}

fn repeated_slot_ty(field: &RepeatedEmit, companion: &Ident) -> TokenStream {
    let marker = &field.marker;
    let encoding_ty = &field.encoding_ty;
    let field_const = &field.field_const;
    quote! {
        ::puroro_rt::RepeatedField<
            #marker,
            #encoding_ty,
            { #companion::#field_const },
            A
        >
    }
}

fn map_slot_ty(field: &MapEmit, companion: &Ident) -> TokenStream {
    let key_marker = &field.key_marker;
    let value_marker = &field.value_marker;
    let field_const = &field.field_const;
    quote! {
        ::puroro_rt::MapField<
            #key_marker,
            #value_marker,
            { #companion::#field_const },
            A
        >
    }
}

fn oneof_slot_ty(field: &OneofEmit, companion: &Ident) -> TokenStream {
    let storage_name = &field.storage_name;
    quote! { ::puroro_rt::OneofSlot<#companion::#storage_name<A>> }
}
