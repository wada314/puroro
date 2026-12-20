# protoc-gen-puroro

`protoc` plugin that emits Rust for the [puroro](https://github.com/wada314/puroro) runtime.

**This is not an official Google product.** For production Rust protobuf code, use [`google-protobuf`](https://crates.io/crates/google-protobuf).

Install the binary and leave it on `PATH`. `cargo install` builds the `protoc-gen-puroro` executable:

```shell
cargo install protoc-gen-puroro
mkdir -p out
protoc --puroro_out=out -I . shelf.proto
```

`protoc` runs `protoc-gen-puroro` from `PATH` when it sees `--puroro_out`. The crate name in that `Cargo.toml`, the `name` value under `[package]`, is the string `generated` unless you pass `crate_name`. The diagram in the [puroro README](https://github.com/wada314/puroro/blob/master/README.md#generate-a-crate) shows protobuf `package demo` / `message Shelf` as `generated::demo::Shelf`.

### Cargo features

`default = []`. Stub generators are opt-in and can be enabled independently or together (when both are enabled, `--puroro_opt` decides which stubs to emit at runtime):

- `tonic` — emit tonic gRPC client/server stubs (pulls in `tonic-build` and captures the `tonic` version for generated manifests).
- `puroro-rpc` — emit experimental allocator-aware `puroro-rpc` stubs (`--puroro_opt=rpc=true`).

```shell
cargo install protoc-gen-puroro --features tonic
cargo install protoc-gen-puroro --features puroro-rpc
cargo install protoc-gen-puroro --features tonic,puroro-rpc
```

Without `--features tonic`, any `.proto` file containing `service` definitions returns a codegen error unless tonic emission is suppressed (for example, `--puroro_opt=tonic=false` or `--puroro_opt=tonic_client=false,tonic_server=false`). Passing `tonic=true`, `tonic_client=true`, or `tonic_server=true` explicitly also errors unless suppressed the same way.

Without `--features puroro-rpc`, passing `--puroro_opt=rpc=true` (or bare `rpc`) returns a codegen error unless later suppressed with `rpc=false`.

### Options (`--puroro_opt`)

Comma-separated `key=value` pairs:

| Option | Default | Meaning |
|---|---|---|
| `crate_name` | `generated` | `[package] name` in the generated `Cargo.toml` |
| `proto2_utf8` | `none` | proto2 string views: `none` → `&[u8]`, `verify` → `&str` |
| `tonic` | on when services exist | Emit `pub mod tonic` stubs + package glob re-exports (requires Cargo feature `tonic`); `false` suppresses |
| `tonic_client` | on | Emit `{service}_client` under `tonic` when `tonic` is on |
| `tonic_server` | on | Emit `{service}_server` under `tonic` when `tonic` is on |
| `rpc` | off | Emit `pub mod rpc` companion stubs + package globs (requires Cargo feature `puroro-rpc`); consumer must depend on `puroro-rpc` with feature `h2` (pair with `tonic=false` if built without `--features tonic`) |

The generate → depend → implement → call walkthrough for those stubs lives in the
[puroro README — gRPC stubs (tonic)](https://github.com/wada314/puroro/blob/master/README.md#grpc-stubs-tonic)
(and on docs.rs under [`puroro::tonic`](https://docs.rs/puroro/latest/puroro/tonic/index.html)).

## Build the plugin from a checkout

This is for people changing puroro. Other users stop at `cargo install`.

```shell
cargo build -p protoc-gen-puroro # add --features tonic and/or --features puroro-rpc for gRPC stub codegen
mkdir -p out
protoc --plugin=protoc-gen-puroro=$PWD/target/debug/protoc-gen-puroro --puroro_out=out -I . shelf.proto
```

Application code should not depend on this crate as a library. Depend on the generated crate. Runtime traits are that crate's `puroro` module.

## License

[Apache License 2.0](https://github.com/wada314/puroro/blob/master/LICENSE).
