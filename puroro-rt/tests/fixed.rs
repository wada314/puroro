//! Round-trip tests for fixed-width scalar catalog types.

use ::allocator_api2::alloc::{Allocator, Global};
use ::allocator_api2::vec::Vec as AllocVec;
use ::bitvec::array::BitArray;
use ::bitvec::order::Lsb0;
use ::bytes::{Buf, BufMut};
use ::protobuf_core::FieldNumber;
use ::puroro::{DecodeBuf, DecodeError, Message};
use ::puroro_rt::decode::{next_tag, skip_field_and_save};
use ::puroro_rt::{
    EncodeCtx, Expanded, Explicit, FieldDeallocate, FieldEncode, MessageCommon, MessageEncode,
    MessageMerge, Packed, ProtoDouble, ProtoFixed32, ProtoFloat, RepeatedField, SingularField,
};

/// Minimal message exercising singular + packed + expanded fixed fields.
struct FixedDemo<A: Allocator + Clone = Global> {
    _common: MessageCommon<BitArray<[u8; 1], Lsb0>, A>,
    code: SingularField<ProtoFixed32, Explicit<0>, 1, A>,
    altitude: SingularField<ProtoFloat, Explicit<1>, 2, A>,
    samples: RepeatedField<ProtoDouble, Packed, 3, A>,
    tags: RepeatedField<ProtoFixed32, Expanded, 4, A>,
}

impl FixedDemo<Global> {
    fn new() -> Self {
        Self::new_in(Global)
    }
}

impl<A: Allocator + Clone> FixedDemo<A> {
    fn new_in(alloc: A) -> Self {
        Self {
            _common: MessageCommon::new_in(BitArray::ZERO, alloc.clone()),
            code: SingularField::new_in(alloc.clone()),
            altitude: SingularField::new_in(alloc.clone()),
            samples: RepeatedField::new_in(alloc.clone()),
            tags: RepeatedField::new_in(alloc),
        }
    }
}

impl<A: Allocator + Clone + Default> Default for FixedDemo<A> {
    fn default() -> Self {
        Self::new_in(A::default())
    }
}

impl<A: Allocator + Clone> Drop for FixedDemo<A> {
    fn drop(&mut self) {
        self.code.deallocate(&self._common);
        self.altitude.deallocate(&self._common);
        self.samples.deallocate(&self._common);
        self.tags.deallocate(&self._common);
        self._common.deallocate();
    }
}

impl<A: Allocator + Clone> ::unmanaged::DeallocateIn<A> for FixedDemo<A> {
    #[inline]
    unsafe fn deallocate_in(self, _alloc: &A) {
        drop(self);
    }
}

impl<A: Allocator + Clone> MessageEncode for FixedDemo<A> {
    fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
        let c = &self._common;
        self.code.encoded_len(c, ctx)
            + self.altitude.encoded_len(c, ctx)
            + self.samples.encoded_len(c, ctx)
            + self.tags.encoded_len(c, ctx)
            + c.unknown_fields.len()
    }

    fn encode_raw<CA: Allocator + Clone, B: BufMut>(&self, ctx: &mut EncodeCtx<CA>, buf: &mut B) {
        let c = &self._common;
        self.code.encode_raw(c, ctx, buf);
        self.altitude.encode_raw(c, ctx, buf);
        self.samples.encode_raw(c, ctx, buf);
        self.tags.encode_raw(c, ctx, buf);
        buf.put_slice(&c.unknown_fields);
    }
}

impl<A: Allocator + Clone> MessageMerge for FixedDemo<A> {
    fn merge_from_with_depth<B: DecodeBuf>(
        &mut self,
        buf: &mut B,
        depth: usize,
        end_group: Option<FieldNumber>,
    ) -> Result<(), DecodeError> {
        if depth >= ::puroro::RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        while let Some((field_number, wire_type)) = next_tag(buf, end_group)? {
            match field_number.as_u32() {
                1 => self
                    .code
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                2 => self
                    .altitude
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                3 => self
                    .samples
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                4 => self
                    .tags
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                _ => skip_field_and_save(
                    field_number,
                    wire_type,
                    buf,
                    &mut self._common.unknown_fields,
                    self._common.alloc.clone(),
                )?,
            }
        }
        Ok(())
    }
}

impl<A: Allocator + Clone> ::unmanaged::DefaultIn<A> for FixedDemo<A> {
    #[inline]
    fn default_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }
}

