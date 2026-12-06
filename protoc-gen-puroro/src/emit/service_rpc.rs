//! Emit allocator-aware `{service}_rpc` / `{service}_rpc_client` modules.
//!
//! Independent of tonic stubs. Gated on `cfg(feature = "rpc")`.

use super::ident::is_simple_ident;
use super::type_path::fqn_to_message_root_path;
use crate::case::to_snake_case;
use crate::error::{Error, Result};
use crate::module_tree::layout::nested_root_alias;
use crate::resolved::{Method, Service};
use ::proc_macro2::TokenStream;
use ::quote::{format_ident, quote};
use ::std::vec::Vec;
use ::syn::{Item, parse_quote};

/// Render cfg-gated companion rpc modules for `service`.
pub(super) fn render_rpc_service_items(service: &Service<'_>, package: &str) -> Result<Vec<Item>> {
    if !is_simple_ident(service.name()) {
        return Err(Error::Codegen(format!(
            "cannot use service name `{}` as a Rust identifier",
            service.name()
        )));
    }

    let service_ident = format_ident!("{}", service.name());
    let snake = to_snake_case(service.name());
    let rpc_mod = format_ident!("{snake}_rpc");
    let client_mod = format_ident!("{snake}_rpc_client");
    let server_ident = format_ident!("{}Server", service.name());
    let client_ident = format_ident!("{}Client", service.name());
    let root = nested_root_alias();

    let unary_methods: Vec<&Method<'_>> = service
        .methods()
        .filter(|m| !m.client_streaming() && !m.server_streaming())
        .collect();
    let server_streaming_methods: Vec<&Method<'_>> = service
        .methods()
        .filter(|m| !m.client_streaming() && m.server_streaming())
        .collect();

    let mut trait_methods = Vec::new();
    let mut match_arms = Vec::new();
    for method in &unary_methods {
        push_method(
            package,
            service.name(),
            method,
            false,
            &mut trait_methods,
            &mut match_arms,
        )?;
    }
    for method in &server_streaming_methods {
        push_method(
            package,
            service.name(),
            method,
            true,
            &mut trait_methods,
            &mut match_arms,
        )?;
    }

    let rpc_module: Item = parse_quote! {
        #[cfg(feature = "rpc")]
        pub mod #rpc_mod {
            #root

            /// Generated service trait for `#service_ident`.
            ///
            /// Unary methods are sync. Server-streaming methods are async and
            /// return [`::puroro_rpc::Response`]`<Stream>` — initial metadata on
            /// the response, messages on the stream. The stream type is **not**
            /// required to be `Send` (bump / current-thread friendly).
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

            /// Router that implements [`::puroro_rpc::RoutedService`] for `#service_ident`.
            ///
            /// `AResp` is carried on the wrapper so `T: #service_ident <AReq, AResp>`
            /// keeps `AReq` and `AResp` independent without an unconstrained
            /// type parameter on the `RoutedService` impl. Prefer [`Self::new`]
            /// when responses use [`::allocator_api2::alloc::Global`]; use
            /// [`Self::with_response_alloc`] for a different `AResp`.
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

            impl<AReq, AResp, T> ::puroro_rpc::RoutedService<AReq> for #server_ident <T, AResp>
            where
                AReq: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                AResp: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                T: #service_ident <AReq, AResp>,
            {
                fn call(
                    &self,
                    path: &str,
                    request_alloc: AReq,
                    metadata: ::puroro_rpc::Metadata,
                    framed_request: &[u8],
                ) -> ::puroro_rpc::UnaryOutcome {
                    match path {
                        #(#match_arms)*
                        _ => ::puroro_rpc::UnaryOutcome::from_status(
                            ::puroro_rpc::Status::new(
                                ::puroro_rpc::Code::Unimplemented,
                                ::std::format!("unknown method {path}"),
                            ),
                        ),
                    }
                }
            }
        }
    };

    let client_module: Item = parse_quote! {
        #[cfg(feature = "rpc")]
        pub mod #client_mod {
            /// Client for `#service_ident`.
            ///
            /// Placeholder only: no dial / unary / streaming call API yet.
            /// Do not treat this as an end-to-end streaming client. Wire a
            /// `puroro_rpc::h2::Channel` by hand for framed bytes until stubs
            /// land.
            pub struct #client_ident {
                _private: (),
            }
        }
    };

    Ok(vec![rpc_module, client_module])
}

fn push_method(
    package: &str,
    service_name: &str,
    method: &Method<'_>,
    server_streaming: bool,
    trait_methods: &mut Vec<TokenStream>,
    match_arms: &mut Vec<TokenStream>,
) -> Result<()> {
    if !is_simple_ident(method.name()) {
        return Err(Error::Codegen(format!(
            "cannot use method name `{}` as a Rust identifier",
            method.name()
        )));
    }
    let fn_name = format_ident!("{}", to_snake_case(method.name()));
    let req_path = fqn_to_message_root_path(method.input())?;
    let resp_path = fqn_to_message_root_path(method.output())?;
    let grpc_path = grpc_path(package, service_name, method.name());

    if server_streaming {
        let stream_assoc = format_ident!("{}Stream", method.name());
        trait_methods.push(quote! {
            /// Response message stream for `#fn_name` (not `Send`-bounded).
            type #stream_assoc: ::puroro_rpc::Stream<
                Item = ::core::result::Result<#resp_path <AResp>, ::puroro_rpc::Status>,
            >;

            async fn #fn_name(
                &self,
                request: ::puroro_rpc::Request<#req_path <AReq>>,
            ) -> ::core::result::Result<
                ::puroro_rpc::Response<Self::#stream_assoc>,
                ::puroro_rpc::Status,
            >;
        });
        match_arms.push(quote! {
            #grpc_path => ::puroro_rpc::invoke_server_streaming(
                request_alloc,
                metadata,
                framed_request,
                |request| self.inner.#fn_name(request),
            ),
        });
    } else {
        trait_methods.push(quote! {
            fn #fn_name(
                &self,
                request: ::puroro_rpc::Request<#req_path <AReq>>,
            ) -> ::core::result::Result<
                ::puroro_rpc::Response<#resp_path <AResp>>,
                ::puroro_rpc::Status,
            >;
        });
        match_arms.push(quote! {
            #grpc_path => ::puroro_rpc::invoke_unary(
                request_alloc,
                metadata,
                framed_request,
                |request| self.inner.#fn_name(request),
            ),
        });
    }
    Ok(())
}

fn grpc_path(package: &str, service: &str, method: &str) -> String {
    if package.is_empty() {
        format!("/{service}/{method}")
    } else {
        format!("/{package}.{service}/{method}")
    }
}
