//! Prepare `syn::Item` trees from a resolved schema (`Prepared*` + quote).
//!
//! Current scope: file-level and nested enums/messages with singular / repeated
//! scalar / string / bytes / bool / enum / message fields, real oneofs, and
//! maps with legal keys and Copy scalar / bool values. Orchestration (resolve,
//! target selection, forest install, layout) lives in [`mod@crate::generate`].

use crate::descriptor::{ProtoFqn, UnknownFieldsPolicy};
use crate::error::{Error, Result};
#[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
use crate::module_tree::ServiceStubKind;
use crate::module_tree::layout::RESERVED_ROOT_NAMES;
use crate::module_tree::{ModuleForest, ModuleNode, ModuleOrigin};
use crate::resolved::{Enum, File, Message};
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
#[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
use ::syn::AttrStyle;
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

/// One rendered leaf service stub (`{service}_client` / `{service}_server`)
/// waiting to be installed into the package's `tonic` or `rpc` container node.
#[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
struct PreparedServiceStub {
    kind: ServiceStubKind,
    service_fqn: ProtoFqn,
    proto_file: String,
    module_name: Ident,
    outer_attrs: Vec<Attribute>,
    inner_attrs: Vec<Attribute>,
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
    /// Leaf `{service}_client` / `{service}_server` stubs installed into the
    /// package's `tonic` / `rpc` container nodes in [`ModuleForest`].
    #[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
    service_stubs: Vec<PreparedServiceStub>,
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
    #[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
    let mut service_stubs = Vec::new();
    for service in file.services() {
        #[cfg(feature = "tonic")]
        if let Some(tonic) = tonic {
            let (items, _names) = service::render_service_items(
                service,
                file.package(),
                tonic.build_client,
                tonic.build_server,
            )?;
            prepare_service_stubs(
                ServiceStubKind::Tonic,
                file.package(),
                service.name().as_str(),
                file.name(),
                items,
                &mut service_stubs,
            )?;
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
            let (items, _names) = service_rpc::render_rpc_service_items(service, file.package())?;
            prepare_service_stubs(
                ServiceStubKind::Rpc,
                file.package(),
                service.name().as_str(),
                file.name(),
                items,
                &mut service_stubs,
            )?;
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

    Ok(PreparedFile {
        package: file.package().to_owned(),
        enums: file.enums().map(prepare_enum).collect::<Result<Vec<_>>>()?,
        messages: file
            .messages()
            .map(|m| prepare_message(m, ctx))
            .collect::<Result<Vec<_>>>()?,
        #[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
        service_stubs,
    })
}

#[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
fn prepare_service_stubs(
    kind: ServiceStubKind,
    package: &str,
    service_name: &str,
    proto_file: &str,
    rendered_items: Vec<Item>,
    out: &mut Vec<PreparedServiceStub>,
) -> Result<()> {
    let service_fqn = ProtoFqn::from_package_path(package, &[service_name]);
    for item in rendered_items {
        let Item::Mod(item_mod) = item else {
            return Err(Error::internal(format!(
                "{} service `{service_fqn}` emitted a non-module item",
                kind.label()
            )));
        };
        let Some((_, body_items)) = item_mod.content else {
            return Err(Error::internal(format!(
                "{} service `{service_fqn}` module `{}` has no body",
                kind.label(),
                item_mod.ident
            )));
        };
        let mut outer_attrs = Vec::new();
        let mut inner_attrs = Vec::new();
        for attr in item_mod.attrs {
            match attr.style {
                AttrStyle::Outer => outer_attrs.push(attr),
                AttrStyle::Inner(_) => inner_attrs.push(attr),
            }
        }
        // `layout::render_child_mod` inserts `nested_root_alias()` on every child
        // module, so drop the `_root` alias already emitted by service{,_rpc}.rs.
        let items = body_items
            .into_iter()
            .filter(|item| !matches!(item, Item::Mod(m) if m.ident == "_root"))
            .collect();
        out.push(PreparedServiceStub {
            kind,
            service_fqn: service_fqn.clone(),
            proto_file: proto_file.to_owned(),
            module_name: item_mod.ident,
            outer_attrs,
            inner_attrs,
            items,
        });
    }
    Ok(())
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
            package.install_message(message)?;
        }
        #[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
        for stub in prepared.service_stubs {
            let container = package.ensure_service_stub_container(stub.kind, &prepared.package)?;
            let origin = ModuleOrigin::ServiceStub {
                kind: stub.kind,
                service_fqn: stub.service_fqn,
                proto_file: stub.proto_file,
            };
            container.install_service_stub(
                stub.module_name,
                origin,
                stub.outer_attrs,
                stub.inner_attrs,
                stub.items,
            )?;
        }
        Ok(())
    }
}

