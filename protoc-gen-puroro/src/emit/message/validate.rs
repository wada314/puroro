//! Emit `RecordFields::validate` for required fields and nested reachable messages.

use crate::emit::field_emit::{
    FieldEmit, MapEmit, OneofEmit, RepeatedEmit, SingularEmit, SingularKind,
};
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;

pub(super) fn render_validate_method(fields: &[FieldEmit], companion: &Ident) -> TokenStream {
    let Some(body) = render_validate_body(fields, companion) else {
        return quote! {};
    };
    quote! {
        fn validate(
            &self,
            #[allow(unused_variables)] common: &::puroro_rt::MessageCommon<Self::Bits, A, Self::Unknown>,
        ) -> ::core::result::Result<(), ::puroro::DecodeError> {
            #body
        }
    }
}

fn render_validate_body(fields: &[FieldEmit], companion: &Ident) -> Option<TokenStream> {
    let mut stmts = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Singular(f) => push_singular_validate(f, companion, &mut stmts),
            FieldEmit::Repeated(f) => stmts.extend(render_repeated_validate(f, companion)),
            FieldEmit::Map(f) => stmts.extend(render_map_validate(f, companion)),
            FieldEmit::Oneof(o) => stmts.extend(render_oneof_validate(o, companion)),
        }
    }
    if stmts.is_empty() {
        None
    } else {
        Some(quote! {
            #(#stmts)*
            ::core::result::Result::Ok(())
        })
    }
}

/// `HasField::field` on the fields struct (`self` in validate).
fn field_expr(companion: &Ident, field_const: &Ident) -> TokenStream {
    quote! {
        <Self as ::puroro_rt::HasField<{ #companion::#field_const }>>::field(self)
    }
}

fn push_singular_validate(field: &SingularEmit, companion: &Ident, stmts: &mut Vec<TokenStream>) {
    if field.required {
        let slot = field_expr(companion, &field.field_const);
        stmts.push(quote! {
            #slot.validate_required(common)?;
        });
    }
    if let SingularKind::Message {
        is_lazy,
        validate_nested: true,
        ..
    } = &field.kind
    {
        let slot = field_expr(companion, &field.field_const);
        let validate_fn = if *is_lazy {
            quote! { ::puroro::Lazy::validate }
        } else {
            quote! { ::puroro::Message::validate }
        };
        stmts.push(quote! {
            if let ::core::option::Option::Some(child) = #slot.bind(common).get() {
                #validate_fn(child)?;
            }
        });
    }
}

fn render_repeated_validate(field: &RepeatedEmit, companion: &Ident) -> Option<TokenStream> {
    if !field.validate_nested {
        return None;
    }
    let slot = field_expr(companion, &field.field_const);
    Some(quote! {
        for child in #slot.as_slice() {
            ::puroro::Message::validate(child)?;
        }
    })
}

fn render_map_validate(field: &MapEmit, companion: &Ident) -> Option<TokenStream> {
    if !field.validate_nested {
        return None;
    }
    let slot = field_expr(companion, &field.field_const);
    Some(quote! {
        for child in #slot.values() {
            ::puroro::Message::validate(child)?;
        }
    })
}

fn render_oneof_validate(oneof: &OneofEmit, companion: &Ident) -> Option<TokenStream> {
    let validated_variants: Vec<_> = oneof
        .variants
        .iter()
        .filter(|v| v.validate_nested())
        .collect();
    if validated_variants.is_empty() {
        return None;
    }
    let oneof_name = &oneof.name;
    let shape_name = &oneof.shape_name;
    if validated_variants.len() == 1 && oneof.variants.len() > 1 {
        let vn = &validated_variants[0].variant_name;
        Some(quote! {
            if let ::core::option::Option::Some(storage) = self.#oneof_name.as_ref()
                && let #companion::#shape_name::#vn(child) = ::puroro_rt::OneofGroup::to_ref(storage, common)
            {
                ::puroro::Message::validate(child)?;
            }
        })
    } else {
        let arms: Vec<_> = validated_variants
            .iter()
            .map(|v| {
                let vn = &v.variant_name;
                quote! {
                    #companion::#shape_name::#vn(child) => ::puroro::Message::validate(child)?,
                }
            })
            .collect();
        let wildcard = if validated_variants.len() < oneof.variants.len() {
            quote! { _ => {} }
        } else {
            quote! {}
        };
        Some(quote! {
            if let ::core::option::Option::Some(storage) = self.#oneof_name.as_ref() {
                match ::puroro_rt::OneofGroup::to_ref(storage, common) {
                    #(#arms)*
                    #wildcard
                }
            }
        })
    }
}
