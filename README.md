# puroro

**This crate is AI slop.** A model wrote it, another model approved it, and the diff still called that a review.

**Do not use this crate in most cases.**

This is **not an official Google product**. Google already publishes a production-quality Protocol Buffers implementation for Rust: [`google-protobuf`](https://crates.io/crates/google-protobuf). Its documentation is the [Rust reference](https://protobuf.dev/reference/rust/), and the source lives in [protocolbuffers/protobuf](https://github.com/protocolbuffers/protobuf).

puroro is an independent experiment. It is pre-1.0 and the API changes. Use `google-protobuf` unless you are working on puroro itself.

## What this repository is

`puroro` is the user-facing runtime for that experiment: [`Message`](https://github.com/wada314/puroro/blob/master/src/message.rs) (encode, decode, merge, validate, unknown fields), [`Optional`](https://github.com/wada314/puroro/blob/master/src/optional.rs) for explicit-presence/oneof fields with a non-type-default `[default = "foo"]` proto default (`Option<T>` is used when the effective default equals `T::default()`), and the mutator traits generated code returns.

`.proto` files are compiled with the `protoc-gen-puroro` plugin (`protoc --puroro_out=…`). Install that crate's binary and leave it on `PATH`. Application code depends on the generated crate. Traits such as `Message` and `StringMut` are in that crate's `puroro` module. It should not import `puroro-rt`.

Generated `google.protobuf` descriptor messages and common well-known types live in the sibling [`puroro-types`](puroro-types/) crate (optional; `puroro` does not depend on it). Its rustdoc is on [GitHub Pages](https://wada314.github.io/puroro/puroro_types/index.html).

The interface specification is [DESIGN.md](https://github.com/wada314/puroro/blob/master/DESIGN.md). Generator internals are [IMPLEMENTATION.md](https://github.com/wada314/puroro/blob/master/IMPLEMENTATION.md).

## Status

- The `puroro` library has no `#![feature]` flags. Edition is 2024. The toolchain for this checkout is [`rust-toolchain.toml`](https://github.com/wada314/puroro/blob/master/rust-toolchain.toml).
- Every generated message is generic over one allocator `A: Allocator + Clone` from `allocator-api2`. `new()` uses `Global`.
- proto2, proto3, and editions share one accessor shape. Presence, packing, and enum open/closed follow the field's features.
- The default unknown-field policy preserves unrecognized fields and writes them back. `(puroro.unknown_fields) = REJECT` fails decode with `DecodeError::UnrecognizedField`. That option is outside the protobuf spec. A conforming parser preserves the bytes.
- There is no API compatibility with `prost`, `google-protobuf`, or `quick-protobuf`. Bytes on the wire still follow the protobuf encoding.

## Generate a crate

`protoc` must be on `PATH`. Install the plugin binary with stable Cargo (edition 2024, Rust 1.85 or newer):

```shell
cargo install protoc-gen-puroro
```

`cargo install` builds the `protoc-gen-puroro` executable and copies it onto `PATH`. `protoc` runs that program when it sees `--puroro_out`.

The example message is `Shelf`. It is an editions message with one string, `title`. Editions allow `[default = "foo"]`, so an unset `title` still has the value `"foo"`.

```protobuf
edition = "2023";

package demo;

message Shelf {
  string title = 1 [default = "foo"];
}
```

`bookstore` in the command below is the directory. `--puroro_opt=crate_name=bookstore` sets the crate name: the `name` value under `[package]` in `bookstore/Cargo.toml`. Leave `crate_name` out and that name is the string `generated`. A hyphen in the crate name becomes an underscore in Rust (`demo-proto` becomes `demo_proto`).

```shell
mkdir -p bookstore
protoc --puroro_out=bookstore --puroro_opt=crate_name=bookstore -I . shelf.proto
```

```text
shelf.proto
  edition = "2023"
  package demo
  message Shelf
    string title = 1 [default = "foo"]
            |
            |  protoc --puroro_out=bookstore
            |         --puroro_opt=crate_name=bookstore
            v
bookstore/                          directory from --puroro_out
├── Cargo.toml                      [package] name is the crate name
│     [dependencies]
│       puroro
│       puroro-rt
│       allocator-api2
│       bitvec
│       bytes
│       unmanaged
└── lib.rs
      puroro                        re-export of the puroro crate
      mod demo                      package demo
        Shelf                       message Shelf

from another crate:       bookstore::demo::Shelf
                          bookstore::puroro::Message
from code in bookstore:   demo::Shelf

shelf.proto is the input file. It is not a Rust module.
```

The `[dependencies]` in that `Cargo.toml` are the crates `lib.rs` calls. The plugin writes the version on each line. The root module `puroro` is that runtime crate, re-exported for application code. A schema that would place a module or type named `puroro` at that root is rejected. `package shop.puroro` is a different module (`shop::puroro`). Which other proto names are accepted is [DESIGN.md](DESIGN.md#allowed-and-disallowed-names).

`title` above is an editions string, so it is `&str`. Proto3 rejects `[default = …]`.

## proto2

A proto2 `string` is `&[u8]` unless you pass `--puroro_opt=proto2_utf8=verify`. Combine it with the crate name as `crate_name=bookstore,proto2_utf8=verify`.

## Use the generated crate from another crate

The application crate depends on the generated crate. The path is the `--puroro_out` directory. `Message` and `StringMut` come from that crate's `puroro` module.

```toml
[dependencies]
bookstore = { path = "../bookstore" }
```

`Shelf::new`, `title`, `get`, `unwrap_or_default`, `is_some`, and `is_none` are methods on `Shelf` / `Optional`. `encode_to_vec`, `decode`, and `set` are methods of traits in `bookstore::puroro`. Explicit-presence fields whose effective default equals `T::default()` return `Option<T>`. Because `title` declares `[default = "foo"]`, `title()` returns [`Optional<&str, …>`](https://github.com/wada314/puroro/blob/master/src/optional.rs). `Optional` is not compatible with `std::option::Option` and does not convert to `Option`, because dropping the default loses `"foo"`. `is_some()`, `is_none()`, and `unwrap_or_default()` work across `Option` ↔ `Optional` switches; `get()` is kept on `Optional` only so callers explicitly relying on a custom default fail to compile if `[default = …]` is removed. If the `.proto` file has a field `encode`, call the codec method as `Message::encode(&shelf)`. Another generated crate re-exports the same `puroro` when Cargo resolves one `puroro` version. Import `Message` from one of those crates.

```rust
use bookstore::demo::Shelf;
use bookstore::puroro::{Message, StringMut};

let mut shelf = Shelf::new();
assert!(shelf.title().is_none());
assert_eq!(shelf.title().get(), "foo");
assert_eq!(shelf.title().unwrap_or_default(), "foo");
shelf.title_mut().set("Shore");
assert!(shelf.title().is_some());
assert_eq!(shelf.title().get(), "Shore");

let bytes = shelf.encode_to_vec();
let decoded = Shelf::decode(&bytes[..]).unwrap();
assert_eq!(decoded.title().get(), "Shore");
```

`Shelf::new()` and `Shelf::decode` use the `Global` allocator. `StringMut` has to be in scope for `set`. Generated messages do not emit `has_title()`. The full accessor table is [DESIGN.md §4](https://github.com/wada314/puroro/blob/master/DESIGN.md#4-generated-code-specification).

## gRPC stubs (tonic)

When a `.proto` file has `service` / `rpc`, the plugin emits cfg-gated tonic
client and server modules next to the message types. Message bytes go through
[`puroro::tonic::PuroroCodec`](https://docs.rs/puroro/latest/puroro/tonic/struct.PuroroCodec.html)
(Cargo feature `tonic` on this crate). Overview also on
[`puroro::tonic`](https://docs.rs/puroro/latest/puroro/tonic/index.html) rustdoc.

Custom allocators are not supported on this path. tonic builds each codec with
`Default` and requires decoded messages to be `Send + 'static`, so stubs always
decode with the `Global` allocator (for example `HelloRequest`, not
`HelloRequest<&Bump>`). Use the experimental `puroro-rpc` companion for
allocator-aware gRPC ([Allocator-aware companion (experimental)](#allocator-aware-companion-experimental));
message APIs such as `new_in` / `merge_from` also accept a custom `A` outside gRPC.

### Generate

```protobuf
syntax = "proto3";
package helloworld;

message HelloRequest { string name = 1; }
message HelloReply { string message = 1; }

service Greeter {
  rpc SayHello(HelloRequest) returns (HelloReply);
}
```

```shell
mkdir -p greeter
protoc --puroro_out=greeter --puroro_opt=crate_name=greeter -I . greeter.proto
```

Stub emission is on by default when services exist, and requires
`protoc-gen-puroro` built with `--features tonic` (for example
`cargo install protoc-gen-puroro --features tonic`). Pass
`--puroro_opt=tonic=false` to suppress stubs (also required for `.proto` files
with `service` definitions when the plugin is built without `--features tonic`),
or `tonic_client=false` / `tonic_server=false` to emit only one side. Option
table:
[`protoc-gen-puroro` README](protoc-gen-puroro/README.md#options---puroro_opt).

### Depend on the generated crate

Enable the generated crate's optional `tonic` feature (it also turns on
`puroro/tonic`). The generated `Cargo.toml` pins `tonic` with
`default-features = false` and `features = ["codegen", "transport"]` (or
`["codegen"]` when `tonic_client=false`) so it does not pull in `axum` via
`tonic`'s default `router` feature. Application code that uses
`tonic::transport::Server::builder().add_service(...)` depends on `tonic` with
its default features (including `router`):

```toml
[dependencies]
greeter = { path = "../greeter", features = ["tonic"] }
tonic = "0.14"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "net"] }
```

Without `features = ["tonic"]`, message types still compile; the
`tonic` stub module and its package glob re-exports are `cfg`-gated out.

### Implement and call

Stubs live under `helloworld::tonic::{greeter_client, greeter_server}` and are
also glob-imported into the package module, so short names work when only the
`tonic` feature is on. For `package helloworld` and `service Greeter`:

```text
greeter::helloworld::HelloRequest
greeter::helloworld::{Greeter, GreeterServer, GreeterClient}
greeter::helloworld::tonic::greeter_server::{Greeter, GreeterServer}
greeter::helloworld::tonic::greeter_client::GreeterClient
```

```rust,ignore
use greeter::helloworld::{Greeter, GreeterServer, HelloReply, HelloRequest};
use greeter::puroro::StringMut;
use tonic::{Request, Response, Status};

struct MyGreeter;

#[tonic::async_trait]
impl Greeter for MyGreeter {
    async fn say_hello(
        &self,
        request: Request<HelloRequest>,
    ) -> Result<Response<HelloReply>, Status> {
        let name = request.into_inner().name().to_owned();
        let mut reply = HelloReply::new();
        reply.message_mut().push_str(&format!("Hello {name}"));
        Ok(Response::new(reply))
    }
}

// Server:
tonic::transport::Server::builder()
    .add_service(GreeterServer::new(MyGreeter))
    .serve("127.0.0.1:50051".parse()?)
    .await?;
```

```rust,ignore
use greeter::helloworld::{GreeterClient, HelloRequest};
use greeter::puroro::StringMut;
use tonic::Request;

let mut client = GreeterClient::connect("http://127.0.0.1:50051").await?;
let mut req = HelloRequest::new();
req.name_mut().push_str("world");
let reply = client.say_hello(Request::new(req)).await?.into_inner();
assert_eq!(reply.message(), "Hello world");
```

Stub modules live inside `pub mod tonic` / `pub mod rpc`, so avoid naming a
message companion or subpackage `tonic` / `rpc` at the package root (those
incompatible origins are rejected by codegen). Likewise, avoid defining two
services in the same package whose stub leaf module names normalize to the same
identifier (for example `Greeter` and `greeter` → `greeter_server` /
`greeter_client`); duplicate leaf stub modules are rejected at codegen time.

### Allocator-aware companion (experimental)

Opt in at generate time with `--puroro_opt=rpc=true`, or emit a single side
with `rpc_client=true` / `rpc_server=true` (requires `protoc-gen-puroro` built
with `--features puroro-rpc`, which can be combined with `--features tonic` so
runtime `--puroro_opt` picks which stubs to emit; pass `tonic=false` when built
without `--features tonic`). Stubs live under
`helloworld::rpc::{greeter_client, greeter_server}` and are also glob-imported
into the package module (same short names as tonic).

Generated `Cargo.toml` feature layout:

- `rpc = ["dep:puroro-rpc"]` — compiles server traits and `{Service}Server`
  without `puroro-rpc/h2` or `tokio` (omitted when client-only).
- `rpc-h2 = ["rpc", "puroro-rpc/h2"]` (or `["dep:puroro-rpc", "puroro-rpc/h2"]`
  when client-only) — compiles `{service}_client` over
  `::puroro_rpc::h2::Channel` (omitted when server-only).

Until `puroro-rpc` is published on crates.io, the generated `Cargo.toml` pulls
`puroro-rpc` from the puroro git repo (without forcing `features = ["h2"]`).
For git unification, add a `[patch.crates-io]` table in your workspace root
pointing `puroro` and `puroro-rt` at the same git repo (pinning a `rev` or
`tag` matching your `protoc-gen-puroro` version). For a local checkout, also
add `[patch."https://github.com/wada314/puroro"]` for `puroro-rpc` so it does
not pull a second copy of `puroro`. Unary, server-streaming, client-streaming,
and bidi are emitted.

`puroro-rpc` public module layout:

- **Crate root (`puroro_rpc::*`)** — application-facing types (`Request`,
  `Response`, `Status`, `Code`, `Metadata`, `InvalidMetadata`, `Streaming`,
  `Stream`, `Server`, `ServerBuilder`, `ServerRouter` incl. `Server::dispatch`
  for custom transports and `max_decoding_message_size` /
  `max_encoding_message_size`, `DEFAULT_MAX_DECODING_MESSAGE_SIZE`,
  `DEFAULT_MAX_ENCODING_MESSAGE_SIZE`, and per-RPC arena pools
  `RequestAllocProvider`, `RequestAllocFamily`, `BorrowedAlloc`,
  `LocalArenaPool`, `LocalArenaLease`, `ArenaPool`, `ArenaLease`,
  `DEFAULT_MAX_RETAINED_ARENAS`).
- **`puroro_rpc::h2`** (Cargo feature `h2`) — HTTP/2 server/client adapter
  (`serve`, `serve_with_shutdown`, `serve_listener`,
  `serve_listener_with_shutdown`, `serve_io`, `serve_io_with_shutdown`,
  `serve_connection`, `serve_connection_with_shutdown`, `Channel` incl.
  `Channel::from_io`, `BidiSender`, `TypedBidiSender`, `BidiRequest`,
  `BidiResponse`, `TryIntoUri`, `Uri`, `Error` (`#[non_exhaustive]`),
  `H2Error`).
- **`puroro_rpc::codegen`** — generated-code and router dispatch plumbing
  (`Service`, `DynService`, `DynScopedService`, `DispatchService`,
  `ResponseAlloc`, `SameAsRequest`, `FixedAlloc`, `invoke_*`, `RequestBody`).
- **`puroro_rpc::transport`** — custom-transport, buffered mock, and gRPC
  wire-framing helpers (`ResponseWriter`, `ResponseWriteFuture`,
  `ByteChunkSender`, `ByteChunkStream`, `byte_chunk_channel`,
  `BufferedIncoming`, `CallOutcome`, `encode_frame`, `try_encode_frame`,
  `decode_frame`, `decode_frames`, `FrameError` (`#[non_exhaustive]`)).

Assuming `service Greeter` defines unary `SayHello` and bidi `Chat`, implement
the generated trait generically over the per-RPC arena allocator, wrap it with
`GreeterServer::with_request_alloc` so requests and responses share each RPC's
arena, and pick `ArenaPool` (multi-threaded) or `LocalArenaPool` (`!Send` /
single-threaded). Streaming handlers in this example use `futures::stream::unfold`
from the `futures` crate, and `bumpalo` requires
`bumpalo = { version = "3", features = ["allocator-api2"] }`:

```rust,ignore
use std::sync::Arc;
use bumpalo::Bump;
use greeter::helloworld::{Greeter, GreeterServer, HelloReply, HelloRequest};
use greeter::puroro::StringMut;
use puroro_rpc::{ArenaPool, LocalArenaPool, Request, Response, Server, Status, Stream, Streaming, h2};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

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

// Multi-threaded server with `ArenaPool` (`serve_listener_with_shutdown` takes `Server` by value):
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

// Single-threaded `!Send` server with `LocalArenaPool` (`serve_io_with_shutdown` borrows `&server`):
let local_pool = std::rc::Rc::new(LocalArenaPool::new(Bump::new, |bump: &mut Bump| bump.reset()));
let local_server = Server::builder()
    .local()
    .request_allocator_provider(local_pool)
    .add_service(GreeterServer::with_request_alloc(ArenaGreeter))
    .build();
let (local_shutdown_tx, local_shutdown_rx) = oneshot::channel::<()>();
h2::serve_io_with_shutdown(&local_server, stream, async move {
    let _ = local_shutdown_rx.await;
})
.await?;
```

With the generated crate's `rpc-h2` feature enabled, call unary RPCs with an
independent `&Bump` response allocator and use generated `open_<method>`
(`TypedBidiSender` with no `Req` type parameter or arena lifetime) to reset the
request arena between bidi sends without turbofish:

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

let mut req = HelloRequest::new_in(&req_bump);
req.name_mut().push_str("world");
let reply = client.say_hello(req, &resp_bump).await?.into_body();
assert_eq!(reply.message(), "Hello world");
drop(reply);
req_bump.reset();
resp_bump.reset();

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

Crate guide: [`puroro-rpc/README.md`](puroro-rpc/README.md). Design notes:
[`.cursor/plans/puroro-rpc.md`](.cursor/plans/puroro-rpc.md).

## Build the plugin from a checkout

This is for people changing puroro. The install command above is enough for other users.

```shell
cargo build -p protoc-gen-puroro # add --features tonic and/or --features puroro-rpc for gRPC stub codegen
mkdir -p bookstore
protoc --plugin=protoc-gen-puroro=$PWD/target/debug/protoc-gen-puroro --puroro_out=bookstore --puroro_opt=crate_name=bookstore -I . shelf.proto
```

## Future work

Open items (not permanent refusals). The full list is [DESIGN.md §8](https://github.com/wada314/puroro/blob/master/DESIGN.md#8-future-work).

- gRPC with custom allocators. The tonic stubs do not support them (tonic restriction); see [gRPC stubs (tonic)](#grpc-stubs-tonic). Use the experimental [`puroro-rpc` companion](#allocator-aware-companion-experimental) (currently unpublished).
- Richer packing for `Any` on well-known types. `Timestamp` ↔ `SystemTime` and `Duration` ↔ `std::time::Duration` helpers already live in [`puroro-types`](puroro-types/).
- Full runtime reflection / `DynamicMessage` and parsed descriptor object graphs. Light identity (`Message::FULL_NAME`) is always on; encoded `FileDescriptorSet` bytes are an opt-in `descriptors` feature on generated crates (see `DESIGN.md` §3.1). A reflect layer would sit above `puroro-types`, not in this crate.
- Extensions (`extend` / proto2 extension fields). Deferred; see [DESIGN.md §6.5](https://github.com/wada314/puroro/blob/master/DESIGN.md#65-extensions-not-yet-implemented).

## Not goals

- A builder type separate from the message. Mutation is `let mut` plus `_mut` / `clear_*`.
- Treating `(puroro.unknown_fields) = REJECT` as spec-compliant behavior. The default preserve store is the spec behavior. `DISCARD` accepts the message and drops the bytes.

## License

[Apache License 2.0](https://github.com/wada314/puroro/blob/master/LICENSE).
