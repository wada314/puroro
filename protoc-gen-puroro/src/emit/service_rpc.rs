//! Emit allocator-aware companion stubs under `pub mod rpc`.
//!
//! Module names match tonic's `{snake}_client` / `{snake}_server`. The caller
//! wraps them in `rpc` and glob re-exports into the package module. Gated on
//! `cfg(feature = "rpc")` at the parent module (not here).

use super::type_path::fqn_to_message_root_path;
use crate::error::Result;
use crate::module_tree::layout::nested_root_alias;
use crate::proto_ident::RustIdentKind;
use crate::resolved::{Method, Service};
use ::proc_macro2::{Ident, TokenStream};
use ::quote::quote;
use ::std::vec::Vec;
use ::syn::{Item, parse_quote};

enum MethodKind {
    Unary,
    ServerStreaming,
    ClientStreaming,
    Bidi,
}

/// Render `{snake}_server` + `{snake}_client` modules for `service`.
pub(super) fn render_rpc_service_items(
    service: &Service<'_>,
    package: &str,
) -> Result<(Vec<Item>, Vec<Ident>)> {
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
    let root = nested_root_alias();

    let full_service_name = if package.is_empty() {
        service.name().as_str().to_owned()
    } else {
        format!("{package}.{}", service.name())
    };
    let mut trait_methods = Vec::new();
    let mut call_arms = Vec::new();
    let mut grpc_paths = Vec::new();
    let mut client_methods = Vec::new();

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
            method,
            kind,
            &mut trait_methods,
            &mut call_arms,
            &mut client_methods,
        )?;
        grpc_paths.push(path);
    }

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
            quote! { ::puroro_rpc::invoke_unimplemented(path, writer).await },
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
                    _ => ::puroro_rpc::invoke_unimplemented(path, writer).await,
                }
            },
        )
    };

    let server_module: Item = parse_quote! {
        pub mod #server_mod {
            #root

            /// Generated service trait for `#service_ident`.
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

            /// Router that implements [`::puroro_rpc::Service`] for `#service_ident`.
            ///
            /// `AResp` is carried on the wrapper so `T: #service_ident <AReq, AResp>`
            /// keeps `AReq` and `AResp` independent without an unconstrained
            /// type parameter on the `Service` impl. Prefer [`Self::new`]
            /// when responses use [`::allocator_api2::alloc::Global`]; use
            /// [`Self::with_response_alloc`] for a different `AResp`.
            #[derive(::core::clone::Clone, ::core::fmt::Debug)]
            pub struct #server_ident <T, AResp = ::allocator_api2::alloc::Global> {
                inner: T,
                _response_alloc: ::core::marker::PhantomData<fn() -> AResp>,
            }

            impl<T> #server_ident <T, ::allocator_api2::alloc::Global> {
                pub fn new(inner: T) -> Self {
                    Self::with_response_alloc(inner)
                }
            }

            impl<T, AResp> #server_ident <T, AResp> {
                /// Fully-qualified protobuf service name.
                pub const SERVICE_NAME: &'static str = #full_service_name;

                pub fn with_response_alloc(inner: T) -> Self {
                    Self {
                        inner,
                        _response_alloc: ::core::marker::PhantomData,
                    }
                }

                pub fn into_inner(self) -> T {
                    self.inner
                }

                pub fn get_ref(&self) -> &T {
                    &self.inner
                }
            }

            impl<AReq, AResp, T> ::puroro_rpc::Service<AReq> for #server_ident <T, AResp>
            where
                AReq: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                AResp: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                T: #service_ident <AReq, AResp>,
            {
                fn handles_path(&self, #handles_path_param: &str) -> bool {
                    #handles_path_body
                }

                async fn call<'a>(
                    &'a self,
                    path: &'a str,
                    #req_alloc_param: AReq,
                    #metadata_param: ::puroro_rpc::Metadata,
                    #chunks_param: ::puroro_rpc::ByteChunkStream,
                    writer: ::std::boxed::Box<dyn ::puroro_rpc::ResponseWriter + 'a>,
                ) -> ::core::result::Result<(), ::puroro_rpc::Status>
                where
                    AReq: 'a,
                {
                    #call_body
                }
            }
        }
    };

    let client_module: Item = parse_quote! {
        pub mod #client_mod {
            #root

            /// Client for `#service_ident` over [`::puroro_rpc::h2::Channel`].
            ///
            /// Requires a `puroro-rpc` dependency with feature `h2`. Request and
            /// response allocators are independent (`AReq` / `AResp`); pass the
            /// response allocator into each call (`Global` or `&Bump`).
            #[derive(::core::clone::Clone, ::core::fmt::Debug)]
            pub struct #client_ident {
                channel: ::puroro_rpc::h2::Channel,
            }

            impl #client_ident {
                pub fn new(channel: ::puroro_rpc::h2::Channel) -> Self {
                    Self { channel }
                }

                pub fn into_inner(self) -> ::puroro_rpc::h2::Channel {
                    self.channel
                }

                pub fn get_ref(&self) -> &::puroro_rpc::h2::Channel {
                    &self.channel
                }

                #(#client_methods)*
            }
        }
    };

    Ok((
        vec![server_module, client_module],
        vec![server_mod, client_mod],
    ))
}

