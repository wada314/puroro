//! Multi-service routing over generated `puroro-rpc` stubs
//! (`--features rpc` for server stubs, `--features rpc-h2` for client + loopback).

#[cfg(feature = "rpc")]
mod rpc_multi_service {
    #[cfg(feature = "rpc-h2")]
    use crate::grpc_multi_service::multiservice::{AlphaClient, BetaClient};
    use crate::grpc_multi_service::multiservice::{
        Alpha, AlphaServer, Beta, BetaServer, Empty, EmptyServer, PingReply, PingRequest,
    };
    use ::allocator_api2::alloc::{AllocError, Allocator, Global, Layout};
    use ::core::marker::PhantomData;
    use ::core::ptr::NonNull;
    use ::puroro::{Message, StringMut};
    #[cfg(feature = "rpc-h2")]
    use ::puroro_rpc::h2::{self, Channel};
    use ::puroro_rpc::codegen::Service;
    use ::puroro_rpc::transport::{decode_frame, encode_frame};
    use ::puroro_rpc::{Code, Metadata, Request, Response, Server, Status};
    #[cfg(feature = "rpc-h2")]
    use ::std::net::SocketAddr;
    use ::std::vec::Vec;
    #[cfg(feature = "rpc-h2")]
    use ::tokio::net::TcpListener;

    /// Minimal `!Send` / non-`'static` allocator stand-in (borrowed as `&LocalAlloc`).
    struct LocalAlloc(PhantomData<*const ()>);

    impl LocalAlloc {
        fn new() -> Self {
            Self(PhantomData)
        }
    }

