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
//! sync. Server-streaming handlers are **async** and return
//! [`Response`]`<`[`Stream`]`>` — initial metadata on [`Response`], messages on
//! the stream (`Send` is not required). Today's transport still `block_on`s
//! (via `futures_executor`) and drains that stream into consecutive gRPC
//! frames before respond — ready / iterator streams only, not
//! Tokio-reactor-backed yet. Incremental flush is deferred. Feature `h2` is
//! only a TCP/`h2`-crate adapter. Prefer tonic if you only need `Global`.
//!
//! Public entry points are re-exported below. Modules themselves are private.
//! Prefer [`Server::builder`] over constructing [`Builder`] directly.

pub use crate::frame::{FrameError, decode_frame, decode_frames, encode_frame};
pub use crate::metadata::{InvalidMetadata, Metadata};
pub use crate::request::Request;
pub use crate::response::Response;
pub use crate::server::{Builder, Server};
pub use crate::service::{RoutedService, invoke_server_streaming, invoke_unary};
pub use crate::status::{Code, Status};
pub use crate::streaming::MessageStream;
pub use crate::transport::UnaryIncoming;
pub use crate::unary::UnaryOutcome;
/// Message stream for server-streaming responses (`futures_core::Stream`).
///
/// Not bounded by `Send` — keep bump-backed streams on one worker.
pub use ::futures_core::stream::Stream;

mod frame;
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