fn push_method(
    package: &str,
    service_name: &str,
    method: &Method<'_>,
    kind: MethodKind,
    trait_methods: &mut Vec<TokenStream>,
    call_arms: &mut Vec<TokenStream>,
    client_methods: &mut Vec<TokenStream>,
) -> Result<String> {
    let fn_name = method.name().to_ident(RustIdentKind::Method)?;
    let req_path = fqn_to_message_root_path(method.input())?;
    let resp_path = fqn_to_message_root_path(method.output())?;
    let grpc_path = grpc_path(package, service_name, method.name().as_str());

    match kind {
        MethodKind::ServerStreaming => {
            trait_methods.push(quote! {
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
            call_arms.push(quote! {
                #grpc_path => ::puroro_rpc::invoke_server_streaming(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| self.inner.#fn_name(request),
                )
                .await,
            });
            client_methods.push(quote! {
                pub async fn #fn_name <AReq, AResp>(
                    &self,
                    request: ::puroro_rpc::Request<#req_path <AReq>>,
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
                        .call_server_streaming(#grpc_path, request, response_alloc)
                        .await
                }
            });
        }
        MethodKind::ClientStreaming => {
            trait_methods.push(quote! {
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
            call_arms.push(quote! {
                #grpc_path => ::puroro_rpc::invoke_client_streaming(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| self.inner.#fn_name(request),
                )
                .await,
            });
            client_methods.push(quote! {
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
        MethodKind::Bidi => {
            trait_methods.push(quote! {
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
            call_arms.push(quote! {
                #grpc_path => ::puroro_rpc::invoke_bidi(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| self.inner.#fn_name(request),
                )
                .await,
            });
            client_methods.push(quote! {
                /// For `!Send` or non-`'static` outbound requests (such as
                /// `&Bump`), call `self.get_ref().open_bidi(...)` directly.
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
            });
        }
        MethodKind::Unary => {
            trait_methods.push(quote! {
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
            call_arms.push(quote! {
                #grpc_path => ::puroro_rpc::invoke_unary(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| self.inner.#fn_name(request),
                )
                .await,
            });
            client_methods.push(quote! {
                pub async fn #fn_name <AReq, AResp>(
                    &self,
                    request: ::puroro_rpc::Request<#req_path <AReq>>,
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
                        .call_unary(#grpc_path, request, response_alloc)
                        .await
                }
            });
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
    use crate::descriptor::{MethodDesc, ProtoFile, ProtoFqn};
    use crate::resolved::{Arena, resolve};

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
        let (items, _) = render_rpc_service_items(svc, "example").unwrap();
        let client_mod = match &items[1] {
            Item::Mod(m) => m,
            other => panic!("expected client module, got {other:?}"),
        };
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
    }
}
