//! Emit a message module body from a [`crate::field_kind::MessageFieldPlan`].
//!
//! Singular and repeated scalar / string / bytes / bool / enum / message
//! fields (including IMPLICIT / EXPLICIT / LEGACY_REQUIRED and bool
//! `BitPacked`), real oneof groups, and maps (legal keys × Copy scalar /
//! bool values).

mod accessors;
mod layout;
mod record;
mod validate;

use super::context::MessageEmitContext;
use super::docs;
use super::field_emit;
use crate::error::Result;
use crate::field_kind::bit_array_byte_len;
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
use ::syn::Item;

/// Items for the parent module (struct + impls) and the snake_case companion.
pub(super) struct RenderedMessageItems {
    pub type_items: Vec<Item>,
    pub companion_items: Vec<Item>,
}

/// Render the message struct (parent) and companion (`FIELD_*`, defaults, oneofs).
pub(super) fn render_items(ctx: &MessageEmitContext<'_, '_>) -> Result<RenderedMessageItems> {
    let field_plan = &ctx.field_plan;
    let name = &ctx.type_name;
    let fields_name = &ctx.fields_name;
    let comments = ctx.message.comments();

    let fields = field_plan
        .members()
        .iter()
        .map(|member| field_emit::emit_member(member, ctx))
        .collect::<Result<Vec<_>>>()?;
    let bits_bytes = bit_array_byte_len(field_plan.bit_count());
    let bits_ty = quote! {
        ::bitvec::array::BitArray<[u8; #bits_bytes], ::bitvec::order::Lsb0>
    };
    let unknown_ty = super::unknown_store_ty(field_plan.unknown_fields());

    let slot_aliases = layout::render_slot_aliases(&fields, ctx)?;
    let struct_fields = layout::render_struct_fields(&fields, ctx)?;
    let has_slot_impls = layout::render_has_slot_impls(&fields, ctx)?;
    let record_fields_impl = record::render_record_fields_impl(ctx, &fields, &bits_ty, &unknown_ty);
    let accessors = accessors::render_accessors(&fields, &ctx.companion)?;
    let getters = &accessors.getters;
    let mutators = &accessors.mutators;
    let companion_items =
        layout::render_companion_items(&fields, &bits_ty, field_plan.unknown_fields())?;
    let message_doc = docs::doc_attr(comments);

    let type_items = super::parse::parse_items(quote! {
        // @generated message body from protoc-gen-puroro.

        #(#slot_aliases)*

        pub(crate) struct #fields_name<
            A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone = ::allocator_api2::alloc::Global,
        > {
            #(#struct_fields)*
            _alloc: ::core::marker::PhantomData<A>,
        }

        #(#has_slot_impls)*

        #message_doc
        pub struct #name<
            A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone = ::allocator_api2::alloc::Global,
        > {
            record: ::puroro_rt::Record<#fields_name<A>, A, #unknown_ty>,
        }

        ::puroro_rt::forward_record!(#name, #fields_name);

        #record_fields_impl

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> #name<A> {
            #(#getters)*

            #(#mutators)*
        }
    })?;

    Ok(RenderedMessageItems {
        type_items,
        companion_items,
    })
}

/// `HasField::field_mut` on the fields struct (`self` in merge / apply).
pub(super) fn field_mut_expr(companion: &Ident, field_const: &Ident) -> TokenStream {
    quote! {
        <Self as ::puroro_rt::HasField<{ #companion::#field_const }>>::field_mut(self)
    }
}

/// `HasField::field` on the fields struct (`self` in validate).
pub(super) fn field_expr(companion: &Ident, field_const: &Ident) -> TokenStream {
    quote! {
        <Self as ::puroro_rt::HasField<{ #companion::#field_const }>>::field(self)
    }
}

/// Bound view from `self.record.field::<N>()`. `Record` does not implement `HasField`.
pub(super) fn record_field(companion: &Ident, field_const: &Ident) -> TokenStream {
    bound_record_field(companion, field_const, false)
}

/// Mutable bound view of field `N` on `&mut self.record`.
pub(super) fn record_field_mut(companion: &Ident, field_const: &Ident) -> TokenStream {
    bound_record_field(companion, field_const, true)
}

/// `self.record.field::<N>()` / `field_mut::<N>()`, already bound to `common`.
fn bound_record_field(companion: &Ident, field_const: &Ident, mutable: bool) -> TokenStream {
    let method = if mutable {
        quote! { field_mut }
    } else {
        quote! { field }
    };
    quote! {
        self.record.#method::<{ #companion::#field_const }>()
    }
}
