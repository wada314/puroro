//! User-facing views for `map<K, V>` fields.

use ::core::borrow::Borrow;
use ::core::ops::DerefMut;

/// Shared view of a `map<K, V>` field.
///
/// `K` is the key view type—such as `str`, `[u8]`, or `i32`—rather than an
/// owned buffer type. `V` is the shared value type, such as `i32`, `str`, or a
/// message `M`. [`get`](Self::get) returns [`None`] when the key is absent, not
/// because the value is “unset” in the singular-presence sense.
///
/// Key arguments take [`Borrow`]`<K>` so both `get(1)` and `get(&1)` work for
/// sized keys, `get("k")` for `K = str`, and `get(b"k")` for `K = [u8]`.
pub trait MapRef<K: ?Sized, V: ?Sized> {
    /// Number of entries in the map.
    fn len(&self) -> usize;

    /// `true` when the map has no entries.
    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Shared view of the value for `key`, or [`None`] if absent.
    fn get(&self, key: impl Borrow<K>) -> Option<&V>;
}

/// Mutable view of a `map<K, V>` field, paired with [`MapRef`].
///
/// `V` is the shared value type, such as `i32`, `str`, or a message `M`.
/// [`MutTarget`](Self::MutTarget) is the `_mut` target type, such as `i32`,
/// [`crate::String`]`<A>`, or `M`.
///
/// Set values via [`entry_mut`](Self::entry_mut), then assign or fill them; for
/// example, `*m.entry_mut("k") = 81` or `m.entry_mut(1).push_str("…")`. Key
/// arguments take [`Borrow`]`<K>`, matching [`MapRef::get`].
pub trait MapMut<K: ?Sized, V: ?Sized> {
    /// Owned or mutator target behind [`Mut`](Self::Mut), such as `i32` or
    /// [`crate::String`]`<A>`.
    type MutTarget: ?Sized;

    /// Short-lived mutable handle implementing `DerefMut<Target = MutTarget>`.
    type Mut<'a>: DerefMut<Target = Self::MutTarget>
    where
        Self: 'a;

    /// Number of entries in the map.
    fn len(&self) -> usize;

    /// `true` when the map has no entries.
    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Shared view of the value for `key`, or [`None`] if absent.
    fn get(&self, key: impl Borrow<K>) -> Option<&V>;

    /// Mutable handle for an existing entry, or [`None`] if `key` is absent.
    fn get_mut(&mut self, key: impl Borrow<K>) -> Option<Self::Mut<'_>>;

    /// Inserts a type-default value if `key` is absent, then returns a mut handle.
    fn entry_mut(&mut self, key: impl Borrow<K>) -> Self::Mut<'_>;

    /// Removes the entry for `key` if present and releases its heap allocation.
    fn remove(&mut self, key: impl Borrow<K>);

    /// Removes all entries and releases their heap allocations.
    fn clear(&mut self);
}
