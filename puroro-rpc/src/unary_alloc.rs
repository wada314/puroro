//! Phase-2 allocator matrix for sync unary (plan tests 1–6, 8).

use crate::frame::{decode_frame, encode_frame};
use crate::metadata::Metadata;
use crate::request::Request;
use crate::response::Response;
use crate::status::{Code, Status};
use crate::unary::call_unary;
use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::core::marker::PhantomData;
use ::core::mem;
use ::core::ptr;
use ::puroro::Message;
use ::puroro_sample_generated::Point;
use ::std::vec::Vec;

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
    let mut req = Point::new();
    *req.x_mut() = 1;
    *req.y_mut() = 2;
    let framed = frame_point(&req);

    let out = call_unary::<_, Point<Global>, Point<Global>, _>(
        Global,
        Metadata::new(),
        &framed,
        |request| {
            let alloc = request.alloc();
            let inner = request.into_inner();
            let mut reply = Point::new_in(alloc);
            *reply.x_mut() = inner.x() + 10;
            *reply.y_mut() = inner.y() + 10;
            Ok(Response::new(reply))
        },
    );

    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("response frame");
    let reply = Point::<Global>::decode(payload).expect("decode reply");
    assert_eq!(reply.x(), 11);
    assert_eq!(reply.y(), 12);
}

#[test]
fn unary_bump_request_global_response() {
    let mut bump = Bump::new();
    let mut req = Point::new_in(&bump);
    *req.x_mut() = 5;
    *req.y_mut() = 6;
    let framed = frame_point(&req);

    let out = call_unary::<_, Point<&Bump>, Point<Global>, _>(
        &bump,
        Metadata::new(),
        &framed,
        |request| {
            // Request alloc is &Bump; response uses Global.
            let _req_alloc = request.alloc();
            let inner = request.into_inner();
            let mut reply = Point::new();
            *reply.x_mut() = inner.x() * 2;
            *reply.y_mut() = inner.y() * 2;
            Ok(Response::new(reply))
        },
    );

    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("response frame");
    // Drop / reset bump before touching the Global response payload.
    drop(req);
    bump.reset();

    let reply = Point::<Global>::decode(payload).expect("decode reply");
    assert_eq!(reply.x(), 10);
    assert_eq!(reply.y(), 12);
}

#[test]
fn unary_bump_bump_encoded_survives_reset() {
    let mut bump = Bump::new();
    let mut req = Point::new_in(&bump);
    *req.x_mut() = 3;
    *req.y_mut() = 4;
    let framed = frame_point(&req);

    let out = call_unary::<_, Point<&Bump>, Point<&Bump>, _>(
        &bump,
        Metadata::new(),
        &framed,
        |request| {
            let alloc = request.alloc();
            let inner = request.into_inner();
            let mut reply = Point::new_in(alloc);
            *reply.x_mut() = inner.x() + 1;
            *reply.y_mut() = inner.y() + 1;
            Ok(Response::new(reply))
        },
    );

    assert_eq!(out.grpc_status_code(), Code::Ok);
    // Owned framed bytes must remain valid after arena reset.
    let body = out.body.clone();
    drop(req);
    bump.reset();

    let payload = decode_frame(&body).expect("response frame");
    let reply = Point::<Global>::decode(payload).expect("decode with Global");
    assert_eq!(reply.x(), 4);
    assert_eq!(reply.y(), 5);
}

#[test]
fn unary_global_request_bump_response() {
    let bump = Bump::new();
    let mut req = Point::new();
    *req.x_mut() = 9;
    let framed = frame_point(&req);

    let out = call_unary::<_, Point<Global>, Point<&Bump>, _>(
        Global,
        Metadata::new(),
        &framed,
        |request| {
            let inner = request.into_inner();
            let mut reply = Point::new_in(&bump);
            *reply.x_mut() = inner.x();
            Ok(Response::new(reply))
        },
    );

    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("frame");
    let reply = Point::<Global>::decode(payload).expect("decode");
    assert_eq!(reply.x(), 9);
}

#[test]
fn request_alloc_matches_framework_global() {
    let mut req = Point::new();
    *req.x_mut() = 1;
    let framed = frame_point(&req);
    let mut seen = None;
    let _ = call_unary::<_, Point<Global>, Point<Global>, _>(
        Global,
        Metadata::new(),
        &framed,
        |request| {
            seen = Some(mem::size_of_val(&request.alloc()));
            let _ = request.alloc();
            Ok(Response::new(Point::new()))
        },
    );
    assert_eq!(seen, Some(mem::size_of::<Global>()));
}

#[test]
fn request_alloc_matches_bump_ref() {
    let bump = Bump::new();
    let mut req = Point::new_in(&bump);
    *req.x_mut() = 1;
    let framed = frame_point(&req);
    let mut same_ptr = false;
    let _ = call_unary::<_, Point<&Bump>, Point<Global>, _>(
        &bump,
        Metadata::new(),
        &framed,
        |request| {
            let a = request.alloc();
            same_ptr = ptr::eq(a, &bump);
            Ok(Response::new(Point::new()))
        },
    );
    assert!(same_ptr);
}

#[test]
fn unary_handler_status_becomes_trailers() {
    let framed = frame_point(&Point::new());
    let out = call_unary::<_, Point<Global>, Point<Global>, _>(
        Global,
        Metadata::new(),
        &framed,
        |_request| Err(Status::new(Code::InvalidArgument, "bad point")),
    );
    assert_eq!(out.grpc_status_code(), Code::InvalidArgument);
    assert!(out.body.is_empty());
    assert_eq!(
        out.trailers
            .get("grpc-message")
            .and_then(|v| v.to_str().ok()),
        Some("bad point")
    );
}

/// Documents that bump-backed unary work runs on the calling thread without a
/// `Send` bound on the handler (plan test 8 — current_thread style).
#[test]
fn bump_unary_on_calling_thread_without_send_bound() {
    let bump = Bump::new();
    let mut req = Point::new_in(&bump);
    *req.x_mut() = 42;
    let framed = frame_point(&req);

    // `NotSend` must not cross threads; call_unary accepts it because the
    // handler is invoked synchronously on this stack.
    struct NotSend {
        _marker: PhantomData<*const ()>,
        value: i32,
    }

    let local = NotSend {
        _marker: PhantomData,
        value: 0,
    };

    let out = call_unary::<_, Point<&Bump>, Point<Global>, _>(
        &bump,
        Metadata::new(),
        &framed,
        move |request| {
            let _keep = &local;
            let mut reply = Point::new();
            *reply.x_mut() = request.into_inner().x() + local.value;
            Ok(Response::new(reply))
        },
    );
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
}
