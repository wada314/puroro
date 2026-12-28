//! Compile checks, optional tonic loopback (`--features tonic`), optional
//! puroro-rpc server stubs (`--features rpc`, no `h2`/`tokio`), and optional
//! client + HTTP/2 loopback (`--features rpc-h2`; fixture passes `rpc=true`).

use crate::grpc_helloworld::helloworld::{HelloReply, HelloRequest};
use puroro::{Message, StringMut};

#[test]
fn hello_messages_round_trip_without_tonic_feature() {
    let mut req = HelloRequest::new();
    req.name_mut().push_str("world");
    let bytes = Message::encode_to_vec(&req);
    let decoded = HelloRequest::<::allocator_api2::alloc::Global>::decode(bytes.as_slice())
        .expect("decode");
    assert_eq!(decoded.name(), "world");

    let mut reply = HelloReply::new();
    reply.message_mut().push_str("hello");
    assert_eq!(reply.message(), "hello");
}

#[cfg(feature = "rpc")]
mod rpc_stubs {
    use super::*;
    // Nested path (always unambiguous) plus package glob short names.
    #[cfg(feature = "rpc-h2")]
    use crate::grpc_helloworld::helloworld::rpc::greeter_client::GreeterClient as NestedGreeterClient;
    use crate::grpc_helloworld::helloworld::rpc::greeter_server::{
        Greeter as NestedGreeter, GreeterServer as NestedGreeterServer,
    };
    #[cfg(feature = "rpc-h2")]
    use crate::grpc_helloworld::helloworld::GreeterClient;
    use crate::grpc_helloworld::helloworld::{Greeter, GreeterServer};
    use ::allocator_api2::alloc::Global;
    #[cfg(feature = "rpc-h2")]
    use ::futures::channel::mpsc;
    use ::futures::stream;
    use ::futures::StreamExt as _;
    #[cfg(feature = "rpc-h2")]
    use ::puroro_rpc::h2::{self, Channel};
    use ::puroro_rpc::transport::{decode_frame, decode_frames, encode_frame};
    use ::puroro_rpc::{Code, Metadata, Request, Response, Server, Status, Stream, Streaming};
    #[cfg(feature = "rpc-h2")]
    use ::std::net::SocketAddr;
    use ::std::vec::Vec;
    #[cfg(feature = "rpc-h2")]
    use ::tokio::net::TcpListener;

    #[derive(Clone, Debug)]
    struct TestGreeter;

    impl Greeter<Global> for TestGreeter {
        async fn say_hello(
            &self,
            request: Request<HelloRequest<Global>>,
        ) -> Result<Response<HelloReply<Global>>, Status> {
            let name = request.into_body().name().to_owned();
            let mut reply = HelloReply::new();
            reply
                .message_mut()
                .push_str(&format!("Hello {name}"));
            Ok(Response::new(reply))
        }

        async fn cancel(
            &self,
            _request: Request<HelloRequest<Global>>,
        ) -> Result<Response<HelloReply<Global>>, Status> {
            Err(Status::new(Code::Cancelled, "cancelled by Cancel RPC"))
        }

        async fn say_hello_stream(
            &self,
            request: Request<HelloRequest<Global>>,
        ) -> Result<
            Response<impl Stream<Item = Result<HelloReply<Global>, Status>>>,
            Status,
        > {
            let name = request.into_body().name().to_owned();
            let messages = (1..=3)
                .map(|i| {
                    let mut reply = HelloReply::new();
                    reply
                        .message_mut()
                        .push_str(&format!("Hello {name} #{i}"));
                    Ok(reply)
                })
                .collect::<Vec<_>>();
            Ok(Response::new(stream::iter(messages)))
        }

        async fn say_hello_client_stream(
            &self,
            request: Request<Streaming<HelloRequest<Global>>>,
        ) -> Result<Response<HelloReply<Global>>, Status> {
            let mut inbound = request.into_body();
            let mut names = Vec::new();
            while let Some(msg) = inbound.message().await? {
                names.push(msg.name().to_owned());
            }
            let mut reply = HelloReply::new();
            reply
                .message_mut()
                .push_str(&format!("Hello {}", names.join(", ")));
            Ok(Response::new(reply))
        }

