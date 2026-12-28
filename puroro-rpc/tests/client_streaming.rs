//! Client-streaming: request `Streaming` in, one response message out.
//!
//! Buffered [`Server::handle`] feeds a complete multi-frame body into the same
//! open-stream entry live HTTP/2 uses. Global and `&Bump` request allocators.

use ::allocator_api2::alloc::{Allocator, Global};
use ::bumpalo::Bump;
use ::futures::StreamExt as _;
use ::puroro::Message;
use ::puroro_rpc::codegen::{Service, invoke_client_streaming, invoke_unimplemented};
use ::puroro_rpc::transport::{ByteChunkStream, ResponseWriter, decode_frame, encode_frame};
use ::puroro_rpc::{Code, Metadata, Request, Response, Server, Status, Streaming};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::vec::Vec;

const SUM_PATH: &str = "/sample.PointEcho/Sum";

struct PointSumService;

impl<AReq> Service<AReq> for PointSumService
where
    AReq: Allocator + Clone,
{
    fn handles_path(&self, path: &str) -> bool {
        path == SUM_PATH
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
        if path != SUM_PATH {
            return invoke_unimplemented(path, writer).await;
        }
        invoke_client_streaming::<_, Point<_>, Point<_>, _, _>(
            request_alloc,
            metadata,
            chunks,
            writer,
            |request| async move { sum_points(request).await },
        )
        .await
    }
}

