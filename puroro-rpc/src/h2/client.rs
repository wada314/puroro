//! Feature `h2` client adapter: dial TCP + HTTP/2, exchange framed RPC bytes.

use super::error::Error;
use super::flow::{into_flow_controlled_bytes, send_data_when_capacity};
use super::{GRPC_CONTENT_TYPE, is_grpc_content_type};
use crate::byte_chunks::ByteChunkSender;
use crate::frame::{
    DEFAULT_MAX_DECODING_MESSAGE_SIZE, DEFAULT_MAX_ENCODING_MESSAGE_SIZE, HEADER_LEN,
    inspect_frame_header,
};
use crate::metadata::Metadata;
use crate::status::{Code, Status, status_from_header_map, status_trailers};
use crate::transport::CallOutcome;
use ::bytes::{Bytes, BytesMut};
use ::core::future::Future;
use ::core::pin::pin;
use ::core::task::Poll;
use ::futures_util::future::{Either, select};
use ::h2::client::{self as h2_client, SendRequest};
use ::h2::{Error as H2CrateError, RecvStream, SendStream};
use ::http::{
    HeaderMap, HeaderName, Method, Request, Response as HttpResponse, StatusCode, Uri, header,
};
use ::std::future::poll_fn;
use ::tokio::io::{AsyncRead, AsyncWrite};
use ::tokio::net::TcpStream;

mod sealed {
    use super::Error;
    use ::http::Uri;

    pub trait Sealed {}

    impl<T> Sealed for T
    where
        T: TryInto<Uri>,
        T::Error: Into<Error>,
    {
    }
}

/// Target URI conversions accepted by [`Channel::connect`] and generated
/// client `connect` methods (for example `&str`, `String`, `&String`,
/// [`Uri`], and `&Uri`).
///
/// Blanket-implemented for every `T: TryInto<Uri>` whose error converts
/// into [`Error`], so generated client crates can reference this bound via
/// `puroro_rpc::h2::TryIntoUri` without depending on the `http` crate
/// directly.
pub trait TryIntoUri: sealed::Sealed {
    /// Converts `self` into an HTTP [`Uri`].
    fn try_into_uri(self) -> Result<Uri, Error>;
}

impl<T> TryIntoUri for T
where
    T: TryInto<Uri>,
    T::Error: Into<Error>,
{
    fn try_into_uri(self) -> Result<Uri, Error> {
        self.try_into().map_err(Into::into)
    }
}

/// Convenience client over one HTTP/2 connection.
///
/// Not the first-class transport surface — dial/`h2` only. Speaks framed bytes;
/// choose `A` when encoding the request and when decoding responses.
#[derive(Debug, Clone)]
pub struct Channel {
    sender: SendRequest<Bytes>,
    max_decoding_message_size: usize,
    max_encoding_message_size: usize,
}

