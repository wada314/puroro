# puroro-rt

Internal runtime crate that `protoc-gen-puroro` output calls directly (`::puroro_rt::…`). `protoc-gen-puroro` adds `puroro-rt` automatically to each generated crate's `Cargo.toml`. Application crates should not depend on or import `puroro-rt` directly; depend only on the generated crate and import runtime traits from `<generated_crate>::puroro`. See the [`puroro`](https://github.com/wada314/puroro) repository README for usage instructions.

**This is not an official Google product.** For production Rust protobuf code, use [`google-protobuf`](https://crates.io/crates/google-protobuf).

## License

[Apache License 2.0](https://github.com/wada314/puroro/blob/master/LICENSE).
