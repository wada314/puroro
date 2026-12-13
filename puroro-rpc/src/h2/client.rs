//! Feature `h2` client adapter: dial TCP + HTTP/2, exchange framed RPC bytes.

use super::error::H2Error;
use super::flow::send_data_when_capacity;
use crate::byte_chunks::ByteChunkSender;
use crate::metadata::Metadata;
use crate::status::{Code, Status};
use crate::unary::UnaryOutcome;
use ::bytes::{Bytes, BytesMut};
use ::core::pin::pin;
use ::futures_util::future::{Either, select};
use ::h2::client::{self as h2_client, SendRequest};
use ::h2::{RecvStream, SendStream};
use ::http::{Method, Request, Uri, header};
use ::std::future::poll_fn;
use ::tokio::net::TcpStream;

const GRPC_CONTENT_TYPE: &str = "application/grpc";

/// Convenience client over one HTTP/2 TCP connection.
///
/// Not the first-class transport surface — dial/`h2` only. Speaks framed bytes;
/// choose `A` when encoding the request and when decoding responses.
pub struct Channel {
    sender: SendRequest<Bytes>,
}

impl Channel {
    /// Dial `uri` (`http://host:port/...`; TLS is not supported yet).
    ///
    /// Accepts [`Uri`] or anything [`TryInto`] it (e.g. `&str`, `String`).
    pub async fn connect(uri: impl TryInto<Uri, Error: Into<H2Error>>) -> Result<Self, H2Error> {
        let uri = uri.try_into().map_err(Into::into)?;
        let scheme = uri.scheme_str().unwrap_or("http");
        if scheme != "http" {
            return Err(H2Error::message(format!(
                "unsupported uri scheme `{scheme}` (only `http` for now)"
            )));
        }
        let host = uri
            .host()
            .ok_or_else(|| H2Error::message("uri missing host"))?;
        let port = uri.port_u16().unwrap_or(80);
        let tcp = TcpStream::connect((host, port)).await?;
        let (sender, conn) = h2_client::handshake(tcp).await?;
        ::tokio::spawn(async move {
            if let Err(e) = conn.await {
                ::std::eprintln!("puroro-rpc h2 client connection error: {e}");
            }
        });
        Ok(Self { sender })
    }

    /// Send one RPC with a complete request body: gRPC-framed bytes in,
    /// [`UnaryOutcome`] out (incl. trailers).
    ///
    /// Also usable when the response body holds multiple consecutive frames.
    pub async fn unary(
        &self,
        path: &str,
        request_headers: Metadata,
        framed_request: Bytes,
    ) -> Result<UnaryOutcome, H2Error> {
        let (mut send_stream, response_fut) = self.open_stream_early(path, request_headers).await?;
        let send_fut = send_data_when_capacity(&mut send_stream, framed_request, true);
        let recv_fut = async move {
            let http_response = response_fut.await?;
            let mut headers = Metadata::from(http_response.headers().clone());
            headers.as_mut_header_map().remove(header::CONTENT_TYPE);
            let mut recv_body = http_response.into_body();
            read_unary_outcome(&mut recv_body, headers).await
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
    ) -> Result<(SendStream<Bytes>, h2_client::ResponseFuture), H2Error> {
        self.send_request(path, request_headers).await
    }

    async fn send_request(
        &self,
        path: &str,
        request_headers: Metadata,
    ) -> Result<(SendStream<Bytes>, h2_client::ResponseFuture), H2Error> {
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
            builder.body(()).map_err(H2Error::from)?
        };

        let (response_fut, send_stream) = sender.send_request(http_request, false)?;
        Ok((send_stream, response_fut))
    }
}

fn status_from_trailers(trailers: ::http::HeaderMap) -> Status {
    let metadata = Metadata::from(trailers);
    let code = metadata
        .get("grpc-status")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<i32>().ok())
        .map(Code::from_i32)
        .unwrap_or(Code::Unknown);
    let message = metadata
        .get("grpc-message")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    Status::new(code, message)
}

pub(super) async fn read_unary_outcome(
    body: &mut RecvStream,
    headers: Metadata,
) -> Result<UnaryOutcome, H2Error> {
    let mut buf = BytesMut::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk?;
        let len = chunk.len();
        buf.extend_from_slice(&chunk);
        body.flow_control()
            .release_capacity(len)
            .map_err(H2Error::from)?;
    }
    let trailers = body
        .trailers()
        .await?
        .map(Metadata::from)
        .unwrap_or_else(Metadata::new);

    Ok(UnaryOutcome {
        headers,
        body: buf.freeze(),
        trailers,
    })
}

/// Feed `RecvStream` DATA into a [`ByteChunkSender`] until end or error.
///
/// After DATA ends, reads trailers. A non-OK `grpc-status` is pushed with
/// [`ByteChunkSender::send_error`] so the peer observes it after any messages.
/// OK trailers, or no trailers, call [`ByteChunkSender::close`], which ends
/// the receiver even if another clone of `tx` is still alive.
pub(super) async fn pipe_recv_to_chunks(
    body: &mut RecvStream,
    tx: ByteChunkSender,
) -> Result<(), H2Error> {
    while let Some(chunk) = body.data().await {
        match chunk {
            Ok(chunk) => {
                let len = chunk.len();
                body.flow_control()
                    .release_capacity(len)
                    .map_err(H2Error::from)?;
                if let Err(status) = tx.send_chunk(chunk) {
                    tx.send_error(status);
                    return Ok(());
                }
            }
            Err(e) => {
                tx.send_error(Status::new(Code::Unavailable, e.to_string()));
                return Err(e.into());
            }
        }
    }
    match body.trailers().await {
        Ok(Some(trailers)) => {
            let status = status_from_trailers(trailers);
            if status.code() != Code::Ok {
                tx.send_error(status);
            }
        }
        Ok(None) => {}
        Err(e) => {
            tx.send_error(Status::new(Code::Unavailable, e.to_string()));
            return Err(e.into());
        }
    }
    tx.close();
    Ok(())
}
