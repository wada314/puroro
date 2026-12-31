//! Emit allocator-aware companion stubs under `pub mod rpc`.
//!
//! Module names match tonic's `{snake}_client` / `{snake}_server`. The caller
//! wraps them in `rpc` and glob re-exports into the package module. Container
//! gating is handled by the caller (`rpc` when server stubs are emitted,
//! `rpc-h2` when client-only); when both sides are emitted, `{snake}_client`
//! carries `#[cfg(feature = "rpc-h2")]` so server/core stubs build without
//! `puroro-rpc/h2` or `tokio`.

use super::docs;
use super::type_path::fqn_to_message_root_path;
use crate::descriptor::Comments;
use crate::error::{Error, Result};
use crate::proto_ident::RustIdentKind;
use crate::resolved::{Method, Service};
use ::proc_macro2::TokenStream;
use ::quote::quote;
use ::std::collections::HashMap;
use ::std::vec::Vec;
use ::syn::{Attribute, ItemMod, parse_quote};

/// Inherent method names emitted (or reserved) on generated `{Service}Client`.
const RESERVED_CLIENT_METHODS: &[&str] = &[
    "connect",
    "new",
    "max_decoding_message_size",
    "max_encoding_message_size",
    "into_inner",
    "get_ref",
    "get_mut",
];

struct ClientMethodOrigin {
    rpc_name: String,
    is_bidi_helper: bool,
}

fn describe_client_method(ident: &str, rpc_name: &str, is_bidi_helper: bool) -> String {
    if is_bidi_helper {
        format!("generated bidi helper `{ident}` for RPC `{rpc_name}`")
    } else {
        format!("RPC `{rpc_name}`")
    }
}

fn register_client_method(
    seen: &mut HashMap<String, ClientMethodOrigin>,
    full_service_name: &str,
    ident: String,
    rpc_name: &str,
    is_bidi_helper: bool,
) -> Result<()> {
    if RESERVED_CLIENT_METHODS.contains(&ident.as_str()) {
        let current = describe_client_method(&ident, rpc_name, is_bidi_helper);
        return Err(Error::Codegen(format!(
            "service `{full_service_name}`: {current} collides with reserved client method `{ident}`"
        )));
    }
    if let Some(existing) = seen.get(&ident) {
        let current = describe_client_method(&ident, rpc_name, is_bidi_helper);
        let other = describe_client_method(&ident, &existing.rpc_name, existing.is_bidi_helper);
        return Err(Error::Codegen(format!(
            "service `{full_service_name}`: {current} collides with {other} on client method `{ident}`"
        )));
    }
    seen.insert(
        ident,
        ClientMethodOrigin {
            rpc_name: rpc_name.to_owned(),
            is_bidi_helper,
        },
    );
    Ok(())
}

enum MethodKind {
    Unary,
    ServerStreaming,
    ClientStreaming,
    Bidi,
}

