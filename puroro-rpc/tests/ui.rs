//! Plan test 9: bump / `!Send` boundary for the companion API.
//!
//! - Pass: core [`Server`] accepts `AReq = &Bump` without a `Send` bound.
//! - Pass: [`puroro_rpc::ArenaPool`] compiles with [`puroro_rpc::h2::serve`].
//! - Fail: `Server<&Bump, _>` is not `Send`.
//! - Fail: convenience [`puroro_rpc::h2::serve`] rejects bump (`Send` required).
//! - Fail: convenience [`puroro_rpc::h2::serve`] rejects `LocalArenaPool` (`Sync` required).
//! - Fail: [`puroro_rpc::h2::TypedBidiSender`] rejects wrong message types via `BidiRequest`.

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.pass("tests/ui/pass_bump_core_api.rs");
    t.pass("tests/ui/pass_arena_pool_h2_serve.rs");
    t.compile_fail("tests/ui/fail_bump_server_not_send.rs");
    t.compile_fail("tests/ui/fail_serve_h2_rejects_bump.rs");
    t.compile_fail("tests/ui/fail_serve_h2_rejects_local_arena_pool.rs");
    t.compile_fail("tests/ui/fail_typed_bidi_sender_wrong_message.rs");
}
