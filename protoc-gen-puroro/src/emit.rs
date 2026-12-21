//! Prepare `syn::Item` trees from a resolved schema (`Prepared*` + quote).
//!
//! Current scope: file-level and nested enums/messages with singular / repeated
//! scalar / string / bytes / bool / enum / message fields, real oneofs, and
//! maps with legal keys and Copy scalar / bool values. Orchestration (resolve,
//! target selection, forest install, layout) lives in [`mod@crate::generate`].

use crate::descriptor::{ProtoFqn, UnknownFieldsPolicy};
use crate::error::{Error, Result};
use crate::module_tree::layout::RESERVED_ROOT_NAMES;
#[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
use crate::module_tree::nested_root_alias;
use crate::module_tree::{ModuleForest, ModuleNode, ModuleOrigin};
use crate::resolved::{Enum, File, Message};
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
#[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
use ::syn::parse_quote;
use ::syn::{Attribute, Item};

/// Runtime unknown-field store baked for `policy`.
///
/// Message structs use this as a type alias. Oneof modules use the same tokens
/// as `type Unknown`. `Unspecified` and `Preserve` are `UnknownFields<A>`.
/// `Reject` stays `RejectUnknowns` (it is not rewritten to preserve).
pub(super) fn unknown_store_ty(policy: UnknownFieldsPolicy) -> TokenStream {
    match policy {
        UnknownFieldsPolicy::Discard => quote! { ::puroro_rt::DiscardUnknowns },
        UnknownFieldsPolicy::Reject => quote! { ::puroro_rt::RejectUnknowns },
        UnknownFieldsPolicy::Unspecified | UnknownFieldsPolicy::Preserve => {
            quote! { ::puroro_rt::UnknownFields<A> }
        }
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
fn bound_record_field(companion: &Ident, field_const: &Ident, mutable: bool) -> TokenStream {
    let method = if mutable {
        quote! { field_mut }
    } else {
        quote! { field }
    };
    quote! {
        self.record.#method::<{ #companion::#field_const }>()
    }
}

mod context;
mod defaults;
mod docs;
mod enumeration;
mod field_emit;
mod message;
mod oneof;
mod parse;
#[cfg(feature = "tonic")]
mod service;
#[cfg(feature = "puroro-rpc")]
mod service_rpc;
mod type_path;

pub(crate) use context::EmitContext;

/// Crate-level inner attributes (`//!` / `/*!` header and clippy allows).
///
/// Tooling only needs the `@generated` substring near the top of the file.
/// Source `.proto` paths go in the same doc string so they stay one attribute;
/// prettyplease prints a multiline doc as `/*! … */`.
pub(crate) fn generated_file_attrs(targets: &[&File<'_>]) -> Result<Vec<Attribute>> {
    let files = targets
        .iter()
        .map(|file| format!("- `{}`", file.name()))
        .collect::<Vec<_>>()
        .join("\n");
    let doc = format!("\n@generated — do not edit\n{files}\n");
    let root_tokens = quote! {
        #![doc = #doc]
        #![allow(clippy::absolute_paths)]
        // Empty messages emit a catch-all-only `match` until field arms exist.
        #![allow(clippy::match_single_binding)]
    };
    Ok(parse::parse_file(root_tokens)?.attrs)
}

/// One message, prepared to install into a parent module.
///
/// The struct (and its impls) go on the parent. A snake_case companion holds
/// `FIELD_*` / `BIT_*`, nested types, and oneofs. Nested messages install into
/// that companion the same way. Empty companions are omitted.
struct PreparedMessage {
    /// Items appended to the parent — e.g. `[pub struct Foo, impl Foo { … }]`.
    type_items: Vec<Item>,
    /// Companion module ident — e.g. `foo` for `message Foo`. Unused when omitted.
    module_name: Ident,
    /// Protobuf FQN of this message — e.g. `.example.Foo`. Used at install to
    /// mark the companion with [`ModuleOrigin::Message`].
    proto_fqn: ProtoFqn,
    /// Items in the companion — e.g. `[pub const FIELD_TITLE, …]`.
    /// Empty together with [`Self::nested_enums`] and [`Self::nested`] means no
    /// companion.
    companion_items: Vec<Item>,
    /// Nested enums installed into this companion — e.g. `[PreparedEnum` for `Kind]`.
    nested_enums: Vec<PreparedEnum>,
    /// Nested messages installed into this companion — e.g. `[PreparedMessage` for `Bar]`.
    nested: Vec<PreparedMessage>,
}

/// One enum, prepared to install into a parent module.
struct PreparedEnum {
    /// Items appended to the parent — e.g. `[pub struct Status, impl Status { … }]`.
    items: Vec<Item>,
}

/// One `.proto` file, prepared to install into a package module.
pub(crate) struct PreparedFile {
    /// Protobuf package — e.g. `example.v1`. Empty string is the forest root.
    package: String,
    /// File-level enums — e.g. `[PreparedEnum` for `Status]`.
    enums: Vec<PreparedEnum>,
    /// File-level messages — e.g. `[PreparedMessage` for `Foo]`.
    messages: Vec<PreparedMessage>,
    /// cfg-gated `tonic` / `rpc` parent modules (each holding tonic-style
    /// `{service}_client` / `{service}_server`) plus package-level glob
    /// re-exports of those nested modules' public names.
    service_items: Vec<Item>,
}

/// Which tonic stub modules to emit for services in a file.
///
/// Without the `tonic` Cargo feature this is an empty marker struct so
/// [`prepare_file`] can still detect unsuppressed services and return
/// [`Error::Codegen`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct TonicEmitOptions {
    #[cfg(feature = "tonic")]
    pub build_client: bool,
    #[cfg(feature = "tonic")]
    pub build_server: bool,
}

fn prepare_message<'a>(message: &'a Message<'a>, ctx: &EmitContext<'a>) -> Result<PreparedMessage> {
    let msg_ctx = ctx.for_message(message)?;
    let rendered = message::render_items(&msg_ctx)?;

    let nested_enums = message
        .nested_enums()
        .map(prepare_enum)
        .collect::<Result<Vec<_>>>()?;
    let nested = message
        .nested_messages()
        .filter(|m| !m.is_map_entry())
        .map(|m| prepare_message(m, ctx))
        .collect::<Result<Vec<_>>>()?;

    Ok(PreparedMessage {
        type_items: rendered.type_items,
        module_name: msg_ctx.companion,
        proto_fqn: message.fqn().clone(),
        companion_items: rendered.companion_items,
        nested_enums,
        nested,
    })
}

fn prepare_enum(enumeration: &Enum<'_>) -> Result<PreparedEnum> {
    Ok(PreparedEnum {
        items: enumeration::render_enum(enumeration)?,
    })
}

pub(crate) fn prepare_file<'a>(file: &'a File<'a>, ctx: &EmitContext<'a>) -> Result<PreparedFile> {
    let tonic = ctx.tonic;
    let emit_rpc = ctx.emit_rpc;
    #[cfg(feature = "tonic")]
    let mut tonic_inner = Vec::new();
    #[cfg(feature = "tonic")]
    let mut tonic_mod_names = Vec::new();
    #[cfg(feature = "puroro-rpc")]
    let mut rpc_inner = Vec::new();
    #[cfg(feature = "puroro-rpc")]
    let mut rpc_mod_names = Vec::new();
    for service in file.services() {
        #[cfg(feature = "tonic")]
        if let Some(tonic) = tonic {
            let (items, names) = service::render_service_items(
                service,
                file.package(),
                tonic.build_client,
                tonic.build_server,
            )?;
            tonic_inner.extend(items);
            tonic_mod_names.extend(names);
        }
        #[cfg(not(feature = "tonic"))]
        if tonic.is_some() {
            return Err(Error::Codegen(format!(
                "`{}` defines service `{}` but `protoc-gen-puroro` was built without the \
                 `tonic` Cargo feature; rebuild with `--features tonic` to emit tonic stubs, \
                 or pass `--puroro_opt=tonic=false` to skip them",
                file.name(),
                service.name()
            )));
        }
        #[cfg(feature = "puroro-rpc")]
        if emit_rpc {
            let (items, names) = service_rpc::render_rpc_service_items(service, file.package())?;
            rpc_inner.extend(items);
            rpc_mod_names.extend(names);
        }
        #[cfg(not(feature = "puroro-rpc"))]
        if emit_rpc {
            return Err(Error::Codegen(format!(
                "`{}` defines service `{}` but `protoc-gen-puroro` was built without the \
                 `puroro-rpc` Cargo feature; rebuild with `--features puroro-rpc` to emit \
                 `puroro-rpc` stubs",
                file.name(),
                service.name()
            )));
        }
    }

    #[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
    let mut service_items = Vec::new();
    #[cfg(not(any(feature = "tonic", feature = "puroro-rpc")))]
    let service_items = Vec::new();
    #[cfg(feature = "tonic")]
    if !tonic_inner.is_empty() {
        service_items.push(wrap_stub_parent("tonic", "tonic", tonic_inner));
        service_items.extend(glob_reexports("tonic", &tonic_mod_names, "tonic"));
    }
    #[cfg(feature = "puroro-rpc")]
    if !rpc_inner.is_empty() {
        service_items.push(wrap_stub_parent("rpc", "rpc", rpc_inner));
        service_items.extend(glob_reexports("rpc", &rpc_mod_names, "rpc"));
    }

    Ok(PreparedFile {
        package: file.package().to_owned(),
        enums: file.enums().map(prepare_enum).collect::<Result<Vec<_>>>()?,
        messages: file
            .messages()
            .map(|m| prepare_message(m, ctx))
            .collect::<Result<Vec<_>>>()?,
        service_items,
    })
}

