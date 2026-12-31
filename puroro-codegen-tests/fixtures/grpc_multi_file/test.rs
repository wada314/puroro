//! Multi-file same-package gRPC stubs under `--features tonic`, `--features rpc`
//! (server stubs, no `h2`/`tokio`), and `--features rpc-h2` (client + loopback).

use crate::grpc_multi_file::multifile::{AlphaRequest, BetaRequest};
use ::allocator_api2::alloc::Global;
use ::puroro::{Message, StringMut};

#[test]
fn multi_file_messages_round_trip_without_grpc_features() {
    let mut alpha = AlphaRequest::new();
    alpha.text_mut().push_str("alpha");
    let decoded_alpha =
        AlphaRequest::<Global>::decode(Message::encode_to_vec(&alpha).as_slice()).expect("decode");
    assert_eq!(decoded_alpha.text(), "alpha");

    let mut beta = BetaRequest::new();
    beta.text_mut().push_str("beta");
    let decoded_beta =
        BetaRequest::<Global>::decode(Message::encode_to_vec(&beta).as_slice()).expect("decode");
    assert_eq!(decoded_beta.text(), "beta");
}

#[cfg(feature = "tonic")]
mod tonic_multi_file {
    use crate::grpc_multi_file::multifile::tonic::alpha_client::AlphaClient as NestedAlphaClient;
    use crate::grpc_multi_file::multifile::tonic::alpha_server::{
        Alpha as NestedAlpha, AlphaServer as NestedAlphaServer,
    };
    use crate::grpc_multi_file::multifile::tonic::beta_client::BetaClient as NestedBetaClient;
    use crate::grpc_multi_file::multifile::tonic::beta_server::{
        Beta as NestedBeta, BetaServer as NestedBetaServer,
    };
    use crate::grpc_multi_file::multifile::{
        Alpha, AlphaClient, AlphaReply, AlphaRequest, AlphaServer, Beta, BetaClient, BetaReply,
        BetaRequest, BetaServer,
    };
    use ::puroro::StringMut;
    use ::std::net::SocketAddr;
    use ::tonic::server::NamedService;
    use ::tonic::transport::Channel;
    use ::tonic::transport::server::TcpIncoming;
    use ::tonic::{Request, Response, Status};

    #[derive(Clone)]
    struct TestAlpha;

    #[::tonic::async_trait]
    impl Alpha for TestAlpha {
        async fn ping(
            &self,
            request: Request<AlphaRequest>,
        ) -> Result<Response<AlphaReply>, Status> {
            let mut reply = AlphaReply::new();
            reply
                .text_mut()
                .push_str(&format!("alpha:{}", request.into_inner().text()));
            Ok(Response::new(reply))
        }
    }

    #[derive(Clone)]
    struct TestBeta;

    #[::tonic::async_trait]
    impl Beta for TestBeta {
        async fn echo(
            &self,
            request: Request<BetaRequest>,
        ) -> Result<Response<BetaReply>, Status> {
            let mut reply = BetaReply::new();
            reply
                .text_mut()
                .push_str(&format!("beta:{}", request.into_inner().text()));
            Ok(Response::new(reply))
        }

        async fn cross_file(
            &self,
            request: Request<AlphaRequest>,
        ) -> Result<Response<BetaReply>, Status> {
            let mut reply = BetaReply::new();
            reply
                .text_mut()
                .push_str(&format!("cross:{}", request.into_inner().text()));
            Ok(Response::new(reply))
        }
    }

