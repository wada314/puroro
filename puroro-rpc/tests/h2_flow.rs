//! Bidi session while the peer does not read.
//!
//! Session order, request sender held the whole time:
//! 1. Peer advertises a 1KiB window and does not read.
//! 2. The other half sends messages that fill that window, then one later message.
//! 3. The response must still be open. Previously the extra send failed and the
//!    response ended here.
//! 4. The peer reads. The later message arrives only after that. The response
//!    is still open.

use ::allocator_api2::alloc::Global;
use ::bytes::Bytes;
use ::futures::channel::mpsc;
use ::futures::stream::{self, StreamExt as _};
use ::h2::RecvStream;
use ::h2::client::Builder as ClientBuilder;
use ::h2::server::Builder as ServerBuilder;
use ::http::{Request as HttpRequest, Response as HttpResponse, header};
use ::puroro::Message;
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::{
    ByteChunkStream, GrpcWrite, Metadata, Request, Response, RoutedService, Server, Status,
    invoke_bidi, invoke_unimplemented,
};
use ::puroro_sample_generated::Point;
use ::std::future::poll_fn;
use ::std::net::SocketAddr;
use ::std::time::{Duration, Instant};
use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::sync::oneshot;
use ::tokio::time::timeout;

const WINDOW: u32 = 1024;
const BIDI_PATH: &str = "/sample.PointEcho/Bidi";
const LATER_X: i32 = 4242;
const LATER_Y: i32 = 7;

fn point(x: i32, y: i32) -> Point<Global> {
    let mut message = Point::new();
    *message.x_mut() = x;
    *message.y_mut() = y;
    message
}

fn frame_len(x: i32, y: i32) -> usize {
    let mut payload = Vec::new();
    Message::encode(&point(x, y), &mut payload);
    5 + payload.len()
}

fn filler_count() -> usize {
    let one = frame_len(1, 1);
    (WINDOW as usize / one) + 2
}

fn complete_points(buf: &[u8]) -> Vec<(i32, i32)> {
    let mut index = 0;
    let mut points = Vec::new();
    while buf.len().saturating_sub(index) >= 5 {
        if buf[index] != 0 {
            break;
        }
        let len = u32::from_be_bytes(buf[index + 1..index + 5].try_into().expect("len")) as usize;
        let total = 5 + len;
        if buf.len() - index < total {
            break;
        }
        let payload = &buf[index + 5..index + total];
        let mut message = Point::new();
        Message::merge_from(&mut message, &mut &payload[..]).expect("decode point");
        points.push((message.x(), message.y()));
        index += total;
    }
    points
}

fn has_later(buf: &[u8]) -> bool {
    complete_points(buf)
        .into_iter()
        .any(|(x, y)| x == LATER_X && y == LATER_Y)
}

/// Read what is already buffered. Do not release window.
async fn take_without_release(body: &mut RecvStream, buf: &mut Vec<u8>) -> Result<(), ::h2::Error> {
    let started = Instant::now();
    loop {
        match timeout(Duration::from_millis(50), body.data()).await {
            Ok(Some(Ok(chunk))) => buf.extend_from_slice(&chunk),
            Ok(Some(Err(err))) => return Err(err),
            Ok(None) => return Ok(()),
            Err(_) => {
                if !buf.is_empty() || started.elapsed() > Duration::from_secs(1) {
                    return Ok(());
                }
            }
        }
    }
}

async fn read_until_later(body: &mut RecvStream, buf: &mut Vec<u8>) {
    let started = Instant::now();
    loop {
        if has_later(buf) {
            return;
        }
        if started.elapsed() > Duration::from_secs(2) {
            panic!(
                "later message did not arrive after the peer read ({} bytes)",
                buf.len()
            );
        }
        match timeout(Duration::from_millis(200), body.data()).await {
            Ok(Some(Ok(chunk))) => {
                let len = chunk.len();
                buf.extend_from_slice(&chunk);
                body.flow_control().release_capacity(len).expect("release");
            }
            Ok(Some(Err(err))) => {
                panic!("response ended while the request was still held: {err}")
            }
            Ok(None) => panic!("response ended before the later message"),
            Err(_) => {}
        }
    }
}

struct FloodService;

