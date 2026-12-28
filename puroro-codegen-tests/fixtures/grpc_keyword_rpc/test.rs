//! Rust keyword escaping in generated `puroro-rpc` services and methods
//! (`--features rpc` for server stubs, `--features rpc-h2` for client + loopback).

#[cfg(feature = "rpc")]
mod rpc_keyword {
    #[cfg(feature = "rpc-h2")]
    use crate::grpc_keyword_rpc::keywordrpc::{KeywordServiceClient, MatchClient};
    use crate::grpc_keyword_rpc::keywordrpc::{
        EchoReply, EchoRequest, KeywordService, KeywordServiceServer, Match, MatchServer,
    };
    use ::allocator_api2::alloc::{Allocator, Global};
    use ::futures::stream;
    use ::puroro::{Message, StringMut};
    #[cfg(feature = "rpc-h2")]
    use ::puroro_rpc::h2::{self, Channel};
    use ::puroro_rpc::codegen::Service;
    use ::puroro_rpc::transport::{decode_frame, encode_frame};
    use ::puroro_rpc::{Code, Metadata, Request, Response, Server, Status, Stream, Streaming};
    #[cfg(feature = "rpc-h2")]
    use ::std::net::SocketAddr;
    use ::std::vec::Vec;
    #[cfg(feature = "rpc-h2")]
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