async fn sum_points<AReq>(
    request: Request<Streaming<Point<AReq>>>,
) -> Result<Response<Point<Global>>, Status>
where
    AReq: Allocator + Clone,
{
    let mut inbound = ::std::pin::pin!(request.into_body());
    let mut x = 0;
    let mut y = 0;
    while let Some(item) = inbound.next().await {
        let msg = item?;
        if msg.x() < 0 {
            return Err(Status::new(Code::InvalidArgument, "negative x"));
        }
        x += msg.x();
        y += msg.y();
    }
    let mut reply = Point::new();
    *reply.x_mut() = x;
    *reply.y_mut() = y;
    Ok(Response::new(reply))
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

fn frames(points: &[Point<Global>]) -> Vec<u8> {
    let mut body = Vec::new();
    for point in points {
        body.extend_from_slice(&frame_point(point));
    }
    body
}

fn point(x: i32, y: i32) -> Point<Global> {
    let mut p = Point::new();
    *p.x_mut() = x;
    *p.y_mut() = y;
    p
}

#[test]
fn client_streaming_sums_frames() {
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
        .build();
    let body = frames(&[point(1, 2), point(3, 4)]);
    let out = server.handle(SUM_PATH, Metadata::new(), &body);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("one response frame");
    let reply = Point::<Global>::decode(payload).expect("decode");
    assert_eq!((reply.x(), reply.y()), (4, 6));
}

#[test]
fn client_streaming_empty_request_is_zero() {
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
        .build();
    let out = server.handle(SUM_PATH, Metadata::new(), &[]);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("one response frame");
    let reply = Point::<Global>::decode(payload).expect("decode");
    assert_eq!((reply.x(), reply.y()), (0, 0));
}

#[test]
fn client_streaming_handler_status() {
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
        .build();
    let body = frames(&[point(-1, 0)]);
    let out = server.handle(SUM_PATH, Metadata::new(), &body);
    assert_eq!(out.grpc_status_code(), Code::InvalidArgument);
    assert!(out.grpc_status().message().contains("negative x"));
    assert!(out.body.is_empty());
}

#[test]
fn client_streaming_truncated_frame_is_internal() {
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
        .build();
    // Length prefix claims 10 payload bytes that never arrive.
    let truncated = [0_u8, 0, 0, 0, 10];
    let out = server.handle(SUM_PATH, Metadata::new(), &truncated);
    assert_eq!(out.grpc_status_code(), Code::Internal);
    assert!(out.grpc_status().message().contains("truncated"));
}

#[test]
fn client_streaming_bump_request_global_response() {
    let mut bump = Bump::new();
    let server = Server::builder()
        .request_allocator(&bump)
        .add_service(PointSumService)
        .build();

    let mut a = Point::new_in(&bump);
    *a.x_mut() = 5;
    *a.y_mut() = 6;
    let mut b = Point::new_in(&bump);
    *b.x_mut() = 7;
    *b.y_mut() = 8;
    let mut body = Vec::new();
    body.extend_from_slice(&frame_point(&a));
    body.extend_from_slice(&frame_point(&b));

    let out = server.handle(SUM_PATH, Metadata::new(), &body);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("response frame").to_vec();
    drop(a);
    drop(b);
    drop(server);
    bump.reset();

    let reply = Point::<Global>::decode(payload.as_slice()).expect("decode");
    assert_eq!((reply.x(), reply.y()), (12, 14));
}

#[test]
fn client_streaming_request_and_stream_alloc_bump() {
    use ::core::ptr;
    use ::puroro_rpc::transport::byte_chunk_channel;

    struct PointSumSameAllocService;

    impl<AReq> Service<AReq> for PointSumSameAllocService
    where
        AReq: Allocator + Clone,
    {
        fn handles_path(&self, path: &str) -> bool {
            path == SUM_PATH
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
            if path != SUM_PATH {
                return invoke_unimplemented(path, writer).await;
            }
            invoke_client_streaming::<_, Point<_>, Point<_>, _, _>(
                request_alloc,
                metadata,
                chunks,
                writer,
                |request| async move {
                    let alloc_from_req = request.alloc();
                    let mut inbound = ::std::pin::pin!(request.into_body());
                    let alloc_from_stream = inbound.alloc();
                    let mut x = 0;
                    let mut y = 0;
                    while let Some(item) = inbound.next().await {
                        let msg = item?;
                        x += msg.x();
                        y += msg.y();
                    }
                    let mut reply = Point::new_in(alloc_from_req);
                    let _other = Point::new_in(alloc_from_stream);
                    *reply.x_mut() = x;
                    *reply.y_mut() = y;
                    Ok(Response::new(reply))
                },
            )
            .await
        }
    }

    let mut bump = Bump::new();
    let (tx, chunks) = byte_chunk_channel();
    tx.close();
    let direct_stream = Streaming::<Point<&Bump>>::new(chunks, &bump);
    assert!(ptr::eq(direct_stream.alloc(), &bump));
    let direct_req = Request::new(direct_stream);
    assert!(ptr::eq(direct_req.alloc(), &bump));
    drop(direct_req);

    let server = Server::builder()
        .request_allocator(&bump)
        .add_service(PointSumSameAllocService)
        .build();
    let body = frames(&[point(10, 20), point(30, 40)]);
    let out = server.handle(SUM_PATH, Metadata::new(), &body);
    assert_eq!(out.grpc_status_code(), Code::Ok);
    let payload = decode_frame(&out.body).expect("response frame").to_vec();
    drop(server);
    bump.reset();

    let reply = Point::<Global>::decode(payload.as_slice()).expect("decode");
    assert_eq!((reply.x(), reply.y()), (40, 60));
}

#[test]
fn streaming_message_reads_frames_and_ends_after_error() {
    use ::bytes::Bytes;
    use ::core::future::Future;
    use ::puroro_rpc::transport::byte_chunk_channel;
    use ::tokio::runtime::Builder;

    fn block_on<F: Future>(fut: F) -> F::Output {
        Builder::new_current_thread()
            .build()
            .expect("rt")
            .block_on(fut)
    }

    // Normal EOF with `&Bump` decoding and no `StreamExt` / pinning.
    let bump = Bump::new();
    let (tx, chunks) = byte_chunk_channel();
    tx.send_chunk(Bytes::from(frames(&[point(1, 2), point(3, 4)])))
        .expect("send");
    tx.close();

    let mut stream = Streaming::<Point<&Bump>>::new(chunks, &bump);
    let coords = block_on(async {
        let mut out = Vec::new();
        while let Some(msg) = stream.message().await? {
            out.push((msg.x(), msg.y()));
        }
        assert!(stream.message().await?.is_none());
        Ok::<_, Status>(out)
    })
    .expect("ok stream");
    assert_eq!(coords, [(1, 2), (3, 4)]);
    drop(stream);

    // Truncated trailing frame surfaces `Err(Internal)` once, then `Ok(None)`.
    let (tx, chunks) = byte_chunk_channel();
    let mut partial = frame_point(&point(7, 8));
    partial.extend_from_slice(&[0_u8, 0, 0, 0, 10]);
    tx.send_chunk(Bytes::from(partial)).expect("send");
    tx.close();

    let mut err_stream = Streaming::<Point<Global>>::new(chunks, Global);
    block_on(async {
        let first = err_stream
            .message()
            .await
            .expect("first ok")
            .expect("first some");
        assert_eq!((first.x(), first.y()), (7, 8));
        let err = err_stream.message().await.expect_err("truncated error");
        assert_eq!(err.code(), Code::Internal);
        assert!(err_stream.message().await.expect("post-error ok").is_none());
    });
}
