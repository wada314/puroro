//! Message-body encode surface used by the field catalog and generated code.
//!
//! This is intentionally **not** part of the user-facing [`puroro::Message`]
//! trait. Library users call [`Message::encode`](::puroro::Message::encode) /
//! [`Message::encode_to_vec`](::puroro::Message::encode_to_vec) /
//! [`Message::encode_to_vec_in`](::puroro::Message::encode_to_vec_in); generated
//! impls forward those to [`encode_message`] / [`encode_message_to_vec`] /
//! [`encode_message_to_vec_in`].

use ::allocator_api2::alloc::{Allocator, Global};
use ::allocator_api2::vec::Vec as AllocVec;
use ::bytes::BufMut;
use ::bytes::buf::UninitSlice;
use ::core::cell::OnceCell;
use ::core::ptr;
use ::hashbrown::{DefaultHashBuilder, HashMap};

/// Scratch state for one root encode (`encode` / equivalent).
///
/// Nested LEN encode needs each child's [`MessageEncode::encoded_len`] both when
/// sizing a parent and when writing that child's length prefix. Passing this
/// context down the encode stack avoids O(depth²) re-walks without TLS / globals.
///
/// The body-length map is allocated lazily on first nested encode so flat
/// messages pay only for an empty [`OnceCell`]. The map uses [`hashbrown`] with
/// the same allocator type as the caller passed to [`EncodeCtx::new_in`].
#[derive(Debug)]
pub struct EncodeCtx<A: Allocator = Global> {
    /// `message as *const ()` → body wire length (no LEN prefix).
    body_lens: OnceCell<HashMap<*const (), usize, DefaultHashBuilder, A>>,
    alloc: A,
}

impl EncodeCtx<Global> {
    /// Empty context on [`Global`]; the length cache is created on first nested
    /// encode.
    #[inline]
    pub fn new() -> Self {
        Self::new_in(Global)
    }
}

impl Default for EncodeCtx<Global> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator> EncodeCtx<A> {
    /// Empty context; the length cache is created on first nested encode using
    /// `alloc`.
    #[inline]
    pub fn new_in(alloc: A) -> Self {
        Self {
            body_lens: OnceCell::new(),
            alloc,
        }
    }

    /// Cached `message.encoded_len(self)`, inserting on miss.
    #[inline]
    pub fn body_len_for<M: MessageEncode>(&mut self, message: &M) -> usize
    where
        A: Clone,
    {
        let key = ptr::from_ref(message).cast::<()>();
        if let Some(&n) = self.body_lens.get().and_then(|m| m.get(&key)) {
            return n;
        }
        let n = message.encoded_len(self);
        let alloc = self.alloc.clone();
        self.body_lens.get_or_init(|| {
            HashMap::with_capacity_and_hasher_in(32, DefaultHashBuilder::default(), alloc)
        });
        self.body_lens.get_mut().unwrap().insert(key, n);
        n
    }
}

/// Wire encode for a message body (tag-free fields + unknown bytes).
///
/// Implemented by generated messages and hand-written test / bench messages.
/// Nested-message catalog code ([`ProtoMessage`](crate::ProtoMessage)) bounds on
/// this trait, not on [`puroro::Message`].
///
/// User-facing [`Message::encode`](::puroro::Message::encode) /
/// [`Message::encode_to_vec`](::puroro::Message::encode_to_vec) /
/// [`Message::encode_to_vec_in`](::puroro::Message::encode_to_vec_in) are thin
/// wrappers around [`encode_message`] / [`encode_message_to_vec`] /
/// [`encode_message_to_vec_in`].
pub trait MessageEncode {
    /// Exact number of bytes this message body occupies on the wire.
    /// Must be consistent with [`encode_raw`](Self::encode_raw).
    fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize;

    /// Writes the message body to `buf` without a framing length prefix.
    fn encode_raw<CA: Allocator + Clone, B: BufMut>(&self, ctx: &mut EncodeCtx<CA>, buf: &mut B);
}

/// Appends the encoded message body to `buf` (creates a fresh [`EncodeCtx`] on
/// [`Global`]).
///
/// Does not reserve capacity on `buf`; the caller owns allocation strategy.
/// Prefer [`encode_message_to_vec`] / [`encode_message_to_vec_in`] when
/// allocating a fresh `Vec`. For a custom encode-context allocator, use
/// [`encode_message_in`].
#[inline]
pub fn encode_message<M: MessageEncode, B: BufMut>(message: &M, buf: &mut B) {
    encode_message_in(message, Global, buf);
}

