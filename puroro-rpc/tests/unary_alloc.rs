//! Phase-2/3 allocator matrix via [`Server`] + hand-written [`RoutedService`].

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::bytes::Bytes;
use ::core::marker::PhantomData;
use ::core::mem;
use ::core::ptr;
use ::puroro::Message;
use ::puroro_rpc::{
    ByteChunkStream, Code, GrpcWrite, Metadata, Request, Response, RoutedService, Server, Status,
    UnaryIncoming, UnaryOutcome, decode_frame, encode_frame, invoke_unary, invoke_unimplemented,
};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::cell::Cell;
use ::std::vec::Vec;

const ECHO_PATH: &str = "/sample.PointEcho/Echo";
const PING_PATH: &str = "/sample.PointEcho/Ping";

/// Hand-written multi-method stand-in for generated `*_rpc` routers.
struct PointEchoService;

impl<AReq> RoutedService<AReq> for PointEchoService
where
    AReq: Allocator + Clone,
{
    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: AReq,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn GrpcWrite + 'c>,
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
                        let inner = request.into_inner();
                        let mut reply = Point::new_in(alloc);
                        *reply.x_mut() = inner.x() + 10;
                        *reply.y_mut() = inner.y() + 10;
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            PING_PATH => {
                invoke_unary::<_, Point<_>, Point<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let inner = request.into_inner();
                        let mut reply = Point::new_in(alloc);
                        *reply.x_mut() = inner.x();
                        *reply.y_mut() = 0;
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

struct PointEchoBumpToGlobal;

impl<'a> RoutedService<&'a Bump> for PointEchoBumpToGlobal {
    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: &'a Bump,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn GrpcWrite + 'c>,
    ) -> Result<(), Status>
    where
        &'a Bump: 'c,
    {
        if path != ECHO_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_unary::<_, Point<_>, Point<_>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request| async move {
                let _req_alloc = request.alloc();
                let inner = request.into_inner();
                let mut reply = Point::new();
                *reply.x_mut() = inner.x() * 2;
                *reply.y_mut() = inner.y() * 2;
                Ok(Response::new(reply))
            },
        )
        .await
    }
}

struct PointEchoGlobalToBump<'b> {
    bump: &'b Bump,
}

impl<'b> RoutedService<Global> for PointEchoGlobalToBump<'b> {
    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: Global,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn GrpcWrite + 'c>,
    ) -> Result<(), Status>
    where
        Global: 'c,
    {
        if path != ECHO_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_unary::<_, Point<_>, Point<_>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request| async move {
                let inner = request.into_inner();
                let mut reply = Point::new_in(self.bump);
                *reply.x_mut() = inner.x();
                Ok(Response::new(reply))
            },
        )
        .await
    }
}

struct RejectingEcho;

impl RoutedService<Global> for RejectingEcho {
    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: Global,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn GrpcWrite + 'c>,
    ) -> Result<(), Status>
    where
        Global: 'c,
    {
        if path != ECHO_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_unary::<_, Point<Global>, Point<Global>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |_request| async move { Err(Status::new(Code::InvalidArgument, "bad point")) },
        )
        .await
    }
}

fn frame_point<A>(point: &Point<A>) -> Vec<u8>
where
    A: Allocator + Clone,
{
    let mut payload = Vec::new();
    Message::encode(point, &mut payload);
    let mut framed = Vec::new();
    encode_frame(&payload, &mut framed);
    framed
}

#[test]
fn framing_round_trip_global() {
    let mut p = Point::new();
    *p.x_mut() = 7;
    *p.y_mut() = -3;
    let framed = frame_point(&p);
    let payload = decode_frame(&framed).expect("frame");
    let decoded = Point::<Global>::decode(payload).expect("decode");
    assert_eq!(decoded.x(), 7);
    assert_eq!(decoded.y(), -3);
}

#[test]
fn unary_dispatch_global_global() {
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let mut req = Point::new();
    *req.x_mut() = 1;
    *req.y_mut() = 2;
    let framed = frame_point(&req);

    let out = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("response frame");
    let reply = Point::<Global>::decode(payload).expect("decode reply");
    assert_eq!(reply.x(), 11);
    assert_eq!(reply.y(), 12);
}

#[test]
fn multi_method_ping_path() {
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();
    let mut req = Point::new();
    *req.x_mut() = 5;
    *req.y_mut() = 9;
    let out = server.handle(PING_PATH, Metadata::new(), &frame_point(&req));
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let reply = Point::<Global>::decode(decode_frame(&out.body).unwrap()).unwrap();
    assert_eq!(reply.x(), 5);
    assert_eq!(reply.y(), 0);
}

