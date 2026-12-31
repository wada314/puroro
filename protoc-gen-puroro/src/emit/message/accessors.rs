//! Public getter, mutator, setter, and clear accessors for generated messages.

use crate::emit::field_emit::{
    FieldEmit, MapEmit, RepeatedAccessorStyle, RepeatedEmit, SingularEmit, SingularKind,
    SingularMutStyle,
};
use crate::emit::{oneof, record_field, record_field_mut};
use crate::error::Result;
use crate::proto_ident::{ProtoIdent, RustIdentKind};
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
use ::syn::{Type, parse_quote};

pub(super) struct FieldAccessors {
    pub(super) getters: Vec<TokenStream>,
    pub(super) mutators: Vec<TokenStream>,
}

pub(super) fn render_accessors(fields: &[FieldEmit], companion: &Ident) -> Result<FieldAccessors> {
    let mut getters = Vec::new();
    let mut mutators = Vec::new();
    for field in fields {
        let (g, m) = match field {
            FieldEmit::Repeated(field) => render_repeated_accessors(field, companion)?,
            FieldEmit::Singular(field) => render_singular_accessors(field, companion)?,
            FieldEmit::Map(field) => render_map_accessors(field, companion)?,
            FieldEmit::Oneof(o) => oneof::render_accessors(o, companion)?,
        };
        getters.push(g);
        mutators.push(m);
    }
    Ok(FieldAccessors { getters, mutators })
}

fn accessor_method_names(proto_name: &ProtoIdent) -> Result<(Ident, Ident)> {
    let name_mut = proto_name
        .with_suffix("_mut")
        .to_ident(RustIdentKind::Method)?;
    let clear_name = proto_name
        .with_prefix("clear_")
        .to_ident(RustIdentKind::Method)?;
    Ok((name_mut, clear_name))
}

fn render_map_accessors(field: &MapEmit, companion: &Ident) -> Result<(TokenStream, TokenStream)> {
    let name = &field.name;
    let (name_mut, clear_name) = accessor_method_names(&field.proto_name)?;
    let key_view = &field.key_view;
    let value_view = &field.value_view;
    // Pin MutTarget so `*entry_mut(…) = …` / `push_str` resolve through `impl Trait`.
    let mut_target = field.mut_target.as_ref().unwrap_or(value_view);
    let get = record_field(companion, &field.field_const);
    let get_mut = record_field_mut(companion, &field.field_const);
    let clear = record_field_mut(companion, &field.field_const);
    let doc = &field.doc;
    let getter = quote! {
        #doc
        pub fn #name(&self) -> impl ::puroro::MapRef<#key_view, #value_view> + '_ {
            #get
        }
    };
    let mutator = quote! {
        pub fn #name_mut(
            &mut self,
        ) -> impl ::puroro::MapMut<#key_view, #value_view, MutTarget = #mut_target> + '_ {
            #get_mut
        }

        pub fn #clear_name(&mut self) {
            #clear.clear();
        }
    };
    Ok((getter, mutator))
}

fn render_repeated_accessors(
    field: &RepeatedEmit,
    companion: &Ident,
) -> Result<(TokenStream, TokenStream)> {
    let name = &field.name;
    let (name_mut, clear_name) = accessor_method_names(&field.proto_name)?;
    let elem = &field.slice_elem_ty;
    let get = record_field(companion, &field.field_const);
    let get_mut = record_field_mut(companion, &field.field_const);
    let clear = record_field_mut(companion, &field.field_const);
    let doc = &field.doc;
    let getter = quote! {
        #doc
        pub fn #name(&self) -> &[#elem] {
            #get.as_slice()
        }
    };
    let mutator_body = match field.style {
        RepeatedAccessorStyle::String => quote! {
            pub fn #name_mut(&mut self) -> impl ::puroro::RepeatedStringMut<A> + '_ {
                #get_mut.container_mut()
            }
        },
        RepeatedAccessorStyle::Bytes => quote! {
            pub fn #name_mut(&mut self) -> impl ::puroro::RepeatedBytesMut<A> + '_ {
                #get_mut.container_mut()
            }
        },
        RepeatedAccessorStyle::Slice => quote! {
            pub fn #name_mut<'s>(
                &'s mut self,
            ) -> impl ::core::ops::DerefMut<Target = ::allocator_api2::vec::Vec<#elem, A>> + 's {
                #get_mut.values_mut()
            }
        },
    };
    let mutator = quote! {
        #mutator_body

        pub fn #clear_name(&mut self) {
            #clear.clear();
        }
    };
    Ok((getter, mutator))
}

