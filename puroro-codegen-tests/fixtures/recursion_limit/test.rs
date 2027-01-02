//! Decode rejects a stack deeper than `RECURSION_LIMIT`.

use crate::recursion_limit::{Holder, Nest, Wrap};
use ::puroro::{DecodeError, Message, RECURSION_LIMIT};
use ::puroro_rt::{MessageMerge, ScopedBuf};

fn encode_nest_levels(levels: usize) -> Vec<u8> {
    let mut payload = Vec::new();
    for _ in 0..levels {
        let inner = payload;
        let mut outer = Vec::new();
        outer.push(0x0a); // field 1, LEN
        let mut len = inner.len() as u64;
        loop {
            let mut byte = (len & 0x7f) as u8;
            len >>= 7;
            if len != 0 {
                byte |= 0x80;
            }
            outer.push(byte);
            if len == 0 {
                break;
            }
        }
        outer.extend_from_slice(&inner);
        payload = outer;
    }
    payload
}

#[test]
fn rejects_at_recursion_limit() {
    let over = encode_nest_levels(RECURSION_LIMIT);
    let eager_over: Result<Nest, _> = Nest::decode(&over[..]);
    assert_eq!(eager_over.err(), Some(DecodeError::RecursionLimitExceeded));

    let ok = encode_nest_levels(RECURSION_LIMIT - 1);
    let eager_ok: Result<Nest, _> = Nest::decode(&ok[..]);
    eager_ok.expect("within limit");
}

fn encode_holder(item: &[u8]) -> Vec<u8> {
    let mut outer = Vec::new();
    outer.push(0x0a); // field 1, LEN
    let mut len = item.len() as u64;
    loop {
        let mut byte = (len & 0x7f) as u8;
        len >>= 7;
        if len != 0 {
            byte |= 0x80;
        }
        outer.push(byte);
        if len == 0 {
            break;
        }
    }
    outer.extend_from_slice(item);
    outer
}

fn merge_at<M: MessageMerge + Default>(bytes: &[u8], depth: usize) -> Result<M, DecodeError> {
    let mut message = M::default();
    let mut cursor = bytes;
    let mut scoped = ScopedBuf::new(&mut cursor);
    MessageMerge::merge_from_with_depth(&mut message, &mut scoped, depth, None)?;
    Ok(message)
}

#[test]
fn nesting_beyond_limit_fails() {
    let with_item = encode_holder(&[0x08, 0x01]);
    assert!(matches!(
        merge_at::<Holder>(&with_item, RECURSION_LIMIT - 1),
        Err(DecodeError::RecursionLimitExceeded)
    ));

    let wrap = encode_holder(&with_item);
    assert!(matches!(
        merge_at::<Wrap>(&wrap, RECURSION_LIMIT - 2),
        Err(DecodeError::RecursionLimitExceeded)
    ));
}
