//! User-facing mutator API for singular `bytes` fields.

use ::allocator_api2::alloc::Allocator;
use ::allocator_api2::vec::Vec as AllocVec;
use ::core::ops::Deref;

/// Mutator API for a singular `bytes` field, returned by generated `<field>_mut()` accessors.
///
/// Default singular `bytes` `_mut()` accessors return an implementation of
/// this trait that stores short values inline and promotes longer values to
/// allocator `A`.
pub trait BytesMut<A: Allocator>: Deref<Target = [u8]> {
    /// Replaces the contents by copying from `bytes`.
    fn set(&mut self, bytes: &[u8]);

    /// Replaces the contents by taking ownership of `v`.
    ///
    /// Long values keep `v`'s heap buffer; short values may be stored inline,
    /// releasing `v`'s buffer.
    fn set_vec(&mut self, v: AllocVec<u8, A>);

    /// Clears to empty bytes.
    fn clear(&mut self);

    /// Appends `bytes`.
    fn extend_from_slice(&mut self, bytes: &[u8]);

    /// Appends a single byte.
    fn push(&mut self, b: u8);

    /// Shortens to `new_len` bytes.
    fn truncate(&mut self, new_len: usize);
}