impl Channel {
    /// Perform an HTTP/2 client handshake over an arbitrary async stream
    /// (`TcpStream`, TLS stream, Unix domain socket, `tokio::io::duplex`, …)
    /// and spawn the connection driver task.
    pub async fn from_io<T>(io: T) -> Result<Self, Error>
    where
        T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (sender, conn) = h2_client::handshake(io).await?;
        ::tokio::spawn(async move {
            let _ = conn.await;
        });
        Ok(Self {
            sender,
            max_decoding_message_size: DEFAULT_MAX_DECODING_MESSAGE_SIZE,
            max_encoding_message_size: DEFAULT_MAX_ENCODING_MESSAGE_SIZE,
        })
    }

    /// Dial `uri` (`http://host:port/...`; TLS is not supported yet).
    ///
    /// Accepts [`Uri`], `&Uri`, `&str`, `String`, `&String`, or any other
    /// [`TryIntoUri`] input.
    pub async fn connect(uri: impl TryIntoUri) -> Result<Self, Error> {
        let uri = uri.try_into_uri()?;
        let scheme = uri.scheme_str().unwrap_or("http");
        if scheme != "http" {
            return Err(Error::message(format!(
                "unsupported uri scheme `{scheme}` (only `http` for now)"
            )));
        }
        let host = uri
            .host()
            .ok_or_else(|| Error::message("uri missing host"))?;
        let port = uri.port_u16().unwrap_or(80);
        let tcp = TcpStream::connect((host, port)).await?;
        Self::from_io(tcp).await
    }

    /// Sets the maximum inbound gRPC message payload size accepted by this
    /// channel (defaults to [`DEFAULT_MAX_DECODING_MESSAGE_SIZE`]).
    pub fn max_decoding_message_size(mut self, limit: usize) -> Self {
        self.max_decoding_message_size = limit;
        self
    }

    /// Sets the maximum outbound gRPC message payload size encoded by this
    /// channel (defaults to [`DEFAULT_MAX_ENCODING_MESSAGE_SIZE`]).
    pub fn max_encoding_message_size(mut self, limit: usize) -> Self {
        self.max_encoding_message_size = limit;
        self
    }

    pub(super) fn decoding_limit(&self) -> usize {
        self.max_decoding_message_size
    }

    pub(super) fn encoding_limit(&self) -> usize {
        self.max_encoding_message_size
    }

    /// Send one raw RPC with a complete request body: gRPC-framed bytes in,
    /// [`CallOutcome`] out (incl. trailers).
    ///
    /// Also usable when the response body holds multiple consecutive frames.
    pub async fn unary_raw(
        &self,
        path: &str,
        request_headers: Metadata,
        framed_request: Bytes,
    ) -> Result<CallOutcome, Error> {
        self.unary_raw_with_mode(path, request_headers, framed_request, false)
            .await
    }

    pub(super) async fn unary_raw_with_mode(
        &self,
        path: &str,
        request_headers: Metadata,
        framed_request: Bytes,
        single_frame: bool,
    ) -> Result<CallOutcome, Error> {
        let (mut send_stream, response_fut) = self.open_stream_early(path, request_headers).await?;
        let max_decoding_message_size = self.max_decoding_message_size;
        let send_fut = send_data_when_capacity(&mut send_stream, framed_request, true);
        let recv_fut = async move {
            let http_response = response_fut.await?;
            read_unary_outcome(http_response, max_decoding_message_size, single_frame).await
        };

        let mut send_fut = pin!(send_fut);
        let mut recv_fut = pin!(recv_fut);

        match select(send_fut.as_mut(), recv_fut.as_mut()).await {
            Either::Left((Ok(()), recv_fut)) => recv_fut.await,
            Either::Left((Err(send_err), recv_fut)) => {
                // Server may have sent an early error response + RST_STREAM
                // before reading the entire request; prefer that outcome.
                match recv_fut.await {
                    Ok(outcome) => Ok(outcome),
                    Err(_) => Err(send_err.into()),
                }
            }
            Either::Right((outcome, _send_fut)) => {
                // Server finished the response without waiting for the
                // remaining request bytes.
                outcome
            }
        }
    }

    /// Open a client stream and return the request [`SendStream`] plus response
    /// future so the caller can send DATA before awaiting response headers.
    pub(super) async fn open_stream_early(
        &self,
        path: &str,
        request_headers: Metadata,
    ) -> Result<(SendStream<Bytes>, h2_client::ResponseFuture), Error> {
        self.send_request(path, request_headers).await
    }

    async fn send_request(
        &self,
        path: &str,
        request_headers: Metadata,
    ) -> Result<(SendStream<Bytes>, h2_client::ResponseFuture), Error> {
        let mut sender = self.sender.clone();
        poll_fn(|cx| sender.poll_ready(cx)).await?;

        let http_request = {
            let mut builder = Request::builder()
                .method(Method::POST)
                .uri(path)
                .header(header::CONTENT_TYPE, GRPC_CONTENT_TYPE)
                .header("te", "trailers");
            for (name, value) in request_headers.as_header_map().iter() {
                builder = builder.header(name, value);
            }
            builder.body(()).map_err(Error::from)?
        };

        let (response_fut, send_stream) = sender.send_request(http_request, false)?;
        Ok((send_stream, response_fut))
    }
}

