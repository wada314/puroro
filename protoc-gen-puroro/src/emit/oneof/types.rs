//! Emit oneof shape/case enums, default imports, field aliases, and storage struct.

use crate::emit::field_emit::OneofEmit;
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
use ::syn::{Type, parse_quote};

pub(super) fn render_type_defs(oneof: &OneofEmit) -> TokenStream {
    let shape_enum = render_shape_enum(oneof);
    let case_enum = render_case_enum(oneof);
    let default_uses = render_default_uses(oneof);
    let field_aliases = render_field_aliases(oneof);
    let storage_struct = render_storage_struct(oneof);

    quote! {
        #shape_enum

        #case_enum

        #(#default_uses)*

        #(#field_aliases)*

        #storage_struct
    }
}

fn render_shape_enum(oneof: &OneofEmit) -> TokenStream {
    let shape_name = &oneof.shape_name;
    let type_params: Vec<&Ident> = oneof.variants.iter().map(|v| &v.type_param).collect();
    let shape_variants: Vec<_> = oneof
        .variants
        .iter()
        .map(|v| {
            let vn = &v.variant_name;
            let tp = &v.type_param;
            quote! { #vn(#tp), }
        })
        .collect();

    quote! {
        #[derive(Clone, Copy, PartialEq)]
        pub enum #shape_name<#(#type_params),*> {
            #(#shape_variants)*
        }
    }
}

fn render_case_enum(oneof: &OneofEmit) -> TokenStream {
    let case_name = &oneof.case_name;
    let case_variants: Vec<_> = oneof
        .variants
        .iter()
        .map(|v| {
            let vn = &v.variant_name;
            quote! { #vn, }
        })
        .collect();

    quote! {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum #case_name {
            #(#case_variants)*
        }
    }
}

fn render_default_uses(oneof: &OneofEmit) -> Vec<TokenStream> {
    oneof
        .variants
        .iter()
        .filter_map(|v| {
            let (custom, _) = v.custom_default.as_ref()?;
            let marker = &custom.marker_name;
            Some(quote! { use super::defaults::#marker; })
        })
        .collect()
}

fn render_field_aliases(oneof: &OneofEmit) -> Vec<TokenStream> {
    oneof
        .variants
        .iter()
        .map(|v| {
            let alias = &v.field_alias;
            let marker = &v.marker;
            let field_const = &v.field_const;
            let layout_ty = v.layout_ty.iter();
            let default_ty: Option<Type> = v.custom_default.as_ref().map(|(c, _)| {
                let marker = &c.marker_name;
                parse_quote! { #marker }
            });
            let default_ty = default_ty.iter();
            quote! {
                type #alias<A> = ::puroro_rt::SingularField<
                    #marker,
                    ::puroro_rt::Oneof,
                    { super::#field_const },
                    A
                    #(, #layout_ty)*
                    #(, #default_ty)*
                >;
            }
        })
        .collect()
}

fn render_storage_struct(oneof: &OneofEmit) -> TokenStream {
    let shape_name = &oneof.shape_name;
    let value_name = &oneof.value_name;
    let storage_name = &oneof.storage_name;
    let storage_args: Vec<_> = oneof
        .variants
        .iter()
        .map(|v| {
            let alias = &v.field_alias;
            quote! { #alias<A> }
        })
        .collect();

    quote! {
        type #value_name<A> = #shape_name<#(#storage_args),*>;

        pub(crate) struct #storage_name<A>
        where
            A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
        {
            value: #value_name<A>,
        }
    }
}
