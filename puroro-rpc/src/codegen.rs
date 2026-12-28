//! Generated-code and router dispatch plumbing.
//!
//! End-user application code normally imports types from the crate root (and
//! `h2` when feature `h2` is enabled). Generated `{service}_server` modules and
//! hand-written routers implement [`Service`] and delegate to the `invoke_*`
//! helpers here. [`RequestBody`] is the sealed bound powering
//! [`crate::Request::alloc`].

pub use crate::request::RequestBody;
pub use crate::service::{
    DispatchService, DynScopedService, DynService, Service, invoke_bidi, invoke_client_streaming,
    invoke_server_streaming, invoke_unary, invoke_unimplemented,
};