#[test]
fn unary_bump_request_global_response() {
    let mut bump = Bump::new();
    let server = Server::builder()
        .request_allocator(&bump)
        .add_service(PointEchoBumpToGlobal)
        .build();

    let mut req = Point::new_in(&bump);
    *req.x_mut() = 5;
    *req.y_mut() = 6;
    let framed = frame_point(&req);

    let out = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("response frame");
    drop(req);
    bump.reset();

    let reply = Point::<Global>::decode(payload).expect("decode reply");
    assert_eq!(reply.x(), 10);
    assert_eq!(reply.y(), 12);
}

#[test]
fn unary_bump_bump_encoded_survives_reset() {
    let mut bump = Bump::new();
    let server = Server::builder()
        .request_allocator(&bump)
        .add_service(PointEchoService)
        .build();

    let mut req = Point::new_in(&bump);
    *req.x_mut() = 3;
    *req.y_mut() = 4;
    let framed = frame_point(&req);

    let out = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let body = out.body.clone();
    drop(req);
    bump.reset();

    let payload = decode_frame(&body).expect("response frame");
    let reply = Point::<Global>::decode(payload).expect("decode with Global");
    assert_eq!(reply.x(), 13);
    assert_eq!(reply.y(), 14);
}

#[test]
fn unary_global_request_bump_response() {
    let bump = Bump::new();
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoGlobalToBump { bump: &bump })
        .build();

    let mut req = Point::new();
    *req.x_mut() = 9;
    let framed = frame_point(&req);

    let out = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("frame");
    let reply = Point::<Global>::decode(payload).expect("decode");
    assert_eq!(reply.x(), 9);
}

#[test]
fn request_alloc_matches_framework_global() {
    struct CaptureSize {
        seen: Cell<Option<usize>>,
    }

    impl RoutedService<Global> for CaptureSize {
        async fn call<'c>(
            &'c self,
            path: &'c str,
            request_alloc: Global,
            metadata: Metadata,
            chunks: ByteChunkStream,
            writer: Box<dyn GrpcWrite + 'c>,
        ) -> Result<(), Status>
        where
            Global: 'c,
        {
            if path != ECHO_PATH {
                return invoke_unimplemented(path, writer).await;
            }
            invoke_unary::<_, Point<_>, Point<_>, _, _>(
                request_alloc,
                metadata,
                chunks,
                writer,
                |request| async move {
                    self.seen.set(Some(mem::size_of_val(&request.alloc())));
                    Ok(Response::new(Point::new()))
                },
            )
            .await
        }
    }

    let svc = CaptureSize {
        seen: Cell::new(None),
    };
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(svc)
        .build();

    let framed = frame_point(&Point::new());
    let _ = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(server.service().seen.get(), Some(mem::size_of::<Global>()));
}

#[test]
fn request_alloc_matches_bump_ref() {
    struct CapturePtr<'a> {
        bump: &'a Bump,
        same: Cell<bool>,
    }

    impl<'a> RoutedService<&'a Bump> for CapturePtr<'a> {
        async fn call<'c>(
            &'c self,
            path: &'c str,
            request_alloc: &'a Bump,
            metadata: Metadata,
            chunks: ByteChunkStream,
            writer: Box<dyn GrpcWrite + 'c>,
        ) -> Result<(), Status>
        where
            &'a Bump: 'c,
        {
            if path != ECHO_PATH {
                return invoke_unimplemented(path, writer).await;
            }
            invoke_unary::<_, Point<_>, Point<_>, _, _>(
                request_alloc,
                metadata,
                chunks,
                writer,
                |request| async move {
                    let a = request.alloc();
                    self.same.set(ptr::eq(a, self.bump));
                    Ok(Response::new(Point::new()))
                },
            )
            .await
        }
    }

    let bump = Bump::new();
    let svc = CapturePtr {
        bump: &bump,
        same: Cell::new(false),
    };
    let server = Server::builder()
        .request_allocator(&bump)
        .add_service(svc)
        .build();

    let framed = frame_point(&Point::new_in(&bump));
    let _ = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert!(server.service().same.get());
}

#[test]
fn unary_handler_status_becomes_trailers() {
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(RejectingEcho)
        .build();
    let out = server.handle(ECHO_PATH, Metadata::new(), &frame_point(&Point::new()));
    assert_eq!(out.grpc_status_code(), Code::InvalidArgument);
    assert!(out.body.is_empty());
    assert_eq!(
        out.trailers
            .get("grpc-message")
            .and_then(|v| v.to_str().ok()),
        Some("bad point")
    );
}

#[test]
fn unknown_path_is_unimplemented() {
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();
    let out = server.handle("/nope", Metadata::new(), &frame_point(&Point::new()));
    assert_eq!(out.grpc_status_code(), Code::Unimplemented);
}

