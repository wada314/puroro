# puroro-rpc — allocator-aware gRPC companion

Status: **design locked**; **phases 2–5 + bidi + client-streaming on master** — sole
[`Service`](../../puroro-rpc/src/service.rs) entry is open-stream
[`call`](../../puroro-rpc/src/service.rs) (incremental request bytes +
[`ResponseWriter`](../../puroro-rpc/src/grpc_write.rs)); routers use
[`invoke_unary`](../../puroro-rpc/src/service.rs) /
[`invoke_server_streaming`](../../puroro-rpc/src/service.rs) /
[`invoke_bidi`](../../puroro-rpc/src/service.rs) /
[`invoke_client_streaming`](../../puroro-rpc/src/service.rs) /
[`invoke_unimplemented`](../../puroro-rpc/src/service.rs). Buffered
[`Server::handle`](../../puroro-rpc/src/server.rs) /
[`Server::serve`](../../puroro-rpc/src/server.rs) /
[`BufferedIncoming`](../../puroro-rpc/src/transport.rs) feed a complete body into
the same `call`. Convenience feature `h2`
([`serve_connection`](../../puroro-rpc/src/h2/server.rs) /
[`Channel::connect`](../../puroro-rpc/src/h2/client.rs)) calls `call` so unary,
server-streaming, client-streaming, and **bidi** interleave without freezing the
accept loop;
typed `{service}_client` over `h2::Channel` with `tonic`/`rpc` parent modules +
package globs. Generated manifests inject a git `puroro-rpc` dep (feature
`h2`). Next: user-facing docs.

