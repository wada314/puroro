//! Group getter / clear and per-variant accessors for the parent message.

use crate::emit::field_emit::{OneofEmit, OneofVariantEmit, OneofVariantKind};
use crate::emit::{record_field, record_field_mut};
use crate::error::Result;
use crate::proto_ident::RustIdentKind;
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
use ::syn::parse_quote;

/// Group getter / clear + per-variant accessors for the parent message.
pub(in crate::emit) fn render_accessors(
    oneof: &OneofEmit,
    companion: &Ident,
) -> Result<(TokenStream, TokenStream)> {
    let name = &oneof.name;
    let name_mut = oneof
        .proto_name
        .with_suffix("_mut")
        .with_span(name.span())
        .to_ident(RustIdentKind::Method)?;
    let clear_name = oneof
        .proto_name
        .with_prefix("clear_")
        .with_span(name.span())
        .to_ident(RustIdentKind::Method)?;
    let case_name = &oneof.case_name;
    let shape_name = &oneof.shape_name;
    let storage_name = &oneof.storage_name;
    let ref_tys = super::variant_ref_tys(oneof);

    let mut variant_getters = Vec::new();
    let mut variant_mutators = Vec::new();
    for variant in &oneof.variants {
        let (getter, mutator) = render_variant_accessors(variant, companion)?;
        variant_getters.push(getter);
        variant_mutators.push(mutator);
    }

    let doc = &oneof.doc;
    let getters = quote! {
        #doc
        pub fn #name<'a>(
            &'a self,
        ) -> impl ::puroro::OneofView<
            Case = #companion::#case_name,
            Ref = #companion::#shape_name<#(#ref_tys),*>,
        > + 'a {
            ::puroro_rt::OneofView::<#companion::#storage_name<A>>::new(&self.record.fields.#name, &self.record.common)
        }

        #(#variant_getters)*
    };
    let mutators = quote! {
        pub fn #name_mut<'a>(&'a mut self) -> impl ::puroro::OneofViewMut<Case = #companion::#case_name> + 'a {
            ::puroro_rt::OneofViewMut::<#companion::#storage_name<A>>::new(
                &mut self.record.fields.#name,
                &mut self.record.common,
            )
        }

        pub fn #clear_name(&mut self) {
            ::puroro::OneofViewMut::clear(self.#name_mut());
        }

        #(#variant_mutators)*
    };
    Ok((getters, mutators))
}

fn render_variant_accessors(
    variant: &OneofVariantEmit,
    companion: &Ident,
) -> Result<(TokenStream, TokenStream)> {
    let vname = &variant.name;
    let vname_mut = variant
        .proto_name
        .with_suffix("_mut")
        .with_span(vname.span())
        .to_ident(RustIdentKind::Method)?;
    let field_const = &variant.field_const;
    let get = record_field(companion, field_const);
    let get_mut = record_field_mut(companion, field_const);
    let vdoc = &variant.doc;

    match &variant.kind {
        OneofVariantKind::Message { child_ty, .. } => {
            let getter = quote! {
                #vdoc
                pub fn #vname(&self) -> ::core::option::Option<&#child_ty> {
                    #get.get()
                }
            };
            let mutator = quote! {
                pub fn #vname_mut(&mut self) -> &mut #child_ty {
                    #get_mut.get_mut()
                }
            };
            Ok((getter, mutator))
        }
        OneofVariantKind::Value {
            ref_ty,
            option_ty,
            borrows_self,
            mut_target,
            mut_style,
        } => {
            let getter = if variant.custom_default.is_some() {
                if *borrows_self {
                    quote! {
                        #vdoc
                        pub fn #vname<'a>(
                            &'a self,
                        ) -> ::puroro::Optional<#ref_ty, impl ::puroro::HasDefault<#ref_ty> + use<'a, A>>
                        {
                            #get.optional()
                        }
                    }
                } else {
                    quote! {
                        #vdoc
                        pub fn #vname(
                            &self,
                        ) -> ::puroro::Optional<#ref_ty, impl ::puroro::HasDefault<#ref_ty> + use<A>>
                        {
                            #get.optional()
                        }
                    }
                }
            } else {
                quote! {
                    #vdoc
                    pub fn #vname(&self) -> ::core::option::Option<#option_ty> {
                        #get.get()
                    }
                }
            };
            let mut_ret = mut_style.return_ty(&parse_quote! { 's }, mut_target);
            let mutator = quote! {
                pub fn #vname_mut<'s>(&'s mut self) -> #mut_ret {
                    #get_mut.value_mut()
                }
            };
            Ok((getter, mutator))
        }
    }
}
