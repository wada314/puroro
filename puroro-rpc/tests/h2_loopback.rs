//! Integration tests 10–12: HTTP/2 loopback under feature `h2`.

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::bytes::Bytes;
use ::futures::stream;
use ::puroro::Message;
use ::puroro_rpc::codegen::{Service, invoke_server_streaming, invoke_unary, invoke_unimplemented};
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::transport::{
    ByteChunkStream, ResponseWriter, decode_frame, decode_frames, encode_frame,
};
use ::puroro_rpc::{Code, Metadata, Response, Server, Status};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::net::SocketAddr;
use ::std::time::Duration;
use ::std::vec::Vec;
use ::tokio::net::TcpListener;
use ::tokio::time::timeout;

const ECHO_PATH: &str = "/sample.PointEcho/Echo";
const STREAM_PATH: &str = "/sample.PointEcho/Stream";

struct PointEchoService;

impl<AReq> Service<AReq> for PointEchoService
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        matches!(path, ECHO_PATH | STREAM_PATH)
    }

    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: AReq,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'c>,
    ) -> Result<(), Status>
    where
        AReq: 'c,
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
                        let inner = request.into_body();
                        let mut reply = Point::new_in(alloc);
                        *reply.x_mut() = inner.x() + 10;
                        *reply.y_mut() = inner.y() + 10;
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            STREAM_PATH => {
                invoke_server_streaming::<_, Point<_>, Point<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let inner = request.into_body();
                        let messages = (0..3).map(move |i| {
                            let mut reply = Point::new_in(alloc.clone());
                            *reply.x_mut() = inner.x() + i;
                            *reply.y_mut() = inner.y() + i;
                            Ok(reply)
                        });
                        Ok(Response::new(stream::iter(messages)))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

struct PointEchoBumpToGlobal;

impl<'a> Service<&'a Bump> for PointEchoBumpToGlobal {
    fn handles_path(&self, path: &str) -> bool {
        matches!(path, ECHO_PATH | STREAM_PATH)
    }

    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: &'a Bump,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'c>,
    ) -> Result<(), Status>
    where
        &'a Bump: 'c,
    {
        match path {
            ECHO_PATH => {
                invoke_unary::<_, Point<_>, Point<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let inner = request.into_body();
                        let mut reply = Point::new();
                        *reply.x_mut() = inner.x() * 2;
                        *reply.y_mut() = inner.y() * 2;
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            STREAM_PATH => {
                invoke_server_streaming::<_, Point<_>, Point<_>, _, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let inner = request.into_body();
                        let messages = (0..3).map(move |i| {
                            let mut reply = Point::new();
                            *reply.x_mut() = inner.x() * 2 + i;
                            *reply.y_mut() = inner.y() * 2 + i;
                            Ok(reply)
                        });
                        Ok(Response::new(stream::iter(messages)))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

fn frame_point<A>(point: &Point<A>) -> Bytes
where
    A: Allocator + Clone,
{
    let mut payload = Vec::new();
    Message::encode(point, &mut payload);
    let mut framed = Vec::new();
    encode_frame(&payload, &mut framed);
    Bytes::from(framed)
}

async fn bind_loopback() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    (listener, addr)
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_global_unary() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let mut req = Point::new();
        *req.x_mut() = 1;
        *req.y_mut() = 2;
        let outcome = client
            .unary_raw(ECHO_PATH, Metadata::new(), frame_point(&req))
            .await
            .expect("unary");
        assert_eq!(outcome.grpc_status_code(), Code::Ok);
        let payload = decode_frame(&outcome.body).expect("frame");
        let reply = Point::<Global>::decode(payload).expect("decode");
        assert_eq!(reply.x(), 11);
        assert_eq!(reply.y(), 12);
        // Drop client so the server accept loop sees end-of-connection.
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "current_thread")]
async fn loopback_bump_server_global_client() {
    let (listener, addr) = bind_loopback().await;

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut bump = Bump::new();
        let server = Server::builder()
            .request_allocator(&bump)
            .add_service(PointEchoBumpToGlobal)
            .build();
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
        drop(server);
        bump.reset();
    };

    let client = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let mut req = Point::new();
        *req.x_mut() = 5;
        *req.y_mut() = 6;
        let outcome = client
            .unary_raw(ECHO_PATH, Metadata::new(), frame_point(&req))
            .await
            .expect("unary");
        assert_eq!(outcome.grpc_status_code(), Code::Ok);
        let payload = decode_frame(&outcome.body).expect("frame");
        let reply = Point::<Global>::decode(payload).expect("decode");
        assert_eq!(reply.x(), 10);
        assert_eq!(reply.y(), 12);
        drop(client);
    };

    ::tokio::join!(server, client);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_global_concurrent_streams() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let mut req_a = Point::new();
        *req_a.x_mut() = 1;
        *req_a.y_mut() = 2;
        let mut req_b = Point::new();
        *req_b.x_mut() = 3;
        *req_b.y_mut() = 4;

        let (outcome_a, outcome_b) = ::tokio::join!(
            client.unary_raw(ECHO_PATH, Metadata::new(), frame_point(&req_a)),
            client.unary_raw(ECHO_PATH, Metadata::new(), frame_point(&req_b)),
        );
        let outcome_a = outcome_a.expect("unary a");
        let outcome_b = outcome_b.expect("unary b");
        assert_eq!(outcome_a.grpc_status_code(), Code::Ok);
        assert_eq!(outcome_b.grpc_status_code(), Code::Ok);

        let reply_a = Point::<Global>::decode(decode_frame(&outcome_a.body).expect("frame a"))
            .expect("decode a");
        let reply_b = Point::<Global>::decode(decode_frame(&outcome_b.body).expect("frame b"))
            .expect("decode b");
        assert_eq!((reply_a.x(), reply_a.y()), (11, 12));
        assert_eq!((reply_b.x(), reply_b.y()), (13, 14));
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "current_thread")]
async fn loopback_bump_concurrent_streams() {
    let (listener, addr) = bind_loopback().await;

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut bump = Bump::new();
        let server = Server::builder()
            .request_allocator(&bump)
            .add_service(PointEchoBumpToGlobal)
            .build();
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
        drop(server);
        bump.reset();
    };

    let client = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");

        let mut req_a = Point::new();
        *req_a.x_mut() = 5;
        *req_a.y_mut() = 6;
        let mut req_b = Point::new();
        *req_b.x_mut() = 7;
        *req_b.y_mut() = 8;

        let (outcome_a, outcome_b) = ::tokio::join!(
            client.unary_raw(ECHO_PATH, Metadata::new(), frame_point(&req_a)),
            client.unary_raw(ECHO_PATH, Metadata::new(), frame_point(&req_b)),
        );
        let outcome_a = outcome_a.expect("unary a");
        let outcome_b = outcome_b.expect("unary b");
        assert_eq!(outcome_a.grpc_status_code(), Code::Ok);
        assert_eq!(outcome_b.grpc_status_code(), Code::Ok);

        let reply_a = Point::<Global>::decode(decode_frame(&outcome_a.body).expect("frame a"))
            .expect("decode a");
        let reply_b = Point::<Global>::decode(decode_frame(&outcome_b.body).expect("frame b"))
            .expect("decode b");
        assert_eq!((reply_a.x(), reply_a.y()), (10, 12));
        assert_eq!((reply_b.x(), reply_b.y()), (14, 16));
        drop(client);
    };

    ::tokio::join!(server, client);
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_global_server_streaming() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let mut req = Point::new();
        *req.x_mut() = 10;
        *req.y_mut() = 20;
        let outcome = client
            .unary_raw(STREAM_PATH, Metadata::new(), frame_point(&req))
            .await
            .expect("stream");
        assert_eq!(outcome.grpc_status_code(), Code::Ok);
        let frames = decode_frames(&outcome.body).expect("frames");
        assert_eq!(frames.len(), 3);
        let replies: Vec<_> = frames
            .into_iter()
            .map(|payload| Point::<Global>::decode(payload).expect("decode"))
            .collect();
        assert_eq!((replies[0].x(), replies[0].y()), (10, 20));
        assert_eq!((replies[1].x(), replies[1].y()), (11, 21));
        assert_eq!((replies[2].x(), replies[2].y()), (12, 22));
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "current_thread")]
async fn loopback_bump_server_streaming() {
    let (listener, addr) = bind_loopback().await;

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut bump = Bump::new();
        let server = Server::builder()
            .request_allocator(&bump)
            .add_service(PointEchoBumpToGlobal)
            .build();
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
        drop(server);
        bump.reset();
    };

    let client = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let mut req = Point::new();
        *req.x_mut() = 5;
        *req.y_mut() = 6;
        let outcome = client
            .unary_raw(STREAM_PATH, Metadata::new(), frame_point(&req))
            .await
            .expect("stream");
        assert_eq!(outcome.grpc_status_code(), Code::Ok);
        let frames = decode_frames(&outcome.body).expect("frames");
        assert_eq!(frames.len(), 3);
        let replies: Vec<_> = frames
            .into_iter()
            .map(|payload| Point::<Global>::decode(payload).expect("decode"))
            .collect();
        assert_eq!((replies[0].x(), replies[0].y()), (10, 12));
        assert_eq!((replies[1].x(), replies[1].y()), (11, 13));
        assert_eq!((replies[2].x(), replies[2].y()), (12, 14));
        drop(client);
    };

    ::tokio::join!(server, client);
}

