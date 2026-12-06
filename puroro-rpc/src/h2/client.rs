//! Feature `h2` client adapter: dial TCP + HTTP/2, exchange framed unary bytes.

use super::error::H2Error;
use crate::metadata::Metadata;
use crate::unary::UnaryOutcome;
use ::bytes::{Bytes, BytesMut};
use ::h2::client::{self as h2_client, SendRequest};
use ::http::{Method, Request, Uri, header};
use ::std::future::poll_fn;
use ::tokio::net::TcpStream;

const GRPC_CONTENT_TYPE: &str = "application/grpc";

/// Convenience client over one HTTP/2 TCP connection.
///
/// Not the first-class transport surface — dial/`h2` only. Speaks framed bytes;
/// choose `A` when encoding the request and when decoding
/// [`UnaryOutcome::body`](crate::UnaryOutcome::body).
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
    /// Also used for sync buffered server-streaming: the response [`UnaryOutcome::body`]
    /// may contain multiple consecutive frames ([`crate::decode_frames`]).
    /// Does not allocate protobuf messages — callers encode/decode with their `A`.
    pub async fn unary(
        &self,
        path: &str,
        request_headers: Metadata,
        framed_request: Bytes,
    ) -> Result<UnaryOutcome, H2Error> {
        let mut sender = self.sender.clone();
        // Wait until the connection can accept a new stream.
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

        let (response_fut, mut send_stream) = sender.send_request(http_request, false)?;
        send_stream.send_data(framed_request, true)?;

        let http_response = response_fut.await?;
        let mut headers = Metadata::from(http_response.headers().clone());
        // Drop hop-by-hop content-type from the initial-header bag callers see as gRPC metadata.
        headers.as_mut_header_map().remove(header::CONTENT_TYPE);

        let mut body = http_response.into_body();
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
}