impl ModuleNode {
    fn install_message(&mut self, prepared: PreparedMessage) -> Result<()> {
        self.append_items(prepared.type_items);
        if prepared.companion_items.is_empty()
            && prepared.nested_enums.is_empty()
            && prepared.nested.is_empty()
        {
            return Ok(());
        }
        let companion = self.ensure_child_with_origin(
            prepared.module_name,
            ModuleOrigin::Message {
                proto_fqn: prepared.proto_fqn,
            },
        )?;
        companion.append_items(prepared.companion_items);
        for nested_enum in prepared.nested_enums {
            companion.install_enum(nested_enum);
        }
        for nested in prepared.nested {
            companion.install_message(nested)?;
        }
        Ok(())
    }

    fn install_enum(&mut self, prepared: PreparedEnum) {
        self.append_items(prepared.items);
    }
}

#[cfg(all(test, any(feature = "tonic", feature = "puroro-rpc")))]
mod tests {
    use crate::descriptor::test_helpers as desc;
    use crate::descriptor::{CodegenRequest, FieldType, MessageDesc, ProtoFile, ProtoFqn};
    use crate::generate::generate;
    use ::syn::parse_file;

    fn msg_with_field(name: &str) -> MessageDesc {
        MessageDesc {
            fields: vec![desc::field("value", 1, FieldType::String)],
            ..desc::message(name)
        }
    }

    fn service_file(
        file_name: &str,
        package: &str,
        req_name: &str,
        resp_name: &str,
        service_name: &str,
        method_name: &str,
    ) -> ProtoFile {
        let req_fqn = ProtoFqn::from_package_path(package, &[req_name]);
        let resp_fqn = ProtoFqn::from_package_path(package, &[resp_name]);
        ProtoFile {
            messages: vec![msg_with_field(req_name), msg_with_field(resp_name)],
            services: vec![desc::service(
                service_name,
                vec![desc::method(method_name, req_fqn, resp_fqn)],
            )],
            ..desc::proto_file(file_name, package)
        }
    }

    fn two_file_same_package_request(package: &str, parameter: Option<&str>) -> CodegenRequest {
        let mut req = desc::request(vec![
            service_file(
                "alpha.proto",
                package,
                "AlphaReq",
                "AlphaResp",
                "Alpha",
                "Ping",
            ),
            service_file("beta.proto", package, "BetaReq", "BetaResp", "Beta", "Echo"),
        ]);
        req.meta.parameter = parameter.map(str::to_owned);
        req
    }

    fn lib_rs(req: &CodegenRequest) -> String {
        let resp = generate(req).expect("codegen should succeed");
        resp.files
            .into_iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs")
            .content
    }

    fn count_mod_root(item_mod: &::syn::ItemMod) -> usize {
        item_mod
            .content
            .as_ref()
            .map(|(_, items)| {
                items
                    .iter()
                    .filter(|item| matches!(item, ::syn::Item::Mod(m) if m.ident == "_root"))
                    .count()
            })
            .unwrap_or(0)
    }