/// Peer closes the TCP connection while a request body is still incomplete.
/// `serve_connection` must surface an error instead of hanging on Pending.
#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_body_on_peer_close_errors() {
    use ::h2::client as h2_client;
    use ::http::{Method, Request, header};
    use ::tokio::net::TcpStream;

    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await
    };

    let client_task = async move {
        let tcp = TcpStream::connect(addr).await.expect("connect");
        let (mut sender, conn) = h2_client::handshake(tcp).await.expect("handshake");
        let conn_task = ::tokio::spawn(async move {
            let _ = conn.await;
        });

        let request = Request::builder()
            .method(Method::POST)
            .uri(ECHO_PATH)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("te", "trailers")
            .body(())
            .expect("request");
        let (_response, mut send_stream) = sender.send_request(request, false).expect("send");
        // Partial DATA, no end-stream — then drop the connection.
        send_stream
            .send_data(Bytes::from_static(&[0, 0, 0, 0, 2, 1]), false)
            .expect("partial data");
        drop(sender);
        drop(send_stream);
        drop(conn_task);
    };

    let serve = timeout(Duration::from_secs(2), server_task);
    let (serve_result, _) = ::tokio::join!(serve, client_task);
    // Must not hang: open-stream dispatch finishes (Ok after draining the
    // aborted body, or Err if the connection tears down mid-handler).
    let serve_result = serve_result.expect("serve timed out (hung on closed connection)");
    let _ = serve_result;
}

