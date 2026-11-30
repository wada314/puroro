//! Allocator-aware gRPC companion for puroro.
//!
//! Phase 2 public surface: gRPC length-prefix framing, [`Request`] /
//! [`Response`] / [`Status`]. Synchronous unary dispatch over buffered bytes
//! exists inside the crate for tests; the shared `Server` / dispatcher API
//! comes in a later phase (see `.cursor/plans/puroro-rpc.md`).
//!
//! Handlers are sync. Request and response allocators (`AReq` / `AResp`) are
//! independent `Allocator + Clone` parameters.

pub use crate::frame::{FrameError, decode_frame, encode_frame};
pub use crate::metadata::{InvalidMetadata, Metadata};
pub use crate::request::Request;
pub use crate::response::Response;
pub use crate::status::{Code, Status};

mod frame;
mod metadata;
mod request;
mod response;
mod status;

#[cfg(test)]
mod unary;
#[cfg(test)]
mod unary_alloc;