fn status_from_http_status(status: StatusCode) -> Status {
    let code = match status {
        StatusCode::BAD_REQUEST => Code::Internal,
        StatusCode::UNAUTHORIZED => Code::Unauthenticated,
        StatusCode::FORBIDDEN => Code::PermissionDenied,
        StatusCode::NOT_FOUND => Code::Unimplemented,
        StatusCode::TOO_MANY_REQUESTS
        | StatusCode::BAD_GATEWAY
        | StatusCode::SERVICE_UNAVAILABLE
        | StatusCode::GATEWAY_TIMEOUT => Code::Unavailable,
        _ => Code::Unknown,
    };
    Status::new(code, format!("HTTP status {status}"))
}

pub(super) fn classify_streaming_response(
    http_response: HttpResponse<RecvStream>,
) -> Result<(Metadata, Option<RecvStream>), Status> {
    let (mut parts, body) = http_response.into_parts();
    if let Some(status) = status_from_header_map(&parts.headers) {
        if status.code() != Code::Ok {
            return Err(status);
        }
        if parts.status != StatusCode::OK {
            return Err(status_from_http_status(parts.status));
        }
        if !is_grpc_content_type(&parts.headers) {
            return Err(Status::new(
                Code::Unknown,
                "invalid or missing gRPC content-type",
            ));
        }
        parts.headers.remove(header::CONTENT_TYPE);
        parts.headers.remove("grpc-status");
        parts.headers.remove("grpc-message");
        return Ok((Metadata::from(parts.headers), None));
    }

    if parts.status != StatusCode::OK {
        return Err(status_from_http_status(parts.status));
    }
    if !is_grpc_content_type(&parts.headers) {
        return Err(Status::new(
            Code::Unknown,
            "invalid or missing gRPC content-type",
        ));
    }
    parts.headers.remove(header::CONTENT_TYPE);
    Ok((Metadata::from(parts.headers), Some(body)))
}

