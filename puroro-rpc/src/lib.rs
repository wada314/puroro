//! Allocator-aware gRPC companion for puroro.
//!
//! This crate exists because tonic stubs cannot carry a custom message
//! allocator (`A`). Here request and response allocators (`AReq` / `AResp`) are
//! independent `Allocator + Clone` parameters — including `!Send` arenas such
//! as `&Bump`. Handlers stay sync so work can run on the worker that owns `A`.
//!
//! Core surface: gRPC framing, [`Request`] / [`Response`] / [`Status`],
//! type-state [`Server`], [`RoutedService`], and [`UnaryIncoming`] (one inbound
//! HTTP/2-stream-shaped unary). Feature `h2` is only a TCP/`h2`-crate adapter
//! onto that surface (`h2::serve_h2_connection`, `h2::Channel`). Prefer tonic
//! if you only need `Global`.
//!
//! Public entry points are re-exported below. Modules themselves are private.
//! Prefer [`Server::builder`] over constructing [`Builder`] directly.

pub use crate::frame::{FrameError, decode_frame, encode_frame};
pub use crate::metadata::{InvalidMetadata, Metadata};
pub use crate::request::Request;
pub use crate::response::Response;
pub use crate::server::{Builder, Server};
pub use crate::service::{RoutedService, invoke_unary};
pub use crate::status::{Code, Status};
pub use crate::transport::UnaryIncoming;
pub use crate::unary::UnaryOutcome;

mod frame;
mod metadata;
mod request;
mod response;
mod server;
mod service;
mod status;
mod transport;
mod unary;

#[cfg(feature = "h2")]
pub mod h2;

#[cfg(test)]
mod unary_alloc;

#[cfg(all(test, feature = "h2"))]
mod h2_loopback;