        async fn chat(
            &self,
            request: Request<Streaming<HelloRequest<Global>>>,
        ) -> Result<
            Response<impl Stream<Item = Result<HelloReply<Global>, Status>>>,
            Status,
        > {
            enum ChatState<S> {
                First(S),
                Reading(S),
                Done,
            }

            let inbound = request.into_body();
            let stream = stream::unfold(ChatState::First(inbound), |state| async move {
                match state {
                    ChatState::First(inbound) => {
                        let mut hello = HelloReply::new();
                        hello.message_mut().push_str("hello-first");
                        Some((Ok(hello), ChatState::Reading(inbound)))
                    }
                    ChatState::Reading(mut inbound) => match inbound.next().await {
                        Some(Ok(msg)) => {
                            let mut reply = HelloReply::new();
                            reply
                                .message_mut()
                                .push_str(&format!("echo:{}", msg.name()));
                            Some((Ok(reply), ChatState::Reading(inbound)))
                        }
                        Some(Err(status)) => Some((Err(status), ChatState::Done)),
                        None => None,
                    },
                    ChatState::Done => None,
                }
            });

            Ok(Response::new(stream))
        }
    }

    #[test]
    fn rpc_stub_types_are_public() {
        #[cfg(feature = "rpc-h2")]
        let _ = ::std::any::type_name::<GreeterClient>();
        let _ = ::std::any::type_name::<GreeterServer<TestGreeter>>();
        #[cfg(feature = "rpc-h2")]
        let _ = ::std::any::type_name::<NestedGreeterClient>();
        let _ = ::std::any::type_name::<NestedGreeterServer<TestGreeter>>();
        fn _trait_bound<T: Greeter<Global>>() {}
        fn _nested_trait_bound<T: NestedGreeter<Global>>() {}
        let _ = <HelloRequest<Global> as Message>::FULL_NAME;
    }

    #[test]
    fn rpc_stub_clone_and_debug() {
        let server = GreeterServer::new(TestGreeter);
        let cloned = server.clone();
        assert!(format!("{cloned:?}").contains("GreeterServer"));

        // Generated `GreeterServer<T>` satisfies `h2::serve` bounds when `T: Clone + Send + Sync + 'static`.
        let _built = Server::builder()
            .request_allocator(Global)
            .add_service(server)
            .build();
        #[cfg(feature = "rpc-h2")]
        let _serve_fut = h2::serve(_built, SocketAddr::from(([127, 0, 0, 1], 0)));
    }

    #[test]
    fn unary_say_hello_over_routed_server() {
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(GreeterServer::new(TestGreeter))
            .build();

        let mut req = HelloRequest::new();
        req.name_mut().push_str("world");
        let payload = Message::encode_to_vec(&req);
        let mut framed = Vec::new();
        encode_frame(&payload, &mut framed);
        let outcome =
            server.handle("/helloworld.Greeter/SayHello", Metadata::new(), &framed);
        assert_eq!(outcome.grpc_status_code(), Code::Ok);
        let body = decode_frame(&outcome.body).expect("decode frame");
        let reply = HelloReply::<Global>::decode(body).expect("decode reply");
        assert_eq!(reply.message(), "Hello world");
    }

    #[test]
    fn unknown_path_is_unimplemented() {
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(GreeterServer::new(TestGreeter))
            .build();
        let mut framed = Vec::new();
        encode_frame(&[], &mut framed);
        let outcome =
            server.handle("/helloworld.Greeter/Missing", Metadata::new(), &framed);
        assert_eq!(outcome.grpc_status_code(), Code::Unimplemented);
    }

    #[test]
    fn server_streaming_say_hello_over_routed_server() {
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(GreeterServer::new(TestGreeter))
            .build();

        let mut req = HelloRequest::new();
        req.name_mut().push_str("world");
        let payload = Message::encode_to_vec(&req);
        let mut framed = Vec::new();
        encode_frame(&payload, &mut framed);
        let outcome = server.handle(
            "/helloworld.Greeter/SayHelloStream",
            Metadata::new(),
            &framed,
        );
        assert_eq!(outcome.grpc_status_code(), Code::Ok);
        let frames = decode_frames(&outcome.body).expect("frames");
        assert_eq!(frames.len(), 3);
        let messages: Vec<_> = frames
            .into_iter()
            .map(|payload| HelloReply::<Global>::decode(payload).expect("decode"))
            .collect();
        assert_eq!(messages[0].message(), "Hello world #1");
        assert_eq!(messages[1].message(), "Hello world #2");
        assert_eq!(messages[2].message(), "Hello world #3");
    }

