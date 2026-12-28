//! Phase-2/3 allocator matrix via [`Server`] + hand-written [`Service`].

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::bytes::Bytes;
use ::core::fmt::Debug;
use ::core::marker::PhantomData;
use ::core::mem;
use ::core::ptr;
use ::puroro::Message;
use ::puroro_rpc::codegen::{Service, invoke_unary, invoke_unimplemented};
use ::puroro_rpc::transport::{
    BufferedIncoming, ByteChunkStream, CallOutcome, ResponseWriter, decode_frame, encode_frame,
};
use ::puroro_rpc::{Code, Metadata, Request, Response, Server, Status};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::cell::Cell;
use ::std::rc::Rc;
use ::std::vec::Vec;

const ECHO_PATH: &str = "/sample.PointEcho/Echo";
const PING_PATH: &str = "/sample.PointEcho/Ping";

/// Hand-written multi-method stand-in for generated `*_rpc` routers.
struct PointEchoService;

impl<AReq> Service<AReq> for PointEchoService
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        matches!(path, ECHO_PATH | PING_PATH)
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
            PING_PATH => {
                invoke_unary::<_, Point<_>, Point<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let alloc = request.alloc();
                        let inner = request.into_body();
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

impl<'a> Service<&'a Bump> for PointEchoBumpToGlobal {
    fn handles_path(&self, path: &str) -> bool {
        path == ECHO_PATH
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
                let inner = request.into_body();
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

impl<'b> Service<Global> for PointEchoGlobalToBump<'b> {
    fn handles_path(&self, path: &str) -> bool {
        path == ECHO_PATH
    }

    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: Global,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'c>,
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
                let inner = request.into_body();
                let mut reply = Point::new_in(self.bump);
                *reply.x_mut() = inner.x();
                Ok(Response::new(reply))
            },
        )
        .await
    }
}

struct RejectingEcho;

impl Service<Global> for RejectingEcho {
    fn handles_path(&self, path: &str) -> bool {
        path == ECHO_PATH
    }

    async fn call<'c>(
        &'c self,
        path: &'c str,
        request_alloc: Global,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'c>,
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
    let payload = decode_frame(&out.body).expect("response frame").to_vec();
    drop(req);
    drop(server);
    bump.reset();

    let reply = Point::<Global>::decode(payload.as_slice()).expect("decode reply");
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
    drop(server);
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
        .local()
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
        seen: Rc<Cell<Option<usize>>>,
    }

    impl Service<Global> for CaptureSize {
        fn handles_path(&self, path: &str) -> bool {
            path == ECHO_PATH
        }

        async fn call<'c>(
            &'c self,
            path: &'c str,
            request_alloc: Global,
            metadata: Metadata,
            chunks: ByteChunkStream,
            writer: Box<dyn ResponseWriter + 'c>,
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

    let seen = Rc::new(Cell::new(None));
    let svc = CaptureSize {
        seen: Rc::clone(&seen),
    };
    let server = Server::builder()
        .local()
        .request_allocator(Global)
        .add_service(svc)
        .build();

    let framed = frame_point(&Point::new());
    let _ = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(seen.get(), Some(mem::size_of::<Global>()));
}

#[test]
fn request_alloc_matches_bump_ref() {
    struct CapturePtr<'a> {
        bump: &'a Bump,
        same: Rc<Cell<bool>>,
    }

    impl<'a> Service<&'a Bump> for CapturePtr<'a> {
        fn handles_path(&self, path: &str) -> bool {
            path == ECHO_PATH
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
    let same = Rc::new(Cell::new(false));
    let svc = CapturePtr {
        bump: &bump,
        same: Rc::clone(&same),
    };
    let server = Server::builder()
        .request_allocator(&bump)
        .local()
        .add_service(svc)
        .build();

    let framed = frame_point(&Point::new_in(&bump));
    let _ = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert!(same.get());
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

    impl<'a> Service<&'a Bump> for NotSendEcho {
        fn handles_path(&self, path: &str) -> bool {
            path == ECHO_PATH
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
                    *reply.x_mut() = request.into_body().x() + self.value;
                    Ok(Response::new(reply))
                },
            )
            .await
        }
    }

    let bump = Bump::new();
    let server = Server::builder()
        .local()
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
    assert_eq!(request.body().x(), 1);
    assert_eq!(
        mem::size_of_val(request.body().allocator()),
        mem::size_of::<Global>()
    );
}