#[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
fn wrap_stub_parent(feature: &str, module_name: &str, items: Vec<Item>) -> Item {
    let feature_lit = feature.to_owned();
    let mod_ident = Ident::new(module_name, ::proc_macro2::Span::call_site());
    // Bridge package `_root` into this parent so nested `{service}_*` modules
    // can keep using `nested_root_alias()` (`super::super::_root`).
    let root = nested_root_alias();
    parse_quote! {
        #[cfg(feature = #feature_lit)]
        pub mod #mod_ident {
            #root
            #(#items)*
        }
    }
}

#[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
fn glob_reexports(parent: &str, nested_mods: &[Ident], feature: &str) -> Vec<Item> {
    let parent_ident = Ident::new(parent, ::proc_macro2::Span::call_site());
    let feature_lit = feature.to_owned();
    nested_mods
        .iter()
        .map(|nested| {
            parse_quote! {
                #[cfg(feature = #feature_lit)]
                pub use self::#parent_ident::#nested::*;
            }
        })
        .collect()
}

impl ModuleForest {
    pub(crate) fn install_file(&mut self, prepared: PreparedFile) -> Result<()> {
        let package = self.ensure_package(&prepared.package)?;
        let is_root = package.name().is_none();
        for e in prepared.enums {
            package.install_enum(e);
        }
        for message in prepared.messages {
            if is_root {
                let companion = message.module_name.to_string();
                if RESERVED_ROOT_NAMES.contains(&companion.as_str()) {
                    return Err(Error::Codegen(format!(
                        "`{companion}` is reserved at the generated crate root"
                    )));
                }
            }
            package.install_message(message);
        }
        package.append_items(prepared.service_items);
        Ok(())
    }
}

impl ModuleNode {
    fn install_message(&mut self, prepared: PreparedMessage) {
        self.append_items(prepared.type_items);
        if prepared.companion_items.is_empty()
            && prepared.nested_enums.is_empty()
            && prepared.nested.is_empty()
        {
            return;
        }
        let companion = self.get_or_insert_child(prepared.module_name);
        companion.add_origin(ModuleOrigin::Message {
            proto_fqn: prepared.proto_fqn,
        });
        companion.append_items(prepared.companion_items);
        for nested_enum in prepared.nested_enums {
            companion.install_enum(nested_enum);
        }
        for nested in prepared.nested {
            companion.install_message(nested);
        }
    }

    fn install_enum(&mut self, prepared: PreparedEnum) {
        self.append_items(prepared.items);
    }
}
