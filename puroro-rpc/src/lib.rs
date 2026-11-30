//! Allocator-aware gRPC companion for puroro.
//!
//! Phase 2/3 surface: gRPC length-prefix framing, [`Request`] / [`Response`] /
//! [`Status`], type-state [`Server`], and [`RoutedService`] for multi-method
//! path dispatch (codegen `{service}_rpc` implements it). Concrete HTTP/2
//! dial/listen is a later `h2` feature (see `.cursor/plans/puroro-rpc.md`).
//!
//! Handlers are sync. Request and response allocators (`AReq` / `AResp`) are
//! independent `Allocator + Clone` parameters.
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

#[cfg(test)]
mod unary_alloc;
