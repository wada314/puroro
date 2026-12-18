//! Proto-type marker encode facet + tagged-field framing.
//!
//! [`EncodeType`] is implemented by protobuf **types** (e.g. `int32` /
//! `ProtoInt32`, `string` / `ProtoString` — not wire shapes like `Varint` / `Len`
//! alone). [`payload_len`](EncodeType::payload_len) /
//! [`encode_payload`](EncodeType::encode_payload) write the **complete untagged
//! wire body** for [`WIRE_TYPE`](EncodeType::WIRE_TYPE) (for `Len` types such as
//! string / bytes / message: length varint + content).
//!
//! [`encode_field`] / [`encoded_len_field`] add only the tag. Presence omit stays
//! on [`FieldEncode`](crate::fields::shared::FieldEncode).

use ::allocator_api2::alloc::Allocator;
use ::bytes::BufMut;
use ::protobuf_core::{FieldNumber, Varint};
use ::puroro::WireType;

use crate::encode;
use crate::message_encode::{EncodeCtx, MessageEncode};

use super::len::{LenCodec, LenScalar};
use super::numerical::{Numerical, NumericalType};
use super::proto_group::ProtoGroup;
use super::proto_message::ProtoMessage;
use super::wire_payload::WirePayload;

/// Encode facet of a protobuf **type** marker (`ProtoInt32`, `ProtoString`, …).
///
/// Distinct from a **wire type** (`WireType::Varint`, `WireType::Len`, …): the
/// same Rust value (e.g. `i32`) can be `int32`, `sint32`, or `sfixed32`, each
/// with its own marker and codec.
///
/// Markers remain the implementors so that typed view → wire-body mapping stays
/// with the proto type.
pub trait EncodeType {
    /// View passed to payload / tagged encode (also the singular getter view).
    ///
    /// Always `Copy` (by-value scalars such as `i32`, or shared references such
    /// as `&str`) so Len framing can measure then write the same view.
    type View<'a, A: Allocator>: Copy
    where
        Self: 'a,
        A: 'a;

    /// Wire type used on the tag (`Varint`, `Int32` / fixed32-family, `Int64` /
    /// fixed64-family, `Len`, or `SGroup` for [`super::proto_group::ProtoGroup`]).
    ///
    /// `SGroup` means the untagged body is the raw group interior. Tagged encode
    /// writes the start-group tag, that body, and the matching end-group tag.
    const WIRE_TYPE: WireType;

    /// Byte length of the complete untagged wire body (no tag; for `Len`,
    /// includes the length varint; for `SGroup`, the interior only).
    fn payload_len<'a, A: Allocator, CA: Allocator + Clone>(
        value: Self::View<'a, A>,
        ctx: &mut EncodeCtx<CA>,
    ) -> usize
    where
        Self: 'a;

    /// Writes the complete untagged wire body (no tag; for `Len`, includes the
    /// length varint).
    fn encode_payload<'a, A, B, CA>(value: Self::View<'a, A>, ctx: &mut EncodeCtx<CA>, buf: &mut B)
    where
        Self: 'a,
        A: Allocator,
        B: BufMut,
        CA: Allocator + Clone;
}

/// Tagged occurrence length: tag + untagged wire body. No omit.
#[inline]
pub(crate) fn encoded_len_field<'a, T, A, CA>(
    value: T::View<'a, A>,
    field: FieldNumber,
    ctx: &mut EncodeCtx<CA>,
) -> usize
where
    T: EncodeType + 'a,
    A: Allocator + 'a,
    CA: Allocator + Clone,
{
    match T::WIRE_TYPE {
        WireType::Varint | WireType::Int32 | WireType::Int64 | WireType::Len => {
            encode::encoded_len_tag(field, T::WIRE_TYPE) + T::payload_len(value, ctx)
        }
        WireType::SGroup => {
            encode::encoded_len_tag(field, WireType::SGroup)
                + T::payload_len(value, ctx)
                + encode::encoded_len_tag(field, WireType::EGroup)
        }
        WireType::EGroup => panic!("end-group is not a protobuf type marker"),
    }
}

