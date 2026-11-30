//! HTTP/2 dial/listen so custom `AReq` / `AResp` reach a real socket.
//!
//! The motivating path is bumpalo (and other non-`Global` allocators), not a
//! second Global-only stack — use tonic for that. Wire bytes stay allocator-
//! agnostic; [`Server`](crate::Server) still decodes with the configured
//! `AReq`, and clients decode `UnaryOutcome` bodies with whatever `A` they
//! choose.
//!
//! - [`serve`]: `AReq: Send + Sync` (e.g. `Global`, or a custom Send allocator)
//! - [`serve_with_bump`]: per-connection `&Bump` (`!Send`), sequential accept
//! - [`Channel`]: connect + unary over framed bytes (trailers preserved)

mod client;
mod error;
mod server;

pub use client::Channel;
pub use error::H2Error;
pub use server::{serve, serve_with_bump};

#[cfg(test)]
pub(crate) use server::serve_connection;
