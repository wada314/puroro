//! `&Bump` request allocators keep the server on one worker: not `Send`.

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

fn assert_send<T: Send>(_: &T) {}

fn main() {
    let bump = Bump::new();
    let server = Server::builder()
        .request_allocator(&bump)
        .add_service(Echo)
        .build();
    assert_send(&server);
}