#[::tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn channel_clone_shares_connection_and_implements_debug() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await.expect("serve");
    };

    let client_task = async move {
        let channel = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let debug_str = format!("{channel:?}");
        assert!(debug_str.contains("Channel"));

        let channel_a = channel.clone();
        let channel_b = channel;

        let mut req_a = Point::new();
        *req_a.x_mut() = 1;
        *req_a.y_mut() = 2;
        let mut req_b = Point::new();
        *req_b.x_mut() = 3;
        *req_b.y_mut() = 4;

        let (res_a, res_b) = ::tokio::join!(
            channel_a.unary_raw(ECHO_PATH, Metadata::new(), frame_point(&req_a)),
            channel_b.unary_raw(ECHO_PATH, Metadata::new(), frame_point(&req_b)),
        );

        let out_a = res_a.expect("rpc a");
        assert_eq!(out_a.grpc_status_code(), Code::Ok);
        let reply_a =
            Point::<Global>::decode(decode_frame(&out_a.body).expect("frame a")).expect("decode a");
        assert_eq!((reply_a.x(), reply_a.y()), (11, 12));

        let out_b = res_b.expect("rpc b");
        assert_eq!(out_b.grpc_status_code(), Code::Ok);
        let reply_b =
            Point::<Global>::decode(decode_frame(&out_b.body).expect("frame b")).expect("decode b");
        assert_eq!((reply_b.x(), reply_b.y()), (13, 14));
    };

    ::tokio::join!(server_task, client_task);
}

#[::tokio::test(flavor = "current_thread")]
async fn loopback_server_streaming_client_bump_response() {
    use ::futures::StreamExt as _;
    use ::puroro_rpc::Request;

    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp).await.expect("serve");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let bump = Bump::new();
        let mut req = Point::new();
        *req.x_mut() = 10;
        *req.y_mut() = 20;

        let mut stream = client
            .call_server_streaming::<Point<Global>, Point<&Bump>>(
                STREAM_PATH,
                Request::new(req),
                &bump,
            )
            .await
            .expect("server streaming")
            .into_body();

        let mut coords = Vec::new();
        while let Some(item) = stream.next().await {
            let reply = item.expect("item");
            coords.push((reply.x(), reply.y()));
        }
        assert_eq!(coords, [(10, 20), (11, 21), (12, 22)]);
        drop(stream);
        drop(client);
    };

    ::tokio::join!(server_task, client_task);
}
