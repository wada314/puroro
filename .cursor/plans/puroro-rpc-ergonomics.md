# puroro-rpc — ergonomics follow-up checklist

Companion task list for [`puroro-rpc.md`](puroro-rpc.md). Captures small,
self-contained API and codegen ergonomics improvements so coding agents can
implement them as independent, parallel PRs.

## Constraints (apply to every item)

- Preserve the allocator-first design: never add `Send`, `Sync`, or `'static`
  bounds where `&Bump` / current-thread execution is supported.
- Follow `puroro` code style: `crate::` / `self::` for same-crate paths, leading
  `::` for external paths, English comments, simple `#ident` interpolations in
  `quote!`.
- Verification bar for each PR:
  ```sh
  cargo fmt --all -- --check
  cargo test -p puroro-rpc
  cargo test -p puroro-rpc --features h2
  cargo test -p puroro-codegen-tests --features rpc   # when codegen or public API used by fixtures changes
  cargo clippy --all-targets --workspace \
    --exclude puroro-codegen-tests --exclude puroro-types --exclude puroro-benches --exclude address-view-spike \
    -- -D warnings
  RUSTDOCFLAGS='-D warnings' cargo doc --no-deps -p puroro-rpc --features h2 -p protoc-gen-puroro
  ```

## Completed (merged on `master`)

