//! Convenience TCP / `h2` adapter onto open-stream gRPC dispatch.
//!
//! Core routing is [`crate::RoutedService::call`] (incremental request bytes +
//! [`crate::GrpcWrite`] responses). This module turns `TcpStream` / `Uri` into
//! that shape:
//!
//! - [`serve_h2`] / [`serve_h2_connection`]: accept HTTP/2 streams and drive
//! - [`Channel`]: dial + unary / server-streaming / client-streaming / bidi
//!
//! Concurrent stream body feeding for the in-task (`!Send`) path lives in
//! `conn_mux`.

mod call;
mod client;
mod conn_mux;
mod error;
mod flow;
mod server;
mod writer;

pub use client::Channel;
pub use error::H2Error;
pub use server::{serve_h2, serve_h2_connection};
