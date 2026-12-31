//! Unary handler awaits a test-owned gate without stalling a sibling RPC.
//!
//! [`block_until_released`] returns only when the test sends on `release`.
//! That send is after the sibling unary has completed, so the wait cannot
//! finish early.

use ::allocator_api2::alloc::Global;
use ::bytes::Bytes;
use ::puroro::Message;
use ::puroro_rpc::codegen::{Service, invoke_unary, invoke_unimplemented};
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::transport::{ByteChunkStream, ResponseWriter, decode_frame, encode_frame};
use ::puroro_rpc::{Code, Metadata, Request, Response, Server, Status};
use ::puroro_sample_generated::Point;
use ::std::boxed::Box;
use ::std::net::SocketAddr;
use ::std::pin::pin;
use ::std::sync::Mutex;
use ::std::time::Duration;
use ::std::vec::Vec;
use ::tokio::net::TcpListener;
use ::tokio::sync::oneshot;
use ::tokio::time::timeout;

const SLOW_PATH: &str = "/sample.SlowUnary/Slow";
const PING_PATH: &str = "/sample.SlowUnary/Ping";

/// Stays pending until `release` receives a value.
///
/// The test sends that value only after the sibling unary has returned, so
/// this function cannot complete before that point in the test.
async fn block_until_released(release: oneshot::Receiver<()>) {
    release.await.expect("release");
}

struct SlowUnary {
    started: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
}

impl Service<Global> for SlowUnary {
    fn handles_path(&self, path: &str) -> bool {
        matches!(path, SLOW_PATH | PING_PATH)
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
        match path {
            SLOW_PATH => {
                invoke_unary::<_, Point<_>, Point<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| async move {
                        let x = request.into_body().x();
                        if let Some(tx) = self.started.lock().expect("started").take() {
                            let _ = tx.send(());
                        }
                        let release = self.release.lock().expect("release").take();
                        block_until_released(release.expect("release receiver")).await;
                        let mut reply = Point::new();
                        *reply.x_mut() = x;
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
                        let x = request.into_body().x();
                        let mut reply = Point::new();
                        *reply.x_mut() = x + 1;
                        Ok(Response::new(reply))
                    },
                )
                .await
            }
            _ => invoke_unimplemented(path, writer).await,
        }
    }
}

fn frame_point(point: &Point<Global>) -> Bytes {
    let mut payload = Vec::new();
    Message::encode(point, &mut payload);
    let mut framed = Vec::new();
    encode_frame(&payload, &mut framed);
    Bytes::from(framed)
}

#[::tokio::test(flavor = "current_thread")]
async fn unary_await_yields_to_sibling_unary() {
    let (listener, addr) = {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        (listener, addr)
    };
    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(SlowUnary {
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(Some(release_rx)),
        })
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
        let mut slow_req = Point::new();
        *slow_req.x_mut() = 7;
        let slow_fut = client.call_unary::<Point<Global>, Point<Global>>(
            SLOW_PATH,
            Request::new(slow_req),
            Global,
        );
        let mut slow_fut = pin!(slow_fut);

        timeout(Duration::from_secs(2), async {
            ::tokio::select! {
                result = &mut slow_fut => panic!("slow unary finished before release: {result:?}"),
                started = started_rx => started.expect("handler dropped the start signal"),
            }
        })
        .await
        .expect("handler entered block_until_released");

        let mut ping_req = Point::new();
        *ping_req.x_mut() = 4;
        let ping = timeout(
            Duration::from_secs(2),
            client.unary_raw(PING_PATH, Metadata::new(), frame_point(&ping_req)),
        )
        .await
        .expect("sibling unary while block_until_released is pending")
        .expect("ping");
        assert_eq!(ping.grpc_status_code(), Code::Ok);
        let ping_reply = Point::<Global>::decode(decode_frame(&ping.body).expect("ping frame"))
            .expect("ping decode");
        assert_eq!(ping_reply.x(), 5);

        release_tx.send(()).expect("release block_until_released");
        let reply = slow_fut.await.expect("slow unary");
        assert_eq!(reply.into_body().x(), 7);
    };

    ::tokio::join!(server_task, client_task);
}