Depends on: [service-rpc-stub-codegen.md — tonic vs allocator-first](service-rpc-stub-codegen.md#decision-tonic-vs-allocator-first-grpc).

tonic stubs remain the `Global`-only easy path. This plan is the separate
companion that makes custom allocators (especially bumpalo) first-class at the
RPC boundary.

## Goal

Provide a gRPC client/server stack for puroro messages where:

- Request and response allocators are independent (`AReq`, `AResp`), each
  `Allocator + Clone` (same bound as generated messages — not forced to `&A`).
- `Global` works, including optional `Send` / `Sync` when the chosen `A` and
  runtime allow it.
- bumpalo works via `A = &Bump` (typically `!Send` / `!Sync`) on a
  worker-pinned / current-thread model.
- The first-class server I/O surface for unary is [`BufferedIncoming`]
  (path, headers, complete request body, respond with headers/body/trailers).
  IP/`Uri` + a concrete h2 library are a convenience wrapper behind a Cargo
  feature. A thinner accept/open-stream trait set (for streaming) remains a
  later phase.

## Non-goals (v1)

- Replacing or extending tonic-build stubs with custom `A`.
- Full HTTP/2 feature surface in the abstract trait (SETTINGS knobs, push,
  priorities, etc.).
- Matching the entire tonic middleware / interceptor ecosystem.
- Lazy message types (`NameLazy`) as RPC payloads.
- gRPC-Web / gRPC-Gateway.

## Layering

```text
┌──────────────────────────────────────────────────────────────┐
│ Convenience (feature `h2`)                                   │
│   h2::serve(SocketAddr) / h2::serve_connection(Tcp)    │
│   h2::Channel::connect(TryInto<Uri>)                         │
│   Concrete stack: Tokio + h2 crate                           │
└────────────────────────────┬─────────────────────────────────┘
                             │ builds impls of ↓
┌────────────────────────────▼─────────────────────────────────┐
│ First-class transport (unary, no concrete h2 crate)          │
│   BufferedIncoming: path, headers, complete body, respond       │
│   (trailers + end-stream on respond)                         │
└────────────────────────────┬─────────────────────────────────┘
                             │
┌────────────────────────────▼─────────────────────────────────┐
│ gRPC + puroro                                                │
│   Framing, Server::serve, Request/Response wrappers    │
│   Decode with AReq, handler, encode with AResp               │
│   Generated service traits (plugin feature `rpc`)            │
└──────────────────────────────────────────────────────────────┘
```

Wire domain (HTTP/2 stream + `Bytes`) may cross threads when types allow.
Message domain (`HelloRequest<AReq>`, `HelloReply<AResp>`) stays on the worker
that owns `AReq` / builds `AResp`. Do not require `Message: Send`.

## Allocator matrix (must work)

| Mode | `AReq` | `AResp` | Runtime | Notes |
|---|---|---|---|---|
| Global / Global | `Global` | `Global` | current-thread **and** multi-thread | Baseline; messages are `Send + Sync` |
| Bump / Global | `&Bump` | `Global` | current-thread or worker-pinned | Decode in arena; response owned on Global so bump can reset after encode |
| Bump / Bump | `&Bump` | `&Bump` | same worker | Both messages tied to bump; encode response to bytes before reset |
| Global / Bump | `Global` | `&Bump` | same worker | Allowed by types; less common; still test |

Rules:

1. Bound is `A: Allocator + Clone` on each side independently. Never require
   `AReq == AResp`.
2. Do **not** require `A: Send` or `A: Sync` on the core traits / generated
   service trait.
3. Convenience multi-thread `serve` that work-steals **message-typed** work is
   only offered when `AReq: Send` and handler futures are `Send` (e.g. both
   Global). Bump paths use pinned workers / `current_thread`.
4. Allocator factories are configured on the server/client builder at init;
   handlers do not pass allocators into every RPC call site. Per-RPC, the
   framework clones `AReq` for decode and exposes it on `Request` if needed;
   `AResp` comes from the handler’s `new_in` (and optionally a response
   factory on the builder for helpers).

## User-facing callee API

### Handler shape

Unary, client-streaming, server-streaming, and bidi methods are **async**.
Unary returns one [`Response`]. Client-streaming takes a request
[`Streaming`] and returns one [`Response`]. Server-streaming and bidi return
[`Response`]`<Stream>` so initial response metadata stays outside the message
stream. Handler futures and stream types are **not** `Send`-bounded (bump /
current-thread). An `.await` inside a unary handler returns `Pending` to the
in-task HTTP/2 mux, so sibling streams on that connection keep moving. A
blocking call that never awaits still occupies the connection task.

```rust
pub trait Greeter<AReq, AResp = AReq>
where
    AReq: Allocator + Clone,
    AResp: Allocator + Clone,
{
    async fn say_hello(
        &self,
        request: Request<HelloRequest<AReq>>,
    ) -> Result<Response<HelloReply<AResp>>, Status>;

    async fn say_hello_stream(
        &self,
        request: Request<HelloRequest<AReq>>,
    ) -> Result<Response<impl Stream<Item = Result<HelloReply<AResp>, Status>>>, Status>;

    async fn record_greetings(
        &self,
        request: Request<Streaming<HelloRequest<AReq>>>,
    ) -> Result<Response<HelloReply<AResp>>, Status>;
}
```

`Request<M>` carries metadata + `alloc() -> M::Alloc` (the `AReq` used to
decode) + `into_inner() -> M`. Handlers build responses with any `AResp`
(`HelloReply::new_in(...)` / `HelloReply::new()` for Global).

### `add_service` + allocator type erasure

`Server::builder().request_allocator(A).add_service(svc).build()` uses
**type-state**, not `dyn` erasure of `A`:

```text
Builder<(), ()> --request_allocator(AReq)--> Builder<AReq, ()>
Builder<AReq, ()> --add_service(S)--> Builder<AReq, S>
Builder<AReq, S> --build()--> Server<AReq, S>
  where S: Greeter<AReq, AResp> for some AResp (per method / associated)
```

- The server value is monomorphized over `AReq` (and the service type).
- For bump: each worker owns a `Bump`; the builder stores a **factory**
  `FnMut(&Worker) -> AReq` (e.g. `|w| &w.bump`) so `AReq = &Bump` never has to
  be `'static` in a type-erased slot.
- Multiple services on one server share the same `AReq` factory. Different
  `AResp` per method is fine (handler returns `HelloReply<AResp>`).
- Do **not** `Box<dyn Greeter<…>>` with a single `A` in v1; that fights
  `&Bump`. If multi-service type erasure is needed later, erase at the
  **Bytes in / Bytes out** dispatcher boundary after encode, not at
  `Message<A>`.

### Server startup (convenience `h2`)

```rust
let server = Server::builder()
    .request_allocator(Global)
    .add_service(MyGreeter)
    .build();
h2::serve(server, "0.0.0.0:50051".parse()?).await?;
// !Send AReq: accept TcpStream yourself, then
// h2::serve_connection(&server, tcp).await?;
```

### Server dispatch (first-class transport)

```rust
let server = Server::builder()
    .request_allocator(Global)
    .add_service(MyGreeter)
    .build();
// `incoming` implements BufferedIncoming (path / headers / body / respond).
server.serve(incoming)?;
```

### Client (convenience `h2`)

```rust
let channel = h2::Channel::connect("http://127.0.0.1:50051").await?;
// Generated GreeterClient wraps Channel once client stubs land on this path.
let mut req = HelloRequest::new_in(Global);
req.name_mut().push_str("world");
let outcome = channel
    .unary_raw("/helloworld.Greeter/SayHello", Metadata::new(), frame)
    .await?;
```

Client destination for the convenience layer is `TryInto<Uri>` (scheme
required). A first-class client outgoing trait is deferred; `Channel` is the
shipped h2 dial helper for now.

## First-class transport surface (unary shipped)

Unary server I/O is [`BufferedIncoming`](../../puroro-rpc/src/transport.rs):

- **Incoming (server):** `:path`, request headers, complete request body
  bytes; [`respond`](../../puroro-rpc/src/transport.rs) writes response
  headers, body, **trailers**, and end-stream.
- **Trailers:** gRPC status is normally carried as `grpc-status` /
  `grpc-message` (and related) in **HTTP trailers**. Mapping trailers ↔
  `puroro_rpc::Status` happens in the gRPC layer. Concrete h2 adapters must
  not drop trailers on the floor.
- Errors mappable to gRPC `Status` / transport error.

Out of this trait (and of the core crate): connection accept loops,
flow-control tuning, TLS, listener bind. Those live in the convenience `h2`
feature (`h2::serve` / `h2::serve_connection` / `h2::Channel`).

Streaming and a first-class **client** open-stream trait remain later phases;
do not treat the old “accept / open-stream” sketch as the current public API.
Do not pull `hyper`/`h2` into the default dependency set of the core crate.

## Codegen (names locked)

Generated crate feature: `rpc` (independent of `tonic`; both may be enabled).

Both stacks use the same leaf module names as tonic
(`{snake}_client` / `{snake}_server`). They sit under distinct parents, and the
package module glob-reexports each leaf’s public names:

| Role | Module | Example (`service Greeter`) |
|---|---|---|
| tonic parent | `tonic` | `helloworld::tonic::greeter_server` |
| rpc parent | `rpc` | `helloworld::rpc::greeter_server` |
| Short names | package glob | `helloworld::{Greeter, GreeterServer, GreeterClient}` |

Ambiguous short names (both features on) are fine until the user names one;
full paths through `tonic::` / `rpc::` always work.

Contents sketch (under `rpc`):

- `greeter_server::Greeter` — service trait over `AReq` / `AResp`
- `greeter_server::GreeterServer` — registration with `puroro-rpc`
- `greeter_client::GreeterClient` — wraps `puroro_rpc::h2::Channel`

Emit traits generic over `AReq` / `AResp`; path registration metadata for the
dispatcher. Do not use tonic-build for this path.

## Crate layout (proposal)

| Crate | Role |
|---|---|
| `puroro-rpc` (name TBD only for packaging; API role fixed) | Core: framing, `Request`/`Response`/`Status`, transport traits, server/client over those traits |
| `puroro-rpc` feature `h2` | Concrete dial/listen using chosen HTTP/2 stack |
| `protoc-gen-puroro` | Emit `rpc` stubs when opted in |
| `puroro` | Unchanged tonic easy path |

Keep `puroro` free of a hard dependency on the new stack.

## Testing requirements (mandatory)

Implementation must land **automated tests** that prove both Global and bumpalo
paths.

### Unit / component (no real TCP)

1. **Framing round-trip** — encode/decode gRPC length-prefixed messages with
   puroro payloads under `Global`.
2. **Unary dispatch in-memory** — mock [`BufferedIncoming`] **including
   trailers**; call a generated (or hand-written mirror) `Greeter<Global, Global>`
   handler; assert response bytes + `grpc-status` trailers.
3. **Unary bump request / Global response** — `AReq = &Bump`, handler builds
   `HelloReply<Global>`; after handler returns, reset bump and assert response
   message (or encoded bytes) still valid.
4. **Unary bump / bump** — both sides `&Bump`; encode to `Vec<u8>` before
   reset; assert encoded payload survives reset.
5. **Split alloc types compile/run** — `Greeter<Global, &Bump>` (or the reverse)
   at least one call path so `AReq != AResp` is not theoretical.
6. **`Request::alloc()`** — decode uses framework `AReq`; `request.alloc()`
   matches (clone-equal behavior for Global / same bump ref).

### Runtime / Send

7. **Global + multi-thread runtime** — unary round-trip on
   `tokio` multi-thread; document that this path requires `AReq: Send` (Global
   satisfies). Use convenience `h2` layer or in-process mock that moves work
   across threads **only as `Bytes`**, or with `Send` messages when testing
   Global handlers on a work-stealing pool.
8. **Bump + current_thread** — unary round-trip with `&Bump` on
   `current_thread` (or a single worker). Compile-fail or runtime skip if
   someone tries to require `Send` on that future in the bump tests.
9. **Negative compile tests** (trybuild or equivalent) — bump-backed handler
   / server API must **not** need `Send` to type-check against the core API.
   Optional: asserting that a deliberately `Send`-bound API rejects `&Bump`
   keeps the boundary honest.

### Integration (feature `h2`)

10. **Loopback Global** — bind `127.0.0.1:0`, `connect` with URI, unary
    SayHello like `grpc_helloworld`, both ends Global.
11. **Loopback bump server / Global client** — server request allocator is
    bump factory; client uses Global; unary succeeds.
12. **Server-streaming** (once streaming is in scope) — at least Global/Global
    and one bump request path.

### Regression vs tonic

13. Keep existing `puroro-codegen-tests` `grpc_helloworld` `--features tonic`
    green; the new stack must not break the easy path.

### Test placement

- Core matrix (1–9): `puroro-rpc` tests (+ `bumpalo` dev-dependency).
- Loopback (10–12): same crate under `h2` feature, or a codegen-tests fixture
  `grpc_helloworld_rpc` with `--features rpc`.
- trybuild negatives live next to the core API that claims `!Send` support.

### Merge bars (per phase)

| PR / phase | Required tests |
|---|---|
| Core unary over **mock** transport (phase 2) | **1–6, 8** (bump in-memory). **9** via trybuild under feature `h2` (`tests/ui`) |
| Codegen `rpc` (phase 3) | Phase 2 bar + generated trait compiles in a fixture; 13 still green |
| Convenience **`h2` feature** (phase 4) | Phase 2/3 + **10 and 11** (Global loopback **and** bump server loopback). Do not advertise bump-over-h2 without 11 |
| Multi-thread Global convenience | **7** before documenting work-stealing / multi-thread serve |
| Server-streaming | **12** when that feature ships |

## Implementation phases

1. **Design** (this document) — lock layering, allocator matrix, transport
   trailers, `add_service` type-state, codegen names, async handlers, test bars.
2. **Core unary over mock transport** — traits + framing + `Request`/`Response`
   + hand-written Greeter; tests 1–6, 8.
3. **Codegen `rpc` feature** — emit `rpc::{greeter_server, greeter_client}` +
   package globs; fixture.
4. **Convenience `h2`** — TCP adapter only: `h2::serve` /
   `h2::serve_connection` / `h2::Channel::connect`; tests 10–11.
   Core dispatch is [`Server::serve`](../../puroro-rpc/src/server.rs) over
   [`BufferedIncoming`](../../puroro-rpc/src/transport.rs) (no `TcpStream` in
   core). Concurrent HTTP/2 stream body assembly for the `!Send` path lives in
   `h2/conn_mux.rs` (HTTP/`Bytes` only); `AReq` enters at gRPC dispatch.
5. **Server-streaming** — async
   [`Response`](../../puroro-rpc/src/response.rs)`<`[`Stream`](../../puroro-rpc/src/lib.rs)`>`
   (no `Send`) via [`invoke_server_streaming`](../../puroro-rpc/src/service.rs)
   from open-stream [`call`](../../puroro-rpc/src/service.rs); codegen emits
   RPITIT `impl Stream` + `async fn`; buffered mocks drain via
   [`Server::handle`](../../puroro-rpc/src/server.rs); tests 12 (Global + bump
   request, in-memory and `h2` loopback). Broader accept traits stay deferred.
6. **Docs** — user-facing notes in DESIGN/README (not only `.cursor/plans`);
   tonic section stays “no custom alloc on tonic stubs”.

## Known follow-ups (after phase 4 / 5 / bidi)

- **`Server::handle` / `Server::serve` use `futures_executor::block_on`.**
  Ready / iterator-backed streams work on that buffered mock path; live HTTP/2
  polls [`Service::call`](../../puroro-rpc/src/service.rs) directly.
- **RPITIT response `Stream` has no lifetime / GAT.** Borrowing `&Bump` or
  request data into the returned stream is awkward today (owned streams work).
  Precise capturing / a GAT may be needed later.
- **Generate-time clash guard for parent / leaf stub modules.** `pub mod tonic`
  / `pub mod rpc` (and leaf `{service}_client` / `{service}_server`) can collide
  with a message companion of the same snake name. README warns; a codegen error
  naming both entities is still deferred (same class as the tonic stub clash).
- **Trailers-only OK unary responses.** `Channel::call_unary` assumes a
  length-prefixed response frame after `grpc-status: 0` (payload may be empty).
  A peer that sends trailers-only / zero DATA on OK surfaces as `Internal` from
  `decode_frame`. Empty-friendly tolerance is deferred.
- **Phase 6 user docs.** Expand the root README companion walkthrough beyond the
  short experimental note (full-path vs glob, `GreeterClient::new(Channel)`,
  allocator matrix, open-stream bidi). Tonic section stays “no custom alloc on
  tonic stubs”.
- **Ergonomics backlog (parallelizable PRs).** Small API and codegen usability
  items (client `connect`, `Status` constructors, `Metadata` helpers,
  `serve_io` / shutdown) are tracked in
  [`puroro-rpc-ergonomics.md`](puroro-rpc-ergonomics.md) with a file-conflict
  matrix for parallel execution. Items 1.1–1.4 (`Clone`/`Debug`, relaxed
  streaming response `Send` bounds, `Streaming::alloc`/`RequestBody`,
  `Streaming::message`) landed in #204–#207, **E3** (`Request`/`Response`
  `into_parts`, `map`, `From<T>`, unified `body` / `body_mut` / `into_body`
  accessors) landed in #209, **E5a** (`Server::new` and default `Global`
  allocator on `ServerBuilder`) landed in #210, **E5b** (multi-service
  `Server<AReq, S: ?Sized>` over `Vec<Box<S>>`, `DynService`, `ServerRouter`,
  `ServerBuilder::local`, generated `SERVICE_NAME` / `handles_path`) landed in
  #211, **E8** (stale module docstring in `puroro-rpc/src/unary.rs`) landed in
  #213, and **E7** (Rust keyword escaping and fallible identifier validation in
  generated RPC services/methods) landed in #214.
