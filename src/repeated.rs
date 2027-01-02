//! User-facing mutator API for repeated fields.
//!
//! Generated `_mut()` accessors for `repeated string` return
//! `impl `[`RepeatedStringMut`], and those for `repeated bytes` return
//! `impl `[`RepeatedBytesMut`]. Generated accessors for repeated scalars,
//! enums, and messages return `impl DerefMut<Target = Vec<T, A>>` using
//! `allocator_api2::vec::Vec`. [`RepeatedContainerMut`] defines the shared
//! element-by-element interface across repeated field containers.

use ::allocator_api2::alloc::Allocator;
use ::allocator_api2::vec::Vec;
use ::core::ops::DerefMut;

use crate::String;

/// Common element-by-element mutator interface for repeated field containers.
///
/// Out-of-range element access goes through [`get_mut`](Self::get_mut) rather
/// than `IndexMut`. [`push`](Self::push) appends a default empty element and
/// returns a mutable handle to it.
pub trait RepeatedContainerMut {
    /// Mutable handle for one element, such as `&mut i32`.
    type Mut<'a>: DerefMut
    where
        Self: 'a;

    /// Number of elements.
    fn len(&self) -> usize;

    /// `true` when there are no elements.
    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends a default / empty element and returns a mutator for it.
    fn push(&mut self) -> Self::Mut<'_>;

    /// Mutable handle for the element at `index`, or `None` if out of range.
    fn get_mut(&mut self, index: usize) -> Option<Self::Mut<'_>>;

    /// Removes all elements and releases their heap allocations.
    fn clear(&mut self);

    /// Removes and releases the last element, returning `true` if one existed.
    fn pop(&mut self) -> bool;
}

/// Mutator API for a `repeated string` field.
///
/// [`Mut`](Self::Mut) dereferences to [`String`]`<A>`, providing methods such
/// as `push_str`.
pub trait RepeatedStringMut<A: Allocator> {
    /// Mutable handle dereferencing to [`String`]`<A>`.
    type Mut<'a>: DerefMut<Target = String<A>>
    where
        Self: 'a;

    /// Number of elements.
    fn len(&self) -> usize;

    /// `true` when there are no elements.
    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends an empty string and returns a mutator for it.
    fn push(&mut self) -> Self::Mut<'_>;

    /// Mutable handle for the element at `index`, or `None` if out of range.
    fn get_mut(&mut self, index: usize) -> Option<Self::Mut<'_>>;

    /// Removes all elements and releases their heap allocations.
    fn clear(&mut self);

    /// Removes and releases the last element, returning `true` if one existed.
    fn pop(&mut self) -> bool;
}

/// Mutator API for a `repeated bytes` field.
///
/// [`Mut`](Self::Mut) dereferences to [`Vec`]`<u8, A>`, providing methods such
/// as `extend_from_slice`.
pub trait RepeatedBytesMut<A: Allocator> {
    /// Mutable handle dereferencing to [`Vec`]`<u8, A>`.
    type Mut<'a>: DerefMut<Target = Vec<u8, A>>
    where
        Self: 'a;

    /// Number of elements.
    fn len(&self) -> usize;

    /// `true` when there are no elements.
    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends an empty bytes value and returns a mutator for it.
    fn push(&mut self) -> Self::Mut<'_>;

    /// Mutable handle for the element at `index`, or `None` if out of range.
    fn get_mut(&mut self, index: usize) -> Option<Self::Mut<'_>>;

    /// Removes all elements and releases their heap allocations.
    fn clear(&mut self);

    /// Removes and releases the last element, returning `true` if one existed.
    fn pop(&mut self) -> bool;
}
