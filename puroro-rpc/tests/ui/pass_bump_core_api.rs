//! Core [`Server`] / [`RoutedService`] must type-check with `AReq = &Bump`
//! (no `Send` / `Sync` bound).

use ::bumpalo::Bump;
use ::puroro_rpc::{Code, Metadata, RoutedService, Server, Status, UnaryOutcome};

struct Echo;

impl<'a> RoutedService<&'a Bump> for Echo {
    fn call(
        &self,
        _path: &str,
        _request_alloc: &'a Bump,
        _metadata: Metadata,
        _framed_request: &[u8],
    ) -> UnaryOutcome {
        UnaryOutcome::from_status(Status::new(Code::Ok, ""))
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
