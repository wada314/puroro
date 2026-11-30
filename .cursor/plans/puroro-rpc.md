# puroro-rpc — allocator-aware gRPC companion

Status: **design locked for implementation** (no code in this slice).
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
- The first-class I/O surface is a **minimal HTTP/2-facing trait** (only what
  gRPC touches). IP/`Uri` + a concrete h2 library are a convenience wrapper
  behind a Cargo feature.

## Non-goals (v1)

- Replacing or extending tonic-build stubs with custom `A`.
- Full HTTP/2 feature surface in the abstract trait (SETTINGS knobs, push,
  priorities, etc.).
- Matching the entire tonic middleware / interceptor ecosystem.
- Lazy message types (`NameLazy`) as RPC payloads.
- gRPC-Web / gRPC-Gateway.
- Client streaming / bidi in the first implementation slice (design must not
  preclude them; unary + server-streaming are the v1 prove-out).

## Layering

```text
┌──────────────────────────────────────────────────────────────┐
│ Convenience (feature `h2` or similar)                        │
│   Server::serve(SocketAddr) / Client::connect(Uri)           │
│   Assumes a chosen HTTP/2 stack (e.g. hyper/h2)              │
└────────────────────────────┬─────────────────────────────────┘
                             │ builds impls of ↓
┌────────────────────────────▼─────────────────────────────────┐
│ First-class transport surface (no concrete h2 crate)         │
│   Traits for “what gRPC touches”: path, headers, body bytes  │
│   Server accept / Client open-stream                         │
└────────────────────────────┬─────────────────────────────────┘
                             │
┌────────────────────────────▼─────────────────────────────────┐
│ gRPC + puroro                                                │
│   Framing, dispatch, Request/Response wrappers               │
│   Decode with AReq, handler, encode with AResp               │
│   Generated service traits (plugin feature, separate from    │
│   `tonic`)                                                   │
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

Generated trait (plugin feature e.g. `rpc`, distinct from `tonic`):

```rust
pub trait Greeter<AReq, AResp = AReq>
where
    AReq: Allocator + Clone,
    AResp: Allocator + Clone,
{
    fn say_hello(
        &self,
        request: Request<HelloRequest<AReq>>,
    ) -> Result<Response<HelloReply<AResp>>, Status>;
}
```

`Request<M>` carries metadata + `alloc() -> M::Alloc` (the `AReq` used to
decode) + `into_inner() -> M`. Handlers build responses with any `AResp`
(`HelloReply::new_in(...)` / `HelloReply::new()` for Global).

Async variant (if offered in v1): same shape with a future that is **not**
bound by `Send` by default.

### Server startup (convenience)

```rust
Server::builder()
    .request_allocator(Global)
    .add_service(MyGreeter)
    .serve("0.0.0.0:50051".parse()?)
    .await?;
```

### Server startup (first-class transport)

```rust
Server::builder()
    .request_allocator(Global)
    .add_service(MyGreeter)
    .serve_http2(incoming)  // Incoming: first-class accept/stream trait
    .await?;
```

### Client (convenience)

```rust
let mut client = GreeterClient::connect("http://127.0.0.1:50051").await?;
// response allocator configured on connect_in / with_response_allocator
let mut req = HelloRequest::new_in(Global);
req.name_mut().push_str("world");
let reply = client.say_hello(Request::new(req)).await?.into_inner();
```

Client destination for the convenience layer is a `Uri` / endpoint string
(scheme required). `SocketAddr` alone is sugar that expands to `http://{addr}`.

## First-class HTTP/2-facing traits (sketch)

Exact names TBD at implementation; surface area is intentionally small:

- **Incoming (server):** next stream with `:path`, headers, request body as
  byte chunks/`Bytes`; API to write response headers + body.
- **Outgoing (client):** open a stream with path + headers; write request body;
  read response headers + body.
- Errors mappable to gRPC `Status` / transport error.

Out of trait: connection preface details, flow-control tuning, TLS, listener
bind. Those live in the convenience `h2` feature implementation.

