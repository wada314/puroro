//! Emit `OneofVariant`, `OneofEncodable`, and `OneofDeallocate` impls.

use crate::emit::field_emit::{OneofEmit, OneofVariantEmit};
use ::proc_macro2::TokenStream;
use ::quote::quote;

pub(super) fn render_oneof_variant_impls(oneof: &OneofEmit) -> Vec<TokenStream> {
    oneof
        .variants
        .iter()
        .map(|variant| render_oneof_variant_impl(oneof, variant))
        .collect()
}

fn render_oneof_variant_impl(oneof: &OneofEmit, variant: &OneofVariantEmit) -> TokenStream {
    let shape_name = &oneof.shape_name;
    let storage_name = &oneof.storage_name;
    let vn = &variant.variant_name;
    let alias = &variant.field_alias;
    let field_const = &variant.field_const;

    quote! {
        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone>
            ::puroro_rt::OneofVariant<{ super::#field_const }> for #storage_name<A>
        {
            type Value = #alias<A>;

            fn variant_ref(&self) -> ::core::option::Option<&Self::Value> {
                match &self.value {
                    #shape_name::#vn(f) => ::core::option::Option::Some(f),
                    _ => ::core::option::Option::None,
                }
            }

            fn variant_mut(&mut self) -> ::core::option::Option<&mut Self::Value> {
                match &mut self.value {
                    #shape_name::#vn(f) => ::core::option::Option::Some(f),
                    _ => ::core::option::Option::None,
                }
            }

            fn from_variant(value: Self::Value) -> Self {
                Self {
                    value: #shape_name::#vn(value),
                }
            }
        }
    }
}

pub(super) fn render_oneof_encodable_impl(oneof: &OneofEmit) -> TokenStream {
    let shape_name = &oneof.shape_name;
    let storage_name = &oneof.storage_name;
    let encode_len_arms: Vec<_> = oneof
        .variants
        .iter()
        .map(|v| {
            let vn = &v.variant_name;
            quote! { #shape_name::#vn(f) => ::puroro_rt::FieldEncode::encoded_len(f, common, ctx), }
        })
        .collect();
    let encode_raw_arms: Vec<_> = oneof
        .variants
        .iter()
        .map(|v| {
            let vn = &v.variant_name;
            quote! { #shape_name::#vn(f) => ::puroro_rt::FieldEncode::encode_raw(f, common, ctx, buf), }
        })
        .collect();

    quote! {
        impl<A: Allocator + ::core::clone::Clone> OneofEncodable<A> for #storage_name<A> {
            fn encoded_len<P, U: UnknownStore<A>, CA: Allocator + ::core::clone::Clone>(
                &self,
                common: &MessageCommon<P, A, U>,
                ctx: &mut ::puroro_rt::EncodeCtx<CA>,
            ) -> usize
            where
                MessageCommon<P, A, U>: MessageCommonBits + MessageCommonAlloc<Alloc = A>,
            {
                match &self.value {
                    #(#encode_len_arms)*
                }
            }

            fn encode_raw<
                P,
                U: UnknownStore<A>,
                B: BufMut,
                CA: Allocator + ::core::clone::Clone,
            >(
                &self,
                common: &MessageCommon<P, A, U>,
                ctx: &mut ::puroro_rt::EncodeCtx<CA>,
                buf: &mut B,
            ) where
                MessageCommon<P, A, U>: MessageCommonBits + MessageCommonAlloc<Alloc = A>,
            {
                match &self.value {
                    #(#encode_raw_arms)*
                }
            }
        }
    }
}

pub(super) fn render_oneof_deallocate_impl(oneof: &OneofEmit) -> TokenStream {
    let shape_name = &oneof.shape_name;
    let storage_name = &oneof.storage_name;
    let dealloc_arms: Vec<_> = oneof
        .variants
        .iter()
        .map(|v| {
            let vn = &v.variant_name;
            quote! { #shape_name::#vn(mut f) => f.deallocate(common), }
        })
        .collect();

    quote! {
        impl<A: Allocator + ::core::clone::Clone, P, U: UnknownStore<A>>
            OneofDeallocate<MessageCommon<P, A, U>> for #storage_name<A>
        where
            MessageCommon<P, A, U>: MessageCommonBits,
        {
            unsafe fn deallocate(self, common: &MessageCommon<P, A, U>) {
                match self.value {
                    #(#dealloc_arms)*
                }
            }
        }
    }
}
