//! Errors from the convenience HTTP/2 adapter.

use ::core::convert::Infallible;
use ::http::uri::InvalidUri;
use ::std::io;
use ::std::string::String;
use ::thiserror::Error as ThisError;

/// Failure while dialing, accepting, or exchanging one gRPC call over HTTP/2.
#[derive(Debug, ThisError)]
pub enum Error {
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

impl Error {
    pub(super) fn message(msg: impl Into<String>) -> Self {
        Self::Message(msg.into())
    }
}

impl From<Infallible> for Error {
    fn from(never: Infallible) -> Self {
        match never {}
    }
}