    #[test]
    fn tonic_multi_file_paths_and_service_names() {
        assert_eq!(
            <AlphaServer<TestAlpha> as NamedService>::NAME,
            "multifile.Alpha"
        );
        assert_eq!(
            <NestedAlphaServer<TestAlpha> as NamedService>::NAME,
            "multifile.Alpha"
        );
        assert_eq!(
            <BetaServer<TestBeta> as NamedService>::NAME,
            "multifile.Beta"
        );
        assert_eq!(
            <NestedBetaServer<TestBeta> as NamedService>::NAME,
            "multifile.Beta"
        );
        assert_eq!(
            crate::grpc_multi_file::multifile::tonic::alpha_server::SERVICE_NAME,
            "multifile.Alpha"
        );
        assert_eq!(
            crate::grpc_multi_file::multifile::tonic::beta_server::SERVICE_NAME,
            "multifile.Beta"
        );
        fn _assert_alpha<T: Alpha + NestedAlpha>() {}
        fn _assert_beta<T: Beta + NestedBeta>() {}
        _assert_alpha::<TestAlpha>();
        _assert_beta::<TestBeta>();
        let _ = ::std::any::type_name::<AlphaClient<Channel>>();
        let _ = ::std::any::type_name::<NestedAlphaClient<Channel>>();
        let _ = ::std::any::type_name::<BetaClient<Channel>>();
        let _ = ::std::any::type_name::<NestedBetaClient<Channel>>();
    }

    #[derive(Clone)]
    struct MultiService {
        alpha: AlphaServer<TestAlpha>,
        beta: BetaServer<TestBeta>,
    }

    impl ::tonic::codegen::Service<::tonic::codegen::http::Request<::tonic::body::Body>>
        for MultiService
    {
        type Response = ::tonic::codegen::http::Response<::tonic::body::Body>;
        type Error = ::core::convert::Infallible;
        type Future = <AlphaServer<TestAlpha> as ::tonic::codegen::Service<
            ::tonic::codegen::http::Request<::tonic::body::Body>,
        >>::Future;

        fn poll_ready(
            &mut self,
            cx: &mut ::core::task::Context<'_>,
        ) -> ::core::task::Poll<Result<(), Self::Error>> {
            type Req = ::tonic::codegen::http::Request<::tonic::body::Body>;
            match <AlphaServer<TestAlpha> as ::tonic::codegen::Service<Req>>::poll_ready(
                &mut self.alpha,
                cx,
            ) {
                ::core::task::Poll::Ready(Ok(())) => {
                    <BetaServer<TestBeta> as ::tonic::codegen::Service<Req>>::poll_ready(
                        &mut self.beta,
                        cx,
                    )
                }
                other => other,
            }
        }

        fn call(
            &mut self,
            req: ::tonic::codegen::http::Request<::tonic::body::Body>,
        ) -> Self::Future {
            if req.uri().path().starts_with("/multifile.Alpha/") {
                self.alpha.call(req)
            } else {
                self.beta.call(req)
            }
        }
    }

    #[::tokio::test]
    async fn tonic_multi_file_loopback_round_trip() {
        let incoming =
            TcpIncoming::bind(SocketAddr::from(([127, 0, 0, 1], 0))).expect("bind loopback");
        let addr = incoming.local_addr().expect("local_addr");
        let (shutdown_tx, shutdown_rx) = ::tokio::sync::oneshot::channel::<()>();

        let serve = ::tokio::spawn(async move {
            let multi = MultiService {
                alpha: AlphaServer::new(TestAlpha),
                beta: BetaServer::new(TestBeta),
            };
            ::tonic::transport::Server::builder()
                .serve_with_incoming_shutdown(multi, incoming, async {
                    let _ = shutdown_rx.await;
                })
                .await
        });

        let endpoint = format!("http://{addr}");
        let mut alpha_client = AlphaClient::connect(endpoint.clone())
            .await
            .expect("connect alpha");
        let mut beta_client = BetaClient::connect(endpoint).await.expect("connect beta");

        let mut alpha_req = AlphaRequest::new();
        alpha_req.text_mut().push_str("hi");
        let alpha_reply = alpha_client
            .ping(Request::new(alpha_req))
            .await
            .expect("ping")
            .into_inner();
        assert_eq!(alpha_reply.text(), "alpha:hi");

        let mut beta_req = BetaRequest::new();
        beta_req.text_mut().push_str("world");
        let beta_reply = beta_client
            .echo(Request::new(beta_req))
            .await
            .expect("echo")
            .into_inner();
        assert_eq!(beta_reply.text(), "beta:world");

        let mut cross_req = AlphaRequest::new();
        cross_req.text_mut().push_str("shared");
        let cross_reply = beta_client
            .cross_file(Request::new(cross_req))
            .await
            .expect("cross_file")
            .into_inner();
        assert_eq!(cross_reply.text(), "cross:shared");

        let _ = shutdown_tx.send(());
        serve.await.expect("join server").expect("serve");
    }
}

