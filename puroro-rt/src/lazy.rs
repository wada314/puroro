//! Catalog and wire-codec integration for [`puroro::Lazy`].

use ::allocator_api2::alloc::Allocator;
use ::bytes::{Buf, BufMut};
use ::protobuf_core::FieldNumber;
use ::puroro::{DecodeError, Lazy, Message, RECURSION_LIMIT};
use ::unmanaged::{CloneIn, DeallocateIn};

use crate::DecodeBuf;

use crate::fields::shared::{CloneBound, DeallocateBound, MessageBindingMut};
use crate::message_encode::{EncodeCtx, MessageEncode};
use crate::message_merge::MessageMerge;

impl<M> DeallocateBound<M::Alloc> for Lazy<M>
where
    M: Message,
    M::Alloc: Clone,
{
    #[inline]
    fn deallocate_bound<Cx: MessageBindingMut<M::Alloc>>(self, common: &Cx) {
        // SAFETY: `common.alloc()` matches `M::Alloc` used to build `Lazy<M>`,
        // and `Lazy<M>` owns its allocator via `LazyConverter`.
        unsafe { DeallocateIn::deallocate_in(self, common.alloc()) }
    }
}

impl<M> CloneBound<M::Alloc> for Lazy<M>
where
    M: Message + CloneIn<M::Alloc>,
    M::Alloc: Clone,
{
    #[inline]
    fn clone_bound<Cx: MessageBindingMut<M::Alloc>>(&self, _common: &Cx, alloc: M::Alloc) -> Self {
        CloneIn::clone_in(self, alloc)
    }
}

impl<M> MessageEncode for Lazy<M>
where
    M: Message + MessageEncode,
    M::Alloc: Clone,
{
    #[inline]
    fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
        if let Some(raw) = self.raw_bytes() {
            raw.len()
        } else {
            self.as_parsed()
                .expect("Lazy always holds raw bytes or a parsed message")
                .encoded_len(ctx)
        }
    }

    #[inline]
    fn encode_raw<CA: Allocator + Clone, B: BufMut>(&self, ctx: &mut EncodeCtx<CA>, buf: &mut B) {
        if let Some(raw) = self.raw_bytes() {
            buf.put_slice(raw);
        } else {
            self.as_parsed()
                .expect("Lazy always holds raw bytes or a parsed message")
                .encode_raw(ctx, buf);
        }
    }
}

