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
use ::core::{mem, ptr};
use ::hashbrown::{DefaultHashBuilder, HashMap};

/// Cache key for [`EncodeCtx::body_lens`].
///
/// A raw pointer (`*const ()`) alone is not unique across messages in one
/// encode tree:
///
/// 1. **Parent vs. inline child (`depth`).** Under `#[repr(Rust)]`, an inline
///    child message can sit at offset 0 of its parent, giving
///    `ptr(&parent) == ptr(&parent.child)`. Including `size_of::<M>()` alone is
///    not enough to separate them: a parent with a ZST `MessageCommon`
///    (`Bits = ()`, `Global`, `DiscardUnknowns` / `RejectUnknowns`) whose
///    `OneofSlot` (`Option<...>`) is niche-optimized into an inline child's
///    niche (e.g. a `NonNull` inside a repeated/map `UnmanagedVec`, or an inner
///    oneof discriminant)—as well as any single-field `MessageEncode`
///    wrapper—has both the same address *and* the same `size_of::<M>()` as its
///    child, yet a different wire length (the parent adds tag + LEN prefix).
///    Tracking nesting `depth` via [`EncodeCtx::with_nested`] separates
///    ancestors from descendants unconditionally.
/// 2. **ZST vs. non-ZST siblings (`size`).** An empty message with no presence
///    bits, `Global`, and a ZST unknown store has `size_of::<M>() == 0` and can
///    share both address and `depth` with an adjacent non-ZST sibling field.
///    `MessageEncode` does not require `'static` (messages may carry non-`'static`
///    arena allocators like `&'a Bump`), so `TypeId` is unavailable; `size`
///    distinguishes ZST siblings from non-ZST siblings (and any two generated
///    ZST messages have no fields or unknown store, so both encode to length 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct BodyLenKey {
    ptr: *const (),
    depth: usize,
    size: usize,
}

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
    /// `(message ptr, nesting depth, size_of::<M>())` → body wire length (no LEN prefix).
    body_lens: OnceCell<HashMap<BodyLenKey, usize, DefaultHashBuilder, A>>,
    depth: usize,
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
            depth: 0,
            alloc,
        }
    }

    #[inline]
    pub(crate) fn with_nested<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        struct DepthGuard<'a, A: Allocator> {
            ctx: &'a mut EncodeCtx<A>,
            prev: usize,
        }

        impl<A: Allocator> Drop for DepthGuard<'_, A> {
            #[inline]
            fn drop(&mut self) {
                self.ctx.depth = self.prev;
            }
        }

        let prev = self.depth;
        self.depth = prev + 1;
        let guard = DepthGuard { ctx: self, prev };
        f(guard.ctx)
    }

    /// Cached `message.encoded_len(self)`, inserting on miss.
    #[inline]
    pub fn body_len_for<M: MessageEncode>(&mut self, message: &M) -> usize
    where
        A: Clone,
    {
        let key = BodyLenKey {
            ptr: ptr::from_ref(message).cast::<()>(),
            depth: self.depth,
            size: mem::size_of::<M>(),
        };
        if let Some(&n) = self.body_lens.get().and_then(|m| m.get(&key)) {
            return n;
        }
        let n = self.with_nested(|ctx| message.encoded_len(ctx));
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

    #[test]
    fn encode_ctx_distinguishes_inline_child_at_parent_address() {
        use crate::fields::wire::encode_type::EncodeType;
        use crate::fields::wire::proto_message::ProtoMessage;

        struct Inner(u8);

        impl MessageEncode for Inner {
            fn encoded_len<CA: Allocator + Clone>(&self, _ctx: &mut EncodeCtx<CA>) -> usize {
                2
            }

            fn encode_raw<CA: Allocator + Clone, B: BufMut>(
                &self,
                _ctx: &mut EncodeCtx<CA>,
                buf: &mut B,
            ) {
                buf.put_slice(&[0x08, self.0]);
            }
        }

        // Put `inner` at offset 0 so `ptr::from_ref(&outer) == ptr::from_ref(&outer.inner)`.
        #[repr(C)]
        struct Outer {
            inner: Inner,
            trailing_tag: u8,
        }

        impl MessageEncode for Outer {
            fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
                1 + ProtoMessage::payload_len::<Global, CA>(&self.inner, ctx) + 2
            }

            fn encode_raw<CA: Allocator + Clone, B: BufMut>(
                &self,
                ctx: &mut EncodeCtx<CA>,
                buf: &mut B,
            ) {
                buf.put_u8(0x0a);
                ProtoMessage::encode_payload::<Global, B, CA>(&self.inner, ctx, buf);
                buf.put_slice(&[0x10, self.trailing_tag]);
            }
        }

        struct Top {
            outer: Outer,
        }

        impl MessageEncode for Top {
            fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
                1 + ProtoMessage::payload_len::<Global, CA>(&self.outer, ctx)
            }

            fn encode_raw<CA: Allocator + Clone, B: BufMut>(
                &self,
                ctx: &mut EncodeCtx<CA>,
                buf: &mut B,
            ) {
                buf.put_u8(0x0a);
                ProtoMessage::encode_payload::<Global, B, CA>(&self.outer, ctx, buf);
            }
        }

        let top = Top {
            outer: Outer {
                inner: Inner(42),
                trailing_tag: 7,
            },
        };
        assert_eq!(
            ptr::from_ref(&top.outer).cast::<()>(),
            ptr::from_ref(&top.outer.inner).cast::<()>()
        );
        let bytes = encode_message_to_vec(&top);
        // top: field 1 len 6 -> outer: (field 1 len 2 -> [0x08, 42]) + [0x10, 7]
        assert_eq!(bytes, vec![0x0a, 6, 0x0a, 2, 0x08, 42, 0x10, 7]);
    }

    #[test]
    fn encode_ctx_distinguishes_zst_and_non_zst_siblings_at_same_address() {
        struct ZstFixed;
        impl MessageEncode for ZstFixed {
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

        struct NonEmpty(u8);
        impl MessageEncode for NonEmpty {
            fn encoded_len<CA: Allocator + Clone>(&self, _ctx: &mut EncodeCtx<CA>) -> usize {
                self.0 as usize
            }

            fn encode_raw<CA: Allocator + Clone, B: BufMut>(
                &self,
                _ctx: &mut EncodeCtx<CA>,
                _buf: &mut B,
            ) {
            }
        }

        #[repr(C)]
        struct Siblings {
            zst: ZstFixed,
            val: NonEmpty,
        }

        let s = Siblings {
            zst: ZstFixed,
            val: NonEmpty(5),
        };
        assert_eq!(
            ptr::from_ref(&s.zst).cast::<()>(),
            ptr::from_ref(&s.val).cast::<()>()
        );
        let mut ctx = EncodeCtx::new();
        assert_eq!(ctx.body_len_for(&s.zst), 0);
        assert_eq!(ctx.body_len_for(&s.val), 5);
    }
}
