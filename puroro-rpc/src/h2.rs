//! HTTP/2 dial/listen so custom `AReq` / `AResp` reach a real socket.
//!
//! Not a Global-only second stack — use tonic for that. Wire bytes stay
//! allocator-agnostic; [`Server`](crate::Server) decodes with the configured
//! `AReq`, and clients decode [`UnaryOutcome`](crate::UnaryOutcome) with
//! whatever `A` they choose.
//!
//! - [`Server::serve_h2`](crate::Server::serve_h2): spawn-per-connection when `AReq: Send + Sync`
//! - [`Server::serve_h2_connection`](crate::Server::serve_h2_connection): one connection, any
//!   `AReq`; multiplexes concurrent HTTP/2 streams in-task (no spawn)
//! - [`Channel`]: connect + unary over framed bytes (trailers preserved)

mod client;
mod conn_mux;
mod error;
mod server;

pub use client::Channel;
pub use error::H2Error;