impl<M> MessageMerge for Lazy<M>
where
    M: Message + MessageMerge,
    M::Alloc: Clone,
{
    fn merge_from_with_depth<B: DecodeBuf>(
        &mut self,
        buf: &mut B,
        depth: usize,
        end_group: Option<FieldNumber>,
    ) -> Result<(), DecodeError> {
        if depth >= RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        debug_assert!(
            end_group.is_none(),
            "Lazy<M> does not support group encoding"
        );
        if end_group.is_some() {
            return Err(DecodeError::InvalidTag);
        }
        self.__merge_with(
            depth,
            buf,
            |buf, raw| {
                let rem = buf.remaining();
                raw.reserve(rem);
                while buf.has_remaining() {
                    let chunk = buf.chunk();
                    let len = chunk.len();
                    raw.extend_from_slice(chunk);
                    buf.advance(len);
                }
                Ok(())
            },
            |buf, msg| msg.merge_from_with_depth(buf, depth, end_group),
        )
    }

    fn merge_from_slice(&mut self, slice: &[u8], depth: usize) -> Result<(), DecodeError> {
        if depth >= RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        self.__merge_with(
            depth,
            slice,
            |slice, raw| {
                raw.extend_from_slice(slice);
                Ok(())
            },
            |slice, msg| msg.merge_from_slice(slice, depth),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ScopedBuf;
    use crate::decode::{decode_varint, next_tag};
    use crate::encode::{encode_varint, encoded_len_varint};
    use crate::fields::shared::field_presence::{Explicit, LegacyRequired, Message as MsgPresence};
    use crate::fields::shared::value_layout::{Boxed, Inline};
    use crate::fields::shared::{FieldCloneIn, FieldDeallocate, FieldEncode, MessageCommon};
    use crate::fields::singular::SingularField;
    use crate::fields::wire::proto_message::ProtoMessage;
    use crate::{DefaultIn, encode_message_to_vec};
    use ::allocator_api2::alloc::Global;
    use ::allocator_api2::vec::Vec as AllocVec;
    use ::bitvec::array::BitArray;
    use ::bitvec::order::Lsb0;
    use ::bytes::Buf;
    use ::core::iter;
    use ::protobuf_core::Varint;
    use ::puroro::{UnknownField, WireType};

    type Bits1 = BitArray<[u8; 1], Lsb0>;
    type TestCommon = MessageCommon<Bits1, Global>;

    /// Minimal concrete `Message + MessageEncode + MessageMerge` for catalog tests:
    /// field 1 = `int32 x` (varint). Fails UTF-8 when field 2 appears.
    #[derive(Debug, PartialEq)]
    struct Leaf<A: Allocator + Clone = Global> {
        alloc: A,
        x: i32,
        bad: bool,
    }

    impl<A: Allocator + Clone> DefaultIn<A> for Leaf<A> {
        fn default_in(alloc: A) -> Self {
            Self {
                alloc,
                x: 0,
                bad: false,
            }
        }
    }

    impl<A: Allocator + Clone> CloneIn<A> for Leaf<A> {
        fn clone_in(&self, alloc: A) -> Self {
            Self {
                alloc,
                x: self.x,
                bad: self.bad,
            }
        }
    }

    impl<A: Allocator + Clone> DeallocateIn<A> for Leaf<A> {
        unsafe fn deallocate_in(self, _alloc: &A) {
            drop(self);
        }
    }

    impl<A: Allocator + Clone> MessageEncode for Leaf<A> {
        fn encoded_len<CA: Allocator + Clone>(&self, _ctx: &mut EncodeCtx<CA>) -> usize {
            if self.x != 0 {
                1 + encoded_len_varint(Varint::from_int32(self.x))
            } else {
                0
            }
        }

        fn encode_raw<CA: Allocator + Clone, B: BufMut>(
            &self,
            _ctx: &mut EncodeCtx<CA>,
            buf: &mut B,
        ) {
            if self.x != 0 {
                buf.put_u8(0x08);
                encode_varint(Varint::from_int32(self.x), buf);
            }
        }
    }

    impl<A: Allocator + Clone> MessageMerge for Leaf<A> {
        fn merge_from_with_depth<B: DecodeBuf>(
            &mut self,
            buf: &mut B,
            depth: usize,
            end_group: Option<FieldNumber>,
        ) -> Result<(), DecodeError> {
            if depth >= RECURSION_LIMIT {
                return Err(DecodeError::RecursionLimitExceeded);
            }
            while let Some((num, wt)) = next_tag(buf, end_group)? {
                match (num.as_u32(), wt) {
                    (1, WireType::Varint) => {
                        let v = decode_varint(buf)?;
                        self.x = v as i32;
                    }
                    (2, WireType::Varint) => {
                        let _ = decode_varint(buf)?;
                        return Err(DecodeError::InvalidUtf8);
                    }
                    _ => return Err(DecodeError::InvalidTag),
                }
            }
            Ok(())
        }
    }

    impl<A: Allocator + Clone> Message for Leaf<A> {
        type Alloc = A;
        const FULL_NAME: &'static str = "test.Leaf";

        fn new_in(alloc: A) -> Self {
            Self::default_in(alloc)
        }

        fn allocator(&self) -> &A {
            &self.alloc
        }

        fn encode<B: BufMut>(&self, buf: &mut B) {
            crate::encode_message(self, buf);
        }

        fn encode_in<B: BufMut>(&self, alloc: A, buf: &mut B) {
            crate::encode_message_in(self, alloc, buf);
        }

        fn encode_to_vec(&self) -> Vec<u8> {
            encode_message_to_vec(self)
        }

        fn encode_to_vec_in(&self, alloc: A) -> AllocVec<u8, A> {
            crate::encode_message_to_vec_in(self, alloc)
        }

        fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
            crate::merge_message(self, buf)
        }

        fn __merge_from_slice_with_depth(
            &mut self,
            slice: &[u8],
            depth: usize,
        ) -> Result<(), DecodeError> {
            MessageMerge::merge_from_slice(self, slice, depth)
        }

        fn unknown_fields(&self) -> impl Iterator<Item = UnknownField<'_>> + '_ {
            iter::empty()
        }
    }

    #[test]
    fn boxed_singular_lazy_field_merge_passthrough_clone_and_drop() {
        let mut common = TestCommon::new_in(Bits1::ZERO, Global);
        let mut field =
            SingularField::<ProtoMessage<Lazy<Leaf>>, MsgPresence, 1, Global, Boxed>::new_in(
                Global,
            );
        assert!(field.bind(&common).get().is_none());

        // Merge invalid inner field 2=1 lazily: outer merge succeeds without parsing.
        let mut part1: &[u8] = &[2, 0x10, 0x01];
        let mut scoped1 = ScopedBuf::new(&mut part1);
        field
            .bind_mut(&mut common)
            .merge(WireType::Len, &mut scoped1, 0)
            .unwrap();

        let lazy = field.bind(&common).get().expect("present");
        assert!(!lazy.is_parsed());
        assert_eq!(lazy.raw_bytes(), Some(&[0x10u8, 0x01][..]));

        // Pass-through encode preserves raw bytes identically.
        let mut ctx = EncodeCtx::new();
        assert_eq!(field.encoded_len(&common, &mut ctx), 4);
        let mut encoded = Vec::new();
        field.encode_raw(&common, &mut ctx, &mut encoded);
        assert_eq!(encoded, vec![0x0a, 2, 0x10, 0x01]);

        // Clone preserves unparsed raw state.
        let mut cloned = field.clone_field(&common, Global);
        assert!(!cloned.bind(&common).get().unwrap().is_parsed());

        // Calling get() now triggers the deferred error.
        assert_eq!(
            field.bind(&common).get().unwrap().get().unwrap_err(),
            DecodeError::InvalidUtf8
        );

        field.deallocate(&common);
        cloned.deallocate(&common);
        common.deallocate();
    }

    #[test]
    fn inline_singular_lazy_field_split_chunk_merge_and_required() {
        let mut common = TestCommon::new_in(Bits1::ZERO, Global);
        let mut field = SingularField::<
            ProtoMessage<Lazy<Leaf>>,
            LegacyRequired<0>,
            1,
            Global,
            Inline,
        >::new_in(Global);
        assert!(field.bind(&common).get().is_none());
        assert_eq!(
            field.validate_required(&common),
            Err(DecodeError::MissingRequiredField { field_number: 1 })
        );

        // Split wire chunk: length 2 split across two slices (`0x02, 0x08` + `0x2a`).
        let a: &[u8] = &[2, 0x08];
        let b: &[u8] = &[0x2a];
        let mut chained = a.chain(b);
        let mut scoped = ScopedBuf::new(&mut chained);
        field
            .bind_mut(&mut common)
            .merge(WireType::Len, &mut scoped, 0)
            .unwrap();
        field.validate_required(&common).unwrap();

        assert_eq!(field.bind(&common).get().unwrap().get().unwrap().x, 42);

        // Second occurrence merges by appending raw bytes and clearing cache.
        let mut second: &[u8] = &[2, 0x08, 0x07];
        let mut scoped2 = ScopedBuf::new(&mut second);
        field
            .bind_mut(&mut common)
            .merge(WireType::Len, &mut scoped2, 0)
            .unwrap();
        assert!(!field.bind(&common).get().unwrap().is_parsed());
        assert_eq!(field.bind(&common).get().unwrap().get().unwrap().x, 7);

        let mut field2 =
            SingularField::<ProtoMessage<Lazy<Leaf>>, Explicit<1>, 2, Global, Inline>::new_in(
                Global,
            );
        let mut ctx = EncodeCtx::new();
        assert_eq!(field2.encoded_len(&common, &mut ctx), 0);
        field2.bind_mut(&mut common).clear();

        field.deallocate(&common);
        field2.deallocate(&common);
        common.deallocate();
    }

    #[test]
    fn recursion_limit_given_left_encode_and_duplicate_malformed_frames() {
        let mut common = TestCommon::new_in(Bits1::ZERO, Global);
        let mut field =
            SingularField::<ProtoMessage<Lazy<Leaf>>, MsgPresence, 1, Global, Boxed>::new_in(
                Global,
            );

        // depth >= RECURSION_LIMIT fails on both slice and split-chunk merges.
        let mut wire: &[u8] = &[2, 0x08, 0x01];
        let mut scoped = ScopedBuf::new(&mut wire);
        assert_eq!(
            field
                .bind_mut(&mut common)
                .merge(WireType::Len, &mut scoped, RECURSION_LIMIT - 1),
            Err(DecodeError::RecursionLimitExceeded)
        );
        let mut lazy_direct = Lazy::<Leaf>::new();
        assert_eq!(
            MessageMerge::merge_from_slice(&mut lazy_direct, &[0x08, 0x01], RECURSION_LIMIT),
            Err(DecodeError::RecursionLimitExceeded)
        );
        let mut s: &[u8] = &[0x08, 0x01];
        let mut sb = ScopedBuf::new(&mut s);
        assert_eq!(
            MessageMerge::merge_from_with_depth(&mut lazy_direct, &mut sb, RECURSION_LIMIT, None),
            Err(DecodeError::RecursionLimitExceeded)
        );

        // Duplicate malformed frames: truncated varint `[0x08, 0x80]` + `[0x01]` must NOT splice
        // into valid `x = 128`.
        let mut bad_part1: &[u8] = &[2, 0x08, 0x80];
        let mut s1 = ScopedBuf::new(&mut bad_part1);
        field
            .bind_mut(&mut common)
            .merge(WireType::Len, &mut s1, 0)
            .unwrap();
        let mut bad_part2: &[u8] = &[1, 0x01];
        let mut s2 = ScopedBuf::new(&mut bad_part2);
        field
            .bind_mut(&mut common)
            .merge(WireType::Len, &mut s2, 0)
            .unwrap();
        assert_eq!(
            field.bind(&common).get().unwrap().get().unwrap_err(),
            DecodeError::UnexpectedEof
        );

        // Mutating via get_mut() enters GivenLeft and encoded_len / encode_raw encode the mutated M.
        field.bind_mut(&mut common).clear();
        let mut valid_wire: &[u8] = &[2, 0x08, 0x05];
        let mut sv = ScopedBuf::new(&mut valid_wire);
        field
            .bind_mut(&mut common)
            .merge(WireType::Len, &mut sv, 0)
            .unwrap();
        field.bind_mut(&mut common).get_mut().get_mut().unwrap().x = 42;
        assert!(field.bind(&common).get().unwrap().raw_bytes().is_none());
        let mut ctx = EncodeCtx::new();
        assert_eq!(field.encoded_len(&common, &mut ctx), 4);
        let mut out = Vec::new();
        field.encode_raw(&common, &mut ctx, &mut out);
        assert_eq!(out, vec![0x0a, 2, 0x08, 42]);

        field.deallocate(&common);
        common.deallocate();
    }
}