#[test]
fn serve_mock_incoming_writes_trailers() {
    /// Test-only in-memory [`BufferedIncoming`] (no TCP); captures the response.
    struct MockIncoming<'a> {
        path: String,
        metadata: Metadata,
        body: Bytes,
        captured: &'a mut Option<CallOutcome>,
    }

    impl BufferedIncoming for MockIncoming<'_> {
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

        fn respond(self, outcome: CallOutcome) -> Result<(), Self::Error> {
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

    // ServerBuilder without calling `request_allocator(Global)` explicitly.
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

    // `ServerBuilder::local()` and `request_allocator(&bump)` compose in either order.
    let bump = Bump::new();
    let bump_server = Server::builder()
        .local()
        .request_allocator(&bump)
        .add_service(PointEchoBumpToGlobal)
        .build();
    let out = bump_server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let reply = Point::<Global>::decode(decode_frame(&out.body).unwrap()).unwrap();
    assert_eq!((reply.x(), reply.y()), (6, 8));
}

const SCALE_PATH: &str = "/sample.PointMath/Scale";
const NEGATE_PATH: &str = "/sample.PointMath/Negate";

struct PointScaleService {
    factor: i32,
}

impl<AReq> Service<AReq> for PointScaleService
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        path == SCALE_PATH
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
        if path != SCALE_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        let factor = self.factor;
        invoke_unary::<_, Point<_>, Point<_>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            move |request| async move {
                let alloc = request.alloc();
                let inner = request.into_body();
                let mut reply = Point::new_in(alloc);
                *reply.x_mut() = inner.x() * factor;
                *reply.y_mut() = inner.y() * factor;
                Ok(Response::new(reply))
            },
        )
        .await
    }
}

struct PointNegateService;

impl<AReq> Service<AReq> for PointNegateService
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        path == NEGATE_PATH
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
        if path != NEGATE_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_unary::<_, Point<_>, Point<_>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request| async move {
                let alloc = request.alloc();
                let inner = request.into_body();
                let mut reply = Point::new_in(alloc);
                *reply.x_mut() = -inner.x();
                *reply.y_mut() = -inner.y();
                Ok(Response::new(reply))
            },
        )
        .await
    }
}

#[test]
fn multi_service_dispatch_global_fixed_type_and_dynamic_loop() {
    let mut req = Point::new();
    *req.x_mut() = 2;
    *req.y_mut() = 5;
    let framed = frame_point(&req);

    // Adding services dynamically in a loop keeps the exact `Server<Global>` type
    // without requiring `Clone` or `Debug` on individual service types.
    let mut router = Server::builder()
        .max_decoding_message_size(2048)
        .into_router()
        .add_service(PointEchoService);
    for factor in [3, 99] {
        // Second `PointScaleService` shares `SCALE_PATH`; first registration wins.
        router = router.add_service(PointScaleService { factor });
    }
    router = router.add_service(PointNegateService);
    let server: Server<Global> = router.build();

    assert_eq!(server.service_count(), 4);
    assert_eq!(server.max_decoding_message_size(), 2048);

    fn assert_debug_send_sync<T: Debug + Send + Sync + 'static>(_: &T) {}
    assert_debug_send_sync(&server);
    assert!(format!("{server:?}").contains("service_count: 4"));

    let echo_out = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(echo_out.grpc_status_code(), Code::Ok);
    let echo_reply = Point::<Global>::decode(decode_frame(&echo_out.body).unwrap()).unwrap();
    assert_eq!((echo_reply.x(), echo_reply.y()), (12, 15));

    let ping_out = server.handle(PING_PATH, Metadata::new(), &framed);
    assert_eq!(ping_out.grpc_status_code(), Code::Ok);
    let ping_reply = Point::<Global>::decode(decode_frame(&ping_out.body).unwrap()).unwrap();
    assert_eq!((ping_reply.x(), ping_reply.y()), (2, 0));

    let scale_out = server.handle(SCALE_PATH, Metadata::new(), &framed);
    assert_eq!(scale_out.grpc_status_code(), Code::Ok);
    let scale_reply = Point::<Global>::decode(decode_frame(&scale_out.body).unwrap()).unwrap();
    assert_eq!((scale_reply.x(), scale_reply.y()), (6, 15));

    let negate_out = server.handle(NEGATE_PATH, Metadata::new(), &framed);
    assert_eq!(negate_out.grpc_status_code(), Code::Ok);
    let negate_reply = Point::<Global>::decode(decode_frame(&negate_out.body).unwrap()).unwrap();
    assert_eq!((negate_reply.x(), negate_reply.y()), (-2, -5));

    let unknown = server.handle("/sample.Unknown/Call", Metadata::new(), &framed);
    assert_eq!(unknown.grpc_status_code(), Code::Unimplemented);
}

