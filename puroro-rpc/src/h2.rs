//! Convenience TCP / `h2` adapter onto the first-class unary transport surface.
//!
//! Core gRPC dispatch is [`crate::Server::serve`] over [`crate::UnaryIncoming`].
//! This module only turns `TcpStream` / `Uri` into that shape:
//!
//! - [`serve_h2`] / [`serve_h2_connection`]: accept HTTP/2 streams, then
//!   `serve`
//! - [`Channel`]: dial + unary over framed bytes (trailers preserved)
//!
//! Concurrent HTTP/2 stream body assembly for the `!Send` path lives in
//! `conn_mux` (HTTP/`Bytes` only).

mod call;
mod client;
mod conn_mux;
mod error;
mod server;

pub use client::Channel;
pub use error::H2Error;
pub use server::{serve_h2, serve_h2_connection};
