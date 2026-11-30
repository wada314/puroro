//! Allocator-aware gRPC companion for puroro.
//!
//! Phase 2–4 surface: gRPC length-prefix framing, [`Request`] / [`Response`] /
//! [`Status`], type-state [`Server`], [`RoutedService`] for multi-method path
//! dispatch, first-class [`UnaryDispatch`](transport::UnaryDispatch), and
//! (feature `h2`) concrete HTTP/2 [`serve`](h2::serve) / [`Channel`](h2::Channel).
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
pub use crate::transport::UnaryDispatch;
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