impl<A: Allocator + Clone> Message for FixedDemo<A> {
    type Alloc = A;
    const FULL_NAME: &'static str = "test.FixedDemo";

    fn new_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }

    fn allocator(&self) -> &A {
        &self._common.alloc
    }

    fn encode<B: BufMut>(&self, buf: &mut B) {
        ::puroro_rt::encode_message(self, buf)
    }

    fn encode_in<B: BufMut>(&self, alloc: A, buf: &mut B)
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_in(self, alloc, buf)
    }

    fn encode_to_vec(&self) -> Vec<u8> {
        ::puroro_rt::encode_message_to_vec(self)
    }

    fn encode_to_vec_in(&self, alloc: A) -> AllocVec<u8, A>
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_to_vec_in(self, alloc)
    }

    fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
        ::puroro_rt::merge_message(self, buf)
    }

    fn unknown_fields(&self) -> impl Iterator<Item = ::puroro::UnknownField<'_>> + '_ {
        self._common.iter_unknown_fields()
    }

    fn validate(&self) -> Result<(), DecodeError> {
        Ok(())
    }
}

#[test]
fn fixed_singular_and_repeated_roundtrip() {
    let mut msg = FixedDemo::new();
    *msg.code.bind_mut(&mut msg._common).value_mut() = 0xA1B2_C3D4;
    *msg.altitude.bind_mut(&mut msg._common).value_mut() = 12.5;
    {
        let mut samples = msg.samples.bind_mut(&mut msg._common).values_mut();
        samples.push(1.25);
        samples.push(-2.5);
        samples.push(3.0);
    }
    {
        let mut tags = msg.tags.bind_mut(&mut msg._common).values_mut();
        tags.push(7);
        tags.push(8);
        tags.push(9);
    }

    let bytes = msg.encode_to_vec();
    let decoded = FixedDemo::<Global>::decode(&bytes[..]).unwrap();

    assert_eq!(
        decoded.code.bind(&decoded._common).optional().get(),
        0xA1B2_C3D4
    );
    assert_eq!(
        decoded.altitude.bind(&decoded._common).optional().get(),
        12.5
    );
    assert_eq!(
        decoded.samples.bind(&decoded._common).as_slice(),
        &[1.25, -2.5, 3.0]
    );
    assert_eq!(decoded.tags.bind(&decoded._common).as_slice(), &[7, 8, 9]);
}

#[test]
fn packed_fixed32_dual_form_decode() {
    // Expanded fixed32 (wire type 5) for field 4: values 1, 2
    let mut bytes = Vec::new();
    // tag = (4 << 3) | 5 = 37
    bytes.push(37);
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.push(37);
    bytes.extend_from_slice(&2u32.to_le_bytes());
    // Packed LEN for field 3 (double): one value 4.0
    // tag = (3 << 3) | 2 = 26
    bytes.push(26);
    bytes.push(8); // length
    bytes.extend_from_slice(&4.0f64.to_le_bytes());

    let decoded = FixedDemo::<Global>::decode(&bytes[..]).unwrap();
    assert_eq!(decoded.tags.bind(&decoded._common).as_slice(), &[1, 2]);
    assert_eq!(decoded.samples.bind(&decoded._common).as_slice(), &[4.0]);
}

#[test]
fn unknown_group_is_preserved_and_round_trips() {
    use ::puroro::UnknownPayload;
    // field 9 SGroup, field 1 varint 5, field 9 EGroup, then field 4 fixed32 = 1.
    let mut bytes = vec![0x4b, 0x08, 0x05, 0x4c, 37];
    bytes.extend_from_slice(&1u32.to_le_bytes());

    let decoded = FixedDemo::<Global>::decode(&bytes[..]).unwrap();
    assert_eq!(decoded.tags.bind(&decoded._common).as_slice(), &[1]);
    let unknown: Vec<_> = decoded.unknown_fields().collect();
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0].number(), 9);
    assert_eq!(unknown[0].payload(), &UnknownPayload::Group(&[0x08, 0x05]));

    let again = decoded.encode_to_vec();
    let round = FixedDemo::<Global>::decode(&again[..]).unwrap();
    let unknown: Vec<_> = round.unknown_fields().collect();
    assert_eq!(unknown[0].payload(), &UnknownPayload::Group(&[0x08, 0x05]));
    assert_eq!(round.tags.bind(&round._common).as_slice(), &[1]);
}