fn doc_with_separator(comments: &Comments) -> (Option<Attribute>, Option<Attribute>) {
    match docs::doc_attr(comments) {
        Some(doc) => (Some(doc), Some(parse_quote! { #[doc = ""] })),
        None => (None, None),
    }
}

/// Render `{snake}_server` and/or `{snake}_client` modules for `service`.
pub(super) fn render_rpc_service_items(
    service: &Service<'_>,
    package: &str,
    build_client: bool,
    build_server: bool,
) -> Result<Vec<ItemMod>> {
    if !build_client && !build_server {
        return Ok(Vec::new());
    }
    let service_ident = service.name().to_ident(RustIdentKind::Type)?;
    let server_mod = service
        .name()
        .with_suffix("_server")
        .to_ident(RustIdentKind::Module)?;
    let client_mod = service
        .name()
        .with_suffix("_client")
        .to_ident(RustIdentKind::Module)?;
    let server_ident = service
        .name()
        .with_suffix("Server")
        .to_ident(RustIdentKind::Type)?;
    let client_ident = service
        .name()
        .with_suffix("Client")
        .to_ident(RustIdentKind::Type)?;

    let (service_doc, service_doc_sep) = doc_with_separator(service.comments());

    let full_service_name = if package.is_empty() {
        service.name().as_str().to_owned()
    } else {
        format!("{package}.{}", service.name())
    };
    if build_client {
        // Validate all regular client RPC methods before bidi `open_*` helpers so
        // `Chat` + `OpenChat` reports the same helper-vs-RPC collision in either order.
        let mut seen_client_methods = HashMap::new();
        for method in service.methods() {
            let fn_ident = method.name().to_ident(RustIdentKind::Method)?;
            register_client_method(
                &mut seen_client_methods,
                &full_service_name,
                fn_ident.to_string(),
                method.name().as_str(),
                false,
            )?;
        }
        for method in service.methods() {
            if method.client_streaming() && method.server_streaming() {
                let open_ident = method
                    .name()
                    .with_prefix("open_")
                    .to_ident(RustIdentKind::Method)?;
                register_client_method(
                    &mut seen_client_methods,
                    &full_service_name,
                    open_ident.to_string(),
                    method.name().as_str(),
                    true,
                )?;
            }
        }
    }

    let mut trait_methods = Vec::new();
    let mut call_arms = Vec::new();
    let mut grpc_paths = Vec::new();
    let mut client_methods = Vec::new();
    let mut client_bidi_items = Vec::new();

    for method in service.methods() {
        let kind = if method.client_streaming() && method.server_streaming() {
            MethodKind::Bidi
        } else if method.client_streaming() {
            MethodKind::ClientStreaming
        } else if method.server_streaming() {
            MethodKind::ServerStreaming
        } else {
            MethodKind::Unary
        };
        let path = push_method(
            package,
            service.name().as_str(),
            &service_ident,
            &client_mod,
            method,
            kind,
            build_server.then_some(&mut trait_methods),
            build_server.then_some(&mut call_arms),
            build_client.then_some(&mut client_methods),
            build_client.then_some(&mut client_bidi_items),
        )?;
        if build_server {
            grpc_paths.push(path);
        }
    }

    let mut modules = Vec::new();

    if build_server {
        let trait_doc_head = format!("Generated service trait for `{service_ident}`.");
        let server_doc_head = format!(
            "Router that implements [`::puroro_rpc::codegen::Service`] for `{service_ident}`."
        );
        let server_doc_mode = format!(
            "`Mode` selects the response allocator resolved via \
             [`::puroro_rpc::codegen::ResponseAlloc`] so `T: {service_ident}<AReq, Mode::Alloc>` \
             supports both fixed allocators ([`::puroro_rpc::codegen::FixedAlloc`]) and \
             per-RPC arena reuse ([`::puroro_rpc::codegen::SameAsRequest`]). Prefer \
             [`Self::new`] when responses use [`::allocator_api2::alloc::Global`]; use \
             [`Self::with_request_alloc`] with [`::puroro_rpc::ArenaPool`] or \
             [`::puroro_rpc::LocalArenaPool`] so both requests and responses share \
             the per-RPC arena; use [`Self::with_response_alloc`] for a different \
             fixed `AResp`."
        );
        let with_request_alloc_doc = format!(
            "Use this with [`::puroro_rpc::ArenaPool`] or \
             [`::puroro_rpc::LocalArenaPool`] when `T` implements \
             `for<'a> {service_ident}<&'a Bump>` so both requests and responses live in \
             the per-RPC arena."
        );
        let (
            handles_path_param,
            handles_path_body,
            req_alloc_param,
            metadata_param,
            chunks_param,
            call_body,
        ) = if grpc_paths.is_empty() {
            (
                quote! { _path },
                quote! { false },
                quote! { _request_alloc },
                quote! { _metadata },
                quote! { _chunks },
                quote! { ::puroro_rpc::codegen::invoke_unimplemented(path, writer).await },
            )
        } else {
            (
                quote! { path },
                quote! { ::core::matches!(path, #(#grpc_paths)|*) },
                quote! { request_alloc },
                quote! { metadata },
                quote! { chunks },
                quote! {
                    match path {
                        #(#call_arms)*
                        _ => ::puroro_rpc::codegen::invoke_unimplemented(path, writer).await,
                    }
                },
            )
        };

        let server_module: ItemMod = parse_quote! {
            pub mod #server_mod {
                /// Fully-qualified protobuf service name.
                pub const SERVICE_NAME: &'static str = #full_service_name;

                #service_doc
                #service_doc_sep
                #[doc = #trait_doc_head]
                ///
                /// Unary, client-streaming, server-streaming, and bidi methods are
                /// async. Unary and client-streaming return one response message
                /// (client-streaming takes a request [`::puroro_rpc::Streaming`]).
                /// Server-streaming and bidi return [`::puroro_rpc::Response`]`<Stream>`
                /// — initial metadata on the response, messages on the stream.
                /// Futures and stream types are not required to be `Send` (bump /
                /// current-thread friendly). A blocking call inside an `async fn`
                /// still occupies the connection task until it returns.
                ///
                /// Implementors typically depend on `futures` (or another
                /// `Stream`/`stream::iter` provider) in addition to `puroro-rpc`.
                ///
                /// `async_fn_in_trait` is allowed on purpose: we must not bake
                /// `Send` into the returned `Future` (unlike the lint's default
                /// suggestion).
                #[allow(async_fn_in_trait)]
                pub trait #service_ident <AReq, AResp = AReq>
                where
                    AReq: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                    AResp: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                {
                    #(#trait_methods)*
                }

                #service_doc
                #service_doc_sep
                #[doc = #server_doc_head]
                ///
                #[doc = #server_doc_mode]
                #[derive(::core::clone::Clone, ::core::fmt::Debug)]
                pub struct #server_ident <
                    T,
                    Mode = ::puroro_rpc::codegen::FixedAlloc<::allocator_api2::alloc::Global>,
                > {
                    inner: T,
                    _response_alloc: ::core::marker::PhantomData<fn() -> Mode>,
                }

                impl<T> #server_ident <T> {
                    /// Wraps `inner` with [`::allocator_api2::alloc::Global`] response messages.
                    pub fn new(inner: T) -> Self {
                        Self::with_response_alloc(inner)
                    }

                    /// Wraps `inner` using each RPC's request allocator for responses as well
                    /// (`AResp = AReq`).
                    ///
                    #[doc = #with_request_alloc_doc]
                    pub fn with_request_alloc(
                        inner: T,
                    ) -> #server_ident <T, ::puroro_rpc::codegen::SameAsRequest> {
                        #server_ident {
                            inner,
                            _response_alloc: ::core::marker::PhantomData,
                        }
                    }

                    /// Wraps `inner` with an explicit fixed response allocator `AResp`.
                    pub fn with_response_alloc<AResp>(
                        inner: T,
                    ) -> #server_ident <T, ::puroro_rpc::codegen::FixedAlloc<AResp>> {
                        #server_ident {
                            inner,
                            _response_alloc: ::core::marker::PhantomData,
                        }
                    }
                }

                impl<T, Mode> #server_ident <T, Mode> {
                    /// Fully-qualified protobuf service name.
                    pub const SERVICE_NAME: &'static str = #full_service_name;

                    pub fn into_inner(self) -> T {
                        self.inner
                    }

                    pub fn get_ref(&self) -> &T {
                        &self.inner
                    }

                    pub fn get_mut(&mut self) -> &mut T {
                        &mut self.inner
                    }
                }

                impl<AReq, Mode, T> ::puroro_rpc::codegen::Service<AReq> for #server_ident <T, Mode>
                where
                    AReq: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                    Mode: ::puroro_rpc::codegen::ResponseAlloc<AReq>,
                    T: self::#service_ident <AReq, Mode::Alloc>,
                {
                    fn handles_path(&self, #handles_path_param: &str) -> bool {
                        #handles_path_body
                    }

                    async fn call<'a>(
                        &'a self,
                        path: &'a str,
                        #req_alloc_param: AReq,
                        #metadata_param: ::puroro_rpc::Metadata,
                        #chunks_param: ::puroro_rpc::transport::ByteChunkStream,
                        writer: ::std::boxed::Box<dyn ::puroro_rpc::transport::ResponseWriter + 'a>,
                    ) -> ::core::result::Result<(), ::puroro_rpc::Status>
                    where
                        AReq: 'a,
                    {
                        #call_body
                    }
                }
            }
        };
        modules.push(server_module);
    }

    if build_client {
        let client_doc_head =
            format!("Client for `{service_ident}` over [`::puroro_rpc::h2::Channel`].");
        let client_doc_h2 = "Requires the generated crate's `rpc-h2` feature (which enables \
            `puroro-rpc/h2`). Request and response allocators are independent (`AReq` / `AResp`); \
            pass the response allocator into each call (`Global` or `&Bump`).";
        // When both sides are emitted, the parent `pub mod rpc` uses `feature = "rpc"`,
        // so gate the client submodule on `rpc-h2`. For client-only emission the parent
        // container already carries `#[cfg(feature = "rpc-h2")]`.
        let client_cfg: Option<Attribute> = if build_server {
            Some(parse_quote!(#[cfg(feature = "rpc-h2")]))
        } else {
            None
        };
        let client_module: ItemMod = parse_quote! {
            #client_cfg
            pub mod #client_mod {
                #service_doc
                #service_doc_sep
                #[doc = #client_doc_head]
                ///
                #[doc = #client_doc_h2]
                #[derive(::core::clone::Clone, ::core::fmt::Debug)]
                pub struct #client_ident {
                    channel: ::puroro_rpc::h2::Channel,
                }

                impl #client_ident {
                    /// Fully-qualified protobuf service name.
                    pub const SERVICE_NAME: &'static str = #full_service_name;

                    /// Connects to `uri` over HTTP/2 and wraps the resulting
                    /// [`::puroro_rpc::h2::Channel`].
                    pub async fn connect(
                        uri: impl ::puroro_rpc::h2::TryIntoUri,
                    ) -> ::core::result::Result<Self, ::puroro_rpc::h2::Error> {
                        let channel = ::puroro_rpc::h2::Channel::connect(uri).await?;
                        ::core::result::Result::Ok(Self::new(channel))
                    }

                    pub fn new(channel: ::puroro_rpc::h2::Channel) -> Self {
                        Self { channel }
                    }

                    /// Sets the maximum inbound gRPC message payload size accepted by this
                    /// client (defaults to [`::puroro_rpc::DEFAULT_MAX_DECODING_MESSAGE_SIZE`]).
                    pub fn max_decoding_message_size(mut self, limit: usize) -> Self {
                        self.channel = self.channel.max_decoding_message_size(limit);
                        self
                    }

                    /// Sets the maximum outbound gRPC message payload size encoded by this
                    /// client (defaults to [`::puroro_rpc::DEFAULT_MAX_ENCODING_MESSAGE_SIZE`]).
                    pub fn max_encoding_message_size(mut self, limit: usize) -> Self {
                        self.channel = self.channel.max_encoding_message_size(limit);
                        self
                    }

                    pub fn into_inner(self) -> ::puroro_rpc::h2::Channel {
                        self.channel
                    }

                    pub fn get_ref(&self) -> &::puroro_rpc::h2::Channel {
                        &self.channel
                    }

                    pub fn get_mut(&mut self) -> &mut ::puroro_rpc::h2::Channel {
                        &mut self.channel
                    }

                    #(#client_methods)*
                }

                #(#client_bidi_items)*
            }
        };
        modules.push(client_module);
    }

    Ok(modules)
}

