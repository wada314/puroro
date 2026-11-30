# puroro

**This crate is AI slop.** A model wrote it, another model approved it, and the diff still called that a review.

**Do not use this crate in most cases.**

This is **not an official Google product**. Google already publishes a production-quality Protocol Buffers implementation for Rust: [`google-protobuf`](https://crates.io/crates/google-protobuf). Its documentation is the [Rust reference](https://protobuf.dev/reference/rust/), and the source lives in [protocolbuffers/protobuf](https://github.com/protocolbuffers/protobuf).

puroro is an independent experiment. It is pre-1.0 and the API changes. Use `google-protobuf` unless you are working on puroro itself.

## What this repository is

`puroro` is the user-facing runtime for that experiment: [`Message`](https://github.com/wada314/puroro/blob/master/src/message.rs) (encode, decode, merge, validate, unknown fields), [`Optional`](https://github.com/wada314/puroro/blob/master/src/optional.rs) for explicit-presence fields (like `Option`, with a `[default = "foo"]` proto default), and the mutator traits generated code returns.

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

### Experimental lazy aliases

By default the plugin emits only the eager message (`Shelf`). Pass `--puroro_opt=lazy=true` (alone or comma-combined with `crate_name=…`) to also emit experimental `ShelfLazy` and to enable `puroro-rt`'s `lazy` feature in the generated `Cargo.toml`. Lazy design is not settled; API and behaviour may change. `(puroro.child_parse) = LAZY` also requires that opt-in. Details: [DESIGN.md §8](DESIGN.md#tasklaya--lazy-parse-timing).

## proto2

A proto2 `string` is `&[u8]` unless you pass `--puroro_opt=proto2_utf8=verify`. Combine it with the crate name as `crate_name=bookstore,proto2_utf8=verify`.

## Use the generated crate from another crate

The application crate depends on the generated crate. The path is the `--puroro_out` directory. `Message` and `StringMut` come from that crate's `puroro` module.

```toml
[dependencies]
bookstore = { path = "../bookstore" }
```

`Shelf::new`, `title`, `get`, and `is_set` are methods on `Shelf`. `encode_to_vec`, `decode`, and `set` are methods of traits in `bookstore::puroro`. `title()` returns [`Optional<&str, …>`](https://github.com/wada314/puroro/blob/master/src/optional.rs). That type follows `std::option::Option`: `is_set()` reports whether the field was set, and `get()` returns that value. When `title` is absent, `get()` returns the editions default `"foo"`. `Optional` does not convert to `Option`, because that conversion drops the default. `None` would only record that the field is absent, and `"foo"` would be gone. If the `.proto` file has a field `encode`, call the codec method as `Message::encode(&shelf)`. Another generated crate re-exports the same `puroro` when Cargo resolves one `puroro` version. Import `Message` from one of those crates.

```rust
use bookstore::demo::Shelf;
use bookstore::puroro::{Message, StringMut};

let mut shelf = Shelf::new();
assert!(!shelf.title().is_set());
assert_eq!(shelf.title().get(), "foo");
shelf.title_mut().set("Shore");
assert!(shelf.title().is_set());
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
(Cargo feature `tonic` on this crate; generated stubs construct it via `Default`,
which uses the `Global` allocator). The same overview is on
[`puroro::tonic`](https://docs.rs/puroro/latest/puroro/tonic/index.html) rustdoc.

This tonic integration is the **easy path** for ordinary multi-thread servers:
request/response types are eager messages with `A = Global` (for example
`HelloRequest`, not `HelloRequest<&Bump>`). It is not the allocator-first RPC
API. Generated stubs call `PuroroCodec::default()` on each RPC; there is no
stub hook to inject a custom decode allocator. tonic’s `Codec` also requires
decoded messages to be `Send + 'static`, so request-scoped arena patterns such
as `&Bump` cannot ride this path even with hand-rolled wiring.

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

Stub emission is on by default when services exist. Pass
`--puroro_opt=tonic=false` to suppress it (or `tonic_client=false` /
`tonic_server=false` to emit only one side). Option table:
[`protoc-gen-puroro` README](protoc-gen-puroro/README.md#options-puroro_opt).

### Depend on the generated crate

Enable the generated crate's optional `tonic` feature (it also turns on
`puroro/tonic`). Application code typically also depends on `tonic` with
transport:

```toml
[dependencies]
greeter = { path = "../greeter", features = ["tonic"] }
tonic = "0.14"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "net"] }
```

Without `features = ["tonic"]`, message types still compile; the
`{service}_client` / `{service}_server` modules are `cfg`-gated out.

### Implement and call

Paths follow the protobuf package. For `package helloworld` and `service Greeter`:

```text
greeter::helloworld::HelloRequest
greeter::helloworld::greeter_server::{Greeter, GreeterServer}
greeter::helloworld::greeter_client::GreeterClient
```

```rust,ignore
use greeter::helloworld::greeter_server::{Greeter, GreeterServer};
use greeter::helloworld::{HelloReply, HelloRequest};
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
use greeter::helloworld::greeter_client::GreeterClient;
use greeter::helloworld::HelloRequest;
use greeter::puroro::StringMut;
use tonic::Request;

let mut client = GreeterClient::connect("http://127.0.0.1:50051").await?;
let mut req = HelloRequest::new();
req.name_mut().push_str("world");
let reply = client.say_hello(Request::new(req)).await?.into_inner();
assert_eq!(reply.message(), "Hello world");
```

`PuroroCodec::with_alloc` / `PuroroDecoder::with_alloc` exist for **hand-rolled**
tonic `Grpc` / client calls when you need a custom `U::Alloc` that is still
`Clone + Send + 'static` (for example a pool handle). They are not wired into
generated stubs, and they do not make `&Bump`-backed messages work under tonic.

Message-level custom allocators (`new_in`, `merge_from`, `encode_in`, …) remain
first-class outside gRPC. An allocator-first / arena-friendly RPC companion, if
added later, would be separate from these tonic stubs.

Avoid naming a message so its companion module collides with a stub module
(for example `message GreeterClient` next to `service Greeter` both want
`mod greeter_client`).

## Build the plugin from a checkout

This is for people changing puroro. The install command above is enough for other users.

```shell
cargo build -p protoc-gen-puroro
mkdir -p bookstore
protoc --plugin=protoc-gen-puroro=$PWD/target/debug/protoc-gen-puroro --puroro_out=bookstore --puroro_opt=crate_name=bookstore -I . shelf.proto
```

## Future work

Open items (not permanent refusals). The full list is [DESIGN.md §8](https://github.com/wada314/puroro/blob/master/DESIGN.md#8-future-work).

- Allocator-first gRPC companion (optional). Tonic stubs stay the easy `Global` path; see [gRPC stubs (tonic)](#grpc-stubs-tonic). A separate arena-friendly RPC layer is not started.
- Richer packing for `Any` on well-known types. `Timestamp` ↔ `SystemTime` and `Duration` ↔ `std::time::Duration` helpers already live in [`puroro-types`](puroro-types/).
- Full runtime reflection / `DynamicMessage` and parsed descriptor object graphs. Light identity (`Message::FULL_NAME`) is always on; encoded `FileDescriptorSet` bytes are an opt-in `descriptors` feature on generated crates (see `DESIGN.md` §3.1). A reflect layer would sit above `puroro-types`, not in this crate.
- Extensions (`extend` / proto2 extension fields). Deferred; see [DESIGN.md §6.5](https://github.com/wada314/puroro/blob/master/DESIGN.md#65-extensions-not-yet-implemented).

## Not goals

- A builder type separate from the message. Mutation is `let mut` plus `_mut` / `clear_*`.
- Treating `(puroro.unknown_fields) = REJECT` as spec-compliant behavior. The default preserve store is the spec behavior. `DISCARD` accepts the message and drops the bytes.

## License

[Apache License 2.0](https://github.com/wada314/puroro/blob/master/LICENSE).
