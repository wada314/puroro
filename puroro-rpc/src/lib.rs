//! Allocator-aware gRPC companion for puroro.
//!
//! This crate exists because tonic stubs cannot carry a custom message
//! allocator (`A`). Here request and response allocators (`AReq` / `AResp`) are
//! independent `Allocator + Clone` parameters — including `!Send` arenas such
//! as `&Bump`. For long-lived HTTP/2 connections, [`RequestAllocProvider`]
//! with [`LocalArenaPool`] or [`ArenaPool`] checks out an exclusive arena per
//! RPC and resets/returns it when the RPC finishes or is dropped.
//!
//! Application-facing types live at the crate root: [`Request`] / [`Response`] /
//! [`Status`] / [`Code`] / [`Metadata`] / [`InvalidMetadata`], [`Streaming`] /
//! [`Stream`], [`Server`] / [`ServerBuilder`] / [`ServerRouter`],
//! [`DEFAULT_MAX_DECODING_MESSAGE_SIZE`], [`DEFAULT_MAX_ENCODING_MESSAGE_SIZE`],
//! and the arena pool types above.
//! Handlers are async and futures/streams are not required to be `Send`.
//! Unary and client-streaming return one [`Response`] (client-streaming takes a
//! request [`Streaming`]); server-streaming and bidi return
//! [`Response`]`<`[`Stream`]`>`.
//!
//! Lower-level plumbing is organized into submodules:
//! - [`codegen`] — generated-code and router dispatch traits
//!   ([`codegen::Service`], [`codegen::DynService`],
//!   [`codegen::DynScopedService`], [`codegen::DispatchService`]),
//!   [`codegen::ResponseAlloc`] / [`codegen::SameAsRequest`] /
//!   [`codegen::FixedAlloc`], `invoke_*` helpers, and [`codegen::RequestBody`].
//! - [`transport`] — custom-transport, framing, and buffered mock helpers
//!   ([`transport::ResponseWriter`], [`transport::ByteChunkSender`] /
//!   [`transport::ByteChunkStream`], [`transport::BufferedIncoming`],
//!   [`transport::CallOutcome`], `encode_frame` / `try_encode_frame` /
//!   `decode_frame*` / [`transport::FrameError`]). Drive open streams through
//!   [`Server::dispatch`].
//! - Feature `h2` — convenience HTTP/2 client/server adapter (`puroro_rpc::h2`,
//!   including `serve*`, `serve_listener*`, `serve_io*`, `serve_connection*`,
//!   `Channel`, `BidiSender` / `TypedBidiSender` / `BidiRequest` /
//!   `BidiResponse`, and `H2Error` / `Error`).
//!
//! Start servers via [`Server::new`] or [`Server::builder`]. Prefer tonic if
//! you only need `Global`.

#![forbid(unsafe_code)]

pub mod codegen;
pub mod transport;

#[cfg(feature = "h2")]
pub mod h2;

pub use crate::alloc_pool::{
    ArenaLease, ArenaPool, BorrowedAlloc, DEFAULT_MAX_RETAINED_ARENAS, LocalArenaLease,
    LocalArenaPool, RequestAllocFamily, RequestAllocProvider,
};
pub use crate::frame::{DEFAULT_MAX_DECODING_MESSAGE_SIZE, DEFAULT_MAX_ENCODING_MESSAGE_SIZE};
pub use crate::metadata::{InvalidMetadata, Metadata};
pub use crate::request::Request;
pub use crate::response::Response;
pub use crate::server::{Server, ServerBuilder, ServerRouter};
pub use crate::status::{Code, Status};
pub use crate::streaming::Streaming;
/// Message stream for server-streaming / bidi responses (`futures_core::Stream`).
///
/// Not bounded by `Send` — keep bump-backed streams on one worker.
pub use ::futures_core::stream::Stream;

mod alloc_pool;
mod block_on;
mod byte_chunks;
mod frame;
mod grpc_write;
mod metadata;
mod request;
mod response;
mod server;
mod service;
mod status;
mod streaming;