    #[test]
    fn client_streaming_say_hello_over_routed_server() {
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(GreeterServer::new(TestGreeter))
            .build();

        let mut framed = Vec::new();
        for name in ["ada", "grace"] {
            let mut req = HelloRequest::new();
            req.name_mut().push_str(name);
            let payload = Message::encode_to_vec(&req);
            encode_frame(&payload, &mut framed);
        }
        let outcome = server.handle(
            "/helloworld.Greeter/SayHelloClientStream",
            Metadata::new(),
            &framed,
        );
        assert_eq!(outcome.grpc_status_code(), Code::Ok);
        let body = decode_frame(&outcome.body).expect("decode frame");
        let reply = HelloReply::<Global>::decode(body).expect("decode reply");
        assert_eq!(reply.message(), "Hello ada, grace");
    }

    #[cfg(feature = "rpc-h2")]
    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn typed_client_unary_and_server_streaming_loopback() {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(GreeterServer::new(TestGreeter))
            .build();

        let server_task = async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            h2::serve_connection(&server, tcp)
                .await
                .expect("serve");
        };

        let client_task = async move {
            let channel = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let client = GreeterClient::new(channel);
            assert!(format!("{client:?}").contains("GreeterClient"));
            let client_clone = client.clone();

            let mut req = HelloRequest::new();
            req.name_mut().push_str("world");
            let reply = client_clone
                .say_hello(Request::new(req), Global)
                .await
                .expect("SayHello")
                .into_body();
            assert_eq!(reply.message(), "Hello world");
            drop(client_clone);

            let mut req = HelloRequest::new();
            req.name_mut().push_str("world");
            let mut stream = client
                .say_hello_stream(Request::new(req), Global)
                .await
                .expect("SayHelloStream")
                .into_body();
            let mut messages = Vec::new();
            while let Some(item) = stream.next().await {
                messages.push(item.expect("item").message().to_owned());
            }
            assert_eq!(
                messages,
                ["Hello world #1", "Hello world #2", "Hello world #3"]
            );

            let cancel_err = client
                .cancel(Request::new(HelloRequest::new()), Global)
                .await
                .expect_err("Cancel");
            assert_eq!(cancel_err.code(), Code::Cancelled);

            let (req_tx, req_rx) = mpsc::unbounded();
            let mut chat = client
                .chat(Request::new(req_rx), Global)
                .await
                .expect("Chat")
                .into_body();
            let first = chat.next().await.expect("first").expect("ok");
            assert_eq!(first.message(), "hello-first");
            let mut follow = HelloRequest::new();
            follow.name_mut().push_str("later");
            req_tx
                .unbounded_send(Ok(follow))
                .expect("send follow-up");
            let second = chat.next().await.expect("second").expect("ok");
            assert_eq!(second.message(), "echo:later");
            drop(req_tx);
            assert!(chat.next().await.is_none());

            let requests = stream::iter(["ada", "grace"].into_iter().map(|name| {
                let mut req = HelloRequest::new();
                req.name_mut().push_str(name);
                Ok(req)
            }));
            let recorded = client
                .say_hello_client_stream(Request::new(requests), Global)
                .await
                .expect("SayHelloClientStream")
                .into_body();
            assert_eq!(recorded.message(), "Hello ada, grace");
            drop(client);
        };

