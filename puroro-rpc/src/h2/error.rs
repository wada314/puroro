//! Errors from the convenience HTTP/2 adapter.

use ::core::convert::Infallible;
use ::core::fmt;
use ::http::uri::InvalidUri;
use ::std::error::Error as StdError;
use ::std::io;
use ::std::string::String;
use ::thiserror::Error as ThisError;

/// Opaque wrapper around an underlying HTTP/2 protocol or transport error.
///
/// Keeps the `h2` crate out of `puroro-rpc`'s public API while preserving
/// formatting, [`StdError::source`], and I/O error inspection.
#[derive(Debug)]
pub struct H2Error(::h2::Error);

impl H2Error {
    /// Returns `true` if the underlying HTTP/2 error wraps an I/O error.
    pub fn is_io(&self) -> bool {
        self.0.is_io()
    }

    /// Returns the underlying I/O error if this error was caused by one.
    pub fn get_io(&self) -> Option<&io::Error> {
        self.0.get_io()
    }
}

impl fmt::Display for H2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl StdError for H2Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.0)
    }
}

/// Failure while dialing, accepting, or exchanging one gRPC call over HTTP/2.
#[derive(Debug, ThisError)]
#[non_exhaustive]
pub enum Error {
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("http/2: {0}")]
    H2(#[from] H2Error),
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

impl From<::h2::Error> for Error {
    fn from(err: ::h2::Error) -> Self {
        Self::H2(H2Error(err))
    }
}

impl From<Infallible> for Error {
    fn from(never: Infallible) -> Self {
        match never {}
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, H2Error};
    use ::core::pin::Pin;
    use ::core::task::{Context, Poll};
    use ::h2::client::handshake;
    use ::std::error::Error as StdError;
    use ::std::io;
    use ::tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use ::tokio::runtime::Builder;

    struct FailingIo;

    impl AsyncRead for FailingIo {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "read boom")))
        }
    }

    impl AsyncWrite for FailingIo {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "write boom")))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "flush boom")))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "shutdown boom",
            )))
        }
    }

    fn make_io_h2_error() -> ::h2::Error {
        let rt = Builder::new_current_thread()
            .build()
            .expect("build current-thread runtime");
        let err = match rt.block_on(handshake(FailingIo)) {
            Ok(_) => panic!("handshake on failing io should error"),
            Err(err) => err,
        };
        assert!(err.is_io(), "expected io-backed h2::Error, got {err:?}");
        err
    }

    #[test]
    fn h2_error_non_io_traits_and_accessors() {
        let raw = ::h2::Error::from(::h2::Reason::CANCEL);
        let expected_display = raw.to_string();
        let expected_inner_debug = format!("{raw:?}");
        let wrapper = H2Error(raw);

        assert!(!wrapper.is_io());
        assert!(wrapper.get_io().is_none());
        assert_eq!(wrapper.to_string(), expected_display);
        assert!(format!("{wrapper:?}").contains(&expected_inner_debug));

        let src = wrapper.source().expect("source must expose inner h2 error");
        assert_eq!(src.to_string(), expected_display);
        assert!(src.downcast_ref::<::h2::Error>().is_some());
    }

    #[test]
    fn h2_error_io_traits_and_accessors() {
        let raw = make_io_h2_error();
        let expected_display = raw.to_string();
        let expected_inner_debug = format!("{raw:?}");
        let wrapper = H2Error(raw);

        assert!(wrapper.is_io());
        let io_err = wrapper.get_io().expect("io error must be present");
        assert_eq!(io_err.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(wrapper.to_string(), expected_display);
        assert!(format!("{wrapper:?}").contains(&expected_inner_debug));

        let src = wrapper.source().expect("source must expose inner h2 error");
        assert_eq!(src.to_string(), expected_display);
        assert!(src.downcast_ref::<::h2::Error>().is_some());
    }

    #[test]
    fn error_from_raw_h2_error_wraps_in_h2_error() {
        let raw = make_io_h2_error();
        let expected_display = raw.to_string();
        let err = Error::from(raw);

        assert_eq!(err.to_string(), format!("http/2: {expected_display}"));
        match &err {
            Error::H2(inner) => {
                assert!(inner.is_io());
                assert_eq!(
                    inner.get_io().expect("io error").kind(),
                    io::ErrorKind::BrokenPipe
                );
                assert_eq!(inner.to_string(), expected_display);
            }
            other => panic!("expected Error::H2, got {other:?}"),
        }

        let src = err.source().expect("Error::H2 must expose H2Error source");
        assert!(src.downcast_ref::<H2Error>().is_some());
        assert!(
            src.source()
                .and_then(|s| s.downcast_ref::<::h2::Error>())
                .is_some()
        );
    }

    #[test]
    fn error_from_h2_error_wrapper() {
        let raw = ::h2::Error::from(::h2::Reason::REFUSED_STREAM);
        let expected_display = raw.to_string();
        let wrapper = H2Error(raw);
        let err = Error::from(wrapper);

        assert_eq!(err.to_string(), format!("http/2: {expected_display}"));
        match &err {
            Error::H2(inner) => {
                assert!(!inner.is_io());
                assert!(inner.get_io().is_none());
                assert_eq!(inner.to_string(), expected_display);
            }
            other => panic!("expected Error::H2, got {other:?}"),
        }

        let src = err.source().expect("Error::H2 must expose H2Error source");
        assert!(src.downcast_ref::<H2Error>().is_some());
        assert!(
            src.source()
                .and_then(|s| s.downcast_ref::<::h2::Error>())
                .is_some()
        );
    }
}