/// Tagged occurrence: tag + untagged wire body. No omit.
#[inline]
pub(crate) fn encode_field<'a, T, A, B, CA>(
    value: T::View<'a, A>,
    field: FieldNumber,
    ctx: &mut EncodeCtx<CA>,
    buf: &mut B,
) where
    T: EncodeType + 'a,
    A: Allocator + 'a,
    B: BufMut,
    CA: Allocator + Clone,
{
    match T::WIRE_TYPE {
        WireType::Varint | WireType::Int32 | WireType::Int64 | WireType::Len => {
            encode::encode_tag(field, T::WIRE_TYPE, buf);
            T::encode_payload(value, ctx, buf);
        }
        WireType::SGroup => {
            encode::encode_tag(field, WireType::SGroup, buf);
            T::encode_payload(value, ctx, buf);
            encode::encode_tag(field, WireType::EGroup, buf);
        }
        WireType::EGroup => panic!("end-group is not a protobuf type marker"),
    }
}

impl<C: NumericalType> EncodeType for Numerical<C> {
    type View<'a, A: Allocator>
        = C::NativeType
    where
        Self: 'a,
        A: 'a;

    const WIRE_TYPE: WireType = <C::WireBody as WirePayload>::WIRE_TYPE;

    #[inline]
    fn payload_len<'a, A: Allocator, CA: Allocator + Clone>(
        value: C::NativeType,
        _ctx: &mut EncodeCtx<CA>,
    ) -> usize
    where
        Self: 'a,
    {
        C::to_wire_body(value).encoded_len()
    }

    #[inline]
    fn encode_payload<'a, A, B, CA>(value: C::NativeType, _ctx: &mut EncodeCtx<CA>, buf: &mut B)
    where
        Self: 'a,
        A: Allocator,
        B: BufMut,
        CA: Allocator + Clone,
    {
        C::to_wire_body(value).encode(buf);
    }
}

impl<C: LenCodec> EncodeType for LenScalar<C> {
    type View<'a, A: Allocator>
        = &'a C::RefView
    where
        Self: 'a,
        A: 'a;

    const WIRE_TYPE: WireType = WireType::Len;

    #[inline]
    fn payload_len<'a, A: Allocator, CA: Allocator + Clone>(
        value: &'a C::RefView,
        _ctx: &mut EncodeCtx<CA>,
    ) -> usize
    where
        Self: 'a,
    {
        let n = C::as_wire_bytes(value).len();
        encode::encoded_len_varint(Varint::from_uint64(n as u64)) + n
    }

    #[inline]
    fn encode_payload<'a, A, B, CA>(value: &'a C::RefView, _ctx: &mut EncodeCtx<CA>, buf: &mut B)
    where
        Self: 'a,
        A: Allocator,
        B: BufMut,
        CA: Allocator + Clone,
    {
        let bytes = C::as_wire_bytes(value);
        encode::encode_varint(Varint::from_uint64(bytes.len() as u64), buf);
        buf.put_slice(bytes);
    }
}

impl<M: MessageEncode> EncodeType for ProtoMessage<M> {
    type View<'a, A: Allocator>
        = &'a M
    where
        Self: 'a,
        A: 'a;

    const WIRE_TYPE: WireType = WireType::Len;

    #[inline]
    fn payload_len<'a, A: Allocator, CA: Allocator + Clone>(
        value: &'a M,
        ctx: &mut EncodeCtx<CA>,
    ) -> usize
    where
        Self: 'a,
    {
        let n = ctx.body_len_for(value);
        encode::encoded_len_varint(Varint::from_uint64(n as u64)) + n
    }

    #[inline]
    fn encode_payload<'a, A, B, CA>(value: &'a M, ctx: &mut EncodeCtx<CA>, buf: &mut B)
    where
        Self: 'a,
        A: Allocator,
        B: BufMut,
        CA: Allocator + Clone,
    {
        let n = ctx.body_len_for(value);
        encode::encode_varint(Varint::from_uint64(n as u64), buf);
        ctx.with_nested(|ctx| value.encode_raw(ctx, buf));
    }
}

impl<M: MessageEncode> EncodeType for ProtoGroup<M> {
    type View<'a, A: Allocator>
        = &'a M
    where
        Self: 'a,
        A: 'a;

    const WIRE_TYPE: WireType = WireType::SGroup;

    #[inline]
    fn payload_len<'a, A: Allocator, CA: Allocator + Clone>(
        value: &'a M,
        ctx: &mut EncodeCtx<CA>,
    ) -> usize
    where
        Self: 'a,
    {
        ctx.with_nested(|ctx| value.encoded_len(ctx))
    }

    #[inline]
    fn encode_payload<'a, A, B, CA>(value: &'a M, ctx: &mut EncodeCtx<CA>, buf: &mut B)
    where
        Self: 'a,
        A: Allocator,
        B: BufMut,
        CA: Allocator + Clone,
    {
        ctx.with_nested(|ctx| value.encode_raw(ctx, buf));
    }
}
