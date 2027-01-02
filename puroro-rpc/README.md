# puroro-rpc

**This crate is experimental and currently unpublished (`publish = false`).** It is **not an official Google product**. Most users should use Google's [`google-protobuf`](https://crates.io/crates/google-protobuf) for protobuf messages and [`tonic`](https://crates.io/crates/tonic) for gRPC if you only need the `Global` allocator.

`puroro-rpc` is the allocator-aware gRPC companion for [`puroro`](https://github.com/wada314/puroro/blob/master/README.md). Generated `tonic` stubs construct codecs with `Default` and require `Send + 'static` messages, so they always decode with `Global`. `puroro-rpc` keeps request and response allocators as independent `Allocator + Clone` parameters (`AReq` / `AResp`) — including `!Send` arenas such as `&bumpalo::Bump` — and leaves handler futures and response streams not bounded by `Send`.

See the root [`README.md`](https://github.com/wada314/puroro/blob/master/README.md) for installing `protoc-gen-puroro`, generating crates with `--puroro_opt=rpc=true`, and workspace git unification.

## Allocator design and arena pools

- **Independent `AReq` / `AResp`.** Service traits (`Greeter<AReq, AResp = AReq>`) and client calls accept any `Allocator + Clone` independently on the request and response sides.
- **Per-RPC arena checkout.** For long-lived HTTP/2 connections, configure `RequestAllocProvider` on `ServerBuilder` so each inbound RPC checks out an exclusive arena lease and resets/returns it when the RPC finishes, errors, or is dropped:
  - `LocalArenaPool` is `RefCell`-backed for single-threaded or `!Send` servers using `h2::serve_io*`, `h2::serve_connection*`, or custom single-threaded transports.
  - `ArenaPool` is `Mutex`-backed and implements `Send + Sync` when the arena and callbacks are `Send` / `Sync`, for multi-threaded `h2::serve*` and `h2::serve_listener*`.
  - Both pools implement `RequestAllocProvider`, lending `&'a T` per RPC via `BorrowedAlloc<T>`, and retain up to `DEFAULT_MAX_RETAINED_ARENAS` (64) idle arenas by default. Use `with_max_retained` to change that cap.
  - `reset` runs inside the lease's `Drop` implementation and must not panic, because panicking during unwind aborts the process. Allocators such as `bumpalo::Bump::reset()` keep their largest chunk, so replace oversized arenas inside `reset` if you need to cap retained memory.
- **Response allocator selection.** Generated `{Service}Server<T, Mode>` resolves `AResp` through `puroro_rpc::codegen::ResponseAlloc<AReq>`:
  - `{Service}Server::new(inner)` uses `FixedAlloc<Global>`.
  - `{Service}Server::with_request_alloc(inner)` uses `SameAsRequest` (`AResp = AReq`), keeping both requests and responses inside the per-RPC arena.
  - `{Service}Server::with_response_alloc::<AResp>(inner)` uses an explicit `FixedAlloc<AResp>`.

## Cargo features

- **Default (`default = []`)** — core server (`Server`, `ServerBuilder`, `ServerRouter`, `Server::dispatch`), application types (`Request`, `Response`, `Status`, `Code`, `Metadata`, `Streaming`, `Stream`), message-size constants (`DEFAULT_MAX_DECODING_MESSAGE_SIZE` = 4 MiB, `DEFAULT_MAX_ENCODING_MESSAGE_SIZE` = `usize::MAX`), per-RPC arena pools, `puroro_rpc::codegen`, and `puroro_rpc::transport`. Does not pull in `h2` or `tokio`.
- **`h2`** — HTTP/2 server/client adapter over `h2` + Tokio (`puroro_rpc::h2`), including `serve*`, `serve_listener*`, `serve_io*`, `serve_connection*`, `Channel` (`connect`, `from_io`), `BidiSender`, `TypedBidiSender`, `BidiRequest`, `BidiResponse`, `TryIntoUri`, `Uri`, `Error` (`#[non_exhaustive]`), and opaque `H2Error`.

Message payload limits can be configured via `.max_decoding_message_size(limit)` and `.max_encoding_message_size(limit)` on `ServerBuilder`, `ServerRouter`, `Channel`, and generated `{Service}Client` (`Server` exposes matching getter methods). `Server::dispatch` applies the server's configured defaults for custom transports unless a `ByteChunkStream` overrides its decoding limit.

## Module layout

- **Crate root (`puroro_rpc::*`)** — `Request`, `Response`, `Status`, `Code`, `Metadata`, `InvalidMetadata`, `Streaming`, `Stream`, `Server`, `ServerBuilder`, `ServerRouter` (incl. `Server::dispatch`), `DEFAULT_MAX_DECODING_MESSAGE_SIZE`, `DEFAULT_MAX_ENCODING_MESSAGE_SIZE`, `RequestAllocProvider`, `RequestAllocFamily`, `BorrowedAlloc`, `LocalArenaPool`, `LocalArenaLease`, `ArenaPool`, `ArenaLease`, `DEFAULT_MAX_RETAINED_ARENAS`.
- **`puroro_rpc::h2`** (feature `h2`) — `serve`, `serve_with_shutdown`, `serve_listener`, `serve_listener_with_shutdown`, `serve_io`, `serve_io_with_shutdown`, `serve_connection`, `serve_connection_with_shutdown`, `Channel` (`connect`, `from_io`, `max_decoding_message_size`, `max_encoding_message_size`, `unary_raw`, `call_*`, `open_bidi`), `BidiSender`, `TypedBidiSender`, `BidiRequest`, `BidiResponse`, `TryIntoUri`, `Uri`, `Error`, `H2Error`.
- **`puroro_rpc::codegen`** — `Service`, `DynService`, `DynScopedService`, `DispatchService`, `ResponseAlloc`, `SameAsRequest`, `FixedAlloc`, `RequestBody`, `invoke_unary`, `invoke_server_streaming`, `invoke_client_streaming`, `invoke_bidi`, `invoke_unimplemented`.
- **`puroro_rpc::transport`** — `ResponseWriter`, `ResponseWriteFuture`, `ByteChunkSender`, `ByteChunkStream`, `byte_chunk_channel`, `BufferedIncoming`, `CallOutcome`, `encode_frame`, `try_encode_frame`, `decode_frame`, `decode_frames`, `FrameError` (`#[non_exhaustive]`).

## Quick example

Generate a crate with `--puroro_opt=rpc=true` (see root [`README.md`](https://github.com/wada314/puroro/blob/master/README.md#allocator-aware-grpc-with-puroro-rpc-experimental)). Assuming `service Greeter` defines unary `rpc SayHello(HelloRequest) returns (HelloReply)` and bidi `rpc Chat(stream HelloRequest) returns (stream HelloReply)`:

### Service implementation

The bidi handler below uses `futures::stream::unfold` from the `futures` crate, and `bumpalo` requires `bumpalo = { version = "3", features = ["allocator-api2"] }` so `&Bump` implements `allocator_api2::alloc::Allocator`.

```rust,ignore
use bumpalo::Bump;
use greeter::helloworld::{Greeter, HelloReply, HelloRequest};
use greeter::puroro::StringMut;
use puroro_rpc::{Request, Response, Status, Stream, Streaming};

struct ArenaGreeter;

impl<'a> Greeter<&'a Bump> for ArenaGreeter {
    async fn say_hello(
        &self,
        request: Request<HelloRequest<&'a Bump>>,
    ) -> Result<Response<HelloReply<&'a Bump>>, Status> {
        let alloc = request.alloc();
        let mut reply = HelloReply::new_in(alloc);
        reply.message_mut().push_str("Hello ");
        reply.message_mut().push_str(request.body().name());
        Ok(Response::new(reply))
    }

    async fn chat(
        &self,
        request: Request<Streaming<HelloRequest<&'a Bump>>>,
    ) -> Result<Response<impl Stream<Item = Result<HelloReply<&'a Bump>, Status>>>, Status> {
        let alloc = request.alloc();
        let inbound = request.into_body();
        let out = futures::stream::unfold(inbound, move |mut inbound| async move {
            match inbound.message().await {
                Ok(Some(msg)) => {
                    let mut reply = HelloReply::new_in(alloc);
                    reply.message_mut().push_str("echo:");
                    reply.message_mut().push_str(msg.name());
                    Some((Ok(reply), inbound))
                }
                Ok(None) => None,
                Err(status) => Some((Err(status), inbound)),
            }
        });
        Ok(Response::new(out))
    }
}
```

### Multi-threaded server (`ArenaPool`)

`h2::serve_listener_with_shutdown` takes `Server` by value and drives accepted connections across a worker pool of current-thread Tokio runtimes:

```rust,ignore
use std::sync::Arc;
use bumpalo::Bump;
use greeter::helloworld::GreeterServer;
use puroro_rpc::{ArenaPool, Server, h2};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

let pool = Arc::new(ArenaPool::new(Bump::new, |bump: &mut Bump| bump.reset()));
let server = Server::builder()
    .max_decoding_message_size(1024 * 1024)
    .max_encoding_message_size(1024 * 1024)
    .request_allocator_provider(pool)
    .add_service(GreeterServer::with_request_alloc(ArenaGreeter))
    .build();

let listener = TcpListener::bind("127.0.0.1:50051").await?;
// Trigger graceful shutdown with `let _ = shutdown_tx.send(());`.
let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
h2::serve_listener_with_shutdown(server, listener, async move {
    let _ = shutdown_rx.await;
})
.await?;
```

### Single-threaded server (`LocalArenaPool`)

For `!Send` services or `LocalArenaPool`, borrow `&server` into `h2::serve_io_with_shutdown` (works with `TcpStream`, TLS streams, Unix sockets, or `tokio::io::duplex`; `serve_connection_with_shutdown` wraps `TcpStream`):

```rust,ignore
use std::rc::Rc;
use bumpalo::Bump;
use greeter::helloworld::GreeterServer;
use puroro_rpc::{LocalArenaPool, Server, h2};
use tokio::sync::oneshot;

let pool = Rc::new(LocalArenaPool::new(Bump::new, |bump: &mut Bump| bump.reset()));
let server = Server::builder()
    .local()
    .max_decoding_message_size(1024 * 1024)
    .max_encoding_message_size(1024 * 1024)
    .request_allocator_provider(pool)
    .add_service(GreeterServer::with_request_alloc(ArenaGreeter))
    .build();

// Trigger graceful shutdown with `let _ = shutdown_tx.send(());`.
let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
// Run on a current-thread runtime (or inside a `LocalSet` when spawning local tasks).
// Assuming `stream` is an accepted TcpStream or custom AsyncRead + AsyncWrite:
h2::serve_io_with_shutdown(&server, stream, async move {
    let _ = shutdown_rx.await;
})
.await?;
```

### Client (`&Bump` decoding and `open_chat` resets)

Enable the generated crate's `rpc-h2` feature. Unary, server-streaming, and client-streaming accept independent `AReq` / `AResp`. For `!Send` outbound bidi messages, generated `open_<method>` returns a `TypedBidiSender` that encodes each message during `send(&msg)` without borrowing the request arena across sends, so you can drop each message and reset `req_bump` immediately after sending:

```rust,ignore
use bumpalo::Bump;
use greeter::helloworld::{GreeterClient, HelloRequest};
use greeter::puroro::StringMut;
use puroro_rpc::Metadata;

let client = GreeterClient::connect("http://127.0.0.1:50051")
    .await?
    .max_decoding_message_size(1024 * 1024)
    .max_encoding_message_size(1024 * 1024);

let mut req_bump = Bump::new();
let mut resp_bump = Bump::new();

// Unary: decode response into `&resp_bump`.
let mut req = HelloRequest::new_in(&req_bump);
req.name_mut().push_str("world");
let reply = client.say_hello(req, &resp_bump).await?.into_body();
assert_eq!(reply.message(), "Hello world");
drop(reply);
req_bump.reset();
resp_bump.reset();

// Bidi: `open_chat` returns `(TypedBidiSender<_>, BidiResponse<HelloReply<&Bump>>)`.
let (mut tx, resp) = client.open_chat(Metadata::new(), &resp_bump).await?;
let mut msg = HelloRequest::new_in(&req_bump);
msg.name_mut().push_str("ping-1");
tx.send(&msg).await?;
drop(msg);
req_bump.reset();

let mut inbound = resp.response().await?.into_body();
if let Some(reply) = inbound.message().await? {
    assert_eq!(reply.message(), "echo:ping-1");
}

let mut msg = HelloRequest::new_in(&req_bump);
msg.name_mut().push_str("ping-2");
tx.send(&msg).await?;
drop(msg);
req_bump.reset();
if let Some(reply) = inbound.message().await? {
    assert_eq!(reply.message(), "echo:ping-2");
}

tx.close().await?;
drop(inbound);
resp_bump.reset();
```

For non-TCP transports on the client side, dial with `h2::Channel::from_io(stream).await?` and wrap it with `GreeterClient::new(channel)`. For custom server transports without `h2` or `tokio`, drive `server.dispatch(path, metadata, chunks, Box::new(writer)).await` using `puroro_rpc::transport::{ByteChunkStream, ResponseWriter}`.

## License

[Apache License 2.0](https://github.com/wada314/puroro/blob/master/LICENSE).