Prefer generics in the gRPC core (`S: Http2Incoming`) with a boxed/erased
convenience for dyn where object safety allows. Do not pull `hyper`/`h2` into
the default dependency set of the core crate.

## Codegen

- New generated modules (names TBD, must not collide with tonic’s
  `{service}_client` / `{service}_server` — e.g. distinct suffix or feature
  gated exclusive emit).
- Feature on generated crate separate from `tonic` (e.g. `rpc`).
- Emit traits generic over `AReq` / `AResp`; path registration metadata for
  the companion dispatcher.
- Do not use tonic-build for this path.

## Crate layout (proposal)

| Crate | Role |
|---|---|
| `puroro-rpc` (name TBD) | Core: framing, `Request`/`Response`/`Status`, transport traits, server/client over those traits |
| `puroro-rpc` feature `h2` | Concrete dial/listen using chosen HTTP/2 stack |
| `protoc-gen-puroro` | Emit `rpc` stubs when opted in |
| `puroro` | Unchanged tonic easy path |

Keep `puroro` free of a hard dependency on the new stack.

## Testing requirements (mandatory)

Implementation must land **automated tests** that prove both Global and bumpalo
paths. Design is not done until this matrix is green.

### Unit / component (no real TCP)

1. **Framing round-trip** — encode/decode gRPC length-prefixed messages with
   puroro payloads under `Global`.
2. **Unary dispatch in-memory** — mock first-class stream traits; call a
   generated (or hand-written mirror) `Greeter<Global, Global>` handler;
   assert response bytes.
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
   future must **not** need `Send` to type-check against the core server API.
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

- Core matrix (1–9): `puroro-rpc` tests (+ optional `bumpalo` dev-dependency).
- Loopback (10–12): same crate under `h2` feature, or a codegen-tests fixture
  `grpc_helloworld_rpc` with `--features rpc`.
- trybuild negatives live next to the core API that claims `!Send` support.

Minimum bar to merge the first implementation PR: **tests 1–6, 8, 10, 13**.
Tests 7, 9, 11 are required before advertising bump + multi-thread convenience
as supported; 12 when streaming ships.

## Implementation phases

1. **Design** (this document) — lock API layering + allocator/test matrix.
2. **Core unary over mock transport** — traits + framing + `Request`/`Response`
   + hand-written Greeter; tests 1–6, 8.
3. **Codegen `rpc` feature** — emit traits; fixture wired to mock or in-process.
4. **Convenience `h2`** — `serve` / `connect`; tests 10–11.
5. **Server-streaming** — extend traits + tests 12.
6. **Docs** — README / DESIGN user-facing notes; tonic section stays “no custom
   alloc on tonic stubs”.

## Decisions locked

1. tonic stubs unchanged (`Global` only); companion is separate.
2. `AReq` and `AResp` are independent `Allocator + Clone` parameters.
3. First-class connection target = minimal gRPC-facing HTTP/2 stream traits;
   IP/`Uri` APIs wrap a concrete library behind a feature.
4. `Send` / `Sync` are properties of chosen `A` + runtime mode, not mandatory
   bounds on the core companion API.
5. bumpalo is supported as `A = &Bump` on worker-pinned / current-thread
   execution; proved by the mandatory test matrix above.
6. Builder may take generic allocator arguments (type-state); factories at
   init, not per user-facing RPC invoke.

## Open choices (resolve at implementation, not blockers for this design)

- Final crate / feature / generated module names.
- Sync-only handlers vs async-without-`Send` in v1.
- Which HTTP/2 library backs the convenience feature.
- Exact header map type on the transport trait (own thin map vs `http::HeaderMap`).

## Success criteria

- Design reviewed/merged as the topic lock for allocator-aware gRPC.
- First implementation PR does not ship without the **minimum bar** tests
  (1–6, 8, 10, 13) covering Global and bumpalo as specified.
- User docs state clearly: tonic path = no custom alloc; `puroro-rpc` path =
  custom alloc with the matrix above.
