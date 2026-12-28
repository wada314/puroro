//! [`puroro_rpc::h2::serve`] work-steals connections and requires
//! `AReq: Send + Sync + 'static`. Bump servers must use
//! [`puroro_rpc::h2::serve_connection`] on a pinned task instead.

use ::bumpalo::Bump;
use ::puroro_rpc::codegen::Service;
use ::puroro_rpc::h2::serve;
use ::puroro_rpc::transport::{ByteChunkStream, ResponseWriter};
use ::puroro_rpc::{Metadata, Server, Status};
use ::std::boxed::Box;
use ::std::net::SocketAddr;

#[derive(Clone)]
struct Echo;

impl<'a> Service<&'a Bump> for Echo {
    fn handles_path(&self, _path: &str) -> bool {
        true
    }

    async fn call<'c>(
        &'c self,
        _path: &'c str,
        _request_alloc: &'a Bump,
        _metadata: Metadata,
        _chunks: ByteChunkStream,
        mut writer: Box<dyn ResponseWriter + 'c>,
    ) -> Result<(), Status>
    where
        &'a Bump: 'c,
    {
        writer.send_status(&Status::ok())?;
        Ok(())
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
    let _fut = serve(server, addr);
}
