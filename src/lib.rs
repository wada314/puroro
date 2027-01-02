//! **puroro** — an experimental Protocol Buffers runtime for Rust.
//!
//! This is not an official Google product. Google publishes
//! [`google-protobuf`](https://crates.io/crates/google-protobuf); see the
//! [Rust reference](https://protobuf.dev/reference/rust/).
//! Do not use this crate in most cases. The crates.io and GitHub landing page
//! is the repository [`README`](https://github.com/wada314/puroro/blob/master/README.md).
//!
//! # Generated messages
//!
//! `protoc-gen-puroro` generates a standalone Rust crate that re-exports this
//! crate as `pub use ::puroro;` at its root. Application code imports runtime
//! traits and types through `<generated_crate>::puroro` and does not need to
//! depend on `puroro` or `puroro-rt` directly.
//!
//! Generated messages expose `.proto` fields as inherent methods—for example,
//! `title()`, `title_mut()`, and `clear_title()` for a field named `title`.
//! Fields that track explicit presence—editions fields by default, proto3
//! `optional`, and proto2 `optional` or `required`—and `oneof` non-message
//! variants return `Option<T>` when their effective protobuf default equals
//! `T::default()`, or [`Optional`] when a custom `[default = …]` differs from
//! `T::default()`; singular message fields return `Option<&M>` (or
//! `Option<&Lazy<M>>`). Implicit-presence fields—such as proto3 singular
//! scalars, strings, bytes, and open enums—return bare `T`. Generated messages
//! do not emit `has_*` methods; check presence with `.is_some()` or
//! `.is_none()` on the `Option` or [`Optional`] returned by the field getter,
//! or with [`OneofView::case`] on a `oneof` group. Codec and validation
//! helpers stay on [`Message`] so proto field names do not collide; call them
//! with fully qualified syntax when needed, such as `Message::validate(&msg)`.
//!
//! See [`generated_code`] for the complete mapping from `.proto` schemas to
//! generated Rust types, methods, constants, and custom options, or browse
//! [`puroro-types`](https://wada314.github.io/puroro/puroro_types/index.html)
//! for live rustdoc generated from `google/protobuf/*.proto`.
//!
//! # Runtime API
//!
//! - [`Message`] — encode, decode, merge, validate, unknown-field iteration,
//!   and [`Message::FULL_NAME`]
//! - [`Lazy`] — deferred-parsing wrapper for singular length-delimited message
//!   fields when enabled in a `.proto` schema
//! - [`Optional`] and [`HasDefault`] — explicit-presence and `oneof` accessors
//!   with a custom `[default = …]`
//! - [`StringMut`] and [`BytesMut`] — singular `string` and `bytes` mutators
//! - [`MapRef`] and [`MapMut`] — map field views and mutators
//! - [`RepeatedContainerMut`], [`RepeatedStringMut`], and [`RepeatedBytesMut`]
//!   — repeated field mutators
//! - [`OneofView`] and [`OneofViewMut`] — `oneof` group views
//! - [`DecodeError`], [`UnknownField`], [`UnknownPayload`], and [`WireType`]
//!
//! # Optional features and sibling crates
//!
//! - Cargo feature `tonic` enables `puroro::tonic`, a `tonic::codec::Codec`
//!   adapter. See
//!   [gRPC stubs (tonic)](https://github.com/wada314/puroro/blob/master/README.md#grpc-stubs-tonic)
//!   in the repository README for service stub codegen and usage.
//! - The experimental sibling **`puroro-rpc`** crate provides allocator-aware
//!   gRPC; see
//!   [Allocator-aware gRPC with `puroro-rpc`](https://github.com/wada314/puroro/blob/master/README.md#allocator-aware-grpc-with-puroro-rpc-experimental).
//! - Generated crates offer an opt-in `descriptors` Cargo feature that embeds
//!   an encoded `FileDescriptorSet` byte slice; see
//!   [Embedded descriptors](https://github.com/wada314/puroro/blob/master/README.md#embedded-descriptors).
//! - Typed `google.protobuf` descriptor messages and well-known types live in
//!   the sibling **`puroro-types`** crate.
//!
//! # Example
//!
//! ```ignore
//! // Assuming `my_proto` was generated from `package example; message Task { string title = 1; }`
//! // and `bytes: Vec<u8>` holds an encoded `Task`:
//! use my_proto::example::Task;
//! use my_proto::puroro::{Message, StringMut};
//!
//! let mut task: Task = Task::decode(bytes.as_slice())?;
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
/// [`RepeatedStringMut`], `string` map values, and singular `string` fields
/// configured with `(puroro.string_layout) = STRING_LAYOUT_HEAP` in
/// `puroro/options.proto`.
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