    fn assert_single_container_and_no_dup_root(content: &str, container_name: &str) {
        let file = parse_file(content).expect("generated lib.rs must parse");
        fn find_containers<'a>(
            items: &'a [::syn::Item],
            target: &str,
            out: &mut Vec<&'a ::syn::ItemMod>,
        ) {
            for item in items {
                if let ::syn::Item::Mod(m) = item {
                    if m.ident == target {
                        out.push(m);
                    }
                    if let Some((_, inner)) = &m.content {
                        find_containers(inner, target, out);
                    }
                }
            }
        }
        let mut containers = Vec::new();
        find_containers(&file.items, container_name, &mut containers);
        assert_eq!(
            containers.len(),
            1,
            "expected exactly one `pub mod {container_name}`:\n{content}"
        );
        let container = containers[0];
        assert_eq!(
            count_mod_root(container),
            1,
            "container _root count:\n{content}"
        );
        let (_, inner_items) = container.content.as_ref().expect("container body");
        let leaf_mods: Vec<_> = inner_items
            .iter()
            .filter_map(|item| match item {
                ::syn::Item::Mod(m) if m.ident != "_root" => Some(m),
                _ => None,
            })
            .collect();
        assert!(
            !leaf_mods.is_empty(),
            "expected leaf stub modules:\n{content}"
        );
        for leaf in leaf_mods {
            assert_eq!(
                count_mod_root(leaf),
                1,
                "leaf `{}` should have exactly one `mod _root`:\n{content}",
                leaf.ident
            );
        }
    }

    fn enabled_params() -> &'static [(&'static str, &'static str)] {
        &[
            #[cfg(feature = "tonic")]
            ("tonic", "rpc=false"),
            #[cfg(feature = "puroro-rpc")]
            ("rpc", "tonic=false,rpc=true"),
        ]
    }

    #[test]
    fn multi_file_same_package_merges_into_single_stub_container() {
        for &(mod_name, param) in enabled_params() {
            let content = lib_rs(&two_file_same_package_request("shared", Some(param)));
            assert_single_container_and_no_dup_root(&content, mod_name);
            assert!(
                content.contains("#[allow(ambiguous_glob_reexports)]"),
                "missing allow(ambiguous_glob_reexports) for {mod_name}:\n{content}"
            );
            assert!(
                content.contains(&format!("pub use self::{mod_name}::alpha_server::*;")),
                "{content}"
            );
            assert!(
                content.contains(&format!("pub use self::{mod_name}::beta_server::*;")),
                "{content}"
            );
        }
    }

    #[test]
    fn multi_file_empty_package_merges_into_single_root_stub_container() {
        for &(mod_name, param) in enabled_params() {
            let content = lib_rs(&two_file_same_package_request("", Some(param)));
            assert_single_container_and_no_dup_root(&content, mod_name);
            assert!(
                content.contains("#[allow(ambiguous_glob_reexports)]"),
                "missing allow(ambiguous_glob_reexports) for root {mod_name}:\n{content}"
            );
        }
    }

    #[test]
    fn stub_container_collides_with_package_segment_in_both_orders() {
        for &(mod_name, param) in enabled_params() {
            for base_pkg in ["", "foo"] {
                let subpkg = if base_pkg.is_empty() {
                    mod_name.to_owned()
                } else {
                    format!("{base_pkg}.{mod_name}")
                };
                let pkg_file = ProtoFile {
                    messages: vec![msg_with_field("Holder")],
                    ..desc::proto_file("subpkg.proto", &subpkg)
                };
                let svc_file = service_file("svc.proto", base_pkg, "Req", "Resp", "Svc", "Call");

                for files in [
                    vec![pkg_file.clone(), svc_file.clone()],
                    vec![svc_file, pkg_file],
                ] {
                    let mut req = desc::request(files);
                    req.meta.parameter = Some(param.into());
                    let err = generate(&req).expect_err("expected package collision");
                    let msg = err.to_string();
                    assert!(
                        msg.contains(mod_name) && msg.contains(&subpkg),
                        "unexpected collision error for `{subpkg}` ({param}): {msg}"
                    );
                }
            }
        }
    }

    #[test]
    fn stub_container_collides_with_message_companion_in_both_orders_and_same_file() {
        for &(mod_name, param) in enabled_params() {
            let msg_type = if mod_name == "tonic" { "Tonic" } else { "Rpc" };
            for base_pkg in ["", "foo"] {
                let msg_fqn = ProtoFqn::from_package_path(base_pkg, &[msg_type]);
                let msg_file = ProtoFile {
                    messages: vec![msg_with_field(msg_type)],
                    ..desc::proto_file("msg.proto", base_pkg)
                };
                let svc_file = service_file("svc.proto", base_pkg, "Req", "Resp", "Svc", "Call");

                // Two-file orders.
                for files in [
                    vec![msg_file.clone(), svc_file.clone()],
                    vec![svc_file.clone(), msg_file],
                ] {
                    let mut req = desc::request(files);
                    req.meta.parameter = Some(param.into());
                    let err = generate(&req).expect_err("expected message companion collision");
                    let msg = err.to_string();
                    assert!(
                        msg.contains(mod_name) && msg.contains(&msg_fqn.to_string()),
                        "unexpected collision error for `{msg_fqn}` ({param}): {msg}"
                    );
                }

                // Single file defining both.
                let mut combined = svc_file;
                combined.name = "combined.proto".into();
                combined.messages.push(msg_with_field(msg_type));
                let mut req = desc::request(vec![combined]);
                req.meta.parameter = Some(param.into());
                let err = generate(&req).expect_err("expected single-file message collision");
                let msg = err.to_string();
                assert!(
                    msg.contains(mod_name) && msg.contains(&msg_fqn.to_string()),
                    "unexpected single-file collision error for `{msg_fqn}` ({param}): {msg}"
                );
            }
        }
    }

    #[test]
    fn empty_message_with_stub_name_does_not_collide() {
        for &(mod_name, param) in enabled_params() {
            let msg_type = if mod_name == "tonic" { "Tonic" } else { "Rpc" };
            for base_pkg in ["", "foo"] {
                let mut file = service_file("svc.proto", base_pkg, "Req", "Resp", "Svc", "Call");
                // Empty message has no companion module, so it does not occupy `mod tonic`/`mod rpc`.
                file.messages.push(desc::message(msg_type));
                let mut req = desc::request(vec![file]);
                req.meta.parameter = Some(param.into());
                let content = lib_rs(&req);
                assert_single_container_and_no_dup_root(&content, mod_name);
            }
        }
    }

    #[test]
    fn suppressed_stub_family_does_not_collide() {
        for &(mod_name, _param) in enabled_params() {
            let msg_type = if mod_name == "tonic" { "Tonic" } else { "Rpc" };
            let suppress = "tonic=false,rpc=false";
            let mut svc_file = service_file("svc.proto", "foo", "Req", "Resp", "Svc", "Call");
            svc_file.messages.push(msg_with_field(msg_type));
            let mut req = desc::request(vec![
                ProtoFile {
                    messages: vec![msg_with_field("Holder")],
                    ..desc::proto_file("subpkg.proto", format!("foo.{mod_name}"))
                },
                svc_file,
            ]);
            req.meta.parameter = Some(suppress.into());
            generate(&req).expect("suppressed stubs must not collide");
        }
    }

    #[test]
    fn duplicate_leaf_service_stub_names_return_codegen_error() {
        for &(_mod_name, param) in enabled_params() {
            for package in ["", "dup"] {
                let fqn_a = ProtoFqn::from_package_path(package, &["FooBar"]);
                let fqn_b = ProtoFqn::from_package_path(package, &["foo_bar"]);

                // Across two files.
                let mut req = desc::request(vec![
                    service_file("a.proto", package, "AReq", "AResp", "FooBar", "Call"),
                    service_file("b.proto", package, "BReq", "BResp", "foo_bar", "Call"),
                ]);
                req.meta.parameter = Some(param.into());
                let err = generate(&req).expect_err("expected cross-file duplicate leaf error");
                let msg = err.to_string();
                assert!(
                    msg.contains("foo_bar_")
                        && msg.contains(&fqn_a.to_string())
                        && msg.contains(&fqn_b.to_string())
                        && msg.contains("a.proto")
                        && msg.contains("b.proto"),
                    "unexpected cross-file duplicate error ({param}, pkg=`{package}`): {msg}"
                );

                // Within a single file.
                let req_fqn = ProtoFqn::from_package_path(package, &["Req"]);
                let resp_fqn = ProtoFqn::from_package_path(package, &["Resp"]);
                let mut single = desc::request(vec![ProtoFile {
                    messages: vec![msg_with_field("Req"), msg_with_field("Resp")],
                    services: vec![
                        desc::service(
                            "FooBar",
                            vec![desc::method("Call", req_fqn.clone(), resp_fqn.clone())],
                        ),
                        desc::service("foo_bar", vec![desc::method("Call", req_fqn, resp_fqn)]),
                    ],
                    ..desc::proto_file("single.proto", package)
                }]);
                single.meta.parameter = Some(param.into());
                let err = generate(&single).expect_err("expected same-file duplicate leaf error");
                let msg = err.to_string();
                assert!(
                    msg.contains("foo_bar_")
                        && msg.contains(&fqn_a.to_string())
                        && msg.contains(&fqn_b.to_string())
                        && msg.contains("single.proto"),
                    "unexpected same-file duplicate error ({param}, pkg=`{package}`): {msg}"
                );
            }
        }
    }

    #[test]
    fn same_service_name_in_different_packages_succeeds() {
        for &(mod_name, param) in enabled_params() {
            let mut req = desc::request(vec![
                service_file("alpha.proto", "alpha", "Req", "Resp", "Greeter", "Call"),
                service_file("beta.proto", "beta", "Req", "Resp", "Greeter", "Call"),
            ]);
            req.meta.parameter = Some(param.into());
            let content = lib_rs(&req);
            let file = parse_file(&content).expect("generated lib.rs must parse");
            assert_eq!(
                content.matches(&format!("pub mod {mod_name} {{")).count(),
                2,
                "expected one `{mod_name}` container per package:\n{content}"
            );
            assert!(
                content.contains("pub use self::") && file.items.len() >= 2,
                "{content}"
            );
        }
    }
}