#[cfg(feature = "rpc")]
mod rpc_multi_file {
    #[cfg(feature = "rpc-h2")]
    use crate::grpc_multi_file::multifile::rpc::alpha_client::AlphaClient as NestedAlphaClient;
    use crate::grpc_multi_file::multifile::rpc::alpha_server::{
        Alpha as NestedAlpha, AlphaServer as NestedAlphaServer,
    };
    #[cfg(feature = "rpc-h2")]
    use crate::grpc_multi_file::multifile::rpc::beta_client::BetaClient as NestedBetaClient;
    use crate::grpc_multi_file::multifile::rpc::beta_server::{
        Beta as NestedBeta, BetaServer as NestedBetaServer,
    };
    #[cfg(feature = "rpc-h2")]
    use crate::grpc_multi_file::multifile::{AlphaClient, BetaClient};
    use crate::grpc_multi_file::multifile::{
        Alpha, AlphaReply, AlphaRequest, AlphaServer, Beta, BetaReply, BetaRequest, BetaServer,
    };
    use ::allocator_api2::alloc::{Allocator, Global};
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

    struct TestAlpha;

    impl<AReq> Alpha<AReq, Global> for TestAlpha
    where
        AReq: Allocator + Clone,
    {
        async fn ping(
            &self,
            request: Request<AlphaRequest<AReq>>,
        ) -> Result<Response<AlphaReply<Global>>, Status> {
            let mut reply = AlphaReply::new();
            reply
                .text_mut()
                .push_str(&format!("alpha:{}", request.into_body().text()));
            Ok(Response::new(reply))
        }
    }

    struct TestBeta;

    impl<AReq> Beta<AReq, Global> for TestBeta
    where
        AReq: Allocator + Clone,
    {
        async fn echo(
            &self,
            request: Request<BetaRequest<AReq>>,
        ) -> Result<Response<BetaReply<Global>>, Status> {
            let mut reply = BetaReply::new();
            reply
                .text_mut()
                .push_str(&format!("beta:{}", request.into_body().text()));
            Ok(Response::new(reply))
        }

        async fn cross_file(
            &self,
            request: Request<AlphaRequest<AReq>>,
        ) -> Result<Response<BetaReply<Global>>, Status> {
            let mut reply = BetaReply::new();
            reply
                .text_mut()
                .push_str(&format!("cross:{}", request.into_body().text()));
            Ok(Response::new(reply))
        }
    }

    fn frame_msg<M: Message>(msg: &M) -> Vec<u8> {
        let payload = Message::encode_to_vec(msg);
        let mut framed = Vec::new();
        encode_frame(&payload, &mut framed);
        framed
    }

