//! [`puroro_rpc::h2::serve_h2`] work-steals connections and requires
//! `AReq: Send + Sync + 'static`. Bump servers must use
//! [`puroro_rpc::h2::serve_h2_connection`] on a pinned task instead.

use ::bumpalo::Bump;
use ::puroro_rpc::h2::serve_h2;
use ::core::future::Future;
use ::core::pin::Pin;
use ::puroro_rpc::{
    ByteChunkStream, GrpcWrite, Metadata, RoutedService, Server, Status,
};
use ::std::boxed::Box;
use ::std::net::SocketAddr;

#[derive(Clone)]
struct Echo;

impl<'a> RoutedService<&'a Bump> for Echo {
    fn call<'c>(
        &'c self,
        _path: &'c str,
        _request_alloc: &'a Bump,
        _metadata: Metadata,
        _chunks: ByteChunkStream,
        mut writer: Box<dyn GrpcWrite + 'c>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Status>> + 'c>>
    where
        &'a Bump: 'c,
    {
        Box::pin(async move {
            writer.send_status(&Status::ok())?;
            Ok(())
        })
    }
}

fn main() {
    let bump = Bump::new();
    let server = Server::builder()
        .request_allocator(&bump)
        .add_service(Echo)
        .build();
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    // Bounds are checked when constructing the future (not only when polled).
    let _fut = serve_h2(server, addr);
}
