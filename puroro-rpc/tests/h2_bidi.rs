//! Bidirectional streaming loopback: interleaved request/response halves.
//!
//! Scenario mirrored from a long-lived module session:
//! - server returns the response stream immediately, then reads requests
//! - response messages can arrive before the request stream ends
//! - a later request is sent after reading a response
//! - either half can finish independently (request half-close)
//! - a concurrent unary Cancel can finish with `Code::Cancelled` while bidi runs

use ::allocator_api2::alloc::Global;
use ::futures::channel::mpsc;
use ::futures::stream::StreamExt as _;
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::{
    ByteChunkStream, Code, GrpcWrite, Metadata, Request, Response, RoutedService, Server, Status,
    invoke_bidi, invoke_unary, invoke_unimplemented,
};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::net::SocketAddr;
use ::tokio::net::TcpListener;
use ::tokio::sync::oneshot;

const BIDI_PATH: &str = "/sample.PointEcho/Bidi";
const CANCEL_PATH: &str = "/sample.PointEcho/Cancel";
const ECHO_PATH: &str = "/sample.PointEcho/Echo";

struct PointEchoService;

impl RoutedService<Global> for PointEchoService {
    async fn call<'a>(
        &'a self,
        path: &'a str,
        request_alloc: Global,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn GrpcWrite + 'a>,
    ) -> Result<(), Status>
    where
        Global: 'a,
    {
        match path {
            ECHO_PATH => {
                invoke_unary::<_, Point<_>, Point<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let inner = request.into_inner();
                        let mut reply = Point::new_in(alloc);
                        *reply.x_mut() = inner.x() + 10;
                        *reply.y_mut() = inner.y() + 10;
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            CANCEL_PATH => {
                invoke_unary::<_, Point<Global>, Point<Global>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |_request| async move {
                        Err::<Response<Point<Global>>, _>(Status::new(
                            Code::Cancelled,
                            "cancelled by Cancel RPC",
                        ))
                    },
                )
                .await
            }
            BIDI_PATH => {
                invoke_bidi::<_, Point<_>, Point<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let mut inbound = request.into_inner();
                        let (tx, rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();

                        // First response before any further request traffic is required.
                        let mut hello = Point::new();
                        *hello.x_mut() = 1;
                        *hello.y_mut() = 1;
                        tx.unbounded_send(Ok(hello)).expect("hello");

                        ::tokio::spawn(async move {
                            while let Some(item) = inbound.next().await {
                                match item {
                                    Ok(msg) => {
                                        let mut reply = Point::new();
                                        *reply.x_mut() = msg.x() * 10;
                                        *reply.y_mut() = msg.y() * 10;
                                        if tx.unbounded_send(Ok(reply)).is_err() {
                                            break;
                                        }
                                    }
                                    Err(status) => {
                                        let _ = tx.unbounded_send(Err(status));
                                        break;
                                    }
                                }
                            }
                            // Request half-close: end the response stream.
                            drop(tx);
                        });

                        Ok(Response::new(rx))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

async fn bind_loopback() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    (listener, addr)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_bidi_interleaved_half_close() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_h2_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let (req_tx, req_rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
        let mut outbound = Point::new();
        *outbound.x_mut() = 2;
        *outbound.y_mut() = 3;

        let response = client
            .call_bidi::<_, Point<_>, Point<_>>(BIDI_PATH, Request::new(req_rx), Global)
            .await
            .expect("bidi open");
        let mut inbound = response.into_body();

        // Response before the request stream ends (and before we send).
        let first = inbound.next().await.expect("first").expect("ok");
        assert_eq!((first.x(), first.y()), (1, 1));

        // Later request after a response.
        req_tx.unbounded_send(Ok(outbound)).expect("send request");
        let second = inbound.next().await.expect("second").expect("ok");
        assert_eq!((second.x(), second.y()), (20, 30));

        // Independent request half-close ends the server response loop.
        drop(req_tx);
        assert!(inbound.next().await.is_none());

        drop(client);
    };

    tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_bidi_does_not_freeze_unary_cancel() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_h2_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let (req_tx, req_rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
        let (gate_tx, gate_rx) = oneshot::channel::<()>();

        let bidi = {
            let client = &client;
            async move {
                let response = client
                    .call_bidi::<_, Point<_>, Point<_>>(BIDI_PATH, Request::new(req_rx), Global)
                    .await
                    .expect("bidi");
                let mut inbound = response.into_body();
                let first = inbound.next().await.expect("hello").expect("ok");
                assert_eq!((first.x(), first.y()), (1, 1));
                // Hold the bidi open until Cancel finishes.
                let _ = gate_rx.await;
                drop(req_tx);
                let _ = inbound.next().await;
            }
        };

        let cancel = {
            let client = &client;
            async move {
                let mut req = Point::new();
                *req.x_mut() = 0;
                *req.y_mut() = 0;
                let err = client
                    .call_unary::<Point<Global>, Point<Global>>(
                        CANCEL_PATH,
                        Request::new(req),
                        Global,
                    )
                    .await
                    .expect_err("cancel status");
                assert_eq!(err.code(), Code::Cancelled);
                let _ = gate_tx.send(());
            }
        };

        tokio::join!(bidi, cancel);
        drop(client);
    };

    tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_bidi_surfaces_request_stream_error() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_h2_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let (req_tx, req_rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
        let response = client
            .call_bidi::<_, Point<_>, Point<_>>(BIDI_PATH, Request::new(req_rx), Global)
            .await
            .expect("bidi open");
        let mut inbound = response.into_body();
        let first = inbound.next().await.expect("hello").expect("ok");
        assert_eq!((first.x(), first.y()), (1, 1));

        // A failed request-side send (here: Err on the request stream) must
        // surface on the response Streaming, not complete as success.
        req_tx
            .unbounded_send(Err(Status::new(
                Code::Unavailable,
                "client request send failed",
            )))
            .expect("inject request err");

        let err = inbound
            .next()
            .await
            .expect("status item")
            .expect_err("must be Err");
        assert_eq!(err.code(), Code::Unavailable);
        assert!(err.message().contains("client request send failed"));

        drop(req_tx);
        drop(client);
    };

    // Failed send RSTs the stream; serve may not exit cleanly — stop when the
    // client assertion finishes.
    tokio::select! {
        () = client_task => {}
        () = server_task => {}
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_unary_cancelled_status() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_h2_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let mut req = Point::new();
        *req.x_mut() = 1;
        *req.y_mut() = 1;
        let err = client
            .call_unary::<Point<Global>, Point<Global>>(CANCEL_PATH, Request::new(req), Global)
            .await
            .expect_err("cancelled");
        assert_eq!(err.code(), Code::Cancelled);
        assert!(err.message().contains("cancelled"));
        drop(client);
    };

    tokio::join!(server_task, client_task);
}
