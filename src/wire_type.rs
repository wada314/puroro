//! Protocol Buffers wire type tags ([`WireType`]), as reported by
//! [`UnknownField::wire_type`](crate::UnknownField::wire_type).

pub use ::protobuf_core::WireType;

use crate::error::DecodeError;

/// Decode a raw 3-bit value from a tag into a [`WireType`].
#[inline]
pub fn from_raw(raw: u8) -> Result<WireType, DecodeError> {
    WireType::try_from(raw).map_err(Into::into)
}
