//! Phase-5 server-streaming: async `Response<Stream>` (Global + bump request).

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::futures::stream;
use ::puroro::Message;
use ::puroro_rpc::codegen::{Service, invoke_server_streaming, invoke_unimplemented};
use ::puroro_rpc::transport::{
    ByteChunkStream, ResponseWriter, decode_frame, decode_frames, encode_frame,
};
use ::puroro_rpc::{Code, Metadata, Response, Server, Status};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::vec::Vec;

const STREAM_PATH: &str = "/sample.PointEcho/Stream";

struct PointStreamService;

impl<AReq> Service<AReq> for PointStreamService
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        path == STREAM_PATH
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
        if path != STREAM_PATH {
            return invoke_unimplemented(path, writer).await;
        }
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
}

struct PointStreamBumpToGlobal;

impl<'a> Service<&'a Bump> for PointStreamBumpToGlobal {
    fn handles_path(&self, path: &str) -> bool {
        path == STREAM_PATH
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
        if path != STREAM_PATH {
            return invoke_unimplemented(path, writer).await;
        }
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
    let out = server.handle(STREAM_PATH, Metadata::new(), &frame_point(&req));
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
    let out = server.handle(STREAM_PATH, Metadata::new(), &framed);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let body = out.body.clone();
    drop(req);
    drop(server);
    bump.reset();

    let replies = decode_point_stream(&body);
    assert_eq!(replies.len(), 3);
    assert_eq!((replies[0].x(), replies[0].y()), (10, 12));
    assert_eq!((replies[1].x(), replies[1].y()), (11, 13));
    assert_eq!((replies[2].x(), replies[2].y()), (12, 14));
}