fn render_singular_accessors(
    field: &SingularEmit,
    companion: &Ident,
) -> Result<(TokenStream, TokenStream)> {
    match &field.kind {
        SingularKind::Message {
            field_ty,
            child_ty,
            is_lazy,
            ..
        } => render_singular_message_accessors(field, field_ty, child_ty, *is_lazy, companion),
        SingularKind::Option {
            option_ty,
            mut_target,
            mut_style,
        } => {
            let name = &field.name;
            let get = record_field(companion, &field.field_const);
            let doc = &field.doc;
            let getter = quote! {
                #doc
                pub fn #name(&self) -> ::core::option::Option<#option_ty> {
                    #get.get()
                }
            };
            render_singular_value_accessors(field, getter, mut_target, *mut_style, companion)
        }
        SingularKind::Optional {
            optional_ty,
            borrows_self,
            mut_target,
            mut_style,
        } => {
            let name = &field.name;
            let get = record_field(companion, &field.field_const);
            let doc = &field.doc;
            let getter = if *borrows_self {
                quote! {
                    #doc
                    pub fn #name<'a>(&'a self) -> ::puroro::Optional<#optional_ty, impl ::puroro::HasDefault<#optional_ty> + use<'a, A>>
                    {
                        #get.optional()
                    }
                }
            } else {
                quote! {
                    #doc
                    pub fn #name(&self) -> ::puroro::Optional<#optional_ty, impl ::puroro::HasDefault<#optional_ty> + use<A>>
                    {
                        #get.optional()
                    }
                }
            };
            render_singular_value_accessors(field, getter, mut_target, *mut_style, companion)
        }
        SingularKind::Value {
            implicit_ty,
            mut_target,
            mut_style,
        } => {
            let name = &field.name;
            let get = record_field(companion, &field.field_const);
            let doc = &field.doc;
            let getter = quote! {
                #doc
                pub fn #name(&self) -> #implicit_ty {
                    #get.value()
                }
            };
            render_singular_value_accessors(field, getter, mut_target, *mut_style, companion)
        }
    }
}

fn render_singular_message_accessors(
    field: &SingularEmit,
    field_ty: &Type,
    child_ty: &Type,
    is_lazy: bool,
    companion: &Ident,
) -> Result<(TokenStream, TokenStream)> {
    let name = &field.name;
    let (name_mut, clear_name) = accessor_method_names(&field.proto_name)?;
    let set_name = field
        .proto_name
        .with_prefix("set_")
        .to_ident(RustIdentKind::Method)?;
    let get = record_field(companion, &field.field_const);
    let get_mut = record_field_mut(companion, &field.field_const);
    let set = record_field_mut(companion, &field.field_const);
    let clear = record_field_mut(companion, &field.field_const);
    let doc = &field.doc;
    let getter = quote! {
        #doc
        pub fn #name(&self) -> ::core::option::Option<&#field_ty> {
            #get.get()
        }
    };
    let set_value = if is_lazy {
        quote! { ::puroro::Lazy::from_message(src) }
    } else {
        quote! { src }
    };
    let mutator = quote! {
        pub fn #name_mut(&mut self) -> &mut #field_ty {
            #get_mut.get_mut()
        }

        pub fn #set_name(&mut self, src: #child_ty) {
            #set.set(#set_value);
        }

        pub fn #clear_name(&mut self) {
            #clear.clear();
        }
    };
    Ok((getter, mutator))
}

fn render_singular_value_accessors(
    field: &SingularEmit,
    getter: TokenStream,
    mut_target: &Type,
    mut_style: SingularMutStyle,
    companion: &Ident,
) -> Result<(TokenStream, TokenStream)> {
    let (name_mut, clear_name) = accessor_method_names(&field.proto_name)?;
    let get_mut = record_field_mut(companion, &field.field_const);
    let clear = record_field_mut(companion, &field.field_const);
    // RPIT `StringMut` so public signatures do not name `puroro-rt`.
    let mut_ret = mut_style.return_ty(&parse_quote! { 's }, mut_target);
    let mutator = quote! {
        pub fn #name_mut<'s>(&'s mut self) -> #mut_ret {
            #get_mut.value_mut()
        }

        pub fn #clear_name(&mut self) {
            #clear.clear();
        }
    };
    Ok((getter, mutator))
}
