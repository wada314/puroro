//! Convenience TCP / `h2` adapter onto open-stream gRPC dispatch.
//!
//! Core routing is [`crate::codegen::Service::call`] (incremental request bytes +
//! [`crate::transport::ResponseWriter`] responses). This module turns `TcpStream` / `Uri`
//! into that shape:
//!
//! - [`serve`] / [`serve_connection`]: accept HTTP/2 streams and drive
//! - [`Channel`]: dial + unary / server-streaming / client-streaming / bidi
//! - [`BidiSender`] / [`BidiResponse`]: `!Send`-request-friendly bidi handles
//!
//! Concurrent stream body feeding for the in-task (`!Send`) path lives in
//! `conn_mux`.

pub use ::http::Uri;
pub use client::TryIntoUri;

mod call;
mod client;
mod conn_mux;
mod error;
mod flow;
mod server;
mod writer;

pub use call::{BidiResponse, BidiSender};
pub use client::Channel;
pub use error::Error;
pub use server::{
    serve, serve_connection, serve_io, serve_listener, serve_listener_with_shutdown,
    serve_with_shutdown,
};
