//! Sending a message type without `BidiRequest<Tag>` through
//! [`puroro_rpc::h2::TypedBidiSender`] must fail to compile.

use ::allocator_api2::alloc::Allocator;
use ::bumpalo::Bump;
use ::puroro_rpc::h2::{BidiRequest, TypedBidiSender};
use ::puroro_sample_generated::{Address, Task};

#[derive(Debug)]
struct ChatTag;

impl<A> BidiRequest<ChatTag> for Task<A> where A: Allocator + Clone {}

async fn send_messages(tx: &mut TypedBidiSender<ChatTag>) {
    let mut bump = Bump::new();
    let task = Task::new_in(&bump);
    let _ = tx.send(&task).await;
    drop(task);
    bump.reset();

    let wrong = Address::new_in(&bump);
    let _ = tx.send(&wrong).await;
}

fn main() {
    let _ = send_messages;
}