        ::tokio::join!(server_task, client_task);
    }

    #[cfg(feature = "rpc-h2")]
    #[::tokio::test(flavor = "current_thread")]
    async fn typed_client_streaming_accepts_non_send_non_static_response_alloc() {
        use ::allocator_api2::alloc::{AllocError, Allocator, Layout};
        use ::core::marker::PhantomData;
        use ::core::ptr::NonNull;
        use ::std::rc::Rc;

        #[derive(Clone)]
        struct LocalAlloc<'a> {
            _anchor: &'a (),
            _not_send: PhantomData<Rc<()>>,
        }

        // SAFETY: delegates directly to `Global`.
        unsafe impl Allocator for LocalAlloc<'_> {
            fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
                Global.allocate(layout)
            }

            unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
                unsafe { Global.deallocate(ptr, layout) }
            }
        }

        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(GreeterServer::new(TestGreeter))
            .build();

        let server_task = async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            h2::serve_connection(&server, tcp)
                .await
                .expect("serve");
        };

        let client_task = async move {
            let channel = Channel::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            let client = GreeterClient::new(channel);
            let scope_anchor = ();
            let alloc = LocalAlloc {
                _anchor: &scope_anchor,
                _not_send: PhantomData,
            };

            let mut req = HelloRequest::new();
            req.name_mut().push_str("local");
            let mut stream = client
                .say_hello_stream(Request::new(req), alloc.clone())
                .await
                .expect("SayHelloStream")
                .into_body();
            let mut replies = Vec::new();
            while let Some(item) = stream.next().await {
                replies.push(item.expect("item").message().to_owned());
            }
            assert_eq!(
                replies,
                ["Hello local #1", "Hello local #2", "Hello local #3"]
            );

            let (req_tx, req_rx) = mpsc::unbounded();
            let mut chat = client
                .chat(Request::new(req_rx), alloc)
                .await
                .expect("Chat")
                .into_body();
            let first = chat.next().await.expect("first").expect("ok");
            assert_eq!(first.message(), "hello-first");
            let mut follow = HelloRequest::new();
            follow.name_mut().push_str("arena");
            req_tx
                .unbounded_send(Ok(follow))
                .expect("send follow-up");
            let second = chat.next().await.expect("second").expect("ok");
            assert_eq!(second.message(), "echo:arena");
            drop(req_tx);
            assert!(chat.next().await.is_none());
            drop(chat);
            drop(client);
        };

        ::tokio::join!(server_task, client_task);
    }

    #[cfg(feature = "rpc-h2")]
    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn typed_client_connect_accepts_string_str_and_uri() {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(GreeterServer::new(TestGreeter))
            .build();

        let server_task = async move {
            for _ in 0..3 {
                let (tcp, _) = listener.accept().await.expect("accept");
                h2::serve_connection(&server, tcp)
                    .await
                    .expect("serve");
            }
        };

        let client_task = async move {
            let uri_string = format!("http://{addr}");
            let uri_str = uri_string.as_str();
            let parsed_uri: h2::Uri = uri_str.parse().expect("parse h2::Uri");

            let client_from_string = GreeterClient::connect(uri_string.clone())
                .await
                .expect("connect String");
            let mut req = HelloRequest::new();
            req.name_mut().push_str("string");
            let reply = client_from_string
                .say_hello(Request::new(req), Global)
                .await
                .expect("say_hello String")
                .into_body();
            assert_eq!(reply.message(), "Hello string");
            drop(client_from_string);

            let client_from_str = GreeterClient::connect(uri_str)
                .await
                .expect("connect &str");
            let mut req = HelloRequest::new();
            req.name_mut().push_str("str");
            let reply = client_from_str
                .say_hello(Request::new(req), Global)
                .await
                .expect("say_hello &str")
                .into_body();
            assert_eq!(reply.message(), "Hello str");
            drop(client_from_str);

            let client_from_uri = GreeterClient::connect(parsed_uri)
                .await
                .expect("connect h2::Uri");
            let mut req = HelloRequest::new();
            req.name_mut().push_str("uri");
            let reply = client_from_uri
                .say_hello(Request::new(req), Global)
                .await
                .expect("say_hello h2::Uri")
                .into_body();
            assert_eq!(reply.message(), "Hello uri");
            drop(client_from_uri);

            let invalid_err = GreeterClient::connect("not a valid uri")
                .await
                .expect_err("invalid uri should fail");
            assert!(
                matches!(invalid_err, h2::Error::InvalidUri(_)),
                "unexpected error: {invalid_err:?}"
            );
        };

        ::tokio::join!(server_task, client_task);
    }

    #[cfg(feature = "rpc-h2")]
    #[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn typed_client_max_decoding_message_size_and_get_mut() {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(GreeterServer::new(TestGreeter))
            .build();

        let server_task = async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            h2::serve_connection(&server, tcp)
                .await
                .expect("serve");
        };

        let client_task = async move {
            let mut client = GreeterClient::connect(format!("http://{addr}"))
                .await
                .expect("connect")
                .max_decoding_message_size(64);

            let mut small = HelloRequest::new();
            small.name_mut().push_str("ok");
            let reply = client
                .say_hello(Request::new(small), Global)
                .await
                .expect("small unary")
                .into_body();
            assert_eq!(reply.message(), "Hello ok");

            let big_name = "x".repeat(256);
            let mut big = HelloRequest::new();
            big.name_mut().push_str(&big_name);
            let unary_err = client
                .say_hello(Request::new(big), Global)
                .await
                .expect_err("oversized unary should fail");
            assert_eq!(unary_err.code(), Code::ResourceExhausted);

            let mut big_stream_req = HelloRequest::new();
            big_stream_req.name_mut().push_str(&big_name);
            let mut stream = client
                .say_hello_stream(Request::new(big_stream_req), Global)
                .await
                .expect("stream headers")
                .into_body();
            let stream_err = stream
                .next()
                .await
                .expect("stream item")
                .expect_err("oversized stream frame should fail");
            assert_eq!(stream_err.code(), Code::ResourceExhausted);
            drop(stream);

            let ch: &mut Channel = client.get_mut();
            *ch = ch.clone().max_decoding_message_size(4096);

            let mut retry_big = HelloRequest::new();
            retry_big.name_mut().push_str(&big_name);
            let retry_reply = client
                .say_hello(Request::new(retry_big), Global)
                .await
                .expect("oversized unary after raising limit")
                .into_body();
            assert_eq!(retry_reply.message(), format!("Hello {big_name}"));

            let mut retry_big_stream = HelloRequest::new();
            retry_big_stream.name_mut().push_str(&big_name);
            let mut retry_stream = client
                .say_hello_stream(Request::new(retry_big_stream), Global)
                .await
                .expect("oversized stream after raising limit")
                .into_body();
            let first = retry_stream
                .next()
                .await
                .expect("retry stream item")
                .expect("retry stream frame ok");
            assert_eq!(first.message(), format!("Hello {big_name} #1"));
            drop(retry_stream);
            drop(client);
        };

        ::tokio::join!(server_task, client_task);
    }

    #[cfg(feature = "rpc-h2")]
    #[::tokio::test(flavor = "current_thread")]
    async fn typed_client_accepts_bare_message_and_request_new() {
        use ::bumpalo::Bump;

        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let server = Server::builder()
            .request_allocator(Global)
            .add_service(GreeterServer::new(TestGreeter))
            .build();

        let server_task = async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            h2::serve_connection(&server, tcp)
                .await
                .expect("serve");
        };

        let client_task = async move {
            let client = GreeterClient::connect(format!("http://{addr}"))
                .await
                .expect("connect");

            // Bare message and Request::new with Global.
            let mut req_bare = HelloRequest::new();
            req_bare.name_mut().push_str("bare-global");
            let reply = client
                .say_hello(req_bare, Global)
                .await
                .expect("bare unary Global")
                .into_body();
            assert_eq!(reply.message(), "Hello bare-global");

            let mut req_wrapped = HelloRequest::new();
            req_wrapped.name_mut().push_str("wrapped-global");
            let reply = client
                .say_hello(Request::new(req_wrapped), Global)
                .await
                .expect("wrapped unary Global")
                .into_body();
            assert_eq!(reply.message(), "Hello wrapped-global");

            let mut sreq_bare = HelloRequest::new();
            sreq_bare.name_mut().push_str("s-bare-global");
            let mut stream = client
                .say_hello_stream(sreq_bare, Global)
                .await
                .expect("bare stream Global")
                .into_body();
            let first = stream.next().await.expect("first").expect("ok");
            assert_eq!(first.message(), "Hello s-bare-global #1");
            drop(stream);

            let mut sreq_wrapped = HelloRequest::new();
            sreq_wrapped.name_mut().push_str("s-wrapped-global");
            let mut stream = client
                .say_hello_stream(Request::new(sreq_wrapped), Global)
                .await
                .expect("wrapped stream Global")
                .into_body();
            let first = stream.next().await.expect("first").expect("ok");
            assert_eq!(first.message(), "Hello s-wrapped-global #1");
            drop(stream);

            // Bare message and Request::new with &Bump.
            let bump = Bump::new();
            let mut req_bump_bare = HelloRequest::new_in(&bump);
            req_bump_bare.name_mut().push_str("bare-bump");
            let reply = client
                .say_hello(req_bump_bare, &bump)
                .await
                .expect("bare unary Bump")
                .into_body();
            assert_eq!(reply.message(), "Hello bare-bump");

            let mut req_bump_wrapped = HelloRequest::new_in(&bump);
            req_bump_wrapped.name_mut().push_str("wrapped-bump");
            let reply = client
                .say_hello(Request::new(req_bump_wrapped), &bump)
                .await
                .expect("wrapped unary Bump")
                .into_body();
            assert_eq!(reply.message(), "Hello wrapped-bump");

            let mut sreq_bump_bare = HelloRequest::new_in(&bump);
            sreq_bump_bare.name_mut().push_str("s-bare-bump");
            let mut stream = client
                .say_hello_stream(sreq_bump_bare, &bump)
                .await
                .expect("bare stream Bump")
                .into_body();
            let first = stream.next().await.expect("first").expect("ok");
            assert_eq!(first.message(), "Hello s-bare-bump #1");
            drop(stream);

            let mut sreq_bump_wrapped = HelloRequest::new_in(&bump);
            sreq_bump_wrapped.name_mut().push_str("s-wrapped-bump");
            let mut stream = client
                .say_hello_stream(Request::new(sreq_bump_wrapped), &bump)
                .await
                .expect("wrapped stream Bump")
                .into_body();
            let first = stream.next().await.expect("first").expect("ok");
            assert_eq!(first.message(), "Hello s-wrapped-bump #1");
            drop(stream);

            drop(client);
        };

        ::tokio::join!(server_task, client_task);
    }
}

