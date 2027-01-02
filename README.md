# puroro

**This crate is AI slop.**

**Do not use this crate in most cases.**

This is **not an official Google product**. Google already publishes a production-quality Protocol Buffers implementation for Rust: [`google-protobuf`](https://crates.io/crates/google-protobuf). Its documentation is the [Rust reference](https://protobuf.dev/reference/rust/), and the source lives in [protocolbuffers/protobuf](https://github.com/protocolbuffers/protobuf).

## What this repository is

This repository develops **puroro**, an experimental Protocol Buffers runtime and `protoc` code generator for Rust supporting proto2, proto3, and editions with custom allocators via the `allocator-api2` crate. It contains the following crates:

| Crate | Role |
|---|---|
| `puroro`, repository root | User-facing runtime API shared by generated code and application crates. Generated crates re-export it as `<crate>::puroro`, and the `tonic` feature is optional. |
| [`protoc-gen-puroro`](protoc-gen-puroro/) | The `protoc` plugin, invoked via `protoc --puroro_out=…`, that compiles `.proto` files into a standalone Rust crate with optional `tonic` and `puroro-rpc` gRPC stub codegen. |
| [`puroro-rt`](puroro-rt/) | Internal runtime support crate used by generated code; application code should not depend on or import it directly. |
| [`puroro-types`](puroro-types/) | Optional generated `google.protobuf` descriptor messages and well-known types. See the [rustdoc on GitHub Pages](https://wada314.github.io/puroro/puroro_types/index.html). |
| [`puroro-rpc`](puroro-rpc/) | Experimental, unpublished allocator-aware gRPC companion crate. |

## Status

- **Experimental / pre-1.0.** Public APIs may change across minor releases.
- **Rust & toolchain.** `puroro`, `puroro-rt`, `protoc-gen-puroro`, and generated crates target Rust Edition 2024 with no `#![feature]` flags and compile on stable Rust 1.88 or newer. Only developing inside this repository requires nightly Rust.
- **Implemented.** Proto2, proto3, and editions 2023 and 2024 wire encoding and decoding: scalars, strings and bytes, open and closed enums, packed and unpacked repeated fields, maps, nested messages, proto2 groups and editions `features.message_encoding = DELIMITED` messages, oneofs, unknown-field preservation, deferred parsing for singular length-delimited message fields, message type names, optional embedded `FileDescriptorSet` bytes, and gRPC stub generation for `tonic` and `puroro-rpc`.
- **Not yet implemented.** Proto2 extensions, runtime reflection and dynamic messages, deferred parsing inside `oneof`, `repeated`, `map`, proto2 `group`, or editions `features.message_encoding = DELIMITED` fields, and crates.io releases for `puroro-rpc` and `puroro-types`. See [Future work](#future-work).

## Design highlights

- Every generated message is generic over one allocator `A: Allocator + Clone` from `allocator-api2`, defaulting to `Global`. When using `Global`, convenience shortcuts such as `new()` are provided.
- proto2, proto3, and editions share one accessor shape; presence, packing, and enum open/closed behavior follow the field's features.
- By default, messages preserve unrecognized fields and write them back on encode. Using the custom `.proto` message option `(puroro.unknown_fields)`, a message can instead opt into `UNKNOWN_FIELDS_DISCARD` to accept the message and drop unrecognized bytes, or `UNKNOWN_FIELDS_REJECT` to fail decode with `DecodeError::UnrecognizedField`. Both opt-in policies are outside the Protocol Buffers specification, which requires preserving unknown fields.
- There is no API compatibility with `prost`, `google-protobuf`, or `quick-protobuf`. Bytes on the wire still follow the standard Protocol Buffers encoding.

## Generate a crate

`protoc` must be installed and available on `PATH` or invoked by path. Install the code generator plugin with stable Cargo on Rust 1.88 or newer:

```shell
cargo install protoc-gen-puroro
```

`cargo install` builds `protoc-gen-puroro` and installs it into Cargo's binary directory, typically `~/.cargo/bin`. When that directory is on `PATH`, `protoc` runs it automatically when it sees `--puroro_out`; otherwise, pass `--plugin=protoc-gen-puroro=/path/to/protoc-gen-puroro`.

The example message is `Shelf`. It is an editions message with one string, `title`.

```protobuf
edition = "2023";

package demo;

message Shelf {
  string title = 1 [default = "foo"];
}
```

In the command below, `--puroro_out=bookstore` specifies the output directory where the generated `Cargo.toml` and `lib.rs` are written; create that directory first. `--puroro_opt=crate_name=bookstore` sets the generated crate's `[package] name` in `bookstore/Cargo.toml`, defaulting to `generated` if omitted. Hyphens in the crate name become underscores in Rust; for example, `demo-proto` becomes `demo_proto`.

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
      pub use ::puroro;                  re-export of the puroro crate
      pub mod demo;                      package demo
        pub struct Shelf<A = Global> { ... }  message Shelf

from another crate:       use bookstore::demo::Shelf;
                          use bookstore::puroro::Message;
from code in bookstore:   use demo::Shelf;
```

The `[dependencies]` in that `Cargo.toml` are the crates `lib.rs` calls, with versions pinned by the plugin. The root `puroro` re-export gives application code access to runtime traits without adding a direct `puroro` dependency. For reserved crate-root names such as `puroro` and `descriptors` and Rust keyword escaping rules, see [`docs/generated-code.md`](docs/generated-code.md#naming-and-identifier-rules).

### proto2 strings

Proto2 `string` fields do not validate UTF-8 by default, so their generated getters return `&[u8]` instead of `&str`. Pass `--puroro_opt=proto2_utf8=verify` to validate UTF-8 on decode and expose `&str` getters. Combine it with the crate name as `--puroro_opt=crate_name=bookstore,proto2_utf8=verify`.

## Use the generated crate from another crate

The application crate depends on the generated crate at the `--puroro_out` directory. Runtime traits and types are re-exported under the generated crate's `puroro` module.

```toml
[dependencies]
bookstore = { path = "../bookstore" }
```

`Shelf::new`, `title`, `get`, `unwrap_or_default`, `is_some`, and `is_none` are inherent methods on `Shelf` and `Optional`, while `encode_to_vec`, `decode`, and `set` come from traits re-exported under `bookstore::puroro`, namely `Message` and `StringMut` in the example below. Fields that track explicit presence—editions fields by default, proto3 `optional`, and proto2 `optional` or `required`—return `Option<T>` when their protobuf default matches Rust's `T::default()`. Because `title` declares `[default = "foo"]`, which differs from `""`, `title()` returns [`Optional<&str, …>`](https://docs.rs/puroro/latest/puroro/optional/struct.Optional.html). Unlike `std::option::Option<T>`—where an absent value is just `None` with no value—an unset protobuf field still has a default value, `"foo"` here, so `Optional` intentionally does not convert to `Option<T>` because `Option::None` cannot carry that default value. `is_some()`, `is_none()`, and `unwrap_or_default()` work across `Option` ↔ `Optional` switches; `get()` exists only on `Optional` so callers relying specifically on a custom default fail to compile if `[default = …]` is removed.

Note that each generated crate re-exports the version of `puroro` recorded when it was generated. When using multiple generated crates together, make sure they resolve to the same `puroro` version; otherwise traits like `Message` from one crate will not apply to messages from another. Once they share one version, import `Message` from just one of them.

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
let decoded: Shelf = Shelf::decode(&bytes[..]).unwrap();
assert_eq!(decoded.title().get(), "Shore");
```

In the example above, `Shelf::new()` and `Shelf::decode` use the default `Global` allocator; to allocate inside a custom allocator `alloc`, construct with `Shelf::new_in(alloc)` and decode with `Message::merge_from`. `StringMut` has to be in scope to call `set`. Generated messages do not emit `has_title()`; check presence with `shelf.title().is_some()` or `shelf.title().is_none()` instead. For the full mapping of `.proto` types, fields, enums, oneofs, companion constants, and custom options, see [`docs/generated-code.md`](docs/generated-code.md), which is also published under `puroro::generated_code` on docs.rs, or browse live generated rustdoc in [`puroro-types`](https://wada314.github.io/puroro/puroro_types/index.html).

## Embedded descriptors

Every generated `Cargo.toml` defines an opt-in `descriptors` feature, off by default. Enabling it compiles a crate-root `descriptors` module with `FILE_DESCRIPTOR_SET: &'static [u8]`, holding the encoded `google.protobuf.FileDescriptorSet` for the `.proto` files passed to `protoc` in dependency order:

```toml
[dependencies]
bookstore = { path = "../bookstore", features = ["descriptors"] }
```

```rust
let raw_fds: &[u8] = bookstore::descriptors::FILE_DESCRIPTOR_SET;
```

You can pass those bytes directly to tools that expect an encoded `FileDescriptorSet`, such as a gRPC reflection service, or decode them with the sibling [`puroro-types`](puroro-types/) crate:

```rust
use bookstore::puroro::Message;
use puroro_types::google::protobuf::FileDescriptorSet;

let fds: FileDescriptorSet =
    FileDescriptorSet::decode(bookstore::descriptors::FILE_DESCRIPTOR_SET)?;
assert_eq!(fds.file()[0].name(), Some(b"shelf.proto".as_slice())); // descriptor.proto is proto2
```

## gRPC stubs (tonic)

When a `.proto` file has `service` / `rpc`, the plugin emits cfg-gated tonic
client and server modules next to the message types. Message bytes go through
[`puroro::tonic::PuroroCodec`](https://docs.rs/puroro/latest/puroro/tonic/struct.PuroroCodec.html),
enabled by the `tonic` Cargo feature on this crate; see
[`puroro::tonic`](https://docs.rs/puroro/latest/puroro/tonic/index.html) on
docs.rs for the codec API.

Custom allocators are not supported on this path because `tonic` requires
`Global`-backed message types. Use the experimental `puroro-rpc` crate for
allocator-aware gRPC — see
[Allocator-aware gRPC with `puroro-rpc`](#allocator-aware-grpc-with-puroro-rpc-experimental).
Outside `tonic`, message APIs such as `new_in` and `merge_from` also accept a
custom allocator.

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
`protoc-gen-puroro` built with `--features tonic`, for example via
`cargo install protoc-gen-puroro --features tonic`. Pass
`--puroro_opt=tonic=false` to suppress stubs, or `tonic_client=false` /
`tonic_server=false` to emit only client or server stubs. See the option table
in the [`protoc-gen-puroro` README](protoc-gen-puroro/README.md#options---puroro_opt).

Generated stubs live inside `pub mod tonic`, so avoid defining a package-level
message or subpackage named `tonic`, or two services in the same package whose
stub module names normalize to the same identifier, such as `Greeter` and
`greeter`. Both collisions are rejected at codegen time.

### Depend on the generated crate

Enable the generated crate's optional `tonic` feature, which also activates
`puroro/tonic`. Because the generated crate does not enable `tonic`'s `router`
feature on its own, depend on `tonic` with its default features in application
code that serves with `tonic::transport::Server::builder().add_service(...)`:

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
`tonic` feature is on; if both `tonic` and `rpc` features are enabled, use the
qualified `helloworld::tonic::…` / `helloworld::rpc::…` paths. For
`package helloworld` and `service Greeter`:

```text
greeter::helloworld::HelloRequest
greeter::helloworld::{Greeter, GreeterServer, GreeterClient}
// Long-path forms of the re-exported items above:
greeter::helloworld::tonic::greeter_server::{Greeter, GreeterServer}
greeter::helloworld::tonic::greeter_client::GreeterClient
```

```rust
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

```rust
use greeter::helloworld::{GreeterClient, HelloRequest};
use greeter::puroro::StringMut;
use tonic::Request;

let mut client = GreeterClient::connect("http://127.0.0.1:50051").await?;
let mut req = HelloRequest::new();
req.name_mut().push_str("world");
let reply = client.say_hello(Request::new(req)).await?.into_inner();
assert_eq!(reply.message(), "Hello world");
```

## Allocator-aware gRPC with `puroro-rpc` (experimental)

`puroro-rpc` is an experimental, allocator-aware gRPC runtime that replaces
`tonic` when you need custom allocators, such as `&bumpalo::Bump`, for request
and response messages.

### Generate and depend

To emit `puroro-rpc` client and server stubs, build `protoc-gen-puroro` with
`--features puroro-rpc` and pass `--puroro_opt=rpc=true`. To emit only client
stubs or only server stubs, pass `--puroro_opt=rpc_client=true` or
`--puroro_opt=rpc_server=true` instead. You can enable both `--features tonic`
and `--features puroro-rpc` when building the plugin and choose which stubs to
emit at generate time with `--puroro_opt`. If the plugin was built without
`--features tonic`, also pass `tonic=false`, for example
`--puroro_opt=tonic=false,rpc=true`, so `tonic` stub emission is disabled.
Generated stubs live under `helloworld::rpc::{greeter_client, greeter_server}`
and are also glob-imported into the package module with the same short names as
`tonic`. Unary, server-streaming, client-streaming, and bidirectional streaming
RPCs are supported.

As with `tonic`, avoid defining a package-level message or subpackage named
`rpc`, or two services in the same package whose stub module names normalize to
the same identifier; both collisions are rejected at codegen time.

Generated `Cargo.toml` feature layout:

- `rpc = ["dep:puroro-rpc"]` — compiles service traits and `{Service}Server`
  without pulling in `puroro-rpc/h2` or `tokio`. Omitted when generating client
  stubs only.
- `rpc-h2` — enables `puroro-rpc/h2`, and also `rpc` when server stubs are
  emitted, to compile `{service}_client` over `::puroro_rpc::h2::Channel`.
  Omitted when generating server stubs only.

Until `puroro-rpc` is published on crates.io, the generated `Cargo.toml` pulls
`puroro-rpc` from the puroro git repository without enabling `h2` by default.
To keep Cargo from resolving two copies of `puroro`—one from crates.io and one
from git, which would make traits such as `Message` incompatible—add a
`[patch.crates-io]` table in your workspace root pointing `puroro` and
`puroro-rt` at the same git revision or tag as your
`protoc-gen-puroro` binary. When working against a local puroro checkout, also
add `[patch."https://github.com/wada314/puroro"]` for `puroro-rpc` so every
dependency resolves to that checkout.

See [`puroro-rpc/README.md`](puroro-rpc/README.md) for the full module and
feature inventory, including `puroro_rpc::h2`, custom-transport framing, and
crate-root types.

### Server with per-RPC arena pools

Generated `puroro-rpc` service traits are generic over the request and response
allocators: `Greeter<AReq, AResp = AReq>`. For long-lived connections,
configure an arena pool on `Server::builder()`—`ArenaPool` for multi-threaded
servers, or `LocalArenaPool` for single-threaded `!Send` servers—so each inbound
RPC checks out a dedicated arena and resets it when the call finishes. Wrapping
the handler with `GreeterServer::with_request_alloc` uses that per-RPC arena for
both requests and responses, whereas `GreeterServer::new` keeps responses on
`Global`.

Assuming `service Greeter` defines unary `SayHello` and bidirectional `Chat`,
the example below implements both on a per-RPC `&Bump` arena, using
`futures::stream::unfold` from the `futures` crate for the response stream.
`bumpalo` requires `bumpalo = { version = "3", features = ["allocator-api2"] }`
so `&Bump` implements `allocator_api2::alloc::Allocator`:

```rust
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

// Multi-threaded server with ArenaPool; serve_listener_with_shutdown takes Server by value:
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

// Single-threaded !Send server with LocalArenaPool; serve_io_with_shutdown borrows &local_server
// and accepts any AsyncRead + AsyncWrite connection `stream` (such as an accepted TcpStream):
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

### Client with custom allocators

With the generated crate's `rpc-h2` feature enabled, unary calls take a
response allocator such as `&resp_bump` alongside the request message. For
bidirectional streaming RPCs, the generated client also provides
`open_<method>`, shown as `open_chat` below. Its outbound sender encodes each
message immediately during `send(&msg)` without holding a borrow of the request
arena across sends, so you can drop `msg` and reset `req_bump` after every send:

```rust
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

Crate guide: [`puroro-rpc/README.md`](puroro-rpc/README.md).

## Build the plugin from a checkout

This is for people changing puroro. The install command above is enough for other users.

```shell
cargo build -p protoc-gen-puroro # add --features tonic and/or --features puroro-rpc for gRPC stub codegen
mkdir -p bookstore
protoc --plugin=protoc-gen-puroro=$PWD/target/debug/protoc-gen-puroro --puroro_out=bookstore --puroro_opt=crate_name=bookstore -I . shelf.proto
```

## Future work

Items open for future work, in contrast to the non-goals below:

- Stabilizing and publishing `puroro-rpc` and `puroro-types` to crates.io. Generated `tonic` stubs remain `Global`-only because `tonic` does not support custom allocators; see [gRPC stubs (tonic)](#grpc-stubs-tonic) and [Allocator-aware gRPC with `puroro-rpc`](#allocator-aware-grpc-with-puroro-rpc-experimental).
- Field-level deferred parsing with `Lazy<M>`, currently supported on singular length-delimited message fields, for `oneof` variants, `repeated` message fields, `map` message values, proto2 `group` fields, and editions `features.message_encoding = DELIMITED` fields.
- Richer packing for `Any` on well-known types. `Timestamp` ↔ `SystemTime` and `Duration` ↔ `std::time::Duration` helpers already live in [`puroro-types`](puroro-types/).
- Full runtime reflection, `DynamicMessage`, and parsed descriptor object graphs. Message type names via `Message::FULL_NAME` are always available, and encoded `FileDescriptorSet` bytes are available through the opt-in `descriptors` feature described in [Embedded descriptors](#embedded-descriptors).
- Proto2 extensions using `extend`.

## Not goals

- A builder type separate from the message. Mutation is `let mut` plus `_mut` / `clear_*`.
- Treating `(puroro.unknown_fields) = UNKNOWN_FIELDS_REJECT` as spec-compliant behavior. The default policy, `UNKNOWN_FIELDS_PRESERVE`, follows the specification; `UNKNOWN_FIELDS_DISCARD` accepts the message and drops unrecognized bytes.

## License

[Apache License 2.0](https://github.com/wada314/puroro/blob/master/LICENSE).
