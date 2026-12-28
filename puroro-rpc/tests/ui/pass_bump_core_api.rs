//! Core [`Server`] / [`Service`] must type-check with `AReq = &Bump`
//! (no `Send` / `Sync` bound).

use ::bumpalo::Bump;
use ::puroro_rpc::codegen::Service;
use ::puroro_rpc::transport::{ByteChunkStream, ResponseWriter};
use ::puroro_rpc::{Metadata, Server, Status};
use ::std::boxed::Box;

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
    let _ = server.handle("/demo.Echo/Echo", Metadata::new(), &[]);
}
