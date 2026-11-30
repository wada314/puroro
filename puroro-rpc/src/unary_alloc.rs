//! Phase-2 allocator matrix via [`Server`] + hand-written [`UnaryService`].

use crate::frame::{decode_frame, encode_frame};
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::server::{Server, UnaryService};
use crate::status::{Code, Status};
use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::core::marker::PhantomData;
use ::core::mem;
use ::core::ptr;
use ::puroro::Message;
use ::puroro_sample_generated::Point;
use ::std::cell::Cell;
use ::std::vec::Vec;

const ECHO_PATH: &str = "/sample.PointEcho/Echo";

/// Hand-written stand-in for generated `point_echo_rpc::PointEcho`.
struct PointEchoService;

impl<AReq> UnaryService<AReq> for PointEchoService
where
    AReq: Allocator + Clone,
{
    const PATH: &'static str = ECHO_PATH;
    type Request = Point<AReq>;
    type Response = Point<AReq>;

    fn call(&self, request: Request<Self::Request>) -> Result<Response<Self::Response>, Status> {
        let alloc = request.alloc();
        let inner = request.into_inner();
        let mut reply = Point::new_in(alloc);
        *reply.x_mut() = inner.x() + 10;
        *reply.y_mut() = inner.y() + 10;
        Ok(Response::new(reply))
    }
}

/// Same path, but response is always Global (AReq may be `&Bump`).
struct PointEchoBumpToGlobal;

impl<'a> UnaryService<&'a Bump> for PointEchoBumpToGlobal {
    const PATH: &'static str = ECHO_PATH;
    type Request = Point<&'a Bump>;
    type Response = Point<Global>;

    fn call(&self, request: Request<Self::Request>) -> Result<Response<Self::Response>, Status> {
        let _req_alloc = request.alloc();
        let inner = request.into_inner();
        let mut reply = Point::new();
        *reply.x_mut() = inner.x() * 2;
        *reply.y_mut() = inner.y() * 2;
        Ok(Response::new(reply))
    }
}

/// Global request, bump response.
struct PointEchoGlobalToBump<'b> {
    bump: &'b Bump,
}

impl<'b> UnaryService<Global> for PointEchoGlobalToBump<'b> {
    const PATH: &'static str = ECHO_PATH;
    type Request = Point<Global>;
    type Response = Point<&'b Bump>;

    fn call(&self, request: Request<Self::Request>) -> Result<Response<Self::Response>, Status> {
        let inner = request.into_inner();
        let mut reply = Point::new_in(self.bump);
        *reply.x_mut() = inner.x();
        Ok(Response::new(reply))
    }
}

struct RejectingEcho;

impl UnaryService<Global> for RejectingEcho {
    const PATH: &'static str = ECHO_PATH;
    type Request = Point<Global>;
    type Response = Point<Global>;

    fn call(&self, _request: Request<Self::Request>) -> Result<Response<Self::Response>, Status> {
        Err(Status::new(Code::InvalidArgument, "bad point"))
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

    let out = server.handle_unary(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("response frame");
    let reply = Point::<Global>::decode(payload).expect("decode reply");
    assert_eq!(reply.x(), 11);
    assert_eq!(reply.y(), 12);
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

    let out = server.handle_unary(ECHO_PATH, Metadata::new(), &framed);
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

    let out = server.handle_unary(ECHO_PATH, Metadata::new(), &framed);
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

    let out = server.handle_unary(ECHO_PATH, Metadata::new(), &framed);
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

    impl UnaryService<Global> for CaptureSize {
        const PATH: &'static str = ECHO_PATH;
        type Request = Point<Global>;
        type Response = Point<Global>;

        fn call(
            &self,
            request: Request<Self::Request>,
        ) -> Result<Response<Self::Response>, Status> {
            self.seen.set(Some(mem::size_of_val(&request.alloc())));
            Ok(Response::new(Point::new()))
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
    let _ = server.handle_unary(ECHO_PATH, Metadata::new(), &framed);
    assert_eq!(server.service().seen.get(), Some(mem::size_of::<Global>()));
}

#[test]
fn request_alloc_matches_bump_ref() {
    struct CapturePtr<'a> {
        bump: &'a Bump,
        same: Cell<bool>,
    }

    impl<'a> UnaryService<&'a Bump> for CapturePtr<'a> {
        const PATH: &'static str = ECHO_PATH;
        type Request = Point<&'a Bump>;
        type Response = Point<Global>;

        fn call(
            &self,
            request: Request<Self::Request>,
        ) -> Result<Response<Self::Response>, Status> {
            let a = request.alloc();
            self.same.set(ptr::eq(a, self.bump));
            Ok(Response::new(Point::new()))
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
    let _ = server.handle_unary(ECHO_PATH, Metadata::new(), &framed);
    assert!(server.service().same.get());
}

#[test]
fn unary_handler_status_becomes_trailers() {
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(RejectingEcho)
        .build();
    let out = server.handle_unary(ECHO_PATH, Metadata::new(), &frame_point(&Point::new()));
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
    let out = server.handle_unary("/nope", Metadata::new(), &frame_point(&Point::new()));
    assert_eq!(out.grpc_status_code(), Code::Unimplemented);
}

/// Documents that bump-backed unary work runs on the calling thread without a
/// `Send` bound on the handler (plan test 8 — current_thread style).
#[test]
fn bump_unary_on_calling_thread_without_send_bound() {
    struct NotSendEcho {
        _marker: PhantomData<*const ()>,
        value: i32,
    }

    impl<'a> UnaryService<&'a Bump> for NotSendEcho {
        const PATH: &'static str = ECHO_PATH;
        type Request = Point<&'a Bump>;
        type Response = Point<Global>;

        fn call(
            &self,
            request: Request<Self::Request>,
        ) -> Result<Response<Self::Response>, Status> {
            let mut reply = Point::new();
            *reply.x_mut() = request.into_inner().x() + self.value;
            Ok(Response::new(reply))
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
    let out = server.handle_unary(ECHO_PATH, Metadata::new(), &framed);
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