#[cfg(feature = "tonic")]
mod tonic_stubs {
    use super::*;
    use crate::grpc_helloworld::helloworld::tonic::greeter_client::GreeterClient as NestedGreeterClient;
    use crate::grpc_helloworld::helloworld::tonic::greeter_server::{
        Greeter as NestedGreeter, GreeterServer as NestedGreeterServer,
    };
    use crate::grpc_helloworld::helloworld::{Greeter, GreeterClient, GreeterServer};
    use ::allocator_api2::alloc::Global;
    use ::std::net::SocketAddr;
    use ::std::pin::Pin;
    use ::tonic::codegen::tokio_stream::{Stream, StreamExt, iter};
    use ::tonic::transport::Channel;
    use ::tonic::transport::server::TcpIncoming;
    use ::tonic::{Request, Response, Status};

    #[test]
    fn stub_types_are_public() {
        // Touch the names so a missing emit fails this fixture under `--features tonic`.
        let _ = std::any::type_name::<GreeterClient<Channel>>();
        let _ = std::any::type_name::<GreeterServer<()>>();
        let _ = std::any::type_name::<NestedGreeterClient<Channel>>();
        let _ = std::any::type_name::<NestedGreeterServer<()>>();
        fn _server_trait_bound<T: Greeter>() {}
        fn _nested_server_trait_bound<T: NestedGreeter>() {}
        let _ = <HelloRequest<Global> as Message>::FULL_NAME;
        let _ = <HelloReply<Global> as Message>::FULL_NAME;
    }