pub(super) async fn read_unary_outcome(
    http_response: HttpResponse<RecvStream>,
    max_decoding_message_size: usize,
    single_frame: bool,
) -> Result<CallOutcome, Error> {
    let (mut parts, mut body) = http_response.into_parts();
    let http_status = parts.status;
    let valid_content_type = is_grpc_content_type(&parts.headers);

    if let Some(status) = status_from_header_map(&parts.headers) {
        if status.code() == Code::Ok && (http_status != StatusCode::OK || !valid_content_type) {
            let err_status = if http_status != StatusCode::OK {
                status_from_http_status(http_status)
            } else {
                Status::new(Code::Unknown, "invalid or missing gRPC content-type")
            };
            return Ok(CallOutcome::from_status(err_status));
        }
        let mut trailers = Metadata::new();
        if let Some(code) = parts.headers.remove("grpc-status") {
            trailers.insert(HeaderName::from_static("grpc-status"), code);
        }
        if let Some(msg) = parts.headers.remove("grpc-message") {
            trailers.insert(HeaderName::from_static("grpc-message"), msg);
        }
        return Ok(CallOutcome {
            headers: Metadata::new(),
            body: Bytes::new(),
            trailers,
        });
    }

    parts.headers.remove(header::CONTENT_TYPE);
    let headers = Metadata::from(parts.headers);

    let mut buf = BytesMut::new();
    let mut scan_offset: usize = 0;
    let mut current_frame_total: Option<usize> = None;
    let mut completed_first_frame = false;
    let max_non_grpc_body = max_decoding_message_size.saturating_add(HEADER_LEN);

    while let Some(chunk) = body.data().await {
        let chunk = chunk?;
        let chunk_len = chunk.len();
        if chunk_len > 0 {
            if !valid_content_type || http_status != StatusCode::OK {
                if buf.len() < max_non_grpc_body {
                    let take = chunk_len.min(max_non_grpc_body - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                }
            } else {
                // Copy up to a frame header first so oversized prefixes fail
                // before buffering a large chunk or releasing window capacity.
                let mut rest = &chunk[..];
                while !rest.is_empty() {
                    if single_frame && completed_first_frame {
                        return Ok(CallOutcome::from_status(Status::new(
                            Code::Internal,
                            "decode response frame: unexpected trailing bytes after unary frame",
                        )));
                    }
                    if let Some(frame_total) = current_frame_total {
                        let need = frame_total - (buf.len() - scan_offset);
                        let take = rest.len().min(need);
                        buf.extend_from_slice(&rest[..take]);
                        rest = &rest[take..];
                        if buf.len() - scan_offset >= frame_total {
                            scan_offset += frame_total;
                            current_frame_total = None;
                            completed_first_frame = true;
                        }
                        continue;
                    }

                    let available = buf.len() - scan_offset;
                    if available == 0 {
                        match inspect_frame_header(rest, max_decoding_message_size) {
                            Ok(Some(frame_total)) => {
                                let take = rest.len().min(frame_total);
                                buf.extend_from_slice(&rest[..take]);
                                rest = &rest[take..];
                                if take == frame_total {
                                    scan_offset += frame_total;
                                    completed_first_frame = true;
                                } else {
                                    current_frame_total = Some(frame_total);
                                }
                                continue;
                            }
                            Ok(None) => {
                                buf.extend_from_slice(rest);
                                break;
                            }
                            Err(status) => return Ok(CallOutcome::from_status(status)),
                        }
                    }

                    let take = rest.len().min(HEADER_LEN - available);
                    buf.extend_from_slice(&rest[..take]);
                    rest = &rest[take..];

                    match inspect_frame_header(&buf[scan_offset..], max_decoding_message_size) {
                        Ok(Some(frame_total)) if frame_total == HEADER_LEN => {
                            scan_offset += HEADER_LEN;
                            completed_first_frame = true;
                        }
                        Ok(Some(frame_total)) => current_frame_total = Some(frame_total),
                        Ok(None) => break,
                        Err(status) => return Ok(CallOutcome::from_status(status)),
                    }
                }
            }
        }
        body.flow_control()
            .release_capacity(chunk_len)
            .map_err(Error::from)?;
    }

    let raw_trailers = body.trailers().await?;
    let trailers = match raw_trailers {
        Some(raw) if status_from_header_map(&raw).is_some() => Metadata::from(raw),
        _ if http_status != StatusCode::OK => {
            status_trailers(&status_from_http_status(http_status))
        }
        _ if !valid_content_type => status_trailers(&Status::new(
            Code::Unknown,
            "invalid or missing gRPC content-type",
        )),
        _ => status_trailers(&Status::new(Code::Unknown, "missing grpc-status trailer")),
    };

    Ok(CallOutcome {
        headers,
        body: buf.freeze(),
        trailers,
    })
}

/// Feed `RecvStream` DATA into a [`ByteChunkSender`] until end, error, or
/// receiver drop.
///
/// Each DATA chunk is wrapped so flow-control capacity is released when the
/// chunk is dropped (after [`crate::transport::ByteChunkStream`] yields it and the
/// consumer finishes with it, or when the stream is dropped). After DATA ends,
/// reads trailers: non-OK `grpc-status`, missing `grpc-status`, or missing
/// trailers push an error with [`ByteChunkSender::send_error`] so the peer
/// observes it after any messages. OK trailers call [`ByteChunkSender::close`],
/// which ends the receiver even if another clone of `tx` is still alive.
pub(super) async fn pipe_recv_to_chunks(
    body: &mut RecvStream,
    tx: ByteChunkSender,
) -> Result<(), Error> {
    enum NextChunk {
        ReceiverDropped,
        Data(Option<Result<Bytes, H2CrateError>>),
    }

    loop {
        let next = poll_fn(|cx| {
            if tx.poll_receiver_dropped(cx).is_ready() {
                return Poll::Ready(NextChunk::ReceiverDropped);
            }
            if let Poll::Ready(item) = body.poll_data(cx) {
                let item = item.map(|res| {
                    res.map(|chunk| into_flow_controlled_bytes(chunk, body.flow_control()))
                });
                return Poll::Ready(NextChunk::Data(item));
            }
            Poll::Pending
        })
        .await;

        match next {
            NextChunk::ReceiverDropped => return Ok(()),
            NextChunk::Data(Some(Ok(chunk))) => {
                if tx.send_chunk(chunk).is_err() {
                    return Ok(());
                }
            }
            NextChunk::Data(Some(Err(e))) => {
                tx.send_error(Status::new(Code::Unavailable, e.to_string()));
                return Err(e.into());
            }
            NextChunk::Data(None) => break,
        }
    }

    enum NextTrailers {
        ReceiverDropped,
        Done(Result<Option<HeaderMap>, H2CrateError>),
    }

    let trailers_fut = body.trailers();
    let mut trailers_fut = pin!(trailers_fut);
    let trailers = poll_fn(|cx| {
        if tx.poll_receiver_dropped(cx).is_ready() {
            return Poll::Ready(NextTrailers::ReceiverDropped);
        }
        if let Poll::Ready(res) = trailers_fut.as_mut().poll(cx) {
            return Poll::Ready(NextTrailers::Done(res));
        }
        Poll::Pending
    })
    .await;

    match trailers {
        NextTrailers::ReceiverDropped => return Ok(()),
        NextTrailers::Done(Ok(Some(trailers))) => match status_from_header_map(&trailers) {
            Some(status) if status.code() == Code::Ok => {}
            Some(status) => {
                tx.send_error(status);
            }
            None => {
                tx.send_error(Status::new(Code::Unknown, "missing grpc-status trailer"));
            }
        },
        NextTrailers::Done(Ok(None)) => {
            tx.send_error(Status::new(Code::Unknown, "missing grpc-status trailer"));
        }
        NextTrailers::Done(Err(e)) => {
            tx.send_error(Status::new(Code::Unavailable, e.to_string()));
            return Err(e.into());
        }
    }
    tx.close();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Channel, Error, TryIntoUri};
    use ::http::Uri;
    use ::http::uri::InvalidUri;

    struct CustomTarget(&'static str);

    impl TryFrom<CustomTarget> for Uri {
        type Error = InvalidUri;

        fn try_from(value: CustomTarget) -> Result<Self, Self::Error> {
            value.0.parse()
        }
    }

    #[test]
    fn try_into_uri_accepts_common_and_custom_types() {
        let raw = "http://127.0.0.1:50051";
        let expected = Uri::from_static(raw);
        let owned = String::from(raw);
        let borrowed_string = &owned;
        let uri = expected.clone();
        let uri_ref = &uri;
        let byte_slice = raw.as_bytes();
        let byte_vec = raw.as_bytes().to_vec();

        assert_eq!(raw.try_into_uri().unwrap(), expected);
        assert_eq!(borrowed_string.try_into_uri().unwrap(), expected);
        assert_eq!(owned.try_into_uri().unwrap(), expected);
        assert_eq!(uri_ref.try_into_uri().unwrap(), expected);
        assert_eq!(uri.try_into_uri().unwrap(), expected);
        assert_eq!(byte_slice.try_into_uri().unwrap(), expected);
        assert_eq!(byte_vec.try_into_uri().unwrap(), expected);
        assert_eq!(CustomTarget(raw).try_into_uri().unwrap(), expected);
    }

    #[test]
    fn try_into_uri_maps_invalid_uri() {
        let err = "not a valid uri".try_into_uri().unwrap_err();
        assert!(matches!(err, Error::InvalidUri(_)), "got {err:?}");
    }

    #[::tokio::test]
    async fn channel_connect_accepts_str_string_uri_and_uri_ref() {
        let unsupported = "https://127.0.0.1:80";
        let owned = String::from(unsupported);
        let uri = Uri::from_static(unsupported);

        for res in [
            Channel::connect(unsupported).await,
            Channel::connect(owned).await,
            Channel::connect(uri.clone()).await,
            Channel::connect(&uri).await,
        ] {
            let err = res.expect_err("https scheme should be rejected");
            assert!(
                matches!(err, Error::Message(ref msg) if msg.contains("unsupported uri scheme")),
                "got {err:?}"
            );
        }

        let err = Channel::connect("not a valid uri")
            .await
            .expect_err("invalid uri should fail");
        assert!(matches!(err, Error::InvalidUri(_)), "got {err:?}");
    }
}
