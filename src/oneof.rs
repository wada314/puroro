//! User-facing oneof group views.

/// Shared view of a oneof group.
///
/// Returned by a generated `<oneof>()` group getter even when no variant is
/// currently active. [`Ref`](Self::Ref) borrows from this view with the
/// lifetime of the parent message borrow.
pub trait OneofView {
    /// Payload-less discriminant of the active variant.
    type Case;

    /// Projected read view of the active variant.
    type Ref;

    /// Active variant discriminant, or `None` when the group is unset.
    fn case(&self) -> Option<Self::Case>;

    /// Projected read view of the active variant, if any.
    fn as_ref(&self) -> Option<Self::Ref>;
}

/// Mutable view of a oneof group, returned by a generated `<oneof>_mut()` group
/// mutator even when no variant is currently active.
///
/// Prefer per-variant `<variant>_mut()` accessors on the message when switching
/// or initializing a variant. [`as_mut`](Self::as_mut) only projects the
/// *currently* active variant without switching; [`clear`](Self::clear) drops
/// it. Generated `<oneof>_mut()` methods return
/// `impl OneofViewMut<Case = …>` without binding [`Mut`](Self::Mut) to a
/// concrete enum, so callers of generated messages cannot match on `as_mut()`;
/// call per-variant `<variant>_mut()` methods on the message to initialize,
/// switch, or mutate a variant.
pub trait OneofViewMut {
    /// Payload-less discriminant of the active variant.
    type Case;

    /// Projected read view from a shared reborrow via [`as_view`](Self::as_view).
    type Ref<'a>
    where
        Self: 'a;

    /// Projected mutable view of the active variant.
    type Mut;

    /// Shared reborrow for `case` / `as_ref` while holding a mut view.
    type Shared<'a>: OneofView<Case = Self::Case, Ref = Self::Ref<'a>>
    where
        Self: 'a;

    /// Reborrow as a shared view.
    fn as_view(&self) -> Self::Shared<'_>;

    /// Active variant discriminant, or `None` when the group is unset.
    fn case(&self) -> Option<Self::Case>;

    /// Projected mutable view of the *currently active* variant, without
    /// switching variants.
    ///
    /// Consumes `self` so the mutable borrow of the parent message can be
    /// projected into the returned variant mutator. Returns `None` when no
    /// variant is active. Generated `<oneof>_mut()` methods return
    /// `impl OneofViewMut<Case = …>` without binding [`Mut`](Self::Mut) to a
    /// concrete enum, so callers of generated messages cannot match on
    /// `as_mut()`; call per-variant `<variant>_mut()` methods on the message to
    /// initialize, switch, or mutate a variant.
    #[allow(clippy::wrong_self_convention)]
    fn as_mut(self) -> Option<Self::Mut>;

    /// Clears whichever variant is active.
    fn clear(self);
}
