//! [`puroro_rpc::h2::serve_h2`] work-steals connections and requires
//! `AReq: Send + Sync + 'static`. Bump servers must use
//! [`puroro_rpc::h2::serve_h2_connection`] on a pinned task instead.

use ::bumpalo::Bump;
use ::puroro_rpc::h2::serve_h2;
use ::puroro_rpc::{Code, Metadata, RoutedService, Server, Status, UnaryOutcome};
use ::std::net::SocketAddr;

#[derive(Clone)]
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
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    // Bounds are checked when constructing the future (not only when polled).
    let _fut = serve_h2(server, addr);
}
