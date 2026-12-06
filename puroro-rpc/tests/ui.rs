//! Plan test 9: bump / `!Send` boundary for the companion API.
//!
//! - Pass: core [`Server`] accepts `AReq = &Bump` without a `Send` bound.
//! - Fail: `Server<&Bump, _>` is not `Send`.
//! - Fail: convenience [`puroro_rpc::h2::serve_h2`] rejects bump (`Send` required).

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.pass("tests/ui/pass_bump_core_api.rs");
    t.compile_fail("tests/ui/fail_bump_server_not_send.rs");
    t.compile_fail("tests/ui/fail_serve_h2_rejects_bump.rs");
}