- **1.1 (#204):** `#[derive(Clone, Debug)]` on `h2::Channel`, generated
  `{Service}Client`, and generated `{Service}Server`.
- **1.2 (#205):** Relaxed unnecessary `Resp: Send + 'static` / `Resp::Alloc: Send + 'static`
  bounds on `Channel::call_server_streaming`, `Channel::call_bidi`, and
  generated streaming client methods.
- **1.3 (#206):** Added `Streaming::alloc()`, generalized `Request::alloc()` via
  sealed `RequestBody`, and renamed `Request::message` field / constructor args
  to `body`.
- **1.4 (#207):** Added `Streaming::message(&mut self) -> Result<Option<M>, Status>`
  so callers do not need `futures::StreamExt` or pinning.

---

## Remaining items

### E1. Generated `{Service}Client` ergonomics

- **Problem:** Callers must write `Channel::connect(uri).await?` followed by
  `GreeterClient::new(channel)`, cannot configure `max_decoding_message_size` on
  the generated client, and have no `get_mut()` accessor.
- **Primary files:**
  - `protoc-gen-puroro/src/emit/service_rpc.rs`
  - `puroro-codegen-tests/fixtures/grpc_helloworld/test.rs`
- **Changes:**
  - Emit `pub async fn connect(uri: impl ::core::convert::TryInto<::http::Uri, Error: ::core::convert::Into<::puroro_rpc::h2::H2Error>>) -> Result<Self, ::puroro_rpc::h2::H2Error>`
    (or expose a helper on `Channel` / `puroro_rpc::h2` so generated crates do
    not need a direct `http` dependency — **verify** whether generated crates
    depend on `http`; prefer delegating through a trait/bound re-exported by
    `puroro_rpc::h2` if `http` is not in generated manifests).
  - Emit `pub fn max_decoding_message_size(mut self, limit: usize) -> Self`
    delegating to `Channel::max_decoding_message_size`.
  - Emit `pub fn get_mut(&mut self) -> &mut ::puroro_rpc::h2::Channel`.
  - Optional (coordinate with **E3**): once `From<T> for Request<T>` lands,
    consider accepting `impl ::core::convert::Into<::puroro_rpc::Request<...>>`
    on unary / server-streaming client methods (verify type inference with
    `Request::new(...)` and bare messages before committing).
- **Tests:** Exercise `GreeterClient::connect(...)`, `max_decoding_message_size`,
  and `get_mut()` in `puroro-codegen-tests/fixtures/grpc_helloworld/test.rs`.

### E2. `Status` convenience constructors and `is_ok()`

- **Problem:** `Status` only provides `Status::new(code, msg)` and
  `Status::ok()`, making error returns in handlers verbose compared to tonic.
- **Primary files:**
  - `puroro-rpc/src/status.rs`
- **Changes:**
  - Add `pub fn is_ok(&self) -> bool { self.code == Code::Ok }`.
  - Add tonic-compatible constructors for every non-OK canonical `Code`:
    `cancelled`, `unknown`, `invalid_argument`, `deadline_exceeded`,
    `not_found`, `already_exists`, `permission_denied`, `resource_exhausted`,
    `failed_precondition`, `aborted`, `out_of_range`, `unimplemented`,
    `internal`, `unavailable`, `data_loss`, `unauthenticated` — each taking
    `message: impl Into<String>`.
- **Tests:** Unit tests in `puroro-rpc/src/status.rs` asserting code, message,
  and `is_ok()` for `ok()` and every constructor.

### E3. `Request` / `Response` symmetry and zero-copy decomposition

- **Problem:** Neither `Request<T>` nor `Response<T>` has `into_parts(self)`
  despite having `from_parts`, forcing internal callers (`h2/call.rs`) to clone
  `Metadata` before `into_inner()`. Accessor sets are also asymmetric
  (`Response` lacks `get_mut`; `Request` lacks `body` / `body_mut` / `into_body`).
- **Primary files:**
  - `puroro-rpc/src/request.rs`
  - `puroro-rpc/src/response.rs`
  - `puroro-rpc/src/h2/call.rs`
- **Changes:**
  - Add `into_parts(self) -> (Metadata, T)` to both `Request<T>` and
    `Response<T>`.
  - Add `body(&self)`, `body_mut(&mut self)`, `into_body(self)` aliases on
    `Request<T>`, and `get_mut(&mut self)` on `Response<T>`.
  - Add `map<U>(self, f: impl FnOnce(T) -> U) -> Request<U>` / `Response<U>`.
  - Implement `From<T>` for `Request<T>` and `Response<T>`.
  - Replace `request.metadata().clone()` + `request.into_inner()` in
    `puroro-rpc/src/h2/call.rs` with `let (metadata, ...) = request.into_parts();`.
- **Tests:** Unit tests for `into_parts`, `map`, `From`, and symmetric
  accessors (including with `&Bump` messages).

### E4. `Metadata` helper methods

- **Problem:** `Metadata` only wraps `insert`, `insert_str`, and `get`, forcing
  callers into `as_header_map()` / direct `http` crate types for common
  operations.
- **Primary files:**
  - `puroro-rpc/src/metadata.rs`
- **Changes:**
  - Add `get_str(&self, name: &str) -> Option<&str>` (returns `None` if absent
    or non-UTF-8/non-ASCII `HeaderValue`).
  - Add `append(&mut self, name: HeaderName, value: HeaderValue)` and
    `append_str(&mut self, name: &str, value: &str) -> Result<(), InvalidMetadata>`.
  - Add `remove(&mut self, name: &str) -> Option<HeaderValue>`.
  - Add `contains_key(&self, name: &str) -> bool`, `len(&self) -> usize`, and
    `is_empty(&self) -> bool`.
- **Tests:** Unit tests in `puroro-rpc/src/metadata.rs` covering multi-value
  `append_str`, `get_str` (valid & non-UTF-8), `remove`, `len`, `is_empty`,
  `contains_key`, and invalid header rejection.

### E5. `Server::builder()` convenience and multi-service registration

Can be split into two PRs (**E5a** first, then **E5b**):

- **E5a — `Global` shortcut / flexible builder:**
  - **Primary files:** `puroro-rpc/src/server.rs`
  - **Changes:** Add a `Global` convenience constructor (e.g.
    `Server::new(service)` returning `Server<Global, S>`, or allowing
    `Builder::add_service` without forcing `request_allocator(Global)` first).
    Keep `Server::builder().request_allocator(A).add_service(S).build()` working
    unchanged.
  - **Tests:** Unit test in `puroro-rpc/tests/unary_alloc.rs`.

- **E5b — Multi-service routing (`add_service` chaining):**
  - **Primary files:** `puroro-rpc/src/server.rs`, `puroro-rpc/src/service.rs`,
    `protoc-gen-puroro/src/emit/service_rpc.rs`
  - **Problem:** `Builder::add_service` is only implemented on `Builder<AReq, ()>`,
    so a single `Server` can only host one service.
  - **Changes:** Add path-matching support on `RoutedService` (e.g., a defaulted
    or required `handles_path(&self, path: &str) -> bool`, or a generated
    `SERVICE_NAME` / path match) and a zero-erasure combinator (e.g.
    `Chain<S1, S2>` implementing `RoutedService<AReq>` + `Clone` when both are
    `Clone`) so `Builder<AReq, S>::add_service<S2>(...) -> Builder<AReq, Chain<S, S2>>`
    works without `dyn` erasure or `Send` bounds.
  - **Tests:** Multi-service dispatch tests in `puroro-rpc` (Global and `&Bump`)
    and `puroro-codegen-tests` (two services in one server, unknown path still
    returns `Unimplemented`).

### E6. `h2` server lifecycle and generic I/O

- **Problem:** `h2::serve_h2(server, addr)` binds internally and loops forever,
  so callers cannot bind `:0` to inspect `local_addr()`, trigger graceful
  shutdown, or serve over non-TCP `AsyncRead + AsyncWrite` transports (TLS,
  Unix domain sockets, `tokio::io::duplex`) even though `conn_mux::run` is
  already generic over `T: AsyncRead + AsyncWrite + Unpin`.
- **Primary files:**
  - `puroro-rpc/src/h2.rs`
  - `puroro-rpc/src/h2/server.rs`
  - `puroro-rpc/src/h2/conn_mux.rs`
- **Changes:**
  - Expose `pub async fn serve_h2_io<AReq, S, T>(server: &Server<AReq, S>, io: T) -> Result<(), H2Error>`
    where `T: AsyncRead + AsyncWrite + Unpin` (delegate `serve_h2_connection` to
    it).
  - Expose `serve_h2_listener` (accepting a pre-bound `TcpListener`) and/or
    `serve_h2_with_shutdown` (taking a `Future<Output = ()>` shutdown signal).
  - Keep `!Send` support intact on `serve_h2_io` / `serve_h2_connection`.
- **Tests:** Loopback tests in `puroro-rpc/tests/` covering `tokio::io::duplex`
  (Global and `&Bump`) and clean exit on shutdown signal.

### E7. Rust keyword escaping in generated RPC service/method names

- **Problem:** `protoc-gen-puroro/src/emit/service_rpc.rs` builds method idents
  via `format_ident!("{}", to_snake_case(method.name()))` without calling
  `escape_ident`, so proto methods like `rpc Match(...)` or `rpc Type(...)`
  produce invalid Rust identifiers.
- **Primary files:**
  - `protoc-gen-puroro/src/emit/service_rpc.rs`
  - `puroro-codegen-tests` (fixture or unit test in `protoc-gen-puroro`)
- **Changes:**
  - Route generated method / module / type identifiers through `escape_ident`
    (matching the rest of `protoc-gen-puroro/src/emit/`).
  - Keep wire gRPC path strings (`/{package}.{Service}/{Method}`) unescaped.
- **Tests:** Codegen test with keyword RPC method names (e.g. `Match`, `Type`,
  `Async`) verifying both compilation and gRPC path dispatch.

### E8. Stale doc comment cleanup

- **Problem:** Two module docstrings still reflect pre-async / pre-rename states.
- **Primary files:**
  - `puroro-rpc/src/unary.rs` (line 1: `//! Synchronous unary invoke ...` ->
    async unary invoke)
  - `puroro-rpc/src/service.rs` (line 22: `{service}_rpc::{Service}Server` ->
    `rpc::{service}_server::{Service}Server`)
- **Tests:** `RUSTDOCFLAGS='-D warnings' cargo doc --no-deps -p puroro-rpc --features h2`.

---

## Parallelization and file-conflict matrix

Items in the **fully disjoint** group touch completely separate files and can be
implemented and merged in parallel with zero merge conflicts:

| Group | Items | Touched files |
|---|---|---|
| Fully disjoint (run in parallel freely) | **E2**, **E3**, **E4**, **E6**, **E8** | `status.rs` / `request.rs`+`response.rs`+`h2/call.rs` / `metadata.rs` / `h2.rs`+`h2/server.rs`+`h2/conn_mux.rs` / `unary.rs`+`service.rs` |
| Disjoint from above (1 file) | **E5a** | `server.rs` |
| Shared codegen (`service_rpc.rs`) | **E1**, **E7**, **E5b** | All touch `protoc-gen-puroro/src/emit/service_rpc.rs` (and **E5b** also touches `server.rs` + `service.rs`). Implement sequentially or rebase after the first lands. |
