//! Rust keyword escaping in generated `puroro-rpc` services and methods (`--features rpc`).

#[cfg(feature = "rpc")]
mod rpc_keyword {
    use crate::grpc_keyword_rpc::keywordrpc::{
        EchoReply, EchoRequest, KeywordService, KeywordServiceClient, KeywordServiceServer,
        matchClient, matchServer, r#match,
    };
    use ::allocator_api2::alloc::{Allocator, Global};
    use ::futures::stream;
    use ::puroro::{Message, StringMut};
    use ::puroro_rpc::h2::{self, Channel};
    use ::puroro_rpc::{
        Code, Metadata, Request, Response, Server, Service, Status, Stream, Streaming,
        decode_frame, encode_frame,
    };
    use ::std::net::SocketAddr;
    use ::std::vec::Vec;
    use ::tokio::net::TcpListener;

    struct TestKeywordService;

    impl<AReq> KeywordService<AReq, Global> for TestKeywordService
    where
        AReq: Allocator + Clone,
    {
        async fn r#match(
            &self,
            request: Request<EchoRequest<AReq>>,
        ) -> Result<Response<EchoReply<Global>>, Status> {
            let mut reply = EchoReply::new();
            reply
                .value_mut()
                .push_str(&format!("match:{}", request.into_body().value()));
            Ok(Response::new(reply))
        }