#[test]
fn bump_unary_on_calling_thread_without_send_bound() {
    struct NotSendEcho {
        _marker: PhantomData<*const ()>,
        value: i32,
    }

    impl<'a> RoutedService<&'a Bump> for NotSendEcho {
        async fn call<'c>(
            &'c self,
            path: &'c str,
            request_alloc: &'a Bump,
            metadata: Metadata,
            chunks: ByteChunkStream,
            writer: Box<dyn GrpcWrite + 'c>,
        ) -> Result<(), Status>
        where
            &'a Bump: 'c,
        {
            if path != ECHO_PATH {
                return invoke_unimplemented(path, writer).await;
            }
            invoke_unary::<_, Point<_>, Point<_>, _, _>(
                request_alloc,
                metadata,
                chunks,
                writer,
                |request| async move {
                    let mut reply = Point::new();
                    *reply.x_mut() = request.into_inner().x() + self.value;
                    Ok(Response::new(reply))
                },
            )
            .await
        }
    }

    let bump = Bump::new();
    let server = Server::builder()
        .request_allocator(&bump)
        .add_service(NotSendEcho {
            _marker: PhantomData,
            value: 0,
        })
        .build();

    let mut req = Point::new_in(&bump);
    *req.x_mut() = 42;
    let framed = frame_point(&req);
    let out = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).unwrap();
    assert_eq!(Point::<Global>::decode(payload).unwrap().x(), 42);
}

#[test]
fn client_request_new_helper_global() {
    let mut p = Point::new();
    *p.x_mut() = 1;
    let request = Request::<Point<Global>>::new(p);
    assert_eq!(request.get_ref().x(), 1);
    assert_eq!(
        mem::size_of_val(request.get_ref().allocator()),
        mem::size_of::<Global>()
    );
}

#[test]
fn serve_mock_incoming_writes_trailers() {
    /// Test-only in-memory [`UnaryIncoming`] (no TCP); captures the response.
    struct MockIncoming<'a> {
        path: String,
        metadata: Metadata,
        body: Bytes,
        captured: &'a mut Option<UnaryOutcome>,
    }

    impl UnaryIncoming for MockIncoming<'_> {
        type Error = ();

        fn path(&self) -> &str {
            &self.path
        }

        fn metadata(&self) -> &Metadata {
            &self.metadata
        }

        fn body(&self) -> &[u8] {
            &self.body
        }

        fn respond(self, outcome: UnaryOutcome) -> Result<(), Self::Error> {
            *self.captured = Some(outcome);
            Ok(())
        }
    }

    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointEchoService)
        .build();

    let mut req = Point::new();
    *req.x_mut() = 1;
    *req.y_mut() = 2;
    let framed = frame_point(&req);
    let mut captured = None;
    server
        .serve(MockIncoming {
            path: ECHO_PATH.to_owned(),
            metadata: Metadata::new(),
            body: Bytes::from(framed),
            captured: &mut captured,
        })
        .expect("serve");
    let out = captured.expect("responded");
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let reply = Point::<Global>::decode(decode_frame(&out.body).unwrap()).unwrap();
    assert_eq!((reply.x(), reply.y()), (11, 12));
}

#[test]
fn server_new_and_default_global_builder() {
    let mut req = Point::new();
    *req.x_mut() = 3;
    *req.y_mut() = 4;
    let framed = frame_point(&req);

    // Shorthand constructor using Global allocator + defaults.
    let server = Server::new(PointEchoService);
    assert_eq!(
        server.max_decoding_message_size(),
        ::puroro_rpc::DEFAULT_MAX_DECODING_MESSAGE_SIZE
    );
    let out = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let reply = Point::<Global>::decode(decode_frame(&out.body).unwrap()).unwrap();
    assert_eq!((reply.x(), reply.y()), (13, 14));

    // Builder without calling `request_allocator(Global)` explicitly.
    let custom_limit = 1024;
    let server = Server::builder()
        .max_decoding_message_size(custom_limit)
        .add_service(PointEchoService)
        .build();
    assert_eq!(server.max_decoding_message_size(), custom_limit);
    let out = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let reply = Point::<Global>::decode(decode_frame(&out.body).unwrap()).unwrap();
    assert_eq!((reply.x(), reply.y()), (13, 14));

    // Calling `add_service` before `request_allocator(&bump)` also works.
    let bump = Bump::new();
    let bump_server = Server::builder()
        .add_service(PointEchoBumpToGlobal)
        .request_allocator(&bump)
        .build();
    let out = bump_server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let reply = Point::<Global>::decode(decode_frame(&out.body).unwrap()).unwrap();
    assert_eq!((reply.x(), reply.y()), (6, 8));
}