    #[test]
    fn rpc_multi_file_paths_and_routing() {
        assert_eq!(
            crate::grpc_multi_file::multifile::rpc::alpha_server::SERVICE_NAME,
            "multifile.Alpha"
        );
        assert_eq!(
            crate::grpc_multi_file::multifile::rpc::beta_server::SERVICE_NAME,
            "multifile.Beta"
        );
        assert_eq!(AlphaServer::<TestAlpha>::SERVICE_NAME, "multifile.Alpha");
        assert_eq!(
            NestedAlphaServer::<TestAlpha>::SERVICE_NAME,
            "multifile.Alpha"
        );
        assert_eq!(BetaServer::<TestBeta>::SERVICE_NAME, "multifile.Beta");
        assert_eq!(
            NestedBetaServer::<TestBeta>::SERVICE_NAME,
            "multifile.Beta"
        );
        fn _assert_alpha<T: Alpha<Global> + NestedAlpha<Global>>() {}
        fn _assert_beta<T: Beta<Global> + NestedBeta<Global>>() {}
        _assert_alpha::<TestAlpha>();
        _assert_beta::<TestBeta>();
        #[cfg(feature = "rpc-h2")]
        {
            assert_eq!(AlphaClient::SERVICE_NAME, "multifile.Alpha");
            assert_eq!(NestedAlphaClient::SERVICE_NAME, "multifile.Alpha");
            assert_eq!(BetaClient::SERVICE_NAME, "multifile.Beta");
            assert_eq!(NestedBetaClient::SERVICE_NAME, "multifile.Beta");
            let _ = ::std::any::type_name::<AlphaClient>();
            let _ = ::std::any::type_name::<NestedAlphaClient>();
            let _ = ::std::any::type_name::<BetaClient>();
            let _ = ::std::any::type_name::<NestedBetaClient>();
        }

        let mut alpha = AlphaServer::new(TestAlpha);
        let _: &mut TestAlpha = alpha.get_mut();
        assert!(<AlphaServer<TestAlpha> as Service<Global>>::handles_path(
            &alpha,
            "/multifile.Alpha/Ping"
        ));
        let beta = BetaServer::new(TestBeta);
        assert!(<BetaServer<TestBeta> as Service<Global>>::handles_path(
            &beta,
            "/multifile.Beta/Echo"
        ));
        assert!(<BetaServer<TestBeta> as Service<Global>>::handles_path(
            &beta,
            "/multifile.Beta/CrossFile"
        ));

        let server: Server<Global> = Server::builder().add_service(alpha).add_service(beta).build();
        let mut alpha_req = AlphaRequest::new();
        alpha_req.text_mut().push_str("inproc");
        let alpha_out = server.handle(
            "/multifile.Alpha/Ping",
            Metadata::new(),
            &frame_msg(&alpha_req),
        );
        assert_eq!(alpha_out.grpc_status_code(), Code::Ok);
        let alpha_reply =
            AlphaReply::<Global>::decode(decode_frame(&alpha_out.body).expect("frame"))
                .expect("decode");
        assert_eq!(alpha_reply.text(), "alpha:inproc");

        let mut cross_req = AlphaRequest::new();
        cross_req.text_mut().push_str("xfer");
        let cross_out = server.handle(
            "/multifile.Beta/CrossFile",
            Metadata::new(),
            &frame_msg(&cross_req),
        );
        assert_eq!(cross_out.grpc_status_code(), Code::Ok);
        let cross_reply =
            BetaReply::<Global>::decode(decode_frame(&cross_out.body).expect("frame"))
                .expect("decode");
        assert_eq!(cross_reply.text(), "cross:xfer");
    }

    #[cfg(feature = "rpc-h2")]
    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rpc_multi_file_h2_loopback() {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        let server = Server::builder()
            .add_service(AlphaServer::new(TestAlpha))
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
            let beta_client = BetaClient::new(channel);

            let mut alpha_req = AlphaRequest::new();
            alpha_req.text_mut().push_str("hi");
            let alpha_reply = alpha_client
                .ping(Request::new(alpha_req), Global)
                .await
                .expect("ping")
                .into_body();
            assert_eq!(alpha_reply.text(), "alpha:hi");

            let mut beta_req = BetaRequest::new();
            beta_req.text_mut().push_str("world");
            let beta_reply = beta_client
                .echo(Request::new(beta_req), Global)
                .await
                .expect("echo")
                .into_body();
            assert_eq!(beta_reply.text(), "beta:world");

            let mut cross_req = AlphaRequest::new();
            cross_req.text_mut().push_str("shared");
            let cross_reply = beta_client
                .cross_file(Request::new(cross_req), Global)
                .await
                .expect("cross_file")
                .into_body();
            assert_eq!(cross_reply.text(), "cross:shared");
        };

        ::tokio::join!(server_task, client_task);
    }
}
