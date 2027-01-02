//! User-facing mutator API for repeated fields.

use ::allocator_api2::alloc::Allocator;
use ::allocator_api2::vec::Vec;
use ::core::ops::DerefMut;

use crate::String;

/// Common element-by-element mutator interface for repeated field containers.
///
/// Generated `_mut` accessors for `repeated string` and `repeated bytes` return
/// `impl RepeatedStringMut` and `impl RepeatedBytesMut` so callers can mutate
/// elements without exposing internal `puroro-rt` storage types in public
/// signatures. Generated accessors for repeated scalars, enums, and messages
/// dereference directly to `allocator_api2::vec::Vec<T, A>` instead.
///
/// Out-of-range element access goes through [`get_mut`](Self::get_mut) rather
/// than `IndexMut`. [`push`](Self::push) appends a default empty element and
/// returns a mutable handle to it.
pub trait RepeatedContainerMut {
    /// Mutable handle for one element (`&mut i32`, …).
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
/// [`Mut`](Self::Mut) is constrained to [`String`] so callers get `push_str`
/// without exposing internal `puroro-rt` storage types in generated signatures.
pub trait RepeatedStringMut<A: Allocator> {
    /// Mutable string handle (`DerefMut<Target = String<A>>`).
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
/// [`Mut`](Self::Mut) is constrained to [`Vec`]`<u8, A>` so callers get
/// `extend_from_slice` without exposing internal `puroro-rt` storage types in
/// generated signatures.
pub trait RepeatedBytesMut<A: Allocator> {
    /// Mutable bytes handle (`DerefMut<Target = Vec<u8, A>>`).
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
