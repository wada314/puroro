//! Phase-5 server-streaming (buffered): Global/Global and bump request paths.

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::puroro::Message;
use ::puroro_rpc::{
    Code, Metadata, RoutedService, Server, Status, StreamingResponse, UnaryOutcome, decode_frame,
    decode_frames, encode_frame, invoke_server_streaming,
};
use ::puroro_sample_generated::Point;
use ::std::vec::Vec;

const STREAM_PATH: &str = "/sample.PointEcho/Stream";

struct PointStreamService;

impl<AReq> RoutedService<AReq> for PointStreamService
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
        if path != STREAM_PATH {
            return UnaryOutcome::from_status(Status::new(
                Code::Unimplemented,
                format!("unknown method {path}"),
            ));
        }
        invoke_server_streaming::<_, Point<_>, Point<_>, _>(
            request_alloc,
            metadata,
            framed_request,
            |request| {
                let alloc = request.alloc();
                let inner = request.into_inner();
                let messages = (0..3)
                    .map(|i| {
                        let mut reply = Point::new_in(alloc.clone());
                        *reply.x_mut() = inner.x() + i;
                        *reply.y_mut() = inner.y() + i;
                        reply
                    })
                    .collect();
                Ok(StreamingResponse::new(messages))
            },
        )
    }
}

struct PointStreamBumpToGlobal;

impl<'a> RoutedService<&'a Bump> for PointStreamBumpToGlobal {
    fn call_unary(
        &self,
        path: &str,
        request_alloc: &'a Bump,
        metadata: Metadata,
        framed_request: &[u8],
    ) -> UnaryOutcome {
        if path != STREAM_PATH {
            return UnaryOutcome::from_status(Status::new(
                Code::Unimplemented,
                format!("unknown method {path}"),
            ));
        }
        invoke_server_streaming::<_, Point<_>, Point<_>, _>(
            request_alloc,
            metadata,
            framed_request,
            |request| {
                let inner = request.into_inner();
                let messages = (0..3)
                    .map(|i| {
                        let mut reply = Point::new();
                        *reply.x_mut() = inner.x() * 2 + i;
                        *reply.y_mut() = inner.y() * 2 + i;
                        reply
                    })
                    .collect();
                Ok(StreamingResponse::new(messages))
            },
        )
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

fn decode_point_stream(body: &[u8]) -> Vec<Point<Global>> {
    decode_frames(body)
        .expect("frames")
        .into_iter()
        .map(|payload| Point::<Global>::decode(payload).expect("decode"))
        .collect()
}

#[test]
fn multi_frame_round_trip() {
    let mut a = Point::new();
    *a.x_mut() = 1;
    *a.y_mut() = 2;
    let mut b = Point::new();
    *b.x_mut() = 3;
    *b.y_mut() = 4;
    let mut body = Vec::new();
    body.extend_from_slice(&frame_point(&a));
    body.extend_from_slice(&frame_point(&b));
    let frames = decode_frames(&body).expect("frames");
    assert_eq!(frames.len(), 2);
    assert!(decode_frame(&body).is_err(), "multi-frame is not unary");
}

#[test]
fn server_streaming_global_global() {
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointStreamService)
        .build();

    let mut req = Point::new();
    *req.x_mut() = 10;
    *req.y_mut() = 20;
    let out = server.handle_unary(STREAM_PATH, Metadata::new(), &frame_point(&req));
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let replies = decode_point_stream(&out.body);
    assert_eq!(replies.len(), 3);
    assert_eq!((replies[0].x(), replies[0].y()), (10, 20));
    assert_eq!((replies[1].x(), replies[1].y()), (11, 21));
    assert_eq!((replies[2].x(), replies[2].y()), (12, 22));
}

#[test]
fn server_streaming_bump_request_global_response() {
    let mut bump = Bump::new();
    let server = Server::builder()
        .request_allocator(&bump)
        .add_service(PointStreamBumpToGlobal)
        .build();

    let mut req = Point::new_in(&bump);
    *req.x_mut() = 5;
    *req.y_mut() = 6;
    let framed = frame_point(&req);
    let out = server.handle_unary(STREAM_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let body = out.body.clone();
    drop(req);
    bump.reset();

    let replies = decode_point_stream(&body);
    assert_eq!(replies.len(), 3);
    assert_eq!((replies[0].x(), replies[0].y()), (10, 12));
    assert_eq!((replies[1].x(), replies[1].y()), (11, 13));
    assert_eq!((replies[2].x(), replies[2].y()), (12, 14));
}
