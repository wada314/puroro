//! Emit a message module body from a [`MessageFieldPlan`].
//!
//! Singular and repeated scalar / string / bytes / bool / enum / message
//! fields (including IMPLICIT / EXPLICIT / LEGACY_REQUIRED and bool
//! `BitPacked`), real oneof groups, and maps (legal keys × Copy scalar /
//! bool values).

use super::context::MessageEmitContext;
use super::docs;
use super::field_emit::{
    FieldEmit, MapEmit, RepeatedAccessorStyle, RepeatedEmit, ScalarEmit, SingularKind,
};
use super::oneof::{self, OneofEmit};
use crate::descriptor::UnknownFieldsPolicy;
use crate::error::Result;
use crate::field_kind::bit_array_byte_len;
use crate::module_tree::nested_root_alias;
use crate::proto_ident::{ProtoIdent, RustIdentKind};
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
use ::syn::{Item, Type, parse_quote};

/// Items for the parent module (struct + impls) and the snake_case companion.
pub(super) struct RenderedMessageItems {
    pub type_items: Vec<Item>,
    pub companion_items: Vec<Item>,
}

/// Render the message struct (parent) and companion (`FIELD_*`, defaults, oneofs).
pub(super) fn render_items(ctx: &MessageEmitContext<'_, '_>) -> Result<RenderedMessageItems> {
    let field_plan = &ctx.field_plan;
    let name = &ctx.type_name;
    let companion = &ctx.companion;
    let fields_name = &ctx.fields_name;
    let name_str = ctx.message.name().as_str();
    let full_name = ctx.message.fqn().without_leading_dot();
    let may_have_required = ctx.may_have_required;
    let comments = ctx.message.comments();

    let fields = field_plan
        .members()
        .iter()
        .map(|member| super::field_emit::emit_member(member, ctx))
        .collect::<Result<Vec<_>>>()?;
    let bits_bytes = bit_array_byte_len(field_plan.bit_count());
    let bits_ty = quote! {
        ::bitvec::array::BitArray<[u8; #bits_bytes], ::bitvec::order::Lsb0>
    };
    let unknown_ty = super::unknown_store_ty(field_plan.unknown_fields());

    let bit_consts = render_bit_consts(&fields);
    let field_consts = render_field_consts(&fields);
    let defaults_module = render_defaults_module(&fields);
    let slot_aliases = render_slot_aliases(&fields, ctx)?;
    let struct_fields = render_struct_fields(&fields, ctx)?;
    let has_slot_impls = render_has_slot_impls(&fields, ctx)?;
    let new_in_fields = render_new_in_fields(&fields);
    let visit_shared = render_visit_calls(&fields, VisitKind::Shared);
    let visit_pair = render_visit_calls(&fields, VisitKind::Pair);
    let visit_mut = render_visit_calls(&fields, VisitKind::Mut);
    let accessors = render_accessors(&fields, companion)?;
    let getters = &accessors.getters;
    let mutators = &accessors.mutators;
    let clone_stmts = fields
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
        .collect::<Vec<_>>();
    let merge_arms = render_merge_arms(&fields, companion);
    let validate_body = render_validate(&fields, companion);
    let validate_method = record_validate_method(validate_body.as_ref());
    let record_fields_impl = quote! {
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
    };
    let oneof_modules = render_oneof_modules(&fields, &bits_ty, field_plan.unknown_fields())?;

    let companion_items = bit_consts
        .into_iter()
        .chain(field_consts)
        .chain(defaults_module)
        .chain(oneof_modules)
        .collect();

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

fn render_defaults_module(fields: &[FieldEmit]) -> Option<Item> {
    let mut items: Vec<Item> = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Singular(f) => {
                if let Some((_, marker_items)) = &f.custom_default {
                    items.extend(marker_items.iter().cloned());
                }
            }
            FieldEmit::Oneof(o) => {
                for v in &o.variants {
                    if let Some((_, marker_items)) = &v.custom_default {
                        items.extend(marker_items.iter().cloned());
                    }
                }
            }
            FieldEmit::Repeated(_) | FieldEmit::Map(_) => {}
        }
    }
    if items.is_empty() {
        return None;
    }
    let root_alias = nested_root_alias();
    Some(parse_quote! {
        pub(crate) mod defaults {
            #root_alias
            #(#items)*
        }
    })
}

fn render_bit_consts(fields: &[FieldEmit]) -> Vec<Item> {
    let mut items = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Singular(field) => {
                if let Some((ident, bit)) = &field.presence_bit {
                    items.push(parse_quote! {
                        pub const #ident: usize = #bit;
                    });
                }
                if let Some((ident, bit)) = &field.value_bit {
                    items.push(parse_quote! {
                        pub const #ident: usize = #bit;
                    });
                }
            }
            FieldEmit::Oneof(o) => items.extend(oneof::render_bit_consts(o)),
            FieldEmit::Repeated(_) | FieldEmit::Map(_) => {}
        }
    }
    items
}

