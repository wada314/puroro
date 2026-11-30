//! Allocator-aware gRPC companion for puroro.
//!
//! This crate exists because tonic stubs cannot carry a custom message
//! allocator (`A`). Here request and response allocators (`AReq` / `AResp`) are
//! independent `Allocator + Clone` parameters — including `!Send` arenas such
//! as `&Bump`. Handlers stay sync so work can run on the worker that owns `A`.
//!
//! Core surface: gRPC framing, [`Request`] / [`Response`] / [`Status`],
//! type-state [`Server`], [`RoutedService`]. Feature `h2` adds dial/listen so
//! those same `AReq` values reach a real HTTP/2 socket (`Server::serve_http2` /
//! `h2::Channel` under feature `h2`). Prefer tonic if you only need `Global`.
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
pub use crate::unary::UnaryOutcome;

mod frame;
mod metadata;
mod request;
mod response;
mod server;
mod service;
mod status;
mod unary;

#[cfg(feature = "h2")]
pub mod h2;

#[cfg(test)]
mod unary_alloc;

#[cfg(all(test, feature = "h2"))]
mod h2_loopback;
