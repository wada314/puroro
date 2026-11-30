//! Allocator-aware gRPC companion for puroro.
//!
//! Phase 2 surface: gRPC length-prefix framing, [`Request`] / [`Response`] /
//! [`Status`], and a type-state [`Server`] that holds the shared request
//! allocator plus a [`UnaryService`]. Concrete HTTP/2 dial/listen is a later
//! `h2` feature (see `.cursor/plans/puroro-rpc.md`).
//!
//! Handlers are sync. Request and response allocators (`AReq` / `AResp`) are
//! independent `Allocator + Clone` parameters.

pub use crate::frame::{FrameError, decode_frame, encode_frame};
pub use crate::metadata::{InvalidMetadata, Metadata};
pub use crate::request::Request;
pub use crate::response::Response;
pub use crate::server::{Builder, NoRequestAlloc, Server, UnaryService};
pub use crate::status::{Code, Status};
pub use crate::unary::UnaryOutcome;

mod frame;
mod metadata;
mod request;
mod response;
mod server;
mod status;
mod unary;

#[cfg(test)]
mod unary_alloc;