fn bidi_tag_ident(
    client_mod: &::proc_macro2::Ident,
    open_fn_name: &::proc_macro2::Ident,
) -> ::proc_macro2::Ident {
    let client_mod_str = client_mod.to_string();
    let client_mod_name = client_mod_str.strip_prefix("r#").unwrap_or(&client_mod_str);
    let open_fn_str = open_fn_name.to_string();
    let open_fn = open_fn_str.strip_prefix("r#").unwrap_or(&open_fn_str);
    ::quote::format_ident!("__puroro_bidi_{client_mod_name}_{open_fn}")
}

#[allow(clippy::too_many_arguments)]
fn push_method(
    package: &str,
    service_name: &str,
    service_ident: &::proc_macro2::Ident,
    client_mod: &::proc_macro2::Ident,
    method: &Method<'_>,
    kind: MethodKind,
    trait_methods: Option<&mut Vec<TokenStream>>,
    call_arms: Option<&mut Vec<TokenStream>>,
    client_methods: Option<&mut Vec<TokenStream>>,
    client_bidi_items: Option<&mut Vec<TokenStream>>,
) -> Result<String> {
    let fn_name = method.name().to_ident(RustIdentKind::Method)?;
    let req_path = fqn_to_message_root_path(method.input())?;
    let resp_path = fqn_to_message_root_path(method.output())?;
    let grpc_path = grpc_path(package, service_name, method.name().as_str());
    let (method_doc, method_doc_sep) = doc_with_separator(method.comments());

    match kind {
        MethodKind::ServerStreaming => {
            if let Some(trait_methods) = trait_methods {
                trait_methods.push(quote! {
                    #method_doc
                    #method_doc_sep
                    /// Server-streaming: one request, then a response message stream
                    /// (not `Send`-bounded).
                    async fn #fn_name(
                        &self,
                        request: ::puroro_rpc::Request<#req_path <AReq>>,
                    ) -> ::core::result::Result<
                        ::puroro_rpc::Response<
                            impl ::puroro_rpc::Stream<
                                Item = ::core::result::Result<
                                    #resp_path <AResp>,
                                    ::puroro_rpc::Status,
                                >,
                            >,
                        >,
                        ::puroro_rpc::Status,
                    >;
                });
            }
            if let Some(call_arms) = call_arms {
                call_arms.push(quote! {
                    #grpc_path => ::puroro_rpc::codegen::invoke_server_streaming(
                        request_alloc,
                        metadata,
                        chunks,
                        writer,
                        |request| <T as self::#service_ident <AReq, Mode::Alloc>>::#fn_name(&self.inner, request),
                    )
                    .await,
                });
            }
            if let Some(client_methods) = client_methods {
                client_methods.push(quote! {
                    #method_doc
                    pub async fn #fn_name <AReq, AResp>(
                        &self,
                        request: impl ::core::convert::Into<::puroro_rpc::Request<#req_path <AReq>>>,
                        response_alloc: AResp,
                    ) -> ::core::result::Result<
                        ::puroro_rpc::Response<::puroro_rpc::Streaming<#resp_path <AResp>>>,
                        ::puroro_rpc::Status,
                    >
                    where
                        AReq: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                        AResp: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                    {
                        self.channel
                            .call_server_streaming(#grpc_path, request.into(), response_alloc)
                            .await
                    }
                });
            }
        }
        MethodKind::ClientStreaming => {
            if let Some(trait_methods) = trait_methods {
                trait_methods.push(quote! {
                    #method_doc
                    #method_doc_sep
                    /// Client-streaming: request message stream in, one response
                    /// message out (request stream is not `Send`-bounded).
                    async fn #fn_name(
                        &self,
                        request: ::puroro_rpc::Request<::puroro_rpc::Streaming<#req_path <AReq>>>,
                    ) -> ::core::result::Result<
                        ::puroro_rpc::Response<#resp_path <AResp>>,
                        ::puroro_rpc::Status,
                    >;
                });
            }
            if let Some(call_arms) = call_arms {
                call_arms.push(quote! {
                    #grpc_path => ::puroro_rpc::codegen::invoke_client_streaming(
                        request_alloc,
                        metadata,
                        chunks,
                        writer,
                        |request| <T as self::#service_ident <AReq, Mode::Alloc>>::#fn_name(&self.inner, request),
                    )
                    .await,
                });
            }
            if let Some(client_methods) = client_methods {
                client_methods.push(quote! {
                    #method_doc
                    pub async fn #fn_name <ReqStream, AReq, AResp>(
                        &self,
                        request: ::puroro_rpc::Request<ReqStream>,
                        response_alloc: AResp,
                    ) -> ::core::result::Result<
                        ::puroro_rpc::Response<#resp_path <AResp>>,
                        ::puroro_rpc::Status,
                    >
                    where
                        ReqStream: ::puroro_rpc::Stream<
                                Item = ::core::result::Result<#req_path <AReq>, ::puroro_rpc::Status>,
                            >,
                        AReq: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                        AResp: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                    {
                        self.channel
                            .call_client_streaming(#grpc_path, request, response_alloc)
                            .await
                    }
                });
            }
        }
        MethodKind::Bidi => {
            if let Some(trait_methods) = trait_methods {
                trait_methods.push(quote! {
                    #method_doc
                    #method_doc_sep
                    /// Bidi: request message stream in, response message stream out
                    /// (not `Send`-bounded).
                    async fn #fn_name(
                        &self,
                        request: ::puroro_rpc::Request<::puroro_rpc::Streaming<#req_path <AReq>>>,
                    ) -> ::core::result::Result<
                        ::puroro_rpc::Response<
                            impl ::puroro_rpc::Stream<
                                Item = ::core::result::Result<
                                    #resp_path <AResp>,
                                    ::puroro_rpc::Status,
                                >,
                            >,
                        >,
                        ::puroro_rpc::Status,
                    >;
                });
            }
            if let Some(call_arms) = call_arms {
                call_arms.push(quote! {
                    #grpc_path => ::puroro_rpc::codegen::invoke_bidi(
                        request_alloc,
                        metadata,
                        chunks,
                        writer,
                        |request| <T as self::#service_ident <AReq, Mode::Alloc>>::#fn_name(&self.inner, request),
                    )
                    .await,
                });
            }
            if let Some(client_methods) = client_methods {
                let open_fn_name = method
                    .name()
                    .with_prefix("open_")
                    .to_ident(RustIdentKind::Method)?;
                let tag_ident = bidi_tag_ident(client_mod, &open_fn_name);
                let open_doc = format!(
                    "For `!Send` or non-`'static` outbound requests (such as `&Bump`), \
                     call [`Self::{open_fn_name}`] directly."
                );
                let open_method_doc = format!(
                    "Opens the `{}` bidirectional stream with `!Send`-friendly handles.",
                    method.name()
                );
                if let Some(client_bidi_items) = client_bidi_items {
                    client_bidi_items.push(quote! {
                        #[doc(hidden)]
                        #[allow(non_camel_case_types)]
                        #[derive(::core::fmt::Debug)]
                        pub struct #tag_ident;

                        impl<A> ::puroro_rpc::h2::BidiRequest<#tag_ident> for #req_path <A>
                        where
                            A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                        {
                        }
                    });
                }
                client_methods.push(quote! {
                    #method_doc
                    #method_doc_sep
                    #[doc = #open_doc]
                    pub async fn #fn_name <ReqStream, AReq, AResp>(
                        &self,
                        request: ::puroro_rpc::Request<ReqStream>,
                        response_alloc: AResp,
                    ) -> ::core::result::Result<
                        ::puroro_rpc::Response<::puroro_rpc::Streaming<#resp_path <AResp>>>,
                        ::puroro_rpc::Status,
                    >
                    where
                        ReqStream: ::puroro_rpc::Stream<
                                Item = ::core::result::Result<#req_path <AReq>, ::puroro_rpc::Status>,
                            > + ::std::marker::Send
                            + 'static,
                        AReq: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                        #req_path <AReq>: ::std::marker::Send + 'static,
                        AResp: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                    {
                        self.channel
                            .call_bidi(#grpc_path, request, response_alloc)
                            .await
                    }

                    #[doc = #open_method_doc]
                    pub async fn #open_fn_name <AResp>(
                        &self,
                        metadata: ::puroro_rpc::Metadata,
                        response_alloc: AResp,
                    ) -> ::core::result::Result<
                        (
                            ::puroro_rpc::h2::TypedBidiSender<#tag_ident>,
                            ::puroro_rpc::h2::BidiResponse<#resp_path <AResp>>,
                        ),
                        ::puroro_rpc::Status,
                    >
                    where
                        AResp: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                    {
                        let (tx, resp) = self
                            .channel
                            .open_bidi(#grpc_path, metadata, response_alloc)
                            .await?;
                        ::core::result::Result::Ok((::puroro_rpc::h2::TypedBidiSender::new(tx), resp))
                    }
                });
            }
        }
        MethodKind::Unary => {
            if let Some(trait_methods) = trait_methods {
                trait_methods.push(quote! {
                    #method_doc
                    #method_doc_sep
                    /// Unary: one request message, one response message
                    /// (not `Send`-bounded).
                    async fn #fn_name(
                        &self,
                        request: ::puroro_rpc::Request<#req_path <AReq>>,
                    ) -> ::core::result::Result<
                        ::puroro_rpc::Response<#resp_path <AResp>>,
                        ::puroro_rpc::Status,
                    >;
                });
            }
            if let Some(call_arms) = call_arms {
                call_arms.push(quote! {
                    #grpc_path => ::puroro_rpc::codegen::invoke_unary(
                        request_alloc,
                        metadata,
                        chunks,
                        writer,
                        |request| <T as self::#service_ident <AReq, Mode::Alloc>>::#fn_name(&self.inner, request),
                    )
                    .await,
                });
            }
            if let Some(client_methods) = client_methods {
                client_methods.push(quote! {
                    #method_doc
                    pub async fn #fn_name <AReq, AResp>(
                        &self,
                        request: impl ::core::convert::Into<::puroro_rpc::Request<#req_path <AReq>>>,
                        response_alloc: AResp,
                    ) -> ::core::result::Result<
                        ::puroro_rpc::Response<#resp_path <AResp>>,
                        ::puroro_rpc::Status,
                    >
                    where
                        AReq: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                        AResp: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                    {
                        self.channel
                            .call_unary(#grpc_path, request.into(), response_alloc)
                            .await
                    }
                });
            }
        }
    }
    Ok(grpc_path)
}

