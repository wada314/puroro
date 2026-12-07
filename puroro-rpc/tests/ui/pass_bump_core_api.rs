//! Core [`Server`] / [`RoutedService`] must type-check with `AReq = &Bump`
//! (no `Send` / `Sync` bound).

use ::bumpalo::Bump;
use ::core::future::Future;
use ::core::pin::Pin;
use ::puroro_rpc::{
    ByteChunkStream, GrpcWrite, Metadata, RoutedService, Server, Status,
};
use ::std::boxed::Box;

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
    let _ = server.handle("/demo.Echo/Echo", Metadata::new(), &[]);
}