    #[derive(Clone)]
    struct TestGreeter;

    #[::tonic::async_trait]
    impl Greeter for TestGreeter {
        async fn say_hello(
            &self,
            request: Request<HelloRequest>,
        ) -> Result<Response<HelloReply>, Status> {
            let name = request.into_inner().name().to_owned();
            let mut reply = HelloReply::new();
            reply.message_mut().push_str(&format!("Hello {name}"));
            Ok(Response::new(reply))
        }

        type SayHelloStreamStream =
            Pin<Box<dyn Stream<Item = Result<HelloReply, Status>> + Send>>;

        async fn say_hello_stream(
            &self,
            request: Request<HelloRequest>,
        ) -> Result<Response<Self::SayHelloStreamStream>, Status> {
            let name = request.into_inner().name().to_owned();
            let replies = (1..=3).map(move |i| {
                let mut reply = HelloReply::new();
                reply
                    .message_mut()
                    .push_str(&format!("Hello {name} #{i}"));
                Ok(reply)
            });
            Ok(Response::new(Box::pin(iter(replies))))
        }

        async fn cancel(
            &self,
            _request: Request<HelloRequest>,
        ) -> Result<Response<HelloReply>, Status> {
            Err(Status::new(
                ::tonic::Code::Cancelled,
                "cancelled by Cancel RPC",
            ))
        }

