//! Convenience HTTP/2 dial/listen backed by the `h2` crate (feature `h2`).
//!
//! [`Server::serve`](server::serve) / [`Channel::connect`](client::Channel::connect)
//! are the IP/`Uri` wrappers around the first-class [`UnaryDispatch`](crate::transport::UnaryDispatch)
//! boundary. Trailers are preserved end-to-end.

mod client;
mod error;
mod server;

pub use client::Channel;
pub use error::H2Error;
pub use server::{serve, serve_connection, serve_with_bump};
