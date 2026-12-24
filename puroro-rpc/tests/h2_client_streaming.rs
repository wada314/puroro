//! Client-streaming HTTP/2 loopback: stream of requests, one response.

use ::allocator_api2::alloc::Global;
use ::futures::StreamExt as _;
use ::futures::stream;
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::{
    ByteChunkStream, Code, Metadata, Request, Response, ResponseWriter, Server, Service, Status,
    Streaming, invoke_client_streaming, invoke_unimplemented,
};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::net::SocketAddr;
use ::tokio::net::TcpListener;

const SUM_PATH: &str = "/sample.PointEcho/Sum";

struct PointSumService;

impl Service<Global> for PointSumService {
    fn handles_path(&self, path: &str) -> bool {
        path == SUM_PATH
    }

    async fn call<'a>(
        &'a self,
        path: &'a str,
        request_alloc: Global,
        metadata: Metadata,
        chunks: ByteChunkStream,
        writer: Box<dyn ResponseWriter + 'a>,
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
        h2::serve_connection(&server, tcp)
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
        h2::serve_connection(&server, tcp)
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

fn point_in(bump: &::bumpalo::Bump, x: i32, y: i32) -> Point<&::bumpalo::Bump> {
    let mut p = Point::new_in(bump);
    *p.x_mut() = x;
    *p.y_mut() = y;
    p
}

#[tokio::test(flavor = "current_thread")]
async fn loopback_client_streaming_bump_requests_and_response() {
    use ::bumpalo::Bump;
    use ::core::cell::Cell;
    use ::std::rc::Rc;

    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let req_bump = Bump::new();
        let resp_bump = Bump::new();
        let yielded = Rc::new(Cell::new(0_usize));
        let yielded_in_stream = Rc::clone(&yielded);
        // Borrow `&req_bump` (non-`'static`) and capture `Rc<Cell<_>>` (`!Send`).
        let req_bump_ref = &req_bump;
        let requests = stream::iter([(1, 2), (3, 4), (5, 6)]).map(move |(x, y)| {
            yielded_in_stream.set(yielded_in_stream.get() + 1);
            Ok(point_in(req_bump_ref, x, y))
        });

        let reply: Point<&Bump> = client
            .call_client_streaming(SUM_PATH, Request::new(requests), &resp_bump)
            .await
            .expect("sum with bump")
            .into_body();
        assert_eq!((reply.x(), reply.y()), (9, 12));
        assert_eq!(yielded.get(), 3);
        drop(reply);
        drop(client);
    };

    tokio::join!(server_task, client_task);
}

#[tokio::test(flavor = "current_thread")]
async fn loopback_client_streaming_request_stream_error_is_deterministic() {
    use ::bumpalo::Bump;
    use ::std::sync::Mutex;
    use ::std::time::Duration;
    use ::tokio::sync::oneshot;
    use ::tokio::time::timeout;

    struct NotifySumService {
        first_seen: Mutex<Option<oneshot::Sender<()>>>,
    }

    impl Service<Global> for NotifySumService {
        fn handles_path(&self, path: &str) -> bool {
            path == SUM_PATH
        }

        async fn call<'a>(
            &'a self,
            path: &'a str,
            request_alloc: Global,
            metadata: Metadata,
            chunks: ByteChunkStream,
            writer: Box<dyn ResponseWriter + 'a>,
        ) -> Result<(), Status>
        where
            Global: 'a,
        {
            if path != SUM_PATH {
                return invoke_unimplemented(path, writer).await;
            }
            let first_seen = self
                .first_seen
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            invoke_client_streaming::<_, Point<_>, Point<_>, _, _>(
                request_alloc,
                metadata,
                chunks,
                writer,
                |request| async move {
                    let mut inbound = request.into_body();
                    if let Some(item) = inbound.next().await {
                        let _ = item?;
                        if let Some(tx) = first_seen {
                            let _ = tx.send(());
                        }
                    }
                    while let Some(item) = inbound.next().await {
                        let _ = item?;
                    }
                    Ok(Response::new(point(0, 0)))
                },
            )
            .await
        }
    }

    let (listener, addr) = bind_loopback().await;
    let (first_tx, first_rx) = oneshot::channel();
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(NotifySumService {
            first_seen: Mutex::new(Some(first_tx)),
        })
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        let _ = h2::serve_connection(&server, tcp).await;
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let req_bump = Bump::new();
        let resp_bump = Bump::new();
        // Send one frame, wait until the server has observed it on the wire,
        // then emit a request-stream `Err(Status)`.
        let requests =
            stream::once(async { Ok(point_in(&req_bump, 1, 2)) }).chain(stream::once(async move {
                let _ = timeout(Duration::from_secs(2), first_rx)
                    .await
                    .expect("server did not observe first frame");
                Err(Status::new(Code::Aborted, "client stream failed"))
            }));

        let err = timeout(
            Duration::from_secs(2),
            client.call_client_streaming::<_, Point<&Bump>, Point<&Bump>>(
                SUM_PATH,
                Request::new(requests),
                &resp_bump,
            ),
        )
        .await
        .expect("call_client_streaming timed out")
        .expect_err("expected request stream error");
        assert_eq!(err.code(), Code::Aborted);
        assert!(
            err.message().contains("client stream failed"),
            "unexpected message: {:?}",
            err.message()
        );
        drop(client);
    };

    tokio::select! {
        () = client_task => {}
        () = server_task => {}
    }
}

#[tokio::test(flavor = "current_thread")]
async fn loopback_client_streaming_early_server_error_with_open_bump_stream() {
    use ::bumpalo::Bump;
    use ::futures::channel::mpsc;
    use ::std::time::Duration;
    use ::tokio::time::timeout;

    let (listener, addr) = bind_loopback().await;
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(PointSumService)
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let req_bump = Bump::new();
        let resp_bump = Bump::new();
        let (_hold_tx, hold_rx) = mpsc::unbounded::<Result<Point<&Bump>, Status>>();
        let requests = stream::once(async { Ok(point_in(&req_bump, -2, 1)) }).chain(hold_rx);

        let err = timeout(
            Duration::from_secs(2),
            client.call_client_streaming::<_, Point<&Bump>, Point<&Bump>>(
                SUM_PATH,
                Request::new(requests),
                &resp_bump,
            ),
        )
        .await
        .expect("timed out waiting for early server error")
        .expect_err("negative x");
        assert_eq!(err.code(), Code::InvalidArgument);
        assert!(
            err.message().contains("negative x"),
            "unexpected message: {:?}",
            err.message()
        );
        drop(_hold_tx);
        drop(client);
    };

    tokio::join!(server_task, client_task);
}
