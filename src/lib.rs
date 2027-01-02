//! **puroro** — an experimental Protocol Buffers runtime for Rust.
//!
//! This is not an official Google product. Google publishes
//! [`google-protobuf`](https://crates.io/crates/google-protobuf)
//! ([Rust reference](https://protobuf.dev/reference/rust/)).
//! Do not use this crate in most cases. The crates.io / GitHub landing page
//! is the repository [`README`](https://github.com/wada314/puroro/blob/master/README.md).
//!
//! This crate is the public API shared by library users and generated
//! message code:
//!
//! - [`Message`] — encode / decode / merge / validate / unknown fields /
//!   [`Message::FULL_NAME`]
//! - [`Lazy`] — deferred-parsing wrapper for nested message fields when
//!   explicitly specified per field in a protobuf message
//! - [`Optional`] / [`HasDefault`] — explicit-presence / oneof accessors with
//!   a custom `[default = …]` (other explicit fields return `Option<T>`, and
//!   `IMPLICIT` fields including open enums return bare `T`)
//! - [`StringMut`] / [`BytesMut`] — singular `string` / `bytes` mutators
//! - [`MapRef`] / [`MapMut`], [`RepeatedContainerMut`] / [`RepeatedStringMut`] /
//!   [`RepeatedBytesMut`] — map and repeated mutators
//! - [`OneofView`] / [`OneofViewMut`] — oneof group views
//! - [`DecodeError`], [`UnknownField`], [`WireType`]
//! - Cargo feature `tonic` — optional `puroro::tonic` module (`tonic::codec::Codec`
//!   adapter). Service stub codegen and the user walkthrough live in the
//!   [gRPC stubs (tonic)](https://github.com/wada314/puroro/blob/master/README.md#grpc-stubs-tonic)
//!   section of the repository README. For allocator-aware gRPC (including
//!   `&Bump`), see the experimental sibling **`puroro-rpc`** crate
//!   ([Allocator-aware gRPC with `puroro-rpc`](https://github.com/wada314/puroro/blob/master/README.md#allocator-aware-grpc-with-puroro-rpc-experimental))
//!
//! Generated crates also offer an opt-in `descriptors` Cargo feature that
//! embeds an encoded `FileDescriptorSet` byte slice; see the
//! [Embedded descriptors](https://github.com/wada314/puroro/blob/master/README.md#embedded-descriptors)
//! section of the repository README for a concrete example. Typed
//! `google.protobuf` descriptor messages and well-known types live in the
//! sibling **`puroro-types`** crate (this crate does not depend on it).
//!
//! Generated messages expose proto fields as **inherent methods** on the concrete
//! type (`title()`, `title_mut()`, `clear_title()`, …). Explicit-presence and
//! oneof non-message getters return `Option<T>` when the effective default
//! equals `T::default()`, or [`Optional`] when a custom `[default = …]` differs
//! from `T::default()`. `IMPLICIT` fields (including open enums) return bare
//! `T`. Generated messages do not emit `has_*`. Codec helpers stay on
//! [`Message`] so proto names do not collide; call them with fully qualified
//! syntax when needed, such as `Message::validate(&msg)`.
//!
//! See [`generated_code`] for the complete mapping from `.proto` schemas to
//! generated Rust types, methods, constants, and custom options, or browse
//! [`puroro-types`](https://wada314.github.io/puroro/puroro_types/index.html)
//! for live rustdoc generated from `google/protobuf/*.proto`.
//!
//! Internal field storage types and wire-format helpers used by generated code
//! live in the sibling **`puroro-rt`** crate. Generated code depends on it and
//! re-exports this crate as `puroro` at the generated crate root. Application
//! code that only uses generated messages should not need to import `puroro-rt`
//! directly.
//!
//! # Example
//!
//! ```ignore
//! // Assuming `my_proto` was generated from a schema defining `package example; message Task`:
//! use my_proto::example::Task;
//! use my_proto::puroro::{Message, StringMut};
//!
//! let mut task = Task::decode(bytes.as_slice())?;
//! task.title_mut().push_str("hello");
//! assert_eq!(task.title(), Some("hello"));
//! let out = task.encode_to_vec();
//! # Ok::<(), my_proto::puroro::DecodeError>(())
//! ```

mod bytes_mut;
pub mod error;
#[cfg(doc)]
#[doc = include_str!("../docs/generated-code.md")]
pub mod generated_code {}
pub mod lazy;
pub mod map;
pub mod message;
pub mod oneof;
pub mod optional;
mod protobuf_error;
pub mod repeated;
pub mod scoped_buf;
mod string_mut;
#[cfg(feature = "tonic")]
pub mod tonic;
pub mod unknown;
pub mod wire_type;

/// Allocator-aware UTF-8 string buffer used by [`StringMut::set_string`],
/// [`RepeatedStringMut`], heap-layout singular `string` fields, and `string`
/// map values.
pub use ::unmanaged::String;
pub use bytes_mut::BytesMut;
pub use error::DecodeError;
pub use lazy::Lazy;
pub use map::{MapMut, MapRef};
pub use message::{Message, RECURSION_LIMIT};
pub use oneof::{OneofView, OneofViewMut};
pub use optional::{HasDefault, Optional};
pub use repeated::{RepeatedBytesMut, RepeatedContainerMut, RepeatedStringMut};
pub use scoped_buf::{DecodeBuf, LimitGuard, ScopedBuf};
pub use string_mut::StringMut;
pub use unknown::{UnknownField, UnknownPayload};
pub use wire_type::WireType;
