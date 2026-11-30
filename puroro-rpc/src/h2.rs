//! Convenience HTTP/2 dial/listen backed by the `h2` crate (feature `h2`).
//!
//! [`serve`] / [`Channel::connect`](Channel::connect) wrap IP/`Uri` around
//! [`Server::handle_unary`](crate::Server::handle_unary). Trailers are preserved
//! end-to-end.

mod client;
mod error;
mod server;

pub use client::Channel;
pub use error::H2Error;
pub use server::{serve, serve_with_bump};

#[cfg(test)]
pub(crate) use server::serve_connection;
