//! Emit a oneof submodule (`shape` / `Case` / `Storage` + trait impls).

mod accessors;
mod group;
mod storage;
mod types;

pub(super) use accessors::render_accessors;

use super::field_emit::OneofEmit;
use crate::descriptor::UnknownFieldsPolicy;
use crate::error::Result;
use crate::module_tree::nested_root_alias;
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
use ::syn::{Item, parse_quote};

/// Render `mod <oneof> { … }` plus `use` / `pub use` for the parent message module.
pub(super) fn render_module_and_exports(
    oneof: &OneofEmit,
    bits_ty: &TokenStream,
    unknown_fields: UnknownFieldsPolicy,
) -> Result<Vec<Item>> {
    let mod_name = &oneof.mod_name;
    let shape_name = &oneof.shape_name;
    let case_name = &oneof.case_name;
    let storage_name = &oneof.storage_name;

    let module_body = render_module_body(oneof, bits_ty, unknown_fields);
    super::parse::parse_items(quote! {
        mod #mod_name {
            #module_body
        }

        pub(crate) use #mod_name::#storage_name;
        pub use #mod_name::{#shape_name, #case_name};
    })
}

fn render_module_body(
    oneof: &OneofEmit,
    bits_ty: &TokenStream,
    unknown_fields: UnknownFieldsPolicy,
) -> TokenStream {
    let root_alias = nested_root_alias();
    let type_defs = types::render_type_defs(oneof);
    let group_impl = group::render_oneof_group_impl(oneof, bits_ty, unknown_fields);
    let oneof_variant_impls = storage::render_oneof_variant_impls(oneof);
    let encodable_impl = storage::render_oneof_encodable_impl(oneof);
    let deallocate_impl = storage::render_oneof_deallocate_impl(oneof);

    quote! {
        #root_alias

        use ::allocator_api2::alloc::Allocator;
        use ::bytes::BufMut;
        use ::puroro_rt::{
            FieldDeallocate, MessageCommon, MessageCommonAlloc, MessageCommonBits, OneofDeallocate,
            OneofEncodable, OneofGroup, UnknownStore,
        };

        #type_defs

        #group_impl

        #(#oneof_variant_impls)*

        #encodable_impl

        #deallocate_impl
    }
}

/// Variant payload types for `OneofGroup::Ref<'a>` and `OneofView::Ref`.
pub(super) fn variant_ref_tys(oneof: &OneofEmit) -> Vec<TokenStream> {
    oneof
        .variants
        .iter()
        .map(|v| {
            if v.is_message {
                let mut_target = &v.mut_target;
                quote! { &'a #mut_target }
            } else {
                let optional_ty = &v.optional_ty;
                quote! { #optional_ty }
            }
        })
        .collect()
}

/// Merge arms for every variant field number.
pub(super) fn render_merge_arms(oneof: &OneofEmit, companion: &Ident) -> Vec<TokenStream> {
    oneof
        .variants
        .iter()
        .map(|v| {
            let field_const = &v.field_const;
            let slot = super::message::field_mut_expr(companion, field_const);
            quote! {
                #companion::#field_const => {
                    #slot
                        .bind_mut(common)
                        .merge(wire_type, buf, depth)?;
                    ::core::result::Result::Ok(true)
                }
            }
        })
        .collect()
}

/// `FIELD_*` constants for each variant.
pub(super) fn render_field_consts(oneof: &OneofEmit) -> Vec<Item> {
    oneof
        .variants
        .iter()
        .map(|v| {
            let ident = &v.field_const;
            let number = v.number;
            parse_quote! {
                pub const #ident: u32 = #number;
            }
        })
        .collect()
}

/// Bool value-bit constants for oneof variants.
pub(super) fn render_bit_consts(oneof: &OneofEmit) -> Vec<Item> {
    oneof
        .variants
        .iter()
        .filter_map(|v| {
            let (ident, bit) = v.value_bit.as_ref()?;
            Some(parse_quote! {
                pub const #ident: usize = #bit;
            })
        })
        .collect()
}
