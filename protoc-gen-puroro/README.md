# protoc-gen-puroro

`protoc` plugin that emits Rust for the [puroro](https://github.com/wada314/puroro) runtime. Application code should not depend on this crate as a library; depend on the generated crate and import runtime traits from its `puroro` module.

**This is not an official Google product.** For production Rust protobuf code, use [`google-protobuf`](https://crates.io/crates/google-protobuf).

Install the binary and leave it on `PATH`. `cargo install` builds the `protoc-gen-puroro` executable:

```shell
cargo install protoc-gen-puroro
mkdir -p out
protoc --puroro_out=out -I . shelf.proto
```

`protoc` runs `protoc-gen-puroro` from `PATH` when it sees `--puroro_out`. Omitting `crate_name` sets `[package] name` in the generated `Cargo.toml` to `generated`, so `package demo` / `message Shelf` becomes `generated::demo::Shelf`. Passing `--puroro_opt=crate_name=bookstore`, as in the [puroro README](https://github.com/wada314/puroro/blob/master/README.md#generate-a-crate), produces `bookstore::demo::Shelf`.

## Cargo features

`default = []`. Stub generators are opt-in and can be enabled independently or together. When both are enabled, `--puroro_opt` decides which stubs to emit at runtime:

- `tonic` — emits `tonic` gRPC client and server stubs. Enabling this feature pulls in `tonic-build` and captures the `tonic` version for generated manifests.
- `puroro-rpc` — emits experimental allocator-aware `puroro-rpc` stubs when requested via `--puroro_opt=rpc=true`, `rpc_client=true`, or `rpc_server=true`.

```shell
cargo install protoc-gen-puroro --features tonic
cargo install protoc-gen-puroro --features puroro-rpc
cargo install protoc-gen-puroro --features tonic,puroro-rpc
```

Without `--features tonic`, any `.proto` file containing `service` definitions returns a codegen error unless `tonic` emission is suppressed, for example with `--puroro_opt=tonic=false` or `--puroro_opt=tonic_client=false,tonic_server=false`. Passing `tonic=true`, `tonic_client=true`, or `tonic_server=true` explicitly also errors unless suppressed the same way.

Without `--features puroro-rpc`, passing `--puroro_opt=rpc=true`, bare `rpc`, `rpc_client=true`, or `rpc_server=true` returns a codegen error unless suppressed, for example with `rpc=false` or `rpc_client=false,rpc_server=false`.

## Options (`--puroro_opt`)

Comma-separated `key=value` pairs:

| Option | Default | Meaning |
|---|---|---|
| `crate_name` | `generated` | `[package] name` in the generated `Cargo.toml` |
| `proto2_utf8` | `none` | proto2 string views: `none` → `&[u8]`, `verify` → `&str` |
| `tonic` | on when services exist | Emit `pub mod tonic` stubs + package glob re-exports; `false` suppresses |
| `tonic_client` | on | Emit `{service}_client` under `tonic` when `tonic` is on |
| `tonic_server` | on | Emit `{service}_server` under `tonic` when `tonic` is on |
| `rpc` | off | Emit `pub mod rpc` (`puroro-rpc`) stubs + package globs; `false` suppresses |
| `rpc_client` | follows `rpc` (`false` if `rpc` unset) | Emit `{service}_client` under `rpc` (gated on generated feature `rpc-h2`) |
| `rpc_server` | follows `rpc` (`false` if `rpc` unset) | Emit `{service}_server` under `rpc` (gated on generated feature `rpc`) |

Notes:
- `tonic` requires Cargo feature `tonic`. The generated `tonic` dependency uses `default-features = false` with `codegen` + `transport`, or `codegen` only when `tonic_client=false`.
- `rpc` requires Cargo feature `puroro-rpc`. Bare `rpc` is shorthand for `rpc=true`. Setting `rpc=false` suppresses `puroro-rpc` stubs even if `rpc_client` or `rpc_server` is set. Pair with `tonic=false` when the plugin was built without `--features tonic`.
- Generated feature `rpc-h2` enables `puroro-rpc/h2`; generated feature `rpc` has no `h2` or `tokio` dependency.

Generated `Cargo.toml` feature layout for `puroro-rpc`:
- Both client and server (`rpc=true`): `rpc = ["dep:puroro-rpc"]` gates server traits and `{Service}Server` without pulling in `h2` or `tokio`; `rpc-h2 = ["rpc", "puroro-rpc/h2"]` gates `{service}_client`.
- Server only (`rpc=true,rpc_client=false` or `rpc_server=true`): only `rpc = ["dep:puroro-rpc"]` is emitted, with no `rpc-h2` feature.
- Client only (`rpc=true,rpc_server=false` or `rpc_client=true`): only `rpc-h2 = ["dep:puroro-rpc", "puroro-rpc/h2"]` is emitted, and `pub mod rpc` and its globs are gated on `rpc-h2`.
- Until `puroro-rpc` is published on crates.io, `puroro-rpc` is pulled from git at `https://github.com/wada314/puroro`. Add `[patch.crates-io]` for `puroro` and `puroro-rt` matching that `rev` or `tag` so Cargo resolves a single copy of `puroro`. When using a local checkout, also add `[patch."https://github.com/wada314/puroro"]` for `puroro-rpc`, as noted in the comment in the generated `Cargo.toml`.

The generate → depend → implement → call walkthroughs live in the root `puroro` README:
- [gRPC stubs (tonic)](https://github.com/wada314/puroro/blob/master/README.md#grpc-stubs-tonic) (and on docs.rs under [`puroro::tonic`](https://docs.rs/puroro/latest/puroro/tonic/index.html))
- [Allocator-aware gRPC with `puroro-rpc` (experimental)](https://github.com/wada314/puroro/blob/master/README.md#allocator-aware-grpc-with-puroro-rpc-experimental) (and [`puroro-rpc/README.md`](https://github.com/wada314/puroro/blob/master/puroro-rpc/README.md))

## Build the plugin from a checkout

This is for people changing puroro. Other users stop at `cargo install`.

```shell
cargo build -p protoc-gen-puroro # add --features tonic and/or --features puroro-rpc for gRPC stub codegen
mkdir -p out
protoc --plugin=protoc-gen-puroro=$PWD/target/debug/protoc-gen-puroro --puroro_out=out -I . shelf.proto
```

## License

[Apache License 2.0](https://github.com/wada314/puroro/blob/master/LICENSE).
