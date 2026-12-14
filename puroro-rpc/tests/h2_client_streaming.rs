//! Client-streaming HTTP/2 loopback: stream of requests, one response.

use ::allocator_api2::alloc::Global;
use ::futures::StreamExt as _;
use ::futures::stream;
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::{
    ByteChunkStream, Code, GrpcWrite, Metadata, Request, Response, RoutedService, Server, Status,
    Streaming, invoke_client_streaming, invoke_unimplemented,
};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::net::SocketAddr;
use ::tokio::net::TcpListener;

const SUM_PATH: &str = "/sample.PointEcho/Sum";

struct PointSumService;

impl RoutedService<Global> for PointSumService {
    fn handles_path(&self, path: &str) -> bool {
        path == SUM_PATH
    }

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

async fn sum_points(
    request: Request<Streaming<Point<Global>>>,
) -> Result<Response<Point<Global>>, Status> {
    let mut inbound = request.into_body();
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

fn point(x: i32, y: i32) -> Point<Global> {
    let mut p = Point::new();
    *p.x_mut() = x;
    *p.y_mut() = y;
    p
}

async fn bind_loopback() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    (listener, addr)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_client_streaming_sums_requests() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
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
        let requests = stream::iter(vec![Ok(point(1, 2)), Ok(point(3, 4))]);
        let reply = client
            .call_client_streaming::<_, Point<_>, Point<_>>(
                SUM_PATH,
                Request::new(requests),
                Global,
            )
            .await
            .expect("sum")
            .into_body();
        assert_eq!((reply.x(), reply.y()), (4, 6));
        drop(client);
    };

    tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_client_streaming_handler_status() {
    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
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
        let requests = stream::iter(vec![Ok(point(-2, 1))]);
        let err = client
            .call_client_streaming::<_, Point<_>, Point<_>>(
                SUM_PATH,
                Request::new(requests),
                Global,
            )
            .await
            .expect_err("negative");
        assert_eq!(err.code(), Code::InvalidArgument);
        drop(client);
    };

    tokio::join!(server_task, client_task);
}
