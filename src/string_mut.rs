//! User-facing mutator API for singular `string` fields.

use ::allocator_api2::alloc::Allocator;
use ::core::ops::Deref;
use ::unmanaged::String as AllocString;

/// Mutator API for a singular `string` field, returned by generated `<field>_mut()` accessors.
///
/// Default singular `string` `_mut()` accessors return an implementation of
/// this trait that stores short values inline and promotes longer values to
/// allocator `A`.
pub trait StringMut<A: Allocator>: Deref<Target = str> {
    /// Replaces the contents by copying from `s`.
    fn set(&mut self, s: &str);

    /// Replaces the contents by taking ownership of `s`.
    ///
    /// Long values keep `s`'s heap buffer; short values may be stored inline,
    /// releasing `s`'s buffer.
    fn set_string(&mut self, s: AllocString<A>);

    /// Clears to an empty string.
    fn clear(&mut self);

    /// Appends `s`.
    fn push_str(&mut self, s: &str);

    /// Appends a Unicode scalar value.
    fn push(&mut self, ch: char);

    /// Shortens to `new_len` bytes. Panics if `new_len` is not on a char
    /// boundary.
    fn truncate(&mut self, new_len: usize);
}