/// Like [`encode_message`], but builds [`EncodeCtx`] with `alloc` (nested LEN
/// length cache).
#[inline]
pub fn encode_message_in<M, B, A>(message: &M, alloc: A, buf: &mut B)
where
    M: MessageEncode,
    B: BufMut,
    A: Allocator + Clone,
{
    let mut ctx = EncodeCtx::new_in(alloc);
    message.encode_raw(&mut ctx, buf);
}

/// Encodes `message` into a new `Vec<u8>` on [`Global`], sized with
/// [`MessageEncode::encoded_len`].
///
/// The length walk fills [`EncodeCtx`] so nested LEN prefixes reuse cached body
/// lengths during [`MessageEncode::encode_raw`].
#[inline]
pub fn encode_message_to_vec<M: MessageEncode>(message: &M) -> Vec<u8> {
    let mut ctx = EncodeCtx::new();
    let mut v = Vec::with_capacity(message.encoded_len(&mut ctx));
    message.encode_raw(&mut ctx, &mut v);
    v
}

/// Encodes `message` into a new allocator-aware `Vec<u8, A>`, sized with
/// [`MessageEncode::encoded_len`].
///
/// `alloc` is used both for the output buffer and for [`EncodeCtx`]'s nested
/// body-length cache.
#[inline]
pub fn encode_message_to_vec_in<M, A>(message: &M, alloc: A) -> AllocVec<u8, A>
where
    M: MessageEncode,
    A: Allocator + Clone,
{
    let mut ctx = EncodeCtx::new_in(alloc.clone());
    let len = message.encoded_len(&mut ctx);
    let mut v = AllocVec::with_capacity_in(len, alloc);
    message.encode_raw(&mut ctx, &mut AllocVecMut(&mut v));
    debug_assert_eq!(v.len(), len);
    v
}

/// [`BufMut`] adapter over [`AllocVec`] so encode can target a custom allocator.
struct AllocVecMut<'a, A: Allocator>(&'a mut AllocVec<u8, A>);

unsafe impl<A: Allocator> BufMut for AllocVecMut<'_, A> {
    #[inline]
    fn remaining_mut(&self) -> usize {
        isize::MAX as usize - self.0.len()
    }

    #[inline]
    unsafe fn advance_mut(&mut self, cnt: usize) {
        let len = self.0.len();
        let rem = self.0.capacity() - len;
        assert!(
            cnt <= rem,
            "advance_mut out of capacity ({cnt} > {rem} remaining)"
        );
        // SAFETY: caller guarantees the advanced bytes were initialized via
        // `chunk_mut`, and `cnt` fits in spare capacity.
        unsafe { self.0.set_len(len + cnt) };
    }

    #[inline]
    fn chunk_mut(&mut self) -> &mut UninitSlice {
        if self.0.capacity() == self.0.len() {
            self.0.reserve(64);
        }
        let spare = self.0.spare_capacity_mut();
        UninitSlice::uninit(spare)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::allocator_api2::alloc::Global;

    struct Empty;

    impl MessageEncode for Empty {
        fn encoded_len<CA: Allocator + Clone>(&self, _ctx: &mut EncodeCtx<CA>) -> usize {
            0
        }

        fn encode_raw<CA: Allocator + Clone, B: BufMut>(
            &self,
            _ctx: &mut EncodeCtx<CA>,
            _buf: &mut B,
        ) {
        }
    }

    #[test]
    fn encode_to_vec_in_global_matches_encode_to_vec() {
        let via_std = encode_message_to_vec(&Empty);
        let via_in = encode_message_to_vec_in(&Empty, Global);
        assert_eq!(via_std.as_slice(), via_in.as_slice());
    }

    #[test]
    fn encode_ctx_new_in_reference_allocator() {
        let alloc = &Global;
        let mut ctx = EncodeCtx::new_in(alloc);
        assert_eq!(ctx.body_len_for(&Empty), 0);
        // Second call hits the cache (still empty body).
        assert_eq!(ctx.body_len_for(&Empty), 0);
        assert!(ctx.body_lens.get().is_some());
    }
}