fn grpc_path(package: &str, service: &str, method: &str) -> String {
    if package.is_empty() {
        format!("/{service}/{method}")
    } else {
        format!("/{package}.{service}/{method}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::test_helpers as desc;
    use crate::descriptor::{MethodDesc, ProtoFile, ProtoFqn, ServiceDesc};
    use crate::resolved::{Arena, resolve};
    use ::syn::{Expr, Item, Lit, Meta};

    fn doc_strings(attrs: &[Attribute]) -> Vec<String> {
        attrs
            .iter()
            .filter_map(|attr| {
                if !attr.path().is_ident("doc") {
                    return None;
                }
                let Meta::NameValue(nv) = &attr.meta else {
                    return None;
                };
                let Expr::Lit(expr_lit) = &nv.value else {
                    return None;
                };
                let Lit::Str(lit) = &expr_lit.lit else {
                    return None;
                };
                Some(lit.value())
            })
            .collect()
    }

    #[test]
    fn client_streaming_omits_send_static_while_bidi_keeps_them() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![
                    MethodDesc {
                        client_streaming: true,
                        ..desc::method("Upload", req_fqn.clone(), resp_fqn.clone())
                    },
                    MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("Chat", req_fqn, resp_fqn)
                    },
                ],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let modules = render_rpc_service_items(svc, "example", true, true).unwrap();
        let client_mod = &modules[1];
        let impl_block = client_mod
            .content
            .as_ref()
            .unwrap()
            .1
            .iter()
            .find_map(|item| match item {
                Item::Impl(i) => Some(i),
                _ => None,
            })
            .expect("client impl block");

        let find_method = |name: &str| {
            impl_block
                .items
                .iter()
                .find_map(|item| match item {
                    ::syn::ImplItem::Fn(f) if f.sig.ident == name => Some(f),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing method {name}"))
        };

        let upload = find_method("upload");
        let upload_where = upload.sig.generics.where_clause.as_ref().unwrap();
        let upload_where_str = quote!(#upload_where).to_string();
        assert!(
            !upload_where_str.contains("Send"),
            "client-streaming should not require Send: {upload_where_str}"
        );
        assert!(
            !upload_where_str.contains("'static"),
            "client-streaming should not require 'static: {upload_where_str}"
        );

        let chat = find_method("chat");
        let chat_where = chat.sig.generics.where_clause.as_ref().unwrap();
        let send_static_predicates: Vec<String> = chat_where
            .predicates
            .iter()
            .map(|p| quote!(#p).to_string())
            .filter(|s| s.contains("Send") && s.contains("'static"))
            .collect();
        assert_eq!(
            send_static_predicates.len(),
            2,
            "bidi client method should retain Send + 'static on both ReqStream and Req<AReq>: {send_static_predicates:?}"
        );

        let open_chat = find_method("open_chat");
        let open_chat_where = open_chat.sig.generics.where_clause.as_ref().unwrap();
        let open_chat_where_str = quote!(#open_chat_where).to_string();
        assert!(
            !open_chat_where_str.contains("Send"),
            "open_chat must not require Send: {open_chat_where_str}"
        );
        assert!(
            !open_chat_where_str.contains("'static"),
            "open_chat must not require 'static: {open_chat_where_str}"
        );
        let open_chat_str = quote!(#open_chat).to_string();
        assert!(
            open_chat_str
                .contains("open_bidi (\"/example.Echo/Chat\" , metadata , response_alloc)"),
            "open_chat should delegate to Channel::open_bidi: {open_chat_str}"
        );
        let chat_docs = doc_strings(&chat.attrs);
        assert!(
            chat_docs.iter().any(|d| d.contains("[`Self::open_chat`]")),
            "chat docs should point to Self::open_chat: {chat_docs:?}"
        );
    }

    #[test]
    fn open_bidi_helper_collision_returns_codegen_error() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![
                    MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("Chat", req_fqn.clone(), resp_fqn.clone())
                    },
                    desc::method("OpenChat", req_fqn, resp_fqn),
                ],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let err = render_rpc_service_items(svc, "example", true, false)
            .expect_err("expected open_chat collision error");
        let msg = err.to_string();
        assert!(msg.contains("open_chat"), "{msg}");
        assert!(msg.contains("Chat"), "{msg}");
        assert!(msg.contains("OpenChat"), "{msg}");
    }

    #[test]
    fn client_rejects_all_reserved_inherent_method_names() {
        let reserved = [
            ("Connect", "connect"),
            ("New", "new"),
            ("MaxDecodingMessageSize", "max_decoding_message_size"),
            ("MaxEncodingMessageSize", "max_encoding_message_size"),
            ("IntoInner", "into_inner"),
            ("GetRef", "get_ref"),
            ("GetMut", "get_mut"),
        ];
        for (proto_name, rust_name) in reserved {
            let req_fqn = ProtoFqn::parse(".example.Req");
            let resp_fqn = ProtoFqn::parse(".example.Resp");
            let file = ProtoFile {
                messages: vec![desc::message("Req"), desc::message("Resp")],
                services: vec![desc::service(
                    "Echo",
                    vec![desc::method(proto_name, req_fqn, resp_fqn)],
                )],
                ..desc::proto_file("echo.proto", "example")
            };
            let arena = Arena::new();
            let set = resolve(&arena, &[file]).unwrap();
            let svc = set.files().next().unwrap().services().next().unwrap();

            for build_server in [false, true] {
                let err = render_rpc_service_items(svc, "example", true, build_server)
                    .expect_err(&format!(
                        "expected reserved method error for {proto_name} (build_server={build_server})"
                    ));
                let msg = err.to_string();
                assert!(matches!(err, Error::Codegen(_)), "{msg}");
                assert!(
                    msg.contains("example.Echo")
                        && msg.contains(proto_name)
                        && msg.contains(rust_name),
                    "unexpected error for {proto_name}: {msg}"
                );
            }
        }
    }

    #[test]
    fn client_rejects_duplicate_normalized_names_and_bidi_open_collisions() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");

        // Duplicate normalized method names (`FooBar` + `foo_bar`).
        let dup_file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![
                    desc::method("FooBar", req_fqn.clone(), resp_fqn.clone()),
                    desc::method("foo_bar", req_fqn.clone(), resp_fqn.clone()),
                ],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[dup_file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let err = render_rpc_service_items(svc, "example", true, false)
            .expect_err("expected duplicate normalized method error");
        let msg = err.to_string();
        assert!(matches!(err, Error::Codegen(_)), "{msg}");
        assert!(
            msg.contains("example.Echo") && msg.contains("FooBar") && msg.contains("foo_bar"),
            "{msg}"
        );

        // Reverse declaration order: `OpenChat` then bidi `Chat`.
        let rev_file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![
                    desc::method("OpenChat", req_fqn.clone(), resp_fqn.clone()),
                    MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("Chat", req_fqn.clone(), resp_fqn.clone())
                    },
                ],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[rev_file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let err = render_rpc_service_items(svc, "example", true, false)
            .expect_err("expected reverse open_chat collision error");
        let msg = err.to_string();
        assert!(matches!(err, Error::Codegen(_)), "{msg}");
        assert!(
            msg.contains("example.Echo")
                && msg.contains("open_chat")
                && msg.contains("Chat")
                && msg.contains("OpenChat"),
            "{msg}"
        );

        // Two bidi methods normalizing to the same method / `open_*` ident.
        let two_bidi_file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![
                    MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("Chat", req_fqn.clone(), resp_fqn.clone())
                    },
                    MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("chat_", req_fqn, resp_fqn)
                    },
                ],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[two_bidi_file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let err = render_rpc_service_items(svc, "example", true, false)
            .expect_err("expected duplicate bidi collision error");
        let msg = err.to_string();
        assert!(matches!(err, Error::Codegen(_)), "{msg}");
        assert!(
            msg.contains("example.Echo") && msg.contains("Chat") && msg.contains("chat_"),
            "{msg}"
        );

        // Directly verify bidi helper registration checks reserved names and helper-vs-helper collisions.
        let mut seen = HashMap::new();
        let err = register_client_method(&mut seen, "example.Echo", "connect".into(), "Foo", true)
            .expect_err("expected reserved bidi helper error");
        let msg = err.to_string();
        assert!(
            matches!(err, Error::Codegen(_))
                && msg.contains("example.Echo")
                && msg.contains("Foo")
                && msg.contains("connect"),
            "{msg}"
        );

        register_client_method(&mut seen, "example.Echo", "open_chat".into(), "Chat", true)
            .unwrap();
        let err =
            register_client_method(&mut seen, "example.Echo", "open_chat".into(), "chat_", true)
                .expect_err("expected bidi helper collision error");
        let msg = err.to_string();
        assert!(
            matches!(err, Error::Codegen(_))
                && msg.contains("example.Echo")
                && msg.contains("open_chat")
                && msg.contains("Chat")
                && msg.contains("chat_"),
            "{msg}"
        );
    }

    #[test]
    fn server_only_allows_all_reserved_client_method_names() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let methods = [
            "Connect",
            "New",
            "MaxDecodingMessageSize",
            "MaxEncodingMessageSize",
            "IntoInner",
            "GetRef",
            "GetMut",
        ]
        .into_iter()
        .map(|name| desc::method(name, req_fqn.clone(), resp_fqn.clone()))
        .collect();
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service("Echo", methods)],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let modules = render_rpc_service_items(svc, "example", false, true).unwrap();
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].ident, "echo_server");
        let server_tokens = quote!(#(#modules)*).to_string();
        for rust_name in RESERVED_CLIENT_METHODS {
            assert!(
                server_tokens.contains(&format!("async fn {rust_name}")),
                "missing trait method {rust_name}: {server_tokens}"
            );
        }
    }

    #[test]
    fn build_client_and_server_flags_control_emitted_modules_and_cfg() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![desc::method("Ping", req_fqn, resp_fqn)],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();

        let modules = render_rpc_service_items(svc, "example", false, false).unwrap();
        assert!(modules.is_empty());

        let modules = render_rpc_service_items(svc, "example", false, true).unwrap();
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].ident, "echo_server");
        assert!(modules[0].attrs.is_empty());

        let modules = render_rpc_service_items(svc, "example", true, false).unwrap();
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].ident, "echo_client");
        assert!(
            modules[0].attrs.is_empty(),
            "client-only module must not duplicate parent #[cfg(feature = \"rpc-h2\")]: {:?}",
            modules[0].attrs
        );

        let modules = render_rpc_service_items(svc, "example", true, true).unwrap();
        assert_eq!(modules.len(), 2);
        assert_eq!(modules[0].ident, "echo_server");
        assert_eq!(modules[1].ident, "echo_client");
        assert!(modules[0].attrs.is_empty());
        assert_eq!(modules[1].attrs.len(), 1);
        let client_mod = &modules[1];
        let cfg_str = quote!(#client_mod).to_string();
        assert!(cfg_str.contains("feature = \"rpc-h2\""), "{cfg_str}");
    }

    #[test]
    fn forwards_proto_service_and_method_docs_and_interpolates_service_name() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![ServiceDesc {
                comments: Comments {
                    leading: Some(" Service leading doc.\n".into()),
                    trailing: None,
                },
                ..desc::service(
                    "Greeter",
                    vec![
                        MethodDesc {
                            comments: Comments {
                                leading: Some(" Unary leading doc.\n".into()),
                                trailing: None,
                            },
                            ..desc::method("SayHello", req_fqn.clone(), resp_fqn.clone())
                        },
                        MethodDesc {
                            server_streaming: true,
                            comments: Comments {
                                leading: None,
                                trailing: Some(" Server stream trailing doc.\n".into()),
                            },
                            ..desc::method("Watch", req_fqn.clone(), resp_fqn.clone())
                        },
                        MethodDesc {
                            client_streaming: true,
                            comments: Comments {
                                leading: Some(" Client stream leading doc.\n".into()),
                                trailing: None,
                            },
                            ..desc::method("Upload", req_fqn.clone(), resp_fqn.clone())
                        },
                        MethodDesc {
                            client_streaming: true,
                            server_streaming: true,
                            comments: Comments {
                                leading: None,
                                trailing: Some(" Bidi trailing doc.\n".into()),
                            },
                            ..desc::method("Chat", req_fqn.clone(), resp_fqn.clone())
                        },
                        desc::method("Silent", req_fqn, resp_fqn),
                    ],
                )
            }],
            ..desc::proto_file("greeter.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let modules = render_rpc_service_items(svc, "example", true, true).unwrap();

        let server_items = &modules[0].content.as_ref().unwrap().1;
        let trait_item = server_items
            .iter()
            .find_map(|item| match item {
                Item::Trait(t) => Some(t),
                _ => None,
            })
            .expect("service trait");
        let trait_docs = doc_strings(&trait_item.attrs);
        assert_eq!(trait_docs[0], " Service leading doc.");
        assert_eq!(trait_docs[1], "");
        assert!(
            trait_docs
                .iter()
                .any(|d| d.contains("Generated service trait for `Greeter`."))
        );
        assert!(!trait_docs.iter().any(|d| d.contains("#service_ident")));

        let server_struct = server_items
            .iter()
            .find_map(|item| match item {
                Item::Struct(s) => Some(s),
                _ => None,
            })
            .expect("server struct");
        let server_docs = doc_strings(&server_struct.attrs);
        assert_eq!(server_docs[0], " Service leading doc.");
        assert_eq!(server_docs[1], "");
        assert!(server_docs.iter().any(|d| d.contains("for `Greeter`")));
        assert!(
            server_docs
                .iter()
                .any(|d| d.contains("`T: Greeter<AReq, Mode::Alloc>`"))
        );
        assert!(!server_docs.iter().any(|d| d.contains("#service_ident")));

        let expected_method_docs = [
            ("say_hello", Some(" Unary leading doc.")),
            ("watch", Some(" Server stream trailing doc.")),
            ("upload", Some(" Client stream leading doc.")),
            ("chat", Some(" Bidi trailing doc.")),
            ("silent", None),
        ];
        for (method_name, expected_doc) in expected_method_docs {
            let method = trait_item
                .items
                .iter()
                .find_map(|item| match item {
                    ::syn::TraitItem::Fn(f) if f.sig.ident == method_name => Some(f),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing trait method {method_name}"));
            let docs = doc_strings(&method.attrs);
            match expected_doc {
                Some(text) => {
                    assert_eq!(docs[0], text, "trait method {method_name}: {docs:?}");
                    assert_eq!(docs[1], "", "trait method {method_name}: {docs:?}");
                }
                None => {
                    assert!(
                        !docs.iter().any(|d| d.is_empty()),
                        "empty comments must not emit blank doc line on {method_name}: {docs:?}"
                    );
                }
            }
        }

        let client_items = &modules[1].content.as_ref().unwrap().1;
        let client_struct = client_items
            .iter()
            .find_map(|item| match item {
                Item::Struct(s) => Some(s),
                _ => None,
            })
            .expect("client struct");
        let client_docs = doc_strings(&client_struct.attrs);
        assert_eq!(client_docs[0], " Service leading doc.");
        assert_eq!(client_docs[1], "");
        assert!(
            client_docs
                .iter()
                .any(|d| d.contains("Client for `Greeter`"))
        );
        assert!(client_docs.iter().any(|d| d.contains("rpc-h2")));
        assert!(!client_docs.iter().any(|d| d.contains("#service_ident")));

        let client_impl = client_items
            .iter()
            .find_map(|item| match item {
                Item::Impl(i) => Some(i),
                _ => None,
            })
            .expect("client impl");
        for (method_name, expected_doc) in expected_method_docs {
            let method = client_impl
                .items
                .iter()
                .find_map(|item| match item {
                    ::syn::ImplItem::Fn(f) if f.sig.ident == method_name => Some(f),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing client method {method_name}"));
            let docs = doc_strings(&method.attrs);
            match expected_doc {
                Some(text) => {
                    assert_eq!(docs[0], text, "client method {method_name}: {docs:?}");
                    if method_name == "chat" {
                        assert_eq!(docs[1], "", "bidi client method separator: {docs:?}");
                    } else {
                        assert_eq!(docs.len(), 1, "client method {method_name}: {docs:?}");
                    }
                }
                None => {
                    assert!(
                        docs.is_empty(),
                        "silent client method should have no docs: {docs:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn client_emits_connect_max_decoding_get_mut_and_into_request() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![
                    desc::method("Ping", req_fqn.clone(), resp_fqn.clone()),
                    MethodDesc {
                        server_streaming: true,
                        ..desc::method("Watch", req_fqn.clone(), resp_fqn.clone())
                    },
                    MethodDesc {
                        client_streaming: true,
                        ..desc::method("Upload", req_fqn.clone(), resp_fqn.clone())
                    },
                    MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("Chat", req_fqn, resp_fqn)
                    },
                ],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let modules = render_rpc_service_items(svc, "example", true, false).unwrap();
        let client_mod = &modules[0];
        let client_mod_tokens = quote!(#client_mod).to_string();
        assert!(
            !client_mod_tokens.contains("http ::"),
            "generated client module must not reference http:: directly: {client_mod_tokens}"
        );
        let client_impl = client_mod
            .content
            .as_ref()
            .unwrap()
            .1
            .iter()
            .find_map(|item| match item {
                Item::Impl(i) => Some(i),
                _ => None,
            })
            .expect("client impl block");
        let find_method = |name: &str| {
            client_impl
                .items
                .iter()
                .find_map(|item| match item {
                    ::syn::ImplItem::Fn(f) if f.sig.ident == name => Some(f),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing method {name}"))
        };

        let connect = find_method("connect");
        let connect_str = quote!(#connect).to_string();
        assert!(
            connect_str.contains(":: puroro_rpc :: h2 :: TryIntoUri"),
            "connect should use TryIntoUri: {connect_str}"
        );
        assert!(
            connect_str.contains(":: puroro_rpc :: h2 :: Error"),
            "connect should return h2::Error: {connect_str}"
        );
        assert!(
            connect_str.contains(":: puroro_rpc :: h2 :: Channel :: connect (uri)"),
            "connect should delegate to Channel::connect: {connect_str}"
        );

        let max_decoding = find_method("max_decoding_message_size");
        let max_decoding_str = quote!(#max_decoding).to_string();
        assert!(
            max_decoding_str.contains("self . channel . max_decoding_message_size (limit)"),
            "max_decoding_message_size should delegate to Channel: {max_decoding_str}"
        );

        let max_encoding = find_method("max_encoding_message_size");
        let max_encoding_str = quote!(#max_encoding).to_string();
        assert!(
            max_encoding_str.contains("self . channel . max_encoding_message_size (limit)"),
            "max_encoding_message_size should delegate to Channel: {max_encoding_str}"
        );

        let get_mut = find_method("get_mut");
        let get_mut_str = quote!(#get_mut).to_string();
        assert!(
            get_mut_str.contains("& mut :: puroro_rpc :: h2 :: Channel")
                && get_mut_str.contains("& mut self . channel"),
            "get_mut should return &mut Channel: {get_mut_str}"
        );

        for name in ["ping", "watch"] {
            let method = find_method(name);
            let method_str = quote!(#method).to_string();
            assert!(
                method_str.contains("impl :: core :: convert :: Into < :: puroro_rpc :: Request <"),
                "{name} should accept impl Into<Request<...>>: {method_str}"
            );
            assert!(
                method_str.contains("request . into ()"),
                "{name} should pass request.into(): {method_str}"
            );
        }

        for name in ["upload", "chat"] {
            let method = find_method(name);
            let method_str = quote!(#method).to_string();
            assert!(
                method_str.contains("request : :: puroro_rpc :: Request < ReqStream >"),
                "{name} should keep Request<ReqStream>: {method_str}"
            );
        }
    }

    #[test]
    fn server_emits_codegen_and_transport_submodule_paths() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![
                    desc::method("Ping", req_fqn.clone(), resp_fqn.clone()),
                    MethodDesc {
                        server_streaming: true,
                        ..desc::method("Watch", req_fqn.clone(), resp_fqn.clone())
                    },
                    MethodDesc {
                        client_streaming: true,
                        ..desc::method("Upload", req_fqn.clone(), resp_fqn.clone())
                    },
                    MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("Chat", req_fqn, resp_fqn)
                    },
                ],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let modules = render_rpc_service_items(svc, "example", false, true).unwrap();
        let server_tokens = quote!(#(#modules)*).to_string();

        for expected in [
            ":: puroro_rpc :: codegen :: Service",
            ":: puroro_rpc :: codegen :: ResponseAlloc",
            ":: puroro_rpc :: codegen :: SameAsRequest",
            ":: puroro_rpc :: codegen :: FixedAlloc",
            ":: puroro_rpc :: codegen :: invoke_unary",
            ":: puroro_rpc :: codegen :: invoke_server_streaming",
            ":: puroro_rpc :: codegen :: invoke_client_streaming",
            ":: puroro_rpc :: codegen :: invoke_bidi",
            ":: puroro_rpc :: codegen :: invoke_unimplemented",
            ":: puroro_rpc :: transport :: ByteChunkStream",
            ":: puroro_rpc :: transport :: ResponseWriter",
            "pub fn with_request_alloc",
            "pub fn with_response_alloc < AResp >",
            "T : self :: Echo < AReq , Mode :: Alloc >",
            "< T as self :: Echo < AReq , Mode :: Alloc > > :: ping",
        ] {
            assert!(
                server_tokens.contains(expected),
                "missing expected path `{expected}` in:\n{server_tokens}"
            );
        }
        for stale in [
            ":: puroro_rpc :: Service",
            ":: puroro_rpc :: invoke_",
            ":: puroro_rpc :: ByteChunkStream",
            ":: puroro_rpc :: ResponseWriter",
        ] {
            assert!(
                !server_tokens.contains(stale),
                "found stale root path `{stale}` in:\n{server_tokens}"
            );
        }
    }

    #[test]
    fn service_named_mode_uses_self_qualified_trait_path() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Mode",
                vec![desc::method("Ping", req_fqn, resp_fqn)],
            )],
            ..desc::proto_file("mode.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let modules = render_rpc_service_items(svc, "example", false, true).unwrap();
        let server_tokens = quote!(#(#modules)*).to_string();
        assert!(
            server_tokens.contains("T : self :: Mode < AReq , Mode :: Alloc >"),
            "missing self-qualified trait bound in:\n{server_tokens}"
        );
        assert!(
            server_tokens.contains("< T as self :: Mode < AReq , Mode :: Alloc > > :: ping"),
            "missing self-qualified UFCS call in:\n{server_tokens}"
        );
    }

    #[test]
    fn open_bidi_emits_typed_bidi_sender_tag_and_bidi_request_impl() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![MethodDesc {
                    client_streaming: true,
                    server_streaming: true,
                    ..desc::method("Chat", req_fqn, resp_fqn)
                }],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let modules = render_rpc_service_items(svc, "example", true, false).unwrap();
        let client_tokens = quote!(#(#modules)*).to_string();

        for expected in [
            "pub struct __puroro_bidi_echo_client_open_chat ;",
            "impl < A > :: puroro_rpc :: h2 :: BidiRequest < __puroro_bidi_echo_client_open_chat > for self :: _root :: example :: Req < A >",
            "A : :: allocator_api2 :: alloc :: Allocator + :: core :: clone :: Clone",
            ":: puroro_rpc :: h2 :: TypedBidiSender < __puroro_bidi_echo_client_open_chat >",
            ":: puroro_rpc :: h2 :: TypedBidiSender :: new (tx)",
            "# [doc (hidden)]",
            "# [allow (non_camel_case_types)]",
            "# [derive (:: core :: fmt :: Debug)]",
        ] {
            assert!(
                client_tokens.contains(expected),
                "missing `{expected}` in:\n{client_tokens}"
            );
        }
        assert!(
            !client_tokens
                .contains("-> :: core :: result :: Result < (:: puroro_rpc :: h2 :: BidiSender"),
            "open_chat must return TypedBidiSender rather than bare BidiSender:\n{client_tokens}"
        );
    }

    #[test]
    fn two_services_with_same_bidi_method_emit_distinct_tags() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![
                desc::service(
                    "Alpha",
                    vec![MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("Chat", req_fqn.clone(), resp_fqn.clone())
                    }],
                ),
                desc::service(
                    "Beta",
                    vec![MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("Chat", req_fqn, resp_fqn)
                    }],
                ),
            ],
            ..desc::proto_file("dual.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let mut services = set.files().next().unwrap().services();
        let alpha = services.next().unwrap();
        let beta = services.next().unwrap();

        let alpha_modules = render_rpc_service_items(alpha, "example", true, false).unwrap();
        let beta_modules = render_rpc_service_items(beta, "example", true, false).unwrap();
        let alpha_tokens = quote!(#(#alpha_modules)*).to_string();
        let beta_tokens = quote!(#(#beta_modules)*).to_string();

        let extract_tag_structs = |modules: &[ItemMod]| -> Vec<String> {
            modules[0]
                .content
                .as_ref()
                .unwrap()
                .1
                .iter()
                .filter_map(|item| match item {
                    Item::Struct(s) if s.ident.to_string().starts_with("__puroro_bidi_") => {
                        Some(s.ident.to_string())
                    }
                    _ => None,
                })
                .collect()
        };

        let alpha_tags = extract_tag_structs(&alpha_modules);
        let beta_tags = extract_tag_structs(&beta_modules);
        assert_eq!(alpha_tags, vec!["__puroro_bidi_alpha_client_open_chat"]);
        assert_eq!(beta_tags, vec!["__puroro_bidi_beta_client_open_chat"]);
        assert_ne!(alpha_tags, beta_tags);
        assert!(alpha_tokens.contains("BidiRequest < __puroro_bidi_alpha_client_open_chat >"));
        assert!(beta_tokens.contains("BidiRequest < __puroro_bidi_beta_client_open_chat >"));
    }

    #[test]
    fn two_bidi_methods_sharing_request_type_emit_distinct_tags_and_impls() {
        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![
                    MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("ChatFirst", req_fqn.clone(), resp_fqn.clone())
                    },
                    MethodDesc {
                        client_streaming: true,
                        server_streaming: true,
                        ..desc::method("ChatSecond", req_fqn, resp_fqn)
                    },
                ],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let modules = render_rpc_service_items(svc, "example", true, false).unwrap();
        let items = &modules[0].content.as_ref().unwrap().1;

        let tag_structs: Vec<String> = items
            .iter()
            .filter_map(|item| match item {
                Item::Struct(s) if s.ident.to_string().starts_with("__puroro_bidi_") => {
                    Some(s.ident.to_string())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            tag_structs,
            vec![
                "__puroro_bidi_echo_client_open_chat_first",
                "__puroro_bidi_echo_client_open_chat_second",
            ]
        );

        let bidi_impls: Vec<String> = items
            .iter()
            .filter_map(|item| match item {
                Item::Impl(i) => i
                    .trait_
                    .as_ref()
                    .map(|(_, path, _)| quote!(#path).to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(bidi_impls.len(), 2);
        assert_ne!(bidi_impls[0], bidi_impls[1]);
        assert!(bidi_impls[0].contains("__puroro_bidi_echo_client_open_chat_first"));
        assert!(bidi_impls[1].contains("__puroro_bidi_echo_client_open_chat_second"));
    }

    #[test]
    fn bidi_tag_ident_strips_raw_prefix() {
        let client_mod = ::syn::parse_str::<::proc_macro2::Ident>("r#match").unwrap();
        let open_fn = ::syn::parse_str::<::proc_macro2::Ident>("r#type").unwrap();
        assert_eq!(
            bidi_tag_ident(&client_mod, &open_fn).to_string(),
            "__puroro_bidi_match_type"
        );
    }

    #[test]
    fn service_name_and_server_get_mut_symmetry() {
        use ::syn::ImplItem;

        let req_fqn = ProtoFqn::parse(".example.Req");
        let resp_fqn = ProtoFqn::parse(".example.Resp");
        let file = ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![desc::service(
                "Echo",
                vec![desc::method("Ping", req_fqn, resp_fqn)],
            )],
            ..desc::proto_file("echo.proto", "example")
        };
        let arena = Arena::new();
        let set = resolve(&arena, &[file]).unwrap();
        let svc = set.files().next().unwrap().services().next().unwrap();
        let modules = render_rpc_service_items(svc, "example", true, true).unwrap();
        let server_items = &modules[0].content.as_ref().unwrap().1;
        let has_mod_service_name = server_items
            .iter()
            .any(|item| matches!(item, Item::Const(c) if c.ident == "SERVICE_NAME"));
        assert!(
            has_mod_service_name,
            "server module should emit SERVICE_NAME"
        );
        let server_tokens = quote!(#(#modules)*).to_string();
        assert!(
            server_tokens.contains("pub fn get_mut (& mut self) -> & mut T"),
            "server should emit get_mut: {server_tokens}"
        );
        let client_items = &modules[1].content.as_ref().unwrap().1;
        let has_client_service_name = client_items.iter().any(|item| match item {
            Item::Impl(i) => i
                .items
                .iter()
                .any(|ii| matches!(ii, ImplItem::Const(c) if c.ident == "SERVICE_NAME")),
            _ => false,
        });
        assert!(
            has_client_service_name,
            "client impl should emit SERVICE_NAME"
        );
    }
}