/// Companion `FIELD_*` consts (`pub const FIELD_TITLE: u32 = 1`).
///
/// A oneof is one struct member but each variant is its own proto field, so
/// those consts are emitted here (the oneof module names them `super::FIELD_*`).
fn render_field_consts(fields: &[FieldEmit]) -> Vec<Item> {
    let mut items = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Singular(f) => items.push(field_const_item(&f.field_const, f.number)),
            FieldEmit::Repeated(f) => items.push(field_const_item(&f.field_const, f.number)),
            FieldEmit::Map(f) => items.push(field_const_item(&f.field_const, f.number)),
            FieldEmit::Oneof(o) => items.extend(oneof::render_field_consts(o)),
        }
    }
    items
}

fn field_const_item(ident: &Ident, number: u32) -> Item {
    parse_quote! {
        pub const #ident: u32 = #number;
    }
}

fn slot_alias(message_type_name: &str, field_name: &ProtoIdent) -> Result<Ident> {
    field_name
        .with_prefix(message_type_name)
        .with_suffix("Slot")
        .to_ident(RustIdentKind::Type)
}

fn slot_applied(message_type_name: &str, field: &FieldEmit) -> Result<TokenStream> {
    let alias = slot_alias(message_type_name, field.proto_name())?;
    Ok(quote! { #alias<A> })
}

/// One catalog type per slot. The struct and `HasField` name this alias.
fn render_slot_aliases(
    fields: &[FieldEmit],
    ctx: &MessageEmitContext<'_, '_>,
) -> Result<Vec<TokenStream>> {
    let message_type_name = &ctx.type_name_str;
    let companion = &ctx.companion;
    fields
        .iter()
        .map(|field| {
            let alias = slot_alias(message_type_name, field.proto_name())?;
            let ty = field_slot_ty(field, companion);
            Ok(quote! {
                pub(crate) type #alias<A> = #ty;
            })
        })
        .collect()
}

fn render_struct_fields(
    fields: &[FieldEmit],
    ctx: &MessageEmitContext<'_, '_>,
) -> Result<Vec<TokenStream>> {
    let message_type_name = &ctx.type_name_str;
    fields
        .iter()
        .map(|field| {
            let name = field.name();
            let applied = slot_applied(message_type_name, field)?;
            Ok(quote! { #name: #applied, })
        })
        .collect()
}

fn render_has_slot_impls(
    fields: &[FieldEmit],
    ctx: &MessageEmitContext<'_, '_>,
) -> Result<Vec<TokenStream>> {
    let fields_name = &ctx.fields_name;
    let companion = &ctx.companion;
    let message_type_name = &ctx.type_name_str;
    let mut impls = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Oneof(oneof) => {
                let name = &oneof.name;
                let storage = &oneof.storage_name;
                for variant in &oneof.variants {
                    let field_const = &variant.field_const;
                    impls.push(quote! {
                        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone>
                            ::puroro_rt::HasField<{ #companion::#field_const }> for #fields_name<A>
                        {
                            type Ref<'a> = ::puroro_rt::OneofFieldRef<
                                'a,
                                #companion::#storage<A>,
                                { #companion::#field_const },
                            > where Self: 'a;
                            type Mut<'a> = ::puroro_rt::OneofFieldMut<
                                'a,
                                #companion::#storage<A>,
                                { #companion::#field_const },
                            > where Self: 'a;

                            #[inline]
                            fn field<'a>(&'a self) -> Self::Ref<'a> {
                                ::puroro_rt::OneofFieldRef::new(&self.#name)
                            }

                            #[inline]
                            fn field_mut<'a>(&'a mut self) -> Self::Mut<'a> {
                                ::puroro_rt::OneofFieldMut::new(&mut self.#name)
                            }
                        }
                    });
                }
            }
            other => {
                let field_const = other
                    .field_const()
                    .expect("non-oneof field has a FIELD_* const");
                let name = other.name();
                let applied = slot_applied(message_type_name, other)?;
                impls.push(quote! {
                    impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone>
                        ::puroro_rt::HasField<{ #companion::#field_const }> for #fields_name<A>
                    {
                        type Ref<'a> = &'a #applied where Self: 'a;
                        type Mut<'a> = &'a mut #applied where Self: 'a;

                        #[inline]
                        fn field<'a>(&'a self) -> Self::Ref<'a> {
                            &self.#name
                        }

                        #[inline]
                        fn field_mut<'a>(&'a mut self) -> Self::Mut<'a> {
                            &mut self.#name
                        }
                    }
                });
            }
        }
    }
    Ok(impls)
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
pub(super) fn field_mut_expr(companion: &Ident, field_const: &Ident) -> TokenStream {
    quote! {
        <Self as ::puroro_rt::HasField<{ #companion::#field_const }>>::field_mut(self)
    }
}

fn field_expr(companion: &Ident, field_const: &Ident) -> TokenStream {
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
pub(super) fn bound_record_field(
    companion: &Ident,
    field_const: &Ident,
    mutable: bool,
) -> TokenStream {
    let method = if mutable {
        quote! { field_mut }
    } else {
        quote! { field }
    };
    quote! {
        self.record.#method::<{ #companion::#field_const }>()
    }
}

fn field_slot_ty(field: &FieldEmit, companion: &Ident) -> TokenStream {
    match field {
        FieldEmit::Singular(field) => singular_slot_ty(field, companion),
        FieldEmit::Repeated(field) => repeated_slot_ty(field, companion),
        FieldEmit::Map(field) => map_slot_ty(field, companion),
        FieldEmit::Oneof(field) => oneof_slot_ty(field, companion),
    }
}

fn singular_slot_ty(field: &ScalarEmit, companion: &Ident) -> TokenStream {
    let marker = &field.marker;
    let presence_ty = &field.presence_ty;
    let field_const = &field.field_const;
    let layout_ty = field.layout_ty.iter();
    let default_ty: Option<Type> = field.custom_default.as_ref().map(|(c, _)| {
        let marker = &c.marker_name;
        parse_quote! { #companion::defaults::#marker }
    });
    let default_ty = default_ty.iter();
    quote! {
        ::puroro_rt::SingularField<#marker, #presence_ty, { #companion::#field_const }, A #(, #layout_ty)* #(, #default_ty)*>
    }
}

fn repeated_slot_ty(field: &RepeatedEmit, companion: &Ident) -> TokenStream {
    let marker = &field.marker;
    let encoding_ty = &field.encoding_ty;
    let field_const = &field.field_const;
    quote! {
        ::puroro_rt::RepeatedField<
            #marker,
            #encoding_ty,
            { #companion::#field_const },
            A
        >
    }
}

fn map_slot_ty(field: &MapEmit, companion: &Ident) -> TokenStream {
    let key_marker = &field.key_marker;
    let value_marker = &field.value_marker;
    let field_const = &field.field_const;
    quote! {
        ::puroro_rt::MapField<
            #key_marker,
            #value_marker,
            { #companion::#field_const },
            A
        >
    }
}

fn oneof_slot_ty(field: &OneofEmit, companion: &Ident) -> TokenStream {
    let storage_name = &field.storage_name;
    quote! { ::puroro_rt::OneofSlot<#companion::#storage_name<A>> }
}

fn render_oneof_modules(
    fields: &[FieldEmit],
    bits_ty: &TokenStream,
    unknown_fields: UnknownFieldsPolicy,
) -> Result<Vec<Item>> {
    let mut out = Vec::new();
    for field in fields {
        if let FieldEmit::Oneof(o) = field {
            out.extend(oneof::render_module_and_exports(
                o,
                bits_ty,
                unknown_fields,
            )?);
        }
    }
    Ok(out)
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

struct FieldAccessors {
    getters: Vec<TokenStream>,
    mutators: Vec<TokenStream>,
}

fn render_accessors(fields: &[FieldEmit], companion: &Ident) -> Result<FieldAccessors> {
    let mut getters = Vec::new();
    let mut mutators = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Repeated(field) => {
                let (g, m) = render_repeated_accessors(field, companion)?;
                getters.push(g);
                mutators.push(m);
            }
            FieldEmit::Singular(field) => {
                let (g, m) = render_singular_accessors(field, companion)?;
                getters.push(g);
                mutators.push(m);
            }
            FieldEmit::Map(field) => {
                let (g, m) = render_map_accessors(field, companion)?;
                getters.push(g);
                mutators.push(m);
            }
            FieldEmit::Oneof(o) => {
                let (g, m) = oneof::render_accessors(o, companion)?;
                getters.push(g);
                mutators.push(m);
            }
        }
    }
    Ok(FieldAccessors { getters, mutators })
}

fn render_map_accessors(field: &MapEmit, companion: &Ident) -> Result<(TokenStream, TokenStream)> {
    let name = &field.name;
    let name_mut = field
        .proto_name
        .with_suffix("_mut")
        .to_ident(RustIdentKind::Method)?;
    let clear_name = field
        .proto_name
        .with_prefix("clear_")
        .to_ident(RustIdentKind::Method)?;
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
    let name_mut = field
        .proto_name
        .with_suffix("_mut")
        .to_ident(RustIdentKind::Method)?;
    let clear_name = field
        .proto_name
        .with_prefix("clear_")
        .to_ident(RustIdentKind::Method)?;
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
    field: &ScalarEmit,
    companion: &Ident,
) -> Result<(TokenStream, TokenStream)> {
    let name = &field.name;
    let name_mut = field
        .proto_name
        .with_suffix("_mut")
        .to_ident(RustIdentKind::Method)?;
    let clear_name = field
        .proto_name
        .with_prefix("clear_")
        .to_ident(RustIdentKind::Method)?;
    let get = record_field(companion, &field.field_const);
    let get_mut = record_field_mut(companion, &field.field_const);
    let set = record_field_mut(companion, &field.field_const);
    let clear = record_field_mut(companion, &field.field_const);
    let doc = &field.doc;

    let (getter, mut_target, mut_style) = match &field.kind {
        SingularKind::Message {
            field_ty,
            child_ty,
            is_lazy,
            ..
        } => {
            let getter = quote! {
                #doc
                pub fn #name(&self) -> ::core::option::Option<&#field_ty> {
                    #get.get()
                }
            };
            let set_name = field
                .proto_name
                .with_prefix("set_")
                .to_ident(RustIdentKind::Method)?;
            let set_value = if *is_lazy {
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
            return Ok((getter, mutator));
        }
        SingularKind::Optional {
            optional_ty,
            mut_target,
            mut_style,
        } => (
            quote! {
                #doc
                pub fn #name<'a>(&'a self) -> ::puroro::Optional<#optional_ty, impl ::puroro::HasDefault<#optional_ty>>
                where
                    A: 'a,
                {
                    #get.optional()
                }
            },
            mut_target,
            *mut_style,
        ),
        SingularKind::Value {
            implicit_ty,
            mut_target,
            mut_style,
        } => (
            quote! {
                #doc
                pub fn #name(&self) -> #implicit_ty {
                    #get.value()
                }
            },
            mut_target,
            *mut_style,
        ),
    };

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

fn render_merge_arms(fields: &[FieldEmit], companion: &Ident) -> Vec<TokenStream> {
    let mut arms = Vec::new();
    for field in fields {
        if let FieldEmit::Oneof(o) = field {
            arms.extend(oneof::render_merge_arms(o, companion));
            continue;
        }
        let field_const = field
            .field_const()
            .expect("non-oneof field has a FIELD_* const");
        let slot = field_mut_expr(companion, field_const);
        arms.push(quote! {
            #companion::#field_const => {
                #slot
                    .bind_mut(common)
                    .merge(wire_type, buf, depth)?;
                ::core::result::Result::Ok(true)
            }
        });
    }
    arms
}

fn render_validate(fields: &[FieldEmit], companion: &Ident) -> Option<TokenStream> {
    let mut stmts = Vec::new();
    for field in fields {
        match field {
            FieldEmit::Singular(f) => {
                if f.required {
                    let slot = field_expr(companion, &f.field_const);
                    stmts.push(quote! {
                        #slot.validate_required(common)?;
                    });
                }
                if let SingularKind::Message {
                    is_lazy,
                    validate_nested: true,
                    ..
                } = &f.kind
                {
                    let slot = field_expr(companion, &f.field_const);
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
            FieldEmit::Repeated(f) => {
                if f.validate_nested {
                    let slot = field_expr(companion, &f.field_const);
                    stmts.push(quote! {
                        for child in #slot.as_slice() {
                            ::puroro::Message::validate(child)?;
                        }
                    });
                }
            }
            FieldEmit::Map(f) => {
                if f.validate_nested {
                    let slot = field_expr(companion, &f.field_const);
                    stmts.push(quote! {
                        for child in #slot.values() {
                            ::puroro::Message::validate(child)?;
                        }
                    });
                }
            }
            FieldEmit::Oneof(o) => {
                let validated_variants: Vec<_> =
                    o.variants.iter().filter(|v| v.validate_nested).collect();
                if validated_variants.is_empty() {
                    continue;
                }
                let oneof_name = &o.name;
                let shape_name = &o.shape_name;
                if validated_variants.len() == 1 && o.variants.len() > 1 {
                    let vn = &validated_variants[0].variant_name;
                    stmts.push(quote! {
                        if let ::core::option::Option::Some(storage) = self.#oneof_name.as_ref()
                            && let #companion::#shape_name::#vn(child) = ::puroro_rt::OneofGroup::to_ref(storage, common)
                        {
                            ::puroro::Message::validate(child)?;
                        }
                    });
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
                    let wildcard = if validated_variants.len() < o.variants.len() {
                        quote! { _ => {} }
                    } else {
                        quote! {}
                    };
                    stmts.push(quote! {
                        if let ::core::option::Option::Some(storage) = self.#oneof_name.as_ref() {
                            match ::puroro_rt::OneofGroup::to_ref(storage, common) {
                                #(#arms)*
                                #wildcard
                            }
                        }
                    });
                }
            }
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

fn record_validate_method(body: Option<&TokenStream>) -> TokenStream {
    let Some(body) = body else {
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