        async fn r#type(
            &self,
            request: Request<EchoRequest<AReq>>,
        ) -> Result<
            Response<impl Stream<Item = Result<EchoReply<Global>, Status>>>,
            Status,
        > {
            let text = request.into_body().value().to_owned();
            let items = (1..=2)
                .map(|i| {
                    let mut reply = EchoReply::new();
                    reply.value_mut().push_str(&format!("type:{text}#{i}"));
                    Ok(reply)
                })
                .collect::<Vec<_>>();
            Ok(Response::new(stream::iter(items)))
        }

        async fn r#async(
            &self,
            request: Request<Streaming<EchoRequest<AReq>>>,
        ) -> Result<Response<EchoReply<Global>>, Status> {
            let mut inbound = request.into_body();
            let mut parts = Vec::new();
            while let Some(msg) = inbound.message().await? {
                parts.push(msg.value().to_owned());
            }
            let mut reply = EchoReply::new();
            reply
                .value_mut()
                .push_str(&format!("async:{}", parts.join("+")));
            Ok(Response::new(reply))
        }

        async fn r#for(
            &self,
            request: Request<Streaming<EchoRequest<AReq>>>,
        ) -> Result<
            Response<impl Stream<Item = Result<EchoReply<Global>, Status>>>,
            Status,
        > {
            let mut inbound = request.into_body();
            let mut out = Vec::new();
            while let Some(msg) = inbound.message().await? {
                let mut reply = EchoReply::new();
                reply.value_mut().push_str(&format!("for:{}", msg.value()));
                out.push(Ok(reply));
            }
            Ok(Response::new(stream::iter(out)))
        }
    }

    struct TestMatchService;

    impl<AReq> r#match<AReq, Global> for TestMatchService
    where
        AReq: Allocator + Clone,
    {
        async fn r#mod(
            &self,
            request: Request<EchoRequest<AReq>>,
        ) -> Result<Response<EchoReply<Global>>, Status> {
            let mut reply = EchoReply::new();
            reply
                .value_mut()
                .push_str(&format!("mod:{}", request.into_body().value()));
            Ok(Response::new(reply))
        }
    }

    fn frame_echo(value: &str) -> Vec<u8> {
        let mut req = EchoRequest::new();
        req.value_mut().push_str(value);
        let payload = Message::encode_to_vec(&req);
        let mut framed = Vec::new();
        encode_frame(&payload, &mut framed);
        framed
    }

    #[test]
    fn keyword_service_names_and_unescaped_grpc_paths() {
        assert_eq!(
            KeywordServiceServer::<TestKeywordService>::SERVICE_NAME,
            "keywordrpc.KeywordService"
        );
        assert_eq!(
            matchServer::<TestMatchService>::SERVICE_NAME,
            "keywordrpc.match"
        );

        let kw = KeywordServiceServer::new(TestKeywordService);
        for path in [
            "/keywordrpc.KeywordService/Match",
            "/keywordrpc.KeywordService/Type",
            "/keywordrpc.KeywordService/Async",
            "/keywordrpc.KeywordService/For",
        ] {
            assert!(
                <KeywordServiceServer<TestKeywordService> as Service<Global>>::handles_path(
                    &kw, path
                ),
                "expected handles_path to accept {path}"
            );
        }
        assert!(
            !<KeywordServiceServer<TestKeywordService> as Service<Global>>::handles_path(
                &kw,
                "/keywordrpc.KeywordService/r#match"
            )
        );

        let m = matchServer::new(TestMatchService);
        assert!(
            <matchServer<TestMatchService> as Service<Global>>::handles_path(
                &m,
                "/keywordrpc.match/Mod"
            )
        );
        assert!(
            !<matchServer<TestMatchService> as Service<Global>>::handles_path(
                &m,
                "/keywordrpc.r#match/Mod"
            )
        );
    }

    #[test]
    fn keyword_unary_dispatch_in_process() {
        let server: Server<Global> = Server::builder()
            .add_service(KeywordServiceServer::new(TestKeywordService))
            .add_service(matchServer::new(TestMatchService))
            .build();

        let framed = frame_echo("hello");

        let out = server.handle("/keywordrpc.KeywordService/Match", Metadata::new(), &framed);
        assert_eq!(out.grpc_status_code(), Code::Ok);
        let reply =
            EchoReply::<Global>::decode(decode_frame(&out.body).expect("frame")).expect("decode");
        assert_eq!(reply.value(), "match:hello");

        let mod_out = server.handle("/keywordrpc.match/Mod", Metadata::new(), &framed);
        assert_eq!(mod_out.grpc_status_code(), Code::Ok);
        let mod_reply =
            EchoReply::<Global>::decode(decode_frame(&mod_out.body).expect("frame"))
                .expect("decode");
        assert_eq!(mod_reply.value(), "mod:hello");
    }

    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn keyword_methods_over_h2_loopback() {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        let server = Server::builder()
            .add_service(KeywordServiceServer::new(TestKeywordService))
            .add_service(matchServer::new(TestMatchService))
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
            let kw_client = KeywordServiceClient::new(channel.clone());
            let match_client = matchClient::new(channel);

            // Unary `Match` -> `r#match`.
            let mut req = EchoRequest::new();
            req.value_mut().push_str("u");
            let reply = kw_client
                .r#match(Request::new(req), Global)
                .await
                .expect("r#match")
                .into_body();
            assert_eq!(reply.value(), "match:u");

            // Server-streaming `Type` -> `r#type`.
            let mut sreq = EchoRequest::new();
            sreq.value_mut().push_str("s");
            let mut sstream = kw_client
                .r#type(Request::new(sreq), Global)
                .await
                .expect("r#type")
                .into_body();
            let mut svals = Vec::new();
            while let Some(msg) = sstream.message().await.expect("stream msg") {
                svals.push(msg.value().to_owned());
            }
            assert_eq!(svals, ["type:s#1", "type:s#2"]);

            // Client-streaming `Async` -> `r#async`.
            let citems = ["a", "b"].into_iter().map(|s| {
                let mut m = EchoRequest::<Global>::new();
                m.value_mut().push_str(s);
                Ok(m)
            });
            let creply = kw_client
                .r#async(Request::new(stream::iter(citems)), Global)
                .await
                .expect("r#async")
                .into_body();
            assert_eq!(creply.value(), "async:a+b");

            // Bidi `For` -> `r#for`.
            let bitems = ["x", "y"].into_iter().map(|s| {
                let mut m = EchoRequest::<Global>::new();
                m.value_mut().push_str(s);
                Ok(m)
            });
            let mut bstream = kw_client
                .r#for(Request::new(stream::iter(bitems)), Global)
                .await
                .expect("r#for")
                .into_body();
            let mut bvals = Vec::new();
            while let Some(msg) = bstream.message().await.expect("bidi msg") {
                bvals.push(msg.value().to_owned());
            }
            assert_eq!(bvals, ["for:x", "for:y"]);

            // Lowercase keyword service `match` with method `Mod` -> `r#mod`.
            let mut mreq = EchoRequest::new();
            mreq.value_mut().push_str("k");
            let mreply = match_client
                .r#mod(Request::new(mreq), Global)
                .await
                .expect("r#mod")
                .into_body();
            assert_eq!(mreply.value(), "mod:k");
        };

        ::tokio::join!(server_task, client_task);
    }
}
