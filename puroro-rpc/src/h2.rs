//! HTTP/2 dial/listen so custom `AReq` / `AResp` reach a real socket.
//!
//! Not a Global-only second stack — use tonic for that. Wire bytes stay
//! allocator-agnostic; [`Server`](crate::Server) decodes with the configured
//! `AReq`, and clients decode [`UnaryOutcome`](crate::UnaryOutcome) with
//! whatever `A` they choose.
//!
//! - [`serve`]: spawn-per-connection when `AReq: Send + Sync`
//! - [`serve_connection`]: one connection on the current task (any `AReq`)
//! - [`Channel`]: connect + unary over framed bytes (trailers preserved)

mod client;
mod error;
mod server;

pub use client::Channel;
pub use error::H2Error;
pub use server::{serve, serve_connection};
