//! Allocator-aware gRPC companion for puroro.
//!
//! This crate exists because tonic stubs cannot carry a custom message
//! allocator (`A`). Here request and response allocators (`AReq` / `AResp`) are
//! independent `Allocator + Clone` parameters — including `!Send` arenas such
//! as `&Bump`.
//!
//! Core surface: gRPC framing, [`Request`] / [`Response`] / [`Status`],
//! type-state [`Server`], [`RoutedService`], and [`UnaryIncoming`] (one inbound
//! HTTP/2-stream-shaped call with a complete request body). Unary handlers are
//! sync. Server-streaming and bidi handlers are **async** and return
//! [`Response`]`<`[`Stream`]`>` — initial metadata on [`Response`], messages on
//! the stream (`Send` is not required).
//!
//! Live HTTP/2 (feature `h2`) uses [`RoutedService::drive`] so request DATA and
//! response frames interleave while the connection stays polled. The buffered
//! mock path ([`Server::serve`] / [`invoke_server_streaming`]) still drains
//! into consecutive frames for in-memory tests. Prefer tonic if you only need
//! `Global`.
//!
//! Public entry points are re-exported below. Modules themselves are private.
//! Prefer [`Server::builder`] over constructing [`Builder`] directly.

pub use crate::byte_chunks::{ByteChunkSender, ByteChunkStream, byte_chunk_channel};
pub use crate::frame::{FrameError, decode_frame, decode_frames, encode_frame};
pub use crate::grpc_write::GrpcWrite;
pub use crate::metadata::{InvalidMetadata, Metadata};
pub use crate::request::Request;
pub use crate::response::Response;
pub use crate::server::{Builder, Server};
pub use crate::service::{
    RoutedService, invoke_bidi_open, invoke_buffered_open, invoke_server_streaming,
    invoke_server_streaming_open, invoke_unary,
};
pub use crate::status::{Code, Status};
pub use crate::streaming::MessageStream;
pub use crate::streaming::Streaming;
pub use crate::transport::UnaryIncoming;
pub use crate::unary::UnaryOutcome;
/// Message stream for server-streaming / bidi responses (`futures_core::Stream`).
///
/// Not bounded by `Send` — keep bump-backed streams on one worker.
pub use ::futures_core::stream::Stream;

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
mod transport;
mod unary;

#[cfg(feature = "h2")]
pub mod h2;
