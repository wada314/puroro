//! Repeated scalar wire encoding policy (`Packed` vs `Expanded`).
//!
//! Decode always accepts **both** packed (LEN) and expanded (per-element) wire
//! forms for packable fields, regardless of schema declaration (protobuf spec).
//! Encode follows `E`. Non-packable types (string / bytes / future message) only
//! implement [`Expanded`].

use crate::message_encode::EncodeCtx;
use ::allocator_api2::alloc::Allocator;
use ::bytes::BufMut;
use ::protobuf_core::{FieldNumber, Varint};

use crate::encode;
use crate::fields::wire::encode_type::{encode_field, encoded_len_field};
use crate::fields::wire::repeated_element::{PackableRepeatedElement, RepeatedElement};

/// How a repeated field is written on encode.
pub trait RepeatedEncoding<T: RepeatedElement, A: Allocator>: Copy {
    /// Wire byte length when `values` is non-empty; `0` when empty.
    fn encoded_len<CA: Allocator + Clone>(
        field: FieldNumber,
        values: &[T::Element<A>],
        ctx: &mut EncodeCtx<CA>,
    ) -> usize;

    /// Writes the field when `values` is non-empty.
    fn encode<CA: Allocator + Clone, B: BufMut>(
        field: FieldNumber,
        values: &[T::Element<A>],
        ctx: &mut EncodeCtx<CA>,
        buf: &mut B,
    );
}

/// One tagged record per element (expanded varint, string, bytes, …).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Expanded;

impl<T: RepeatedElement, A: Allocator> RepeatedEncoding<T, A> for Expanded {
    fn encoded_len<CA: Allocator + Clone>(
        field: FieldNumber,
        values: &[T::Element<A>],
        ctx: &mut EncodeCtx<CA>,
    ) -> usize {
        values
            .iter()
            .map(|v| encoded_len_field::<T, A, _>(T::wire_view(v), field, ctx))
            .sum()
    }

    fn encode<CA: Allocator + Clone, B: BufMut>(
        field: FieldNumber,
        values: &[T::Element<A>],
        ctx: &mut EncodeCtx<CA>,
        buf: &mut B,
    ) {
        for v in values {
            encode_field::<T, A, B, _>(T::wire_view(v), field, ctx, buf);
        }
    }
}

/// One LEN record containing concatenated packed elements (edition 2024 default for numeric).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Packed;

impl<T: PackableRepeatedElement, A: Allocator> RepeatedEncoding<T, A> for Packed
where
    T::Element<A>: Copy,
{
    fn encoded_len<CA: Allocator + Clone>(
        field: FieldNumber,
        values: &[T::Element<A>],
        _ctx: &mut EncodeCtx<CA>,
    ) -> usize {
        if values.is_empty() {
            return 0;
        }
        encode::encoded_len_len_field(field, T::packed_payload_len(values))
    }

    fn encode<CA: Allocator + Clone, B: BufMut>(
        field: FieldNumber,
        values: &[T::Element<A>],
        _ctx: &mut EncodeCtx<CA>,
        buf: &mut B,
    ) {
        if values.is_empty() {
            return;
        }
        let payload_len = T::packed_payload_len(values);
        encode::encode_tag(field, ::puroro::WireType::Len, buf);
        encode::encode_varint(Varint::from_uint64(payload_len as u64), buf);
        T::encode_packed_payload(values, buf);
    }
}
