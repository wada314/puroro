//! Integration tests 10–11: HTTP/2 loopback under feature `h2`.

use crate::frame::{decode_frame, encode_frame};
use crate::h2::{self, Channel};
use crate::metadata::Metadata;
use crate::response::Response;
use crate::server::Server;
use crate::service::{RoutedService, invoke_unary};
use crate::status::{Code, Status};
use crate::unary::UnaryOutcome;
use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::bytes::Bytes;
use ::puroro::Message;
use ::puroro_sample_generated::Point;
use ::std::net::SocketAddr;
use ::std::vec::Vec;
use ::tokio::net::TcpListener;

const ECHO_PATH: &str = "/sample.PointEcho/Echo";

struct PointEchoService;

impl<AReq> RoutedService<AReq> for PointEchoService
where
    AReq: Allocator + Clone,
{
    fn call_unary(
        &self,
        path: &str,
        request_alloc: AReq,
        metadata: Metadata,
        framed_request: &[u8],
    ) -> UnaryOutcome {
        if path != ECHO_PATH {
            return UnaryOutcome::from_status(Status::new(
                Code::Unimplemented,
                format!("unknown method {path}"),
            ));
        }
        invoke_unary::<_, Point<_>, Point<_>, _>(
            request_alloc,
            metadata,
            framed_request,
            |request| {
                let alloc = request.alloc();
                let inner = request.into_inner();
                let mut reply = Point::new_in(alloc);
                *reply.x_mut() = inner.x() + 10;
                *reply.y_mut() = inner.y() + 10;
                Ok(Response::new(reply))
            },
        )
    }
}

struct PointEchoBumpToGlobal;

impl<'a> RoutedService<&'a Bump> for PointEchoBumpToGlobal {
    fn call_unary(
        &self,
        path: &str,
        request_alloc: &'a Bump,
        metadata: Metadata,
        framed_request: &[u8],
    ) -> UnaryOutcome {
        if path != ECHO_PATH {
            return UnaryOutcome::from_status(Status::new(
                Code::Unimplemented,
                format!("unknown method {path}"),
            ));
        }
        invoke_unary::<_, Point<_>, Point<_>, _>(
            request_alloc,
            metadata,
            framed_request,
            |request| {
                let inner = request.into_inner();
                let mut reply = Point::new();
                *reply.x_mut() = inner.x() * 2;
                *reply.y_mut() = inner.y() * 2;
                Ok(Response::new(reply))
            },
        )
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_global_unary() {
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
        *req.y_mut() = 2;
        let outcome = client
            .unary(ECHO_PATH, Metadata::new(), frame_point(&req))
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

    tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "current_thread")]
async fn loopback_bump_server_global_client() {
    let (listener, addr) = bind_loopback().await;

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut bump = Bump::new();
        let server = Server::builder()
            .request_allocator(&bump)
            .add_service(PointEchoBumpToGlobal)
            .build();
        h2::serve_h2_connection(&server, tcp)
            .await
            .expect("serve conn");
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
            .unary(ECHO_PATH, Metadata::new(), frame_point(&req))
            .await
            .expect("unary");
        assert_eq!(outcome.grpc_status_code(), Code::Ok);
        let payload = decode_frame(&outcome.body).expect("frame");
        let reply = Point::<Global>::decode(payload).expect("decode");
        assert_eq!(reply.x(), 10);
        assert_eq!(reply.y(), 12);
        drop(client);
    };

    tokio::join!(server, client);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_global_concurrent_streams() {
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

        let mut req_a = Point::new();
        *req_a.x_mut() = 1;
        *req_a.y_mut() = 2;
        let mut req_b = Point::new();
        *req_b.x_mut() = 3;
        *req_b.y_mut() = 4;

        let (outcome_a, outcome_b) = tokio::join!(
            client.unary(ECHO_PATH, Metadata::new(), frame_point(&req_a)),
            client.unary(ECHO_PATH, Metadata::new(), frame_point(&req_b)),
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

    tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "current_thread")]
async fn loopback_bump_concurrent_streams() {
    let (listener, addr) = bind_loopback().await;

    let server = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let mut bump = Bump::new();
        let server = Server::builder()
            .request_allocator(&bump)
            .add_service(PointEchoBumpToGlobal)
            .build();
        h2::serve_h2_connection(&server, tcp)
            .await
            .expect("serve conn");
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

        let (outcome_a, outcome_b) = tokio::join!(
            client.unary(ECHO_PATH, Metadata::new(), frame_point(&req_a)),
            client.unary(ECHO_PATH, Metadata::new(), frame_point(&req_b)),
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

    tokio::join!(server, client);
}