impl RoutedService<Global> for FloodService {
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
        if path != BIDI_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        let mut messages = Vec::new();
        for _ in 0..filler_count() {
            messages.push(Ok(point(1, 1)));
        }
        messages.push(Ok(point(LATER_X, LATER_Y)));
        invoke_bidi::<_, Point<_>, Point<_>, _, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request| async move {
                let mut inbound = request.into_inner();
                ::tokio::spawn(async move { while inbound.next().await.is_some() {} });
                Ok(Response::new(stream::iter(messages)))
            },
        )
        .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidi_request_survives_full_send_window() {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (sent_tx, sent_rx) = oneshot::channel::<()>();
    let (got_tx, got_rx) = oneshot::channel::<()>();
    let (done_tx, done_rx) = oneshot::channel::<()>();

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut builder = ServerBuilder::new();
        builder.initial_window_size(WINDOW);
        let mut conn = builder.handshake::<_, Bytes>(tcp).await.expect("handshake");
        let (request, mut respond) = conn.accept().await.expect("stream").expect("request");
        let mut body = request.into_body();
        let response = HttpResponse::builder()
            .status(200)
            .header(header::CONTENT_TYPE, "application/grpc")
            .body(())
            .expect("response");
        let send = respond.send_response(response, false).expect("headers");
        ::tokio::spawn(async move {
            let _ = poll_fn(|cx| conn.poll_closed(cx)).await;
        });

        sent_rx.await.expect("client queued the later request");

        let mut buf = Vec::new();
        take_without_release(&mut body, &mut buf)
            .await
            .unwrap_or_else(|err| panic!("response ended while the request was still held: {err}"));
        assert!(
            !buf.is_empty(),
            "nothing arrived before the peer read; the request send did not start"
        );
        assert!(
            buf.len() <= WINDOW as usize,
            "delivered {} bytes before a window update",
            buf.len()
        );
        assert!(
            !has_later(&buf),
            "later request arrived before the peer read"
        );

        body.flow_control()
            .release_capacity(buf.len())
            .expect("release");
        read_until_later(&mut body, &mut buf).await;
        got_tx.send(()).expect("later request arrived");
        // Stay up until the client has checked the response is still open.
        // Dropping `send` here would reset the stream first.
        let _request_open = send;
        let _ = done_rx.await;
        drop(_request_open);
    };

    let client = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let (req_tx, req_rx) = mpsc::unbounded::<Result<Point<Global>, Status>>();
        let response = client
            .call_bidi::<_, Point<_>, Point<_>>(BIDI_PATH, Request::new(req_rx), Global)
            .await
            .expect("bidi open");
        let mut inbound = response.into_body();

        for _ in 0..filler_count() {
            req_tx
                .unbounded_send(Ok(point(1, 1)))
                .expect("queue filler");
        }
        req_tx
            .unbounded_send(Ok(point(LATER_X, LATER_Y)))
            .expect("queue later request");

        // Request sender is still held. The peer has not read.
        match timeout(Duration::from_millis(300), inbound.next()).await {
            Err(_) => {}
            Ok(item) => panic!("response ended while the request was still held: {item:?}"),
        }
        sent_tx.send(()).expect("signal");

        got_rx.await.expect("server saw the later request");
        match timeout(Duration::from_millis(200), inbound.next()).await {
            Err(_) => {}
            Ok(item) => panic!("response ended after the peer read, request still held: {item:?}"),
        }
        drop(req_tx);
        let _ = done_tx.send(());
        drop(client);
    };

    ::tokio::join!(server, client);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidi_response_survives_full_send_window() {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(FloodService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_h2_connection(&server, tcp).await.expect("serve");
    };

    let client_task = async move {
        let tcp = TcpStream::connect(addr).await.expect("connect");
        let mut builder = ClientBuilder::new();
        builder.initial_window_size(WINDOW);
        let (mut send_req, conn) = builder.handshake::<_, Bytes>(tcp).await.expect("handshake");
        ::tokio::spawn(async move {
            if let Err(err) = conn.await {
                eprintln!("client connection ended: {err}");
            }
        });
        poll_fn(|cx| send_req.poll_ready(cx)).await.expect("ready");
        let request = HttpRequest::builder()
            .method("POST")
            .uri(BIDI_PATH)
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("te", "trailers")
            .body(())
            .expect("request");
        let (response_fut, send) = send_req.send_request(request, false).expect("open");
        let response = response_fut.await.expect("headers");
        assert_eq!(response.status(), 200);
        let mut body = response.into_body();

        let mut buf = Vec::new();
        take_without_release(&mut body, &mut buf)
            .await
            .unwrap_or_else(|err| panic!("response ended while the request was still held: {err}"));
        assert!(
            !buf.is_empty(),
            "no response bytes before the peer read; the response send did not start"
        );
        assert!(
            buf.len() <= WINDOW as usize,
            "delivered {} bytes before a window update",
            buf.len()
        );
        assert!(
            !has_later(&buf),
            "later response arrived before the peer read"
        );

        body.flow_control()
            .release_capacity(buf.len())
            .expect("release");
        read_until_later(&mut body, &mut buf).await;
        // `send` is still held: the request half was not closed before the later message.
        drop(send);
    };

    ::tokio::select! {
        () = server_task => {}
        () = client_task => {}
    }
}
