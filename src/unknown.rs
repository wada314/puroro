//! Unknown field view types for the stable public API.
//!
//! Generated messages expose unknown fields as an iterator of [`UnknownField`],
//! not as a raw wire blob. Internal storage may still be a contiguous partial
//! protobuf stream; that representation is an implementation detail.

use crate::WireType;

/// One unknown field occurrence as seen on the wire.
///
/// The same field number may appear more than once (e.g. repeated unknowns or
/// multiple closed-enum unknowns diverted into the unknown set).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownField<'a> {
    number: u32,
    payload: UnknownPayload<'a>,
}

impl<'a> UnknownField<'a> {
    /// Creates a view of one unknown field.
    ///
    /// Intended for runtime helpers that parse preserved wire bytes; application
    /// code normally obtains instances from message `unknown_fields()` iterators.
    #[inline]
    pub fn new(number: u32, payload: UnknownPayload<'a>) -> Self {
        Self { number, payload }
    }

    /// Field number from the wire tag.
    #[inline]
    pub fn number(&self) -> u32 {
        self.number
    }

    /// Decoded payload for this field.
    #[inline]
    pub fn payload(&self) -> &UnknownPayload<'a> {
        &self.payload
    }

    /// Wire type implied by [`payload`](Self::payload).
    #[inline]
    pub fn wire_type(&self) -> WireType {
        self.payload.wire_type()
    }
}

/// Payload of an unknown field, discriminated by wire type.
///
/// For [`UnknownPayload::Bytes`], the slice contains only the length-delimited
/// payload bytes without the length prefix. For [`UnknownPayload::Group`], the
/// slice contains only the bytes between the start-group and matching end-group
/// tags without those framing tags. Re-encoding the parent message writes all
/// preserved unknown fields back with their original wire framing intact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownPayload<'a> {
    /// Wire type VARINT.
    Varint(u64),
    /// Wire type I64 (fixed64 / sfixed64 / double bit pattern).
    Fixed64(u64),
    /// Wire type LEN — payload bytes only (length prefix not included).
    Bytes(&'a [u8]),
    /// Wire type I32 (fixed32 / sfixed32 / float bit pattern).
    Fixed32(u32),
    /// Interior of a group (start tag and matching end tag not included).
    Group(&'a [u8]),
}

impl UnknownPayload<'_> {
    /// Wire type corresponding to this payload variant.
    #[inline]
    pub fn wire_type(&self) -> WireType {
        match self {
            Self::Varint(_) => WireType::Varint,
            Self::Fixed64(_) => WireType::Int64,
            Self::Bytes(_) => WireType::Len,
            Self::Fixed32(_) => WireType::Int32,
            Self::Group(_) => WireType::SGroup,
        }
    }
}