        async fn r#gen(
            &self,
            request: Request<EchoRequest<AReq>>,
        ) -> Result<Response<EchoReply<Global>>, Status> {
            let mut reply = EchoReply::new();
            reply
                .value_mut()
                .push_str(&format!("gen:{}", request.into_body().value()));
            Ok(Response::new(reply))
        }
    }

    struct TestMatchService;

    impl<AReq> Match<AReq, Global> for TestMatchService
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
            MatchServer::<TestMatchService>::SERVICE_NAME,
            "keywordrpc.match"
        );

        let kw = KeywordServiceServer::new(TestKeywordService);
        for path in [
            "/keywordrpc.KeywordService/Match",
            "/keywordrpc.KeywordService/Type",
            "/keywordrpc.KeywordService/Async",
            "/keywordrpc.KeywordService/For",
            "/keywordrpc.KeywordService/Gen",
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

        let m = MatchServer::new(TestMatchService);
        assert!(
            <MatchServer<TestMatchService> as Service<Global>>::handles_path(
                &m,
                "/keywordrpc.match/Mod"
            )
        );
        assert!(
            !<MatchServer<TestMatchService> as Service<Global>>::handles_path(
                &m,
                "/keywordrpc.Match/Mod"
            )
        );
    }

    #[test]
    fn keyword_unary_dispatch_in_process() {
        let server: Server<Global> = Server::builder()
            .add_service(KeywordServiceServer::new(TestKeywordService))
            .add_service(MatchServer::new(TestMatchService))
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

    #[cfg(feature = "rpc-h2")]
    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn keyword_methods_over_h2_loopback() {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        let server = Server::builder()
            .add_service(KeywordServiceServer::new(TestKeywordService))
            .add_service(MatchServer::new(TestMatchService))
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
            let match_client = MatchClient::new(channel);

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

            // Edition 2024 keyword `Gen` -> `r#gen`.
            let mut greq = EchoRequest::new();
            greq.value_mut().push_str("g");
            let greply = kw_client
                .r#gen(Request::new(greq), Global)
                .await
                .expect("r#gen")
                .into_body();
            assert_eq!(greply.value(), "gen:g");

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

#[cfg(feature = "tonic")]
mod tonic_keyword {
    use crate::grpc_keyword_rpc::keywordrpc::tonic::keyword_service_client::KeywordServiceClient as NestedKeywordServiceClient;
    use crate::grpc_keyword_rpc::keywordrpc::tonic::keyword_service_server::{
        KeywordService as NestedKeywordService, KeywordServiceServer as NestedKeywordServiceServer,
    };
    use crate::grpc_keyword_rpc::keywordrpc::tonic::match_client::MatchClient as NestedMatchClient;
    use crate::grpc_keyword_rpc::keywordrpc::tonic::match_server::{
        Match as NestedMatch, MatchServer as NestedMatchServer,
    };
    use crate::grpc_keyword_rpc::keywordrpc::{
        EchoReply, EchoRequest, KeywordService, KeywordServiceClient, KeywordServiceServer, Match,
        MatchClient, MatchServer,
    };
    use ::puroro::StringMut;
    use ::std::pin::Pin;
    use ::tonic::codegen::tokio_stream::{Stream, iter};
    use ::tonic::server::NamedService;
    use ::tonic::transport::Channel;
    use ::tonic::{Request, Response, Status};

    struct TonicKeywordService;

    #[::tonic::async_trait]
    impl KeywordService for TonicKeywordService {
        async fn r#match(
            &self,
            request: Request<EchoRequest>,
        ) -> Result<Response<EchoReply>, Status> {
            let mut reply = EchoReply::new();
            reply
                .value_mut()
                .push_str(&format!("match:{}", request.into_inner().value()));
            Ok(Response::new(reply))
        }

        type TypeStream = Pin<Box<dyn Stream<Item = Result<EchoReply, Status>> + Send>>;

        async fn r#type(
            &self,
            request: Request<EchoRequest>,
        ) -> Result<Response<Self::TypeStream>, Status> {
            let mut reply = EchoReply::new();
            reply
                .value_mut()
                .push_str(&format!("type:{}", request.into_inner().value()));
            Ok(Response::new(Box::pin(iter([Ok(reply)]))))
        }

        async fn r#async(
            &self,
            _request: Request<::tonic::Streaming<EchoRequest>>,
        ) -> Result<Response<EchoReply>, Status> {
            Ok(Response::new(EchoReply::new()))
        }

        type ForStream = Pin<Box<dyn Stream<Item = Result<EchoReply, Status>> + Send>>;

        async fn r#for(
            &self,
            _request: Request<::tonic::Streaming<EchoRequest>>,
        ) -> Result<Response<Self::ForStream>, Status> {
            Ok(Response::new(Box::pin(iter([]))))
        }

        async fn r#gen(
            &self,
            request: Request<EchoRequest>,
        ) -> Result<Response<EchoReply>, Status> {
            let mut reply = EchoReply::new();
            reply
                .value_mut()
                .push_str(&format!("gen:{}", request.into_inner().value()));
            Ok(Response::new(reply))
        }
    }

    struct TonicMatchService;

    #[::tonic::async_trait]
    impl Match for TonicMatchService {
        async fn r#mod(
            &self,
            request: Request<EchoRequest>,
        ) -> Result<Response<EchoReply>, Status> {
            let mut reply = EchoReply::new();
            reply
                .value_mut()
                .push_str(&format!("mod:{}", request.into_inner().value()));
            Ok(Response::new(reply))
        }
    }

    #[test]
    fn tonic_keyword_stubs_and_named_service() {
        assert_eq!(
            <KeywordServiceServer<TonicKeywordService> as NamedService>::NAME,
            "keywordrpc.KeywordService"
        );
        assert_eq!(
            <NestedKeywordServiceServer<TonicKeywordService> as NamedService>::NAME,
            "keywordrpc.KeywordService"
        );
        assert_eq!(
            <MatchServer<TonicMatchService> as NamedService>::NAME,
            "keywordrpc.match"
        );
        assert_eq!(
            <NestedMatchServer<TonicMatchService> as NamedService>::NAME,
            "keywordrpc.match"
        );

        let _kw_server = KeywordServiceServer::new(TonicKeywordService);
        let _match_server = MatchServer::new(TonicMatchService);
        fn _assert_keyword_trait<T: KeywordService + NestedKeywordService>() {}
        fn _assert_match_trait<T: Match + NestedMatch>() {}
        _assert_keyword_trait::<TonicKeywordService>();
        _assert_match_trait::<TonicMatchService>();

        let _ = ::std::any::type_name::<NestedKeywordServiceClient<Channel>>();
        let _ = ::std::any::type_name::<NestedMatchClient<Channel>>();
    }

    #[allow(dead_code)]
    async fn _typecheck_tonic_client_methods(
        kw: &mut KeywordServiceClient<Channel>,
        m: &mut MatchClient<Channel>,
    ) -> Result<(), Status> {
        let _: Response<EchoReply> = kw.r#match(Request::new(EchoRequest::new())).await?;
        let _: Response<::tonic::codec::Streaming<EchoReply>> =
            kw.r#type(Request::new(EchoRequest::new())).await?;
        let _: Response<EchoReply> = kw.r#async(Request::new(iter([]))).await?;
        let _: Response<::tonic::codec::Streaming<EchoReply>> =
            kw.r#for(Request::new(iter([]))).await?;
        let _: Response<EchoReply> = kw.r#gen(Request::new(EchoRequest::new())).await?;
        let _: Response<EchoReply> = m.r#mod(Request::new(EchoRequest::new())).await?;
        Ok(())
    }
}
