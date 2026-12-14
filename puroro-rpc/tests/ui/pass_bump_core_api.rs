//! Core [`Server`] / [`RoutedService`] must type-check with `AReq = &Bump`
//! (no `Send` / `Sync` bound).

use ::bumpalo::Bump;
use ::puroro_rpc::{
    ByteChunkStream, GrpcWrite, Metadata, RoutedService, Server, Status,
};
use ::std::boxed::Box;

struct Echo;

impl<'a> RoutedService<&'a Bump> for Echo {
    fn handles_path(&self, _path: &str) -> bool {
        true
    }

    async fn call<'c>(
        &'c self,
        _path: &'c str,
        _request_alloc: &'a Bump,
        _metadata: Metadata,
        _chunks: ByteChunkStream,
        mut writer: Box<dyn GrpcWrite + 'c>,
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
