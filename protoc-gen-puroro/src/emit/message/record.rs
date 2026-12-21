//! Emit `impl RecordFields<A>` for a message's backing `*Fields<A>` struct.

use super::validate;
use crate::emit::context::MessageEmitContext;
use crate::emit::field_emit::FieldEmit;
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;

pub(super) fn render_record_fields_impl(
    ctx: &MessageEmitContext<'_, '_>,
    fields: &[FieldEmit],
    bits_ty: &TokenStream,
    unknown_ty: &TokenStream,
) -> TokenStream {
    let fields_name = &ctx.fields_name;
    let companion = &ctx.companion;
    let name_str = ctx.message.name().as_str();
    let full_name = ctx.message.fqn().without_leading_dot();
    let may_have_required = ctx.may_have_required;

    let new_in_fields = render_new_in_fields(fields);
    let clone_stmts = render_clone_stmts(fields);
    let visit_shared = render_visit_calls(fields, VisitKind::Shared);
    let visit_pair = render_visit_calls(fields, VisitKind::Pair);
    let visit_mut = render_visit_calls(fields, VisitKind::Mut);
    let merge_arms = render_merge_arms(fields, companion);
    let validate_method = validate::render_validate_method(fields, companion);

    quote! {
        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone>
            ::puroro_rt::RecordFields<A> for #fields_name<A>
        {
            type Bits = #bits_ty;
            type Unknown = #unknown_ty;

            const DEBUG_NAME: &'static str = #name_str;
            const FULL_NAME: &'static str = #full_name;
            const MAY_HAVE_REQUIRED: bool = #may_have_required;

            fn empty_bits() -> Self::Bits {
                ::bitvec::array::BitArray::ZERO
            }

            #[allow(unused_variables)]
            fn new(alloc: A) -> Self {
                Self {
                    #(#new_in_fields)*
                    _alloc: ::core::marker::PhantomData,
                }
            }

            #[allow(unused_variables)]
            fn clone_fields(
                &self,
                dst: &mut Self,
                src_common: &::puroro_rt::MessageCommon<Self::Bits, A, Self::Unknown>,
                dst_common: &::puroro_rt::MessageCommon<Self::Bits, A, Self::Unknown>,
                alloc: A,
            ) {
                #(#clone_stmts)*
            }

            fn visit_fields<
                V: ::puroro_rt::FieldVisitor<
                    ::puroro_rt::MessageCommon<Self::Bits, A, Self::Unknown>,
                >,
            >(
                &self,
                #[allow(unused_variables)] v: &mut V,
            ) -> ::core::ops::ControlFlow<V::Break> {
                #(#visit_shared)*
                ::core::ops::ControlFlow::Continue(())
            }

            fn visit_pairs<
                V: ::puroro_rt::FieldPairVisitor<
                    ::puroro_rt::MessageCommon<Self::Bits, A, Self::Unknown>,
                >,
            >(
                &self,
                #[allow(unused_variables)] other: &Self,
                #[allow(unused_variables)] v: &mut V,
            ) -> ::core::ops::ControlFlow<V::Break> {
                #(#visit_pair)*
                ::core::ops::ControlFlow::Continue(())
            }

            fn visit_mut<
                V: ::puroro_rt::FieldVisitorMut<
                    ::puroro_rt::MessageCommon<Self::Bits, A, Self::Unknown>,
                >,
            >(
                &mut self,
                #[allow(unused_variables)] v: &mut V,
            ) -> ::core::ops::ControlFlow<V::Break> {
                #(#visit_mut)*
                ::core::ops::ControlFlow::Continue(())
            }

            #[allow(unused_variables)]
            fn merge_known<B: ::puroro::DecodeBuf>(
                &mut self,
                common: &mut ::puroro_rt::MessageCommon<Self::Bits, A, Self::Unknown>,
                field_number: u32,
                wire_type: ::puroro::WireType,
                buf: &mut B,
                depth: usize,
            ) -> ::core::result::Result<bool, ::puroro::DecodeError> {
                match field_number {
                    #(#merge_arms)*
                    _ => ::core::result::Result::Ok(false),
                }
            }

            #validate_method
        }
    }
}

fn render_new_in_fields(fields: &[FieldEmit]) -> Vec<TokenStream> {
    let last = fields.len().saturating_sub(1);
    fields
        .iter()
        .enumerate()
        .map(|(i, field)| {
            let name = field.name();
            let ctor = field.new_in_ctor();
            if i == last {
                quote! { #name: #ctor(alloc), }
            } else {
                quote! { #name: #ctor(alloc.clone()), }
            }
        })
        .collect()
}

fn render_clone_stmts(fields: &[FieldEmit]) -> Vec<TokenStream> {
    fields
        .iter()
        .map(|field| {
            let name = field.name();
            quote! {
                {
                    let new = ::puroro_rt::FieldCloneIn::clone_field(
                        &self.#name,
                        src_common,
                        alloc.clone(),
                    );
                    let mut old = ::core::mem::replace(&mut dst.#name, new);
                    ::puroro_rt::FieldDeallocate::deallocate(&mut old, dst_common);
                }
            }
        })
        .collect()
}

enum VisitKind {
    Shared,
    Pair,
    Mut,
}

fn render_visit_calls(fields: &[FieldEmit], kind: VisitKind) -> Vec<TokenStream> {
    fields
        .iter()
        .map(|field| {
            let name = field.name();
            let name_str = field.name_str();
            match kind {
                VisitKind::Shared => quote! {
                    v.visit(#name_str, &self.#name)?;
                },
                VisitKind::Pair => quote! {
                    v.visit(#name_str, &self.#name, &other.#name)?;
                },
                VisitKind::Mut => quote! {
                    v.visit(#name_str, &mut self.#name)?;
                },
            }
        })
        .collect()
}

/// `HasField::field_mut` on the fields struct (`self` in merge / apply).
fn field_mut_expr(companion: &Ident, field_const: &Ident) -> TokenStream {
    quote! {
        <Self as ::puroro_rt::HasField<{ #companion::#field_const }>>::field_mut(self)
    }
}

fn merge_arm(companion: &Ident, field_const: &Ident) -> TokenStream {
    let slot = field_mut_expr(companion, field_const);
    quote! {
        #companion::#field_const => {
            #slot
                .bind_mut(common)
                .merge(wire_type, buf, depth)?;
            ::core::result::Result::Ok(true)
        }
    }
}

fn render_merge_arms(fields: &[FieldEmit], companion: &Ident) -> Vec<TokenStream> {
    let mut arms = Vec::new();
    for field in fields {
        if let FieldEmit::Oneof(o) = field {
            arms.extend(
                o.variants
                    .iter()
                    .map(|v| merge_arm(companion, &v.field_const)),
            );
            continue;
        }
        let field_const = field
            .field_const()
            .expect("non-oneof field has a FIELD_* const");
        arms.push(merge_arm(companion, field_const));
    }
    arms
}
