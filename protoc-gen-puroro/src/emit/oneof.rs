//! Emit a oneof submodule (`shape` / `Case` / `Storage` + trait impls).

mod accessors;
mod group;
mod storage;
mod types;

pub(super) use accessors::render_accessors;

use super::field_emit::{OneofEmit, OneofVariantKind};
use crate::descriptor::UnknownFieldsPolicy;
use crate::error::Result;
use crate::module_tree::nested_root_alias;
use ::proc_macro2::TokenStream;
use ::quote::quote;
use ::syn::Item;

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
fn variant_ref_tys(oneof: &OneofEmit) -> Vec<TokenStream> {
    oneof
        .variants
        .iter()
        .map(|v| match &v.kind {
            OneofVariantKind::Message { child_ty, .. } => quote! { &'a #child_ty },
            OneofVariantKind::Value { optional_ty, .. } => quote! { #optional_ty },
        })
        .collect()
}
