//! Emit `impl OneofGroup` for a generated oneof storage struct.

use crate::descriptor::UnknownFieldsPolicy;
use crate::emit::field_emit::OneofEmit;
use crate::emit::unknown_store_ty;
use ::proc_macro2::TokenStream;
use ::quote::quote;

pub(super) fn render_oneof_group_impl(
    oneof: &OneofEmit,
    bits_ty: &TokenStream,
    unknown_fields: UnknownFieldsPolicy,
) -> TokenStream {
    let shape_name = &oneof.shape_name;
    let case_name = &oneof.case_name;
    let storage_name = &oneof.storage_name;

    let ref_tys = super::variant_ref_tys(oneof);
    let mut_tys = variant_mut_tys(oneof);
    let case_match_arms = render_case_arms(oneof);
    let to_ref_arms = render_to_ref_arms(oneof);
    let to_mut_arms = render_to_mut_arms(oneof);
    let clone_arms = render_clone_arms(oneof);
    let clear_bits = render_clear_bits(oneof);
    let store = unknown_store_ty(unknown_fields);

    quote! {
        impl<A: Allocator + ::core::clone::Clone> OneofGroup for #storage_name<A> {
            type Case = #case_name;
            type Ref<'a>
                = #shape_name<#(#ref_tys),*>
            where
                A: 'a;
            type Mut<'a>
                = #shape_name<#(#mut_tys),*>
            where
                A: 'a;
            type Bits = #bits_ty;
            type Alloc = A;
            type Unknown = #store;

            fn case(storage: &Self) -> Self::Case {
                match &storage.value {
                    #(#case_match_arms)*
                }
            }

            fn to_ref<'a>(
                storage: &'a Self,
                common: &'a MessageCommon<Self::Bits, Self::Alloc, Self::Unknown>,
            ) -> Self::Ref<'a> {
                match &storage.value {
                    #(#to_ref_arms)*
                }
            }

            fn to_mut<'a>(
                storage: &'a mut Self,
                common: &'a mut MessageCommon<Self::Bits, Self::Alloc, Self::Unknown>,
            ) -> Self::Mut<'a>
            where
                A: ::core::clone::Clone,
            {
                match &mut storage.value {
                    #(#to_mut_arms)*
                }
            }

            fn clone_storage_in(
                storage: &Self,
                common: &MessageCommon<Self::Bits, Self::Alloc, Self::Unknown>,
                alloc: Self::Alloc,
            ) -> Self
            where
                A: ::core::clone::Clone,
            {
                let value = match &storage.value {
                    #(#clone_arms)*
                };
                Self { value }
            }

            fn after_deallocate(
                common: &mut MessageCommon<Self::Bits, Self::Alloc, Self::Unknown>,
            )
            where
                A: ::core::clone::Clone,
            {
                let _ = common;
                #(#clear_bits)*
            }
        }
    }
}

fn variant_mut_tys(oneof: &OneofEmit) -> Vec<TokenStream> {
    oneof
        .variants
        .iter()
        .map(|v| {
            let field_alias = &v.field_alias;
            quote! { <#field_alias<A> as ::puroro_rt::SingularFieldAccess>::Mut<'a> }
        })
        .collect()
}

fn render_case_arms(oneof: &OneofEmit) -> Vec<TokenStream> {
    let shape_name = &oneof.shape_name;
    let case_name = &oneof.case_name;
    oneof
        .variants
        .iter()
        .map(|v| {
            let vn = &v.variant_name;
            quote! {
                #shape_name::#vn(_) => #case_name::#vn,
            }
        })
        .collect()
}

fn render_to_ref_arms(oneof: &OneofEmit) -> Vec<TokenStream> {
    let shape_name = &oneof.shape_name;
    oneof
        .variants
        .iter()
        .map(|v| {
            let vn = &v.variant_name;
            quote! {
                #shape_name::#vn(f) => #shape_name::#vn(f.value(common)),
            }
        })
        .collect()
}

fn render_to_mut_arms(oneof: &OneofEmit) -> Vec<TokenStream> {
    let shape_name = &oneof.shape_name;
    oneof
        .variants
        .iter()
        .map(|v| {
            let vn = &v.variant_name;
            if v.is_bool {
                let bit = v
                    .value_bit
                    .as_ref()
                    .map(|(ident, _)| ident)
                    .expect("oneof bool has value bit");
                quote! {
                    #shape_name::#vn(_) => #shape_name::#vn(common.bit_mut(super::#bit)),
                }
            } else {
                quote! {
                    #shape_name::#vn(f) => #shape_name::#vn(f.value_mut(common)),
                }
            }
        })
        .collect()
}

fn render_clone_arms(oneof: &OneofEmit) -> Vec<TokenStream> {
    let shape_name = &oneof.shape_name;
    oneof
        .variants
        .iter()
        .map(|v| {
            let vn = &v.variant_name;
            quote! {
                #shape_name::#vn(f) => #shape_name::#vn(::puroro_rt::FieldCloneIn::clone_field(
                    f, common, alloc,
                )),
            }
        })
        .collect()
}

/// Parent bits this group owns: SSO heap-arm bits and bool value bits.
///
/// `after_deallocate` wipes them after the variant body is freed so a fresh
/// slot is not paired with a leftover heap arm or bool value.
fn render_clear_bits(oneof: &OneofEmit) -> Vec<TokenStream> {
    oneof
        .variants
        .iter()
        .filter_map(|v| {
            let (ident, _) = v.value_bit.as_ref()?;
            Some(quote! {
                common.set_bit(super::#ident, false);
            })
        })
        .collect()
}
