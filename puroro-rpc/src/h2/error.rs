//! Errors from the convenience HTTP/2 adapter.

use ::http::uri::InvalidUri;
use ::std::io;
use ::std::string::String;
use ::thiserror::Error;

/// Failure while dialing, accepting, or exchanging one gRPC unary over HTTP/2.
#[derive(Debug, Error)]
pub enum H2Error {
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("http/2: {0}")]
    H2(#[from] ::h2::Error),
    #[error("http: {0}")]
    Http(#[from] ::http::Error),
    #[error("invalid uri: {0}")]
    InvalidUri(#[from] InvalidUri),
    #[error("{0}")]
    Message(String),
}

impl H2Error {
    pub(super) fn message(msg: impl Into<String>) -> Self {
        Self::Message(msg.into())
    }
}
