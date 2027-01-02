# puroro

**This crate is AI slop.**

**Do not use this crate in most cases.**

This is **not an official Google product**. Google already publishes a production-quality Protocol Buffers implementation for Rust: [`google-protobuf`](https://crates.io/crates/google-protobuf). Its documentation is the [Rust reference](https://protobuf.dev/reference/rust/), and the source lives in [protocolbuffers/protobuf](https://github.com/protocolbuffers/protobuf).

## What this repository is

This repository develops **puroro**, an experimental Protocol Buffers runtime and `protoc` code generator for Rust supporting proto2, proto3, and editions with allocator-aware messages (`allocator-api2`). It contains the following crates:

| Crate | Role |
|---|---|
| `puroro` (root) | User-facing runtime API shared by generated code and application crates (re-exported by generated crates as `<crate>::puroro`; optional `tonic` feature) |
| [`protoc-gen-puroro`](protoc-gen-puroro/) | `protoc` plugin (`protoc --puroro_out=…`) that compiles `.proto` files into a standalone Rust crate, with optional `tonic` and `puroro-rpc` gRPC stub codegen |
| [`puroro-rt`](puroro-rt/) | Internal runtime support crate used by generated code; application code should not depend on or import it directly |
| [`puroro-types`](puroro-types/) | Optional generated `google.protobuf` descriptor messages and well-known types ([rustdoc on GitHub Pages](https://wada314.github.io/puroro/puroro_types/index.html)) |
| [`puroro-rpc`](puroro-rpc/) | Experimental allocator-aware gRPC companion crate (unpublished) |

## Status

- **Experimental / pre-1.0.** Public APIs may change across minor releases.
- **Rust & toolchain.** `puroro`, `puroro-rt`, `protoc-gen-puroro`, and generated crates target Rust Edition 2024 with no `#![feature]` flags (compile on stable Rust 1.85+). Developing inside this repository checkout uses nightly ([`rust-toolchain.toml`](https://github.com/wada314/puroro/blob/master/rust-toolchain.toml)) for Cargo `-Z bindeps` in workspace tests and `puroro-types`.
- **Implemented.** Proto2, proto3, and editions (2023 / 2024) wire encode/decode (scalars, SSO/heap strings and bytes, open/closed newtype and native Rust enums, packed/expanded repeated fields, maps, inline/boxed nested messages, groups/`DELIMITED`, field-level `Lazy<M>` for non-`oneof` singular length-delimited messages, oneofs, unknown fields, `Message::FULL_NAME`, opt-in `descriptors::FILE_DESCRIPTOR_SET`), plus `tonic` and experimental allocator-aware `puroro-rpc` gRPC codegen.
- **Not yet implemented.** Extensions (`extend` / proto2 extension fields), runtime reflection / `DynamicMessage`, `Lazy<M>` in `oneof` / `repeated` / `map` / `DELIMITED` fields, and crates.io publishing for `puroro-rpc` and `puroro-types` (see [Future work](#future-work)).

## Design highlights

- Every generated message is generic over one allocator `A: Allocator + Clone` from `allocator-api2` (defaulting to `Global`). When using `Global`, a few convenience shortcuts such as `new()` are provided.
- proto2, proto3, and editions share one accessor shape; presence, packing, and enum open/closed behavior follow the field's features.
- The default unknown-field policy (`UNKNOWN_FIELDS_PRESERVE`) preserves unrecognized fields and writes them back. Messages can also opt into `(puroro.unknown_fields) = UNKNOWN_FIELDS_DISCARD` (accept the message and drop unrecognized bytes without storing them) or `UNKNOWN_FIELDS_REJECT` (fail decode with `DecodeError::UnrecognizedField`). Both opt-in policies are outside the protobuf spec, which preserves unknown fields.
- There is no API compatibility with `prost`, `google-protobuf`, or `quick-protobuf`. Bytes on the wire still follow the standard Protocol Buffers encoding.

## Generate a crate

`protoc` is required (on `PATH`, or invoke it by path). Install the plugin binary with stable Cargo (edition 2024, Rust 1.85 or newer):

```shell
cargo install protoc-gen-puroro
```

`cargo install` builds `protoc-gen-puroro` and installs it into Cargo's bin directory (typically `~/.cargo/bin`). When that directory is on `PATH`, `protoc` runs it automatically when it sees `--puroro_out` (otherwise, pass `--plugin=protoc-gen-puroro=/path/to/protoc-gen-puroro`).

The example message is `Shelf`. It is an editions message with one string, `title`.

```protobuf
edition = "2023";

package demo;

message Shelf {
  string title = 1 [default = "foo"];
}
```

In the command below, `--puroro_out=bookstore` specifies the output directory where the generated Rust crate (`Cargo.toml` and `lib.rs`) will be written (create it first). `--puroro_opt=crate_name=bookstore` sets the generated crate's `[package] name` in `bookstore/Cargo.toml` (defaults to `generated` if omitted). A hyphen in the crate name becomes an underscore in Rust (`demo-proto` becomes `demo_proto`).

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

The `[dependencies]` in that `Cargo.toml` are the crates `lib.rs` calls, with versions pinned by the plugin. The root `puroro` re-export gives application code access to runtime traits without adding a direct `puroro` dependency. For reserved crate-root names (`puroro`, `descriptors`) and Rust keyword escaping rules, see [`docs/generated-code.md`](docs/generated-code.md#naming-and-identifier-rules).

## proto2

A proto2 `string` is `&[u8]` unless you pass `--puroro_opt=proto2_utf8=verify`. Combine it with the crate name as `--puroro_opt=crate_name=bookstore,proto2_utf8=verify`.

## Use the generated crate from another crate

The application crate depends on the generated crate at the `--puroro_out` directory. Runtime traits and types are re-exported under the generated crate's `puroro` module.

```toml
[dependencies]
bookstore = { path = "../bookstore" }
```

`Shelf::new`, `title`, `get`, `unwrap_or_default`, `is_some`, and `is_none` are inherent methods on `Shelf` / `Optional`, while `encode_to_vec`, `decode`, and `set` come from traits re-exported under `bookstore::puroro` (`Message` and `StringMut` in the example below). Explicit-presence fields whose effective default equals `T::default()` return `Option<T>`. Because `title` declares `[default = "foo"]` (which differs from `""`), `title()` returns [`Optional<&str, …>`](https://github.com/wada314/puroro/blob/master/src/optional.rs). Unlike `std::option::Option<T>`—where an absent value is just `None` with no value—an unset protobuf field still has a default value (`"foo"` here), so `Optional` intentionally does not convert to `Option<T>` because `Option::None` cannot carry that default value. `is_some()`, `is_none()`, and `unwrap_or_default()` work across `Option` ↔ `Optional` switches; `get()` exists only on `Optional` so callers relying specifically on a custom default fail to compile if `[default = …]` is removed.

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

In the example above, `Shelf::new()` and `Shelf::decode` use the default `Global` allocator; to allocate inside a custom allocator `alloc`, construct with `Shelf::new_in(alloc)` and decode with `Message::merge_from`. `StringMut` has to be in scope to call `set`. Generated messages do not emit `has_title()`. For the full mapping of `.proto` types, fields, enums, oneofs, companion constants, and custom options, see [`docs/generated-code.md`](docs/generated-code.md) (also published under `puroro::generated_code` on docs.rs), or browse live generated rustdoc in [`puroro-types`](https://wada314.github.io/puroro/puroro_types/index.html).

## Embedded descriptors

Every generated `Cargo.toml` defines an opt-in `descriptors` feature (off by default). Enabling it compiles a crate-root `descriptors` module with `FILE_DESCRIPTOR_SET: &'static [u8]`, holding the encoded `google.protobuf.FileDescriptorSet` for the `.proto` files passed to `protoc` (in dependency order):

```toml
[dependencies]
bookstore = { path = "../bookstore", features = ["descriptors"] }
```

```rust,ignore
let raw_fds: &[u8] = bookstore::descriptors::FILE_DESCRIPTOR_SET;
```

You can pass those bytes directly to tools that expect an encoded `FileDescriptorSet` (for example, a gRPC reflection service), or decode them with the sibling [`puroro-types`](puroro-types/) crate:

```rust,ignore
use bookstore::puroro::Message;
use puroro_types::google::protobuf::FileDescriptorSet;

let fds: FileDescriptorSet =
    FileDescriptorSet::decode(bookstore::descriptors::FILE_DESCRIPTOR_SET)?;
assert_eq!(fds.file()[0].name(), Some(b"shelf.proto".as_slice()));
```

## gRPC stubs (tonic)

When a `.proto` file has `service` / `rpc`, the plugin emits cfg-gated tonic
client and server modules next to the message types. Message bytes go through
[`puroro::tonic::PuroroCodec`](https://docs.rs/puroro/latest/puroro/tonic/struct.PuroroCodec.html)
(Cargo feature `tonic` on this crate). Overview also on
[`puroro::tonic`](https://docs.rs/puroro/latest/puroro/tonic/index.html) rustdoc.

Custom allocators are not supported on this path because `tonic` does not support them, so generated `tonic` stubs always use the `Global` allocator. Use the experimental `puroro-rpc` crate for allocator-aware gRPC ([Allocator-aware gRPC with `puroro-rpc`](#allocator-aware-grpc-with-puroro-rpc-experimental)); message APIs such as `new_in` / `merge_from` also accept a custom allocator outside `tonic`.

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
`--puroro_opt=tonic=false` to suppress stubs, or `tonic_client=false` /
`tonic_server=false` to emit only client or server stubs. Option table:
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
// Long-path forms of the re-exported items above:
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

Stub modules live inside `pub mod tonic` / `pub mod rpc`, so avoid defining a
package-level message (whose generated `snake_case` submodule would be
`mod tonic` or `mod rpc`) or subpackage named `tonic` / `rpc` in the same
package. Likewise, avoid defining two services in the same package whose stub
module names normalize to the same identifier (for example `Greeter` and
`greeter` → `greeter_server` / `greeter_client`). Both collisions are rejected
at codegen time.

## Allocator-aware gRPC with `puroro-rpc` (experimental)

`puroro-rpc` is an experimental, allocator-aware gRPC runtime that replaces
`tonic` when you need custom allocators (such as `&bumpalo::Bump`) for request
and response messages.

To emit `puroro-rpc` client and server stubs, build `protoc-gen-puroro` with
`--features puroro-rpc` and pass `--puroro_opt=rpc=true`. To emit only client
stubs or only server stubs, pass `--puroro_opt=rpc_client=true` or
`--puroro_opt=rpc_server=true` instead. You can enable both `--features tonic`
and `--features puroro-rpc` when building the plugin and choose which stubs to
emit at generate time with `--puroro_opt`. If the plugin was built without
`--features tonic`, also pass `tonic=false` (for example
`--puroro_opt=tonic=false,rpc=true`) so `tonic` stub emission is disabled.
Generated stubs live under `helloworld::rpc::{greeter_client, greeter_server}`
and are also glob-imported into the package module with the same short names as
`tonic`. Unary, server-streaming, client-streaming, and bidirectional streaming
RPCs are supported.

Generated `Cargo.toml` feature layout:

- `rpc = ["dep:puroro-rpc"]` — compiles service traits and `{Service}Server`
  without pulling in `puroro-rpc/h2` or `tokio`. Omitted when generating client
  stubs only.
- `rpc-h2` — enables `puroro-rpc/h2` (and `rpc` when server stubs are also
  emitted) to compile `{service}_client` over `::puroro_rpc::h2::Channel`.
  Omitted when generating server stubs only.

Until `puroro-rpc` is published on crates.io, the generated `Cargo.toml` pulls
`puroro-rpc` from the puroro git repository without enabling `h2` by default.
To keep Cargo from resolving two copies of `puroro`—one from crates.io and one
from git, which would make traits such as `Message` incompatible—add a
`[patch.crates-io]` table in your workspace root pointing `puroro` and
`puroro-rt` at the same git revision (`rev` or `tag`) as your
`protoc-gen-puroro` binary. When working against a local puroro checkout, also
add `[patch."https://github.com/wada314/puroro"]` for `puroro-rpc` so every
dependency resolves to that checkout.

Application-facing types (`Request`, `Response`, `Status`, `Code`, `Metadata`,
`Streaming`, `Stream`, `Server`, and the per-RPC arena pools `ArenaPool` and
`LocalArenaPool`) live at the `puroro_rpc` crate root. Enabling Cargo feature
`h2` adds `puroro_rpc::h2`, the Tokio + HTTP/2 client and server adapter
(`serve*`, `Channel`, and bidirectional streaming helpers). Lower-level
generated-code hooks and custom-transport framing helpers live under
`puroro_rpc::codegen` and `puroro_rpc::transport`; see
[`puroro-rpc/README.md`](puroro-rpc/README.md) for the complete module
inventory.

Generated `puroro-rpc` service traits are generic over the request and response
allocators (`Greeter<AReq, AResp = AReq>`). For long-lived connections,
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

With the generated crate's `rpc-h2` feature enabled, unary calls take a
response allocator (such as `&resp_bump`) alongside the request message. For
client-streaming and bidirectional RPCs, the generated client also provides
`open_<method>` (`open_chat` below). Its outbound sender encodes each message
immediately during `send(&msg)` without holding a borrow of the request arena
across sends, so you can drop `msg` and reset `req_bump` after every send:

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
- Deferred parsing (`Lazy<M>`) for `oneof` variants, `repeated` message fields, `map` message values, and `DELIMITED` / group-encoded fields.
- Richer packing for `Any` on well-known types. `Timestamp` ↔ `SystemTime` and `Duration` ↔ `std::time::Duration` helpers already live in [`puroro-types`](puroro-types/).
- Full runtime reflection / `DynamicMessage` and parsed descriptor object graphs. Light identity (`Message::FULL_NAME`) is always on; encoded `FileDescriptorSet` bytes are available via the opt-in `descriptors` feature (see [Embedded descriptors](#embedded-descriptors)). A reflect layer would sit above `puroro-types`, not in this crate.
- Extensions (`extend` / proto2 extension fields).

## Not goals

- A builder type separate from the message. Mutation is `let mut` plus `_mut` / `clear_*`.
- Treating `(puroro.unknown_fields) = UNKNOWN_FIELDS_REJECT` as spec-compliant behavior. The default preserve store (`UNKNOWN_FIELDS_PRESERVE`) is the spec behavior; `UNKNOWN_FIELDS_DISCARD` accepts the message and drops the bytes.

## License

[Apache License 2.0](https://github.com/wada314/puroro/blob/master/LICENSE).
