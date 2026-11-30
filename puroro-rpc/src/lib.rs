//! Allocator-aware gRPC companion for puroro.
//!
//! Phase 2 surface: gRPC length-prefix framing, [`Request`] / [`Response`] /
//! [`Status`], and a **synchronous** unary invoke helper over buffered bytes.
//! Concrete HTTP/2 dial/listen lives behind a later `h2` feature; this crate's
//! first-class sync boundary is “complete unary body in → framed body +
//! trailers out” (see `.cursor/plans/puroro-rpc.md`).
//!
//! Handlers are sync. Request and response allocators (`AReq` / `AResp`) are
//! independent `Allocator + Clone` parameters.

pub use crate::frame::{FrameError, decode_message, encode_message};
pub use crate::metadata::{InvalidMetadata, Metadata};
pub use crate::request::Request;
pub use crate::response::Response;
pub use crate::status::{Code, Status};
pub use crate::unary::{UnaryOutcome, call_unary};

mod frame;
mod metadata;
mod request;
mod response;
mod status;
mod unary;