- **crates.io cut for `puroro-rpc`.** Generated manifests use a git dependency
  today (`publish = false`); switch to a version dep when published.

## Decisions locked

1. tonic stubs unchanged (`Global` only); companion is separate.
2. `AReq` and `AResp` are independent `Allocator + Clone` parameters.
3. First-class unary server target = [`BufferedIncoming`]
   (**path + headers + complete body + respond with trailers/end-stream**);
   `h2::serve` / `Uri` APIs wrap a concrete library behind a feature.
   Broader accept/open-stream traits stay deferred until streaming.
4. `Send` / `Sync` are properties of chosen `A` + runtime mode, not mandatory
   bounds on the core companion API.
5. bumpalo is supported as `A = &Bump` on worker-pinned / current-thread
   execution; proved by the mandatory test matrix above.
6. Builder takes generic allocator arguments (type-state) + optional bump
   factory; no `dyn Greeter<A>` erasure of message-typed services in v1.
7. Generated modules: `rpc::{service}_client` / `rpc::{service}_server` (and
   tonic under `tonic::…`) with package glob re-exports; feature `rpc`.
8. Every RPC handler is **async**, and the returned future is not `Send`-bounded.
   Unary and client-streaming return one `Response` (client-streaming after a
   request `Streaming`). Server-streaming and bidi return `Response<Stream>`
   without a `Send` bound on the stream. Unary waits belong in `.await`
   (`tokio::fs` and similar). A blocking call inside the `async fn` still
   stalls that connection's mux.

## Open choices (not blockers for starting phase 2)

- Exact crate package name on crates.io (workspace name can be `puroro-rpc`).
- Which HTTP/2 library backs the convenience feature.
- Exact header/trailer map type (`http::HeaderMap` vs thin owned map).

## Success criteria

- Design merged as the topic lock for allocator-aware gRPC.
- Implementation PRs respect the **per-phase merge bars** above (mock bump
  before claiming bump; test 11 before claiming bump-over-`h2`).
- User docs (DESIGN/README) state: tonic path = no custom alloc; companion =
  custom alloc with the matrix above (plan file is maintainer detail).