    unsafe impl Allocator for &LocalAlloc {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            unsafe { Global.deallocate(ptr, layout) }
        }
    }

    struct TestAlpha {
        prefix: &'static str,
    }

    impl Default for TestAlpha {
        fn default() -> Self {
            Self { prefix: "alpha" }
        }
    }

    impl<AReq> Alpha<AReq, Global> for TestAlpha
    where
        AReq: Allocator + Clone,
    {
        async fn echo(
            &self,
            request: Request<PingRequest<AReq>>,
        ) -> Result<Response<PingReply<Global>>, Status> {
            let mut reply = PingReply::new();
            reply.payload_mut().push_str(&format!(
                "{}:{}",
                self.prefix,
                request.into_body().payload()
            ));
            Ok(Response::new(reply))
        }

        async fn upper(
            &self,
            request: Request<PingRequest<AReq>>,
        ) -> Result<Response<PingReply<Global>>, Status> {
            let mut reply = PingReply::new();
            reply
                .payload_mut()
                .push_str(&request.into_body().payload().to_uppercase());
            Ok(Response::new(reply))
        }
    }

    struct TestBeta;

    impl<AReq> Beta<AReq, Global> for TestBeta
    where
        AReq: Allocator + Clone,
    {
        async fn reverse(
            &self,
            request: Request<PingRequest<AReq>>,
        ) -> Result<Response<PingReply<Global>>, Status> {
            let reversed: ::std::string::String =
                request.into_body().payload().chars().rev().collect();
            let mut reply = PingReply::new();
            reply.payload_mut().push_str(&format!("beta:{reversed}"));
            Ok(Response::new(reply))
        }
    }

    struct TestBetaLocal<'b> {
        alloc: &'b LocalAlloc,
    }

    impl<'a, 'b> Beta<&'a LocalAlloc, &'b LocalAlloc> for TestBetaLocal<'b> {
        async fn reverse(
            &self,
            request: Request<PingRequest<&'a LocalAlloc>>,
        ) -> Result<Response<PingReply<&'b LocalAlloc>>, Status> {
            let reversed: ::std::string::String =
                request.into_body().payload().chars().rev().collect();
            let mut reply = PingReply::new_in(self.alloc);
            reply
                .payload_mut()
                .push_str(&format!("beta-local:{reversed}"));
            Ok(Response::new(reply))
        }
    }

    struct TestEmpty;

    impl<AReq> Empty<AReq, Global> for TestEmpty
    where
        AReq: Allocator + Clone,
    {
    }

    fn frame_ping(text: &str) -> Vec<u8> {
        let mut req = PingRequest::new();
        req.payload_mut().push_str(text);
        let payload = Message::encode_to_vec(&req);
        let mut framed = Vec::new();
        encode_frame(&payload, &mut framed);
        framed
    }

    #[test]
    fn generated_service_name_and_handles_path() {
        assert_eq!(AlphaServer::<TestAlpha>::SERVICE_NAME, "multiservice.Alpha");
        assert_eq!(BetaServer::<TestBeta>::SERVICE_NAME, "multiservice.Beta");
        assert_eq!(EmptyServer::<TestEmpty>::SERVICE_NAME, "multiservice.Empty");

        let alpha = AlphaServer::new(TestAlpha::default());
        assert!(<AlphaServer<TestAlpha> as Service<Global>>::handles_path(
            &alpha,
            "/multiservice.Alpha/Echo"
        ));
        assert!(<AlphaServer<TestAlpha> as Service<Global>>::handles_path(
            &alpha,
            "/multiservice.Alpha/Upper"
        ));
        assert!(!<AlphaServer<TestAlpha> as Service<Global>>::handles_path(
            &alpha,
            "/multiservice.Beta/Reverse"
        ));
        assert!(!<AlphaServer<TestAlpha> as Service<Global>>::handles_path(
            &alpha,
            "/multiservice.Alpha/Missing"
        ));

        let empty = EmptyServer::new(TestEmpty);
        assert!(!<EmptyServer<TestEmpty> as Service<Global>>::handles_path(
            &empty,
            "/multiservice.Empty/Anything"
        ));
    }

    #[test]
    fn two_generated_services_in_one_server_global() {
        let server: Server<Global> = Server::builder()
            .add_service(AlphaServer::new(TestAlpha::default()))
            .add_service(BetaServer::new(TestBeta))
            .add_service(EmptyServer::new(TestEmpty))
            .build();
        assert_eq!(server.service_count(), 3);

        let framed = frame_ping("abc");

        let alpha_out = server.handle("/multiservice.Alpha/Echo", Metadata::new(), &framed);
        assert_eq!(alpha_out.grpc_status_code(), Code::Ok);
        let alpha_reply =
            PingReply::<Global>::decode(decode_frame(&alpha_out.body).expect("frame"))
                .expect("decode");
        assert_eq!(alpha_reply.payload(), "alpha:abc");

        let upper_out = server.handle("/multiservice.Alpha/Upper", Metadata::new(), &framed);
        assert_eq!(upper_out.grpc_status_code(), Code::Ok);
        let upper_reply =
            PingReply::<Global>::decode(decode_frame(&upper_out.body).expect("frame"))
                .expect("decode");
        assert_eq!(upper_reply.payload(), "ABC");

        let beta_out = server.handle("/multiservice.Beta/Reverse", Metadata::new(), &framed);
        assert_eq!(beta_out.grpc_status_code(), Code::Ok);
        let beta_reply =
            PingReply::<Global>::decode(decode_frame(&beta_out.body).expect("frame"))
                .expect("decode");
        assert_eq!(beta_reply.payload(), "beta:cba");

        let missing = server.handle("/multiservice.Unknown/Nope", Metadata::new(), &framed);
        assert_eq!(missing.grpc_status_code(), Code::Unimplemented);

        let missing_method = server.handle("/multiservice.Alpha/Missing", Metadata::new(), &framed);
        assert_eq!(missing_method.grpc_status_code(), Code::Unimplemented);
    }

    #[test]
    fn two_generated_services_in_one_server_not_send_alloc_with_mixed_response_allocs() {
        let req_alloc = LocalAlloc::new();
        let resp_alloc = LocalAlloc::new();

        // Both services share `!Send` `AReq = &LocalAlloc` while using independent
        // `AResp` (`Global` for Alpha, `&LocalAlloc` for Beta).
        let server = Server::builder()
            .local()
            .request_allocator(&req_alloc)
            .add_service(AlphaServer::new(TestAlpha::default()))
            .add_service(BetaServer::<_, &LocalAlloc>::with_response_alloc(
                TestBetaLocal { alloc: &resp_alloc },
            ))
            .build();

        let framed = frame_ping("xyz");

        let alpha_out = server.handle("/multiservice.Alpha/Echo", Metadata::new(), &framed);
        assert_eq!(alpha_out.grpc_status_code(), Code::Ok);
        let alpha_reply =
            PingReply::<Global>::decode(decode_frame(&alpha_out.body).expect("frame"))
                .expect("decode");
        assert_eq!(alpha_reply.payload(), "alpha:xyz");

        let beta_out = server.handle("/multiservice.Beta/Reverse", Metadata::new(), &framed);
        assert_eq!(beta_out.grpc_status_code(), Code::Ok);
        let beta_reply =
            PingReply::<Global>::decode(decode_frame(&beta_out.body).expect("frame"))
                .expect("decode");
        assert_eq!(beta_reply.payload(), "beta-local:zyx");

        let missing = server.handle("/multiservice.Unknown/Nope", Metadata::new(), &framed);
        assert_eq!(missing.grpc_status_code(), Code::Unimplemented);
    }

    #[test]
    fn dynamic_conditional_and_duplicate_precedence() {
        let build = |enable_beta: bool| -> Server<Global> {
            let mut router = Server::builder().into_router();
            router = router.add_service(AlphaServer::new(TestAlpha { prefix: "first" }));
            // Duplicate registration: earlier service takes precedence.
            router = router.add_service(AlphaServer::new(TestAlpha { prefix: "second" }));
            if enable_beta {
                router = router.add_service(BetaServer::new(TestBeta));
            }
            router.build()
        };

        let framed = frame_ping("hi");

        let enabled = build(true);
        assert_eq!(enabled.service_count(), 3);
        let alpha_out = enabled.handle("/multiservice.Alpha/Echo", Metadata::new(), &framed);
        assert_eq!(alpha_out.grpc_status_code(), Code::Ok);
        let alpha_reply =
            PingReply::<Global>::decode(decode_frame(&alpha_out.body).expect("frame"))
                .expect("decode");
        assert_eq!(alpha_reply.payload(), "first:hi");
        assert_eq!(
            enabled
                .handle("/multiservice.Beta/Reverse", Metadata::new(), &framed)
                .grpc_status_code(),
            Code::Ok
        );

        let disabled = build(false);
        assert_eq!(disabled.service_count(), 2);
        assert_eq!(
            disabled
                .handle("/multiservice.Beta/Reverse", Metadata::new(), &framed)
                .grpc_status_code(),
            Code::Unimplemented
        );
    }

    #[cfg(feature = "rpc-h2")]
    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_generated_services_over_h2_loopback() {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        // `TestAlpha` and `TestBeta` do not even need `Clone` for `serve`
        // because `serve` wraps `Server` in `Arc` once.
        let serve_h2_server = Server::builder()
            .add_service(AlphaServer::new(TestAlpha::default()))
            .add_service(BetaServer::new(TestBeta))
            .build();
        let _serve_h2_check = h2::serve(serve_h2_server, SocketAddr::from(([127, 0, 0, 1], 0)));

        let server = Server::builder()
            .add_service(AlphaServer::new(TestAlpha::default()))
            .add_service(BetaServer::new(TestBeta))
            .build();

        let server_task = async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            h2::serve_connection(&server, tcp)
                .await
                .expect("serve_connection");
        };

        let client_task = async move {
            let channel = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let alpha_client = AlphaClient::new(channel.clone());
            let beta_client = BetaClient::new(channel.clone());

            let mut req_a = PingRequest::new();
            req_a.payload_mut().push_str("hello");
            let reply_a = alpha_client
                .echo(Request::new(req_a), Global)
                .await
                .expect("alpha echo")
                .into_body();
            assert_eq!(reply_a.payload(), "alpha:hello");

            let mut req_u = PingRequest::new();
            req_u.payload_mut().push_str("mixed");
            let reply_u = alpha_client
                .upper(Request::new(req_u), Global)
                .await
                .expect("alpha upper")
                .into_body();
            assert_eq!(reply_u.payload(), "MIXED");

            let mut req_b = PingRequest::new();
            req_b.payload_mut().push_str("world");
            let reply_b = beta_client
                .reverse(Request::new(req_b), Global)
                .await
                .expect("beta reverse")
                .into_body();
            assert_eq!(reply_b.payload(), "beta:dlrow");

            let err = channel
                .call_unary::<PingRequest<Global>, PingReply<Global>>(
                    "/multiservice.Unknown/Call",
                    Request::new(PingRequest::new()),
                    Global,
                )
                .await
                .expect_err("unknown path should fail");
            assert_eq!(err.code(), Code::Unimplemented);
        };

        ::tokio::join!(server_task, client_task);
    }
}
