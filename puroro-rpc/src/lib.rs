//! Allocator-aware gRPC companion for puroro.
//!
//! This crate exists because tonic stubs cannot carry a custom message
//! allocator (`A`). Here request and response allocators (`AReq` / `AResp`) are
//! independent `Allocator + Clone` parameters — including `!Send` arenas such
//! as `&Bump`.
//!
//! Core surface: gRPC framing, [`Request`] / [`Response`] / [`Status`],
//! multi-service [`Server`] / [`Builder`] / [`Router`], and
//! [`RoutedService::call`] (open-stream dispatch: incremental request bytes +
//! [`GrpcWrite`] responses). Application handlers are async. Unary and
//! client-streaming return one [`Response`] (client-streaming takes a request
//! [`Streaming`]). Server-streaming and bidi return [`Response`]`<`[`Stream`]`>`.
//! The handler future is not required to be `Send`.
//!
//! Live HTTP/2 (feature `h2`) dispatches through [`Server`] directly.
//! [`Server::handle`] / [`Server::serve`] / [`UnaryIncoming`] are buffered
//! helpers for in-memory tests. Prefer tonic if you only need `Global`.
//!
//! Public entry points are re-exported below. Modules themselves are private.
//! Start servers via [`Server::new`] or [`Server::builder`].

pub use crate::byte_chunks::{ByteChunkSender, ByteChunkStream, byte_chunk_channel};
pub use crate::frame::{
    DEFAULT_MAX_DECODING_MESSAGE_SIZE, FrameError, decode_frame, decode_frames, encode_frame,
};
pub use crate::grpc_write::{GrpcWrite, GrpcWriteFuture};
pub use crate::metadata::{InvalidMetadata, Metadata};
pub use crate::request::{Request, RequestBody};
pub use crate::response::Response;
pub use crate::server::{Builder, Router, Server};
pub use crate::service::{
    DynService, IntoService, RoutedService, invoke_bidi, invoke_client_streaming,
    invoke_server_streaming, invoke_unary, invoke_unimplemented,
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
mod outcome_write;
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
