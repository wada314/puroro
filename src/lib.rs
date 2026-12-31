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
//! - [`Lazy`] — field-level deferred parsing wrapper for `(puroro.child_parse) = LAZY`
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
//!   ([Allocator-aware companion](https://github.com/wada314/puroro/blob/master/README.md#allocator-aware-companion-experimental))
//!
//! Generated crates may opt into a `descriptors` feature that embeds a
//! `FileDescriptorSet` byte slice (`DESIGN.md` §3.1); that surface lives on
//! the generated crate, not here. Typed `google.protobuf` descriptor messages
//! and well-known types are the sibling **`puroro-types`** crate (this crate
//! does not depend on it).
//!
//! Generated messages expose proto fields as **inherent methods** on the concrete
//! type (`title()`, `title_mut()`, `clear_title()`, …). Explicit-presence and
//! oneof non-message getters return `Option<T>` when the effective default
//! equals `T::default()`, or [`Optional`] when a custom `[default = …]` differs
//! from `T::default()`. `IMPLICIT` fields (including open enums) return bare
//! `T`. Generated messages do not emit `has_*`. Codec helpers stay on
//! [`Message`] so proto names do not collide; call them via UFCS when needed
//! (`Message::validate(&msg)`).
//!
//! The composable field catalog and wire helpers live in the sibling
//! **`puroro-rt`** crate. Generated code depends on it and re-exports this
//! crate as `puroro` at the generated crate root. Application code that only
//! uses generated messages should not need to import `puroro-rt` directly.
//!
//! # Example
//!
//! ```ignore
//! use ::puroro::{Message, StringMut};
//!
//! let mut task = Task::decode(bytes.as_slice())?;
//! task.title_mut().push_str("hello");
//! assert_eq!(task.title(), Some("hello"));
//! let out = task.encode_to_vec();
//! # Ok::<(), puroro::DecodeError>(())
//! ```

mod bytes_mut;
pub mod error;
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

/// Allocator-aware string buffer used as element mutator target for `repeated string`.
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
