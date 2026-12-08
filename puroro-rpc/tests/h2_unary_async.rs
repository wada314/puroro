//! Unary handler reads one byte from a file without stalling a sibling RPC.
//!
//! The request carries a FIFO path. `tokio::fs::read` parks until another
//! task writes a byte. A second unary on the same HTTP/2 connection must
//! finish during that read.

use ::allocator_api2::alloc::Global;
use ::bytes::Bytes;
use ::puroro::Message;
use ::puroro::StringMut as _;
use ::puroro_rpc::h2::{self, Channel};
use ::puroro_rpc::{
    ByteChunkStream, Code, GrpcWrite, Metadata, Request, Response, RoutedService, Server, Status,
    decode_frame, encode_frame, invoke_unary, invoke_unimplemented,
};
use ::puroro_sample_generated::{Address, Point};
use ::std::boxed::Box;
use ::std::env;
use ::std::fs::{self, OpenOptions};
use ::std::io::Write as _;
use ::std::net::SocketAddr;
use ::std::path::PathBuf;
use ::std::pin::pin;
use ::std::process::{self, Command};
use ::std::sync::Mutex;
use ::std::time::{Duration, SystemTime, UNIX_EPOCH};
use ::std::vec::Vec;
use ::tokio::fs::read as read_file;
use ::tokio::net::TcpListener;
use ::tokio::sync::oneshot;
use ::tokio::task;
use ::tokio::time::timeout;

const READ_PATH: &str = "/sample.FileByte/Read";
const PING_PATH: &str = "/sample.FileByte/Ping";

struct FileByteService {
    started: Mutex<Option<oneshot::Sender<()>>>,
}

impl FileByteService {
    async fn read_byte(
        &self,
        request: Request<Address<Global>>,
    ) -> Result<Response<Point<Global>>, Status> {
        let path = request.into_inner().street().get().to_owned();
        if let Some(tx) = self.started.lock().expect("started").take() {
            let _ = tx.send(());
        }
        let bytes = read_file(&path)
            .await
            .map_err(|e| Status::new(Code::NotFound, e.to_string()))?;
        let byte = bytes
            .first()
            .copied()
            .ok_or_else(|| Status::new(Code::Internal, "empty file"))?;
        let mut reply = Point::new();
        *reply.x_mut() = i32::from(byte);
        Ok(Response::new(reply))
    }
}

impl RoutedService<Global> for FileByteService {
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
        match path {
            READ_PATH => {
                invoke_unary::<_, Address<_>, Point<_>, _, _>(
                    request_alloc,
                    metadata,
                    chunks,
                    writer,
                    |request| self.read_byte(request),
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
                        let x = request.into_inner().x();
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

struct TempFifo(PathBuf);

impl TempFifo {
    fn create() -> Self {
        let path = env::temp_dir().join(format!(
            "puroro-rpc-unary-{}-{}.fifo",
            process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let status = Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("spawn mkfifo");
        assert!(status.success(), "mkfifo failed");
        Self(path)
    }
}

impl Drop for TempFifo {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn unary_file_read_yields_to_sibling_unary() {
    let fifo = TempFifo::create();
    let (listener, addr) = {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        (listener, addr)
    };
    let (started_tx, started_rx) = oneshot::channel();
    let server = Server::builder()
        .request_allocator(Global)
        .add_service(FileByteService {
            started: Mutex::new(Some(started_tx)),
        })
        .build();

    let server_task = async move {
        let (tcp, _) = listener.accept().await.expect("accept");
        h2::serve_h2_connection(&server, tcp)
            .await
            .expect("serve conn");
    };

    let path = fifo.0.clone();
    let client_task = async move {
        let client = Channel::connect(format!("http://{addr}"))
            .await
            .expect("connect");
        let mut req = Address::new();
        req.street_mut().push_str(&path.display().to_string());
        let read_fut = client.call_unary::<Address<Global>, Point<Global>>(
            READ_PATH,
            Request::new(req),
            Global,
        );
        let mut read_fut = pin!(read_fut);

        timeout(Duration::from_secs(2), async {
            tokio::select! {
                result = &mut read_fut => panic!("file read finished before a writer: {result:?}"),
                started = started_rx => started.expect("handler dropped the start signal"),
            }
        })
        .await
        .expect("handler entered the file read");

        // `started` is sent in the same poll that first awaits `tokio::fs::read`.
        task::yield_now().await;

        let mut ping_req = Point::new();
        *ping_req.x_mut() = 4;
        let ping = timeout(
            Duration::from_secs(2),
            client.unary(PING_PATH, Metadata::new(), frame_point(&ping_req)),
        )
        .await
        .expect("sibling unary while the file read is parked")
        .expect("ping");
        assert_eq!(ping.grpc_status_code(), Code::Ok);
        let ping_reply = Point::<Global>::decode(decode_frame(&ping.body).expect("ping frame"))
            .expect("ping decode");
        assert_eq!(ping_reply.x(), 5);

        let mut writer = OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open fifo for write");
        writer.write_all(&[0x5a]).expect("write byte");
        drop(writer);

        let reply = read_fut.await.expect("file read");
        assert_eq!(reply.into_body().x(), i32::from(0x5au8));
    };

    tokio::join!(server_task, client_task);
}