        type ChatStream =
            Pin<Box<dyn Stream<Item = Result<HelloReply, Status>> + Send>>;

        async fn say_hello_client_stream(
            &self,
            request: Request<::tonic::Streaming<HelloRequest>>,
        ) -> Result<Response<HelloReply>, Status> {
            let mut inbound = request.into_inner();
            let mut names = Vec::new();
            while let Some(msg) = inbound.message().await? {
                names.push(msg.name().to_owned());
            }
            let mut reply = HelloReply::new();
            reply
                .message_mut()
                .push_str(&format!("Hello {}", names.join(", ")));
            Ok(Response::new(reply))
        }

        async fn chat(
            &self,
            request: Request<::tonic::Streaming<HelloRequest>>,
        ) -> Result<Response<Self::ChatStream>, Status> {
            // Tonic fixture: drain then reply (interleaved bidi is covered by
            // puroro-rpc h2_bidi). Still exercises the generated bidi shape.
            let mut inbound = request.into_inner();
            let mut replies = Vec::new();
            let mut hello = HelloReply::new();
            hello.message_mut().push_str("hello-first");
            replies.push(Ok(hello));
            while let Some(msg) = inbound.message().await? {
                let mut reply = HelloReply::new();
                reply
                    .message_mut()
                    .push_str(&format!("echo:{}", msg.name()));
                replies.push(Ok(reply));
            }
            Ok(Response::new(Box::pin(iter(replies))))
        }
    }

    struct LiveServer {
        client: GreeterClient<Channel>,
        shutdown_tx: ::tokio::sync::oneshot::Sender<()>,
        serve: ::tokio::task::JoinHandle<Result<(), ::tonic::transport::Error>>,
    }

    impl LiveServer {
        async fn start() -> Self {
            let incoming = TcpIncoming::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
                .expect("bind loopback");
            let addr = incoming.local_addr().expect("local_addr");
            let (shutdown_tx, shutdown_rx) = ::tokio::sync::oneshot::channel::<()>();

            let serve = ::tokio::spawn(async move {
                ::tonic::transport::Server::builder()
                    .serve_with_incoming_shutdown(
                        GreeterServer::new(TestGreeter),
                        incoming,
                        async {
                            let _ = shutdown_rx.await;
                        },
                    )
                    .await
            });

            let client = GreeterClient::connect(format!("http://{addr}"))
                .await
                .expect("connect");
            Self {
                client,
                shutdown_tx,
                serve,
            }
        }

        async fn shutdown(self) {
            let _ = self.shutdown_tx.send(());
            self.serve.await.expect("join server").expect("serve");
        }
    }

    #[::tokio::test]
    async fn unary_say_hello_round_trip() {
        let mut live = LiveServer::start().await;
        let mut req = HelloRequest::new();
        req.name_mut().push_str("world");
        let reply = live
            .client
            .say_hello(Request::new(req))
            .await
            .expect("SayHello")
            .into_inner();
        assert_eq!(reply.message(), "Hello world");
        live.shutdown().await;
    }

    #[::tokio::test]
    async fn server_stream_say_hello_round_trip() {
        let mut live = LiveServer::start().await;
        let mut req = HelloRequest::new();
        req.name_mut().push_str("world");
        let mut stream = live
            .client
            .say_hello_stream(Request::new(req))
            .await
            .expect("SayHelloStream")
            .into_inner();

        let mut messages = Vec::new();
        while let Some(item) = stream.next().await {
            let reply = item.expect("stream item");
            messages.push(reply.message().to_owned());
        }
        assert_eq!(
            messages,
            ["Hello world #1", "Hello world #2", "Hello world #3"]
        );
        live.shutdown().await;
    }

    #[::tokio::test]
    async fn client_stream_say_hello_round_trip() {
        let mut live = LiveServer::start().await;
        let outbound = iter(["ada", "grace"].into_iter().map(|name| {
            let mut req = HelloRequest::new();
            req.name_mut().push_str(name);
            req
        }));
        let reply = live
            .client
            .say_hello_client_stream(Request::new(outbound))
            .await
            .expect("SayHelloClientStream")
            .into_inner();
        assert_eq!(reply.message(), "Hello ada, grace");
        live.shutdown().await;
    }
}