#[test]
fn multi_service_dispatch_bump_mixed_response_allocs() {
    let mut bump = Bump::new();
    let mut req = Point::new_in(&bump);
    *req.x_mut() = 3;
    *req.y_mut() = 7;
    let framed = frame_point(&req);
    drop(req);

    // Both services share `AReq = &Bump` while using different response
    // allocators (`Global` in `PointEchoBumpToGlobal`, `&Bump` in `PointScaleService`).
    let server = Server::builder()
        .request_allocator(&bump)
        .local()
        .add_service(PointEchoBumpToGlobal)
        .add_service(PointScaleService { factor: 10 })
        .build();
    assert_eq!(server.service_count(), 2);

    let echo_out = server.handle(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(echo_out.grpc_status_code(), Code::Ok);
    let echo_body = echo_out.body.clone();

    let scale_out = server.handle(SCALE_PATH, Metadata::new(), &framed);
    assert_eq!(scale_out.grpc_status_code(), Code::Ok);
    let scale_body = scale_out.body.clone();

    let unknown = server.handle(NEGATE_PATH, Metadata::new(), &framed);
    assert_eq!(unknown.grpc_status_code(), Code::Unimplemented);

    drop(server);
    bump.reset();

    let echo_reply = Point::<Global>::decode(decode_frame(&echo_body).unwrap()).unwrap();
    assert_eq!((echo_reply.x(), echo_reply.y()), (6, 14));
    let scale_reply = Point::<Global>::decode(decode_frame(&scale_body).unwrap()).unwrap();
    assert_eq!((scale_reply.x(), scale_reply.y()), (30, 70));
}

#[test]
fn multi_service_optional_service_and_empty_router() {
    let mut req = Point::new();
    *req.x_mut() = 4;
    *req.y_mut() = 9;
    let framed = frame_point(&req);

    let build_server = |enable_scale: bool, enable_negate: bool| -> Server<Global> {
        Server::builder()
            .add_optional_service(enable_scale.then_some(PointScaleService { factor: 2 }))
            .add_optional_service(enable_negate.then_some(PointNegateService))
            .build()
    };

    let both_on = build_server(true, true);
    assert_eq!(both_on.service_count(), 2);
    assert_eq!(
        both_on
            .handle(SCALE_PATH, Metadata::new(), &framed)
            .grpc_status_code(),
        Code::Ok
    );
    assert_eq!(
        both_on
            .handle(NEGATE_PATH, Metadata::new(), &framed)
            .grpc_status_code(),
        Code::Ok
    );

    let only_negate = build_server(false, true);
    assert_eq!(only_negate.service_count(), 1);
    assert_eq!(
        only_negate
            .handle(SCALE_PATH, Metadata::new(), &framed)
            .grpc_status_code(),
        Code::Unimplemented
    );
    let negate_out = only_negate.handle(NEGATE_PATH, Metadata::new(), &framed);
    assert_eq!(negate_out.grpc_status_code(), Code::Ok);
    let reply = Point::<Global>::decode(decode_frame(&negate_out.body).unwrap()).unwrap();
    assert_eq!((reply.x(), reply.y()), (-4, -9));

    // Zero registered services cleanly returns `Unimplemented` for every path.
    let both_off = build_server(false, false);
    assert_eq!(both_off.service_count(), 0);
    assert_eq!(
        both_off
            .handle(SCALE_PATH, Metadata::new(), &framed)
            .grpc_status_code(),
        Code::Unimplemented
    );
    assert_eq!(
        both_off
            .handle(NEGATE_PATH, Metadata::new(), &framed)
            .grpc_status_code(),
        Code::Unimplemented
    );

    let empty = Server::builder()
        .add_optional_service(None::<PointScaleService>)
        .build();
    assert_eq!(empty.service_count(), 0);
    assert_eq!(
        empty
            .handle(SCALE_PATH, Metadata::new(), &framed)
            .grpc_status_code(),
        Code::Unimplemented
    );
}
