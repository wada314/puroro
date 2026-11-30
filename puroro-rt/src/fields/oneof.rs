//! Oneof group storage — the exception to per-field independence.
//!
//! Protobuf oneof variants are mutually exclusive: setting or decoding one
//! variant clears any other. [`OneofSlot`] centralises that coupling so
//! individual variant field types are not used on the message struct.
//!
//! Mutation flows through [`OneofSlotMut`], obtained via
//! [`OneofSlot::bind_mut`]; read binding uses [`OneofSlotRef`] via
//! [`OneofSlot::bind`]. Both mirror the bound-view idiom used by the singular /
//! repeated field families: the slot is bound to the message [`MessageCommon`]
//! (for the allocator on the mut path), and the previously-active variant is
//! released through [`OneofDeallocate::deallocate`] before the slot is
//! overwritten. Switching also runs [`OneofGroup::after_deallocate`] so leftover
//! SSO / inlined-child bits are not reused with a fresh empty slot.

use crate::fields::oneof_variant::OneofVariant;
use crate::fields::shared::field_inspect::{FieldCloneIn, FieldDebug, FieldEncode, FieldPartialEq};
use crate::fields::shared::{
    Eager, FieldDeallocate, MessageCommon, MessageCommonAlloc, MessageCommonBits,
    field_presence::{FieldPresence, Oneof},
    value_layout::{ValueLayout, ValueLayoutGet},
    value_slot::{AddressableSlot, ValueSlot, ValueSlotNew},
};
use crate::fields::singular::field::SingularField;
use crate::fields::wire::len::{BytesLikeLenCodec, LenScalar, ProtoBytes, ProtoString};
use crate::fields::wire::numerical::{Numerical, NumericalType};
use crate::fields::wire::proto_message::ProtoMessage;
use crate::fields::wire::singular_type::SingularType;
use crate::fields::wire::slot_new::{BytesSlotNew, StringSlotNew};
use crate::message_encode::EncodeCtx;
use crate::unknown_fields::{UnknownFields, UnknownStore};
use ::allocator_api2::alloc::Allocator;
use ::bytes::BufMut;
use ::core::fmt::{self, Debug, Formatter, Result as FmtResult};
use ::puroro::{
    HasDefault, OneofView as OneofViewTrait, OneofViewMut as OneofViewMutTrait, Optional,
};

/// Install a fresh oneof variant payload.
pub trait OneofInstall<A: Allocator> {
    fn install(alloc: A) -> Self;
}

impl<const FIELD: u32, A, L, D> OneofInstall<A>
    for SingularField<ProtoString, Oneof, FIELD, A, L, D>
where
    A: Allocator + Clone,
    L: StringSlotNew<A>,
    L::Slot: AddressableSlot,
{
    #[inline]
    fn install(alloc: A) -> Self {
        SingularField::from_oneof_slot(L::new_slot(alloc))
    }
}

impl<C, const FIELD: u32, A, L, D> OneofInstall<A>
    for SingularField<LenScalar<C>, Oneof, FIELD, A, L, D>
where
    C: BytesLikeLenCodec,
    A: Allocator + Clone,
    L: BytesSlotNew<A> + ValueLayout<LenScalar<C>, A>,
    <L as ValueLayout<LenScalar<C>, A>>::Slot: AddressableSlot,
    <L as ValueLayout<LenScalar<C>, A>>::Slot: From<<L as ValueLayout<ProtoBytes, A>>::Slot>,
{
    #[inline]
    fn install(alloc: A) -> Self {
        SingularField::from_oneof_slot(L::new_slot(alloc).into())
    }
}

impl<T, const FIELD: u32, A, L, D> OneofInstall<A>
    for SingularField<Numerical<T>, Oneof, FIELD, A, L, D>
where
    T: NumericalType,
    A: Allocator,
    L: ValueLayout<Numerical<T>, A>,
    L::Slot: AddressableSlot,
    <Oneof as FieldPresence>::ValueSlot<L::Slot>: ValueSlotNew<L::Slot, A>,
{
    #[inline]
    fn install(alloc: A) -> Self {
        SingularField::new_in(alloc)
    }
}

impl<M, const FIELD: u32, A, L, D> OneofInstall<A>
    for SingularField<ProtoMessage<M>, Oneof, FIELD, A, L, D>
where
    A: Allocator,
    L: ValueLayout<ProtoMessage<M>, A>,
    L::Slot: AddressableSlot,
    <Oneof as FieldPresence>::ValueSlot<L::Slot>: ValueSlotNew<L::Slot, A>,
    M: crate::MessageEncode,
{
    #[inline]
    fn install(alloc: A) -> Self {
        SingularField::new_in(alloc)
    }
}

/// Explicit release of a generated `oneof` storage enum.
///
/// The enum owns allocator-less field wrappers in its variants. [`OneofSlotMut`]
/// takes the active variant and calls this before overwriting the slot, passing
/// the same [`MessageCommon`] message `Drop` uses so each arm can call
/// [`FieldDeallocate::deallocate`](crate::FieldDeallocate::deallocate).
///
/// `C` is the message common context (typically [`MessageCommon`]). Impls that
/// free heap payloads bound [`MessageCommonAlloc`].
pub trait OneofDeallocate<C> {
    /// Drops the active variant and frees its storage through `common`.
    ///
    /// # Safety
    ///
    /// `common` must be the parent message's [`MessageCommon`] — the same
    /// instance message `Drop` uses. Its allocator must own the variant's
    /// buffers; a different message's common is unsound.
    unsafe fn deallocate(self, common: &C);
}

/// Wire encode behaviour for a generated oneof storage enum variant.
///
/// Methods take [`MessageCommon`] so arms can call [`FieldEncode`] on singular
/// wrappers. A [`MessageCommonBits`] bound is required because a variant may be
/// a bit-packed `bool` whose value lives in the message bitfield.
pub trait OneofEncodable<A: Allocator> {
    /// Wire byte length of this active variant.
    fn encoded_len<P, U: UnknownStore<A>, CA: Allocator + Clone>(
        &self,
        common: &MessageCommon<P, A, U>,
        ctx: &mut EncodeCtx<CA>,
    ) -> usize
    where
        MessageCommon<P, A, U>: MessageCommonBits + MessageCommonAlloc<Alloc = A>;

    /// Encodes this active variant.
    fn encode_raw<P, U: UnknownStore<A>, B: BufMut, CA: Allocator + Clone>(
        &self,
        common: &MessageCommon<P, A, U>,
        ctx: &mut EncodeCtx<CA>,
        buf: &mut B,
    ) where
        MessageCommon<P, A, U>: MessageCommonBits + MessageCommonAlloc<Alloc = A>;
}

/// Storage for a protobuf `oneof` group.
///
/// `E` is the generated `enum` for the group: one unit-or-tuple variant per
/// oneof member, each holding that member's **field wrapper** — the same type a
/// singular field of that kind would use (`SingularField<ProtoString, …>`,
/// `SingularField<ProtoInt32, …>`, `SingularField<ProtoMessage<…>, …>`, …), minus presence
/// (which the slot itself tracks). At most one variant is active, so the slot is
/// just an `Option<E>`. For the allocator-owning cases, `E` is expected to
/// implement [`OneofDeallocate`] so a previously-active variant can be released
/// explicitly before it is overwritten; that bound is required by the mutating
/// view ([`OneofSlotMut`]) rather than by the slot itself, so plain read/encode
/// paths stay free of it.
///
/// The stored variant is replaced whenever another one is set or decoded (last
/// wins on the wire). All mutation goes through [`OneofSlot::bind_mut`]; the
/// inherent [`set`](Self::set) / [`take`](Self::take) / [`clear`](Self::clear)
/// are low-level primitives used by the view and do **not** release the
/// previous variant on their own.
pub struct OneofSlot<E> {
    value: Option<E>,
}

impl<E> OneofSlot<E> {
    /// Creates an empty oneof slot, ignoring `alloc` (codegen uses `new_in` uniformly).
    #[inline]
    pub fn new_in<A: Allocator>(_alloc: A) -> Self {
        Self { value: None }
    }

    /// Builds a slot from an already-constructed active variant (or `None`).
    #[inline]
    pub fn from_option(value: Option<E>) -> Self {
        Self { value }
    }

    /// Returns the active variant, if any.
    #[inline]
    pub fn as_ref(&self) -> Option<&E> {
        self.value.as_ref()
    }

    /// Returns a mutable reference to the active variant, if any.
    #[inline]
    pub fn as_mut(&mut self) -> Option<&mut E> {
        self.value.as_mut()
    }

    /// Installs `value` as the active variant.
    ///
    /// Note: assigning over an existing variant drops it. When `E` owns
    /// allocator-less storage, callers must [`take`](Self::take) and release the
    /// previous variant explicitly before calling `set`. To leave the slot empty,
    /// use [`clear`](Self::clear).
    #[inline]
    pub fn set(&mut self, value: E) {
        self.value = Some(value);
    }

    /// Removes and returns the active variant, leaving the slot empty.
    #[inline]
    pub fn take(&mut self) -> Option<E> {
        self.value.take()
    }

    /// Clears whichever variant was active without freeing it.
    ///
    /// Prefer [`OneofSlotMut::clear`](OneofSlotMut::clear) / [`FieldDeallocate`]
    /// so the active variant is released through the message allocator.
    #[inline]
    pub fn clear(&mut self) {
        self.value = None;
    }

    /// Binds this slot to `common` for read access.
    #[inline]
    pub fn bind<'a, Pb, A: Allocator, U: UnknownStore<A>, L>(
        &'a self,
        common: &'a MessageCommon<Pb, A, U, L>,
    ) -> OneofSlotRef<'a, E, Pb, A, U, L> {
        OneofSlotRef::new(self, common)
    }

    /// Binds this slot to `common` for mutation.
    #[inline]
    pub fn bind_mut<'f, 'c, Pb, A: Allocator, U: UnknownStore<A>, L>(
        &'f mut self,
        common: &'c mut MessageCommon<Pb, A, U, L>,
    ) -> OneofSlotMut<'f, 'c, E, Pb, A, U, L> {
        OneofSlotMut::new(self, common)
    }
}

impl<E, P, A: Allocator, U: UnknownStore<A>, L> FieldDeallocate<MessageCommon<P, A, U, L>>
    for OneofSlot<E>
where
    E: OneofDeallocate<MessageCommon<P, A, U, L>>,
{
    /// Releases the active variant through `common` (no-op when unset).
    #[inline]
    fn deallocate(&mut self, common: &MessageCommon<P, A, U, L>) {
        if let Some(old) = self.take() {
            // SAFETY: `common.alloc` owns the active variant's buffers.
            unsafe { old.deallocate(common) };
        }
    }
}

impl<E> Default for OneofSlot<E> {
    fn default() -> Self {
        Self { value: None }
    }
}

// ---------------------------------------------------------------------------
// Read view
// ---------------------------------------------------------------------------

/// Short-lived shared binding of a oneof slot to its message common state,
/// produced by [`OneofSlot::bind`].
///
/// Mirrors [`OneofSlotMut`] for the read path. Generated group views wrap this
/// (or hold the same pair of references) so `notification()`-style accessors
/// always return a handle, including when the group is unset. Per-variant
/// getters go through [`variant_of`](Self::variant_of).
pub struct OneofSlotRef<'a, E, Pb, A: Allocator, U: UnknownStore<A> = UnknownFields<A>, L = Eager> {
    slot: &'a OneofSlot<E>,
    common: &'a MessageCommon<Pb, A, U, L>,
}

impl<'a, E, Pb, A: Allocator, U: UnknownStore<A>, L> OneofSlotRef<'a, E, Pb, A, U, L> {
    #[inline]
    fn new(slot: &'a OneofSlot<E>, common: &'a MessageCommon<Pb, A, U, L>) -> Self {
        Self { slot, common }
    }

    /// Returns the active storage variant, if any.
    #[inline]
    pub fn as_ref(&self) -> Option<&'a E> {
        self.slot.as_ref()
    }

    /// Projects the active storage enum onto one variant's field wrapper.
    ///
    /// `FIELD` is the protobuf field number for which the storage enum implements
    /// [`OneofVariant`]. Generated message getters use this so oneof members
    /// mirror ordinary fields:
    /// `self.notification.bind(&common).variant_of::<FIELD_EMAIL_ADDRESS>().optional()`.
    #[inline]
    pub fn variant_of<const FIELD: u32>(
        self,
    ) -> OneofVariantRef<'a, <E as OneofVariant<FIELD>>::Value, Pb, A, U, L>
    where
        E: OneofVariant<FIELD>,
    {
        OneofVariantRef::new(
            self.slot
                .as_ref()
                .and_then(|e| <E as OneofVariant<FIELD>>::variant_ref(e)),
            self.common,
        )
    }
}

// ---------------------------------------------------------------------------
// Mutation view
// ---------------------------------------------------------------------------

/// Short-lived binding of a oneof slot to its message common state,
/// produced by [`OneofSlot::bind_mut`].
///
/// Bundles the slot with the allocator context so that generated code can
/// mutate through a single call while the previously-active variant is released
/// consistently (via [`OneofDeallocate`]). A oneof has no presence bit, so the view
/// carries only `common` (for the allocator). Every method consumes the view, so
/// a fresh `bind_mut` precedes each mutation.
pub struct OneofSlotMut<
    'f,
    'c,
    E,
    Pb,
    A: Allocator,
    U: UnknownStore<A> = UnknownFields<A>,
    L = Eager,
> {
    slot: &'f mut OneofSlot<E>,
    common: &'c mut MessageCommon<Pb, A, U, L>,
}

impl<'f, 'c, E, Pb, A: Allocator, U: UnknownStore<A>, L> OneofSlotMut<'f, 'c, E, Pb, A, U, L> {
    #[inline]
    fn new(slot: &'f mut OneofSlot<E>, common: &'c mut MessageCommon<Pb, A, U, L>) -> Self {
        Self { slot, common }
    }

    /// Replaces the whole oneof with `value`, freeing the previously-active
    /// variant first (last wins on the wire). Backs the decode arms.
    pub fn set(self, value: E)
    where
        E: OneofGroup<Bits = Pb, Alloc = A, Unknown = U, Layout = L>,
        A: Clone,
    {
        release_active::<E, Pb, A, U, L>(self.slot, self.common);
        self.slot.set(value);
    }

    /// Ensures the active variant is `FIELD`; otherwise frees any existing
    /// variant and installs a fresh empty one. Returns a mutable reference to
    /// the variant's field wrapper.
    ///
    /// Because `E` may own non-droppable storage, switching variants always goes
    /// through this method (or [`set`](Self::set) / [`clear`](Self::clear)) so the
    /// previous variant is released with the message allocator before the slot is
    /// overwritten.
    ///
    /// Consumes this view so `common` can be re-borrowed; generated accessors and
    /// decode arms then bind the field themselves:
    /// `slot.bind_mut(common).variant_mut::<FIELD_EMAIL_ADDRESS>().bind_mut(common).value_mut()` /
    /// `.merge(…)`.
    pub fn variant_mut<const FIELD: u32>(self) -> &'f mut <E as OneofVariant<FIELD>>::Value
    where
        E: OneofVariant<FIELD> + OneofGroup<Bits = Pb, Alloc = A, Unknown = U, Layout = L>,
        <E as OneofVariant<FIELD>>::Value: OneofInstall<A>,
        A: Clone,
    {
        let slot = self.slot;
        let common = self.common;

        let needs_install = !matches!(
            slot.as_ref(),
            Some(e) if <E as OneofVariant<FIELD>>::variant_ref(e).is_some()
        );

        if needs_install {
            release_active::<E, Pb, A, U, L>(slot, common);
            slot.set(<E as OneofVariant<FIELD>>::from_variant(
                OneofInstall::install(common.alloc.clone()),
            ));
        }

        <E as OneofVariant<FIELD>>::variant_mut(slot.as_mut().unwrap())
            .expect("from_variant must construct the variant that FIELD selects")
    }

    /// Frees the active variant (if any), leaving the slot empty.
    pub fn clear(self)
    where
        E: OneofGroup<Bits = Pb, Alloc = A, Unknown = U, Layout = L>,
        A: Clone,
    {
        release_active::<E, Pb, A, U, L>(self.slot, self.common);
    }
}

/// Takes the active variant, deallocates it, then runs [`OneofGroup::after_deallocate`].
///
/// Message [`Drop`] uses [`FieldDeallocate`] on [`OneofSlot`] instead, which
/// does **not** wipe leftover bits (the whole common is going away).
fn release_active<E, Pb, A, U, L>(slot: &mut OneofSlot<E>, common: &mut MessageCommon<Pb, A, U, L>)
where
    E: OneofGroup<Bits = Pb, Alloc = A, Unknown = U, Layout = L>,
    A: Allocator + Clone,
    U: UnknownStore<A>,
{
    if let Some(old) = slot.take() {
        // SAFETY: `common.alloc` owns the previous variant's buffers.
        unsafe { old.deallocate(common) };
        E::after_deallocate(common);
    }
}

impl<E: Clone> Clone for OneofSlot<E> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
        }
    }
}

impl<E: Debug> fmt::Debug for OneofSlot<E> {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.debug_struct("OneofSlot")
            .field("value", &self.value)
            .finish()
    }
}

impl<E: PartialEq> PartialEq for OneofSlot<E> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<E, Pb, A, U, L> FieldPartialEq<MessageCommon<Pb, A, U, L>> for OneofSlot<E>
where
    E: OneofGroup<Bits = Pb, Alloc = A, Unknown = U, Layout = L>,
    A: Allocator,
    U: UnknownStore<A>,
{
    #[inline]
    fn field_eq(
        &self,
        common: &MessageCommon<Pb, A, U, L>,
        other: &Self,
        other_common: &MessageCommon<Pb, A, U, L>,
    ) -> bool {
        match (self.as_ref(), other.as_ref()) {
            (None, None) => true,
            (Some(a), Some(b)) => E::to_ref(a, common) == E::to_ref(b, other_common),
            _ => false,
        }
    }
}

impl<E, Pb, A, U, L> FieldDebug<MessageCommon<Pb, A, U, L>> for OneofSlot<E>
where
    E: OneofGroup<Bits = Pb, Alloc = A, Unknown = U, Layout = L>,
    A: Allocator,
    U: UnknownStore<A>,
    E::Case: Debug,
{
    #[inline]
    fn fmt_debug(&self, _common: &MessageCommon<Pb, A, U, L>, f: &mut Formatter<'_>) -> FmtResult {
        // Discriminant only — matches `notification().case()` in Debug.
        Debug::fmt(&self.as_ref().map(E::case), f)
    }
}

impl<E, Pb, A, U> FieldEncode<MessageCommon<Pb, A, U>> for OneofSlot<E>
where
    E: OneofEncodable<A> + OneofGroup<Bits = Pb, Alloc = A, Unknown = U>,
    MessageCommon<Pb, A, U>: MessageCommonBits + MessageCommonAlloc<Alloc = A>,
    A: Allocator,
    U: UnknownStore<A>,
{
    fn encoded_len<CA: Allocator + Clone>(
        &self,
        common: &MessageCommon<Pb, A, U>,
        ctx: &mut EncodeCtx<CA>,
    ) -> usize {
        self.as_ref()
            .map(|v| v.encoded_len(common, ctx))
            .unwrap_or(0)
    }

    fn encode_raw<CA: Allocator + Clone, B: BufMut>(
        &self,
        common: &MessageCommon<Pb, A, U>,
        ctx: &mut EncodeCtx<CA>,
        buf: &mut B,
    ) {
        if let Some(v) = self.as_ref() {
            v.encode_raw(common, ctx, buf);
        }
    }
}

impl<E, Pb, A, U, L> FieldCloneIn<MessageCommon<Pb, A, U, L>> for OneofSlot<E>
where
    E: OneofGroup<Bits = Pb, Alloc = A, Unknown = U, Layout = L>,
    A: Allocator + Clone,
    U: UnknownStore<A>,
{
    fn clone_field(&self, common: &MessageCommon<Pb, A, U, L>, alloc: A) -> Self {
        Self::from_option(self.as_ref().map(|s| E::clone_storage_in(s, common, alloc)))
    }
}

// ---------------------------------------------------------------------------
// Per-variant read handles
// ---------------------------------------------------------------------------

/// Borrowed read handle for one member of an active [`OneofSlot`].
///
/// `None` when the slot is unset or holds a different variant. Produced by
/// [`OneofSlotRef::variant_of`] so message getters can mirror ordinary fields
/// (`self.notification.bind(&common).variant_of::<FIELD_WEBHOOK_ID>().optional()`).
///
/// [`optional`](Self::optional) threads the field wrapper's default marker `D`:
/// when this handle is empty, the returned [`Optional`](::puroro::Optional) is
/// unset and `get()` yields `D::DEFAULT` (proto custom default or type zero)
/// without activating the variant — matching official const oneof getters.
pub struct OneofVariantRef<
    'a,
    F,
    Pb,
    A: Allocator,
    U: UnknownStore<A> = UnknownFields<A>,
    L = Eager,
> {
    field: Option<&'a F>,
    common: &'a MessageCommon<Pb, A, U, L>,
}

impl<'a, F, Pb, A: Allocator, U: UnknownStore<A>, L> OneofVariantRef<'a, F, Pb, A, U, L> {
    #[inline]
    pub fn new(field: Option<&'a F>, common: &'a MessageCommon<Pb, A, U, L>) -> Self {
        Self { field, common }
    }

    /// The active variant's field wrapper, if this case is selected.
    #[inline]
    pub fn as_field(self) -> Option<&'a F> {
        self.field
    }
}

impl<
    'a,
    T: SingularType,
    const FIELD: u32,
    A: Allocator,
    L: ValueLayoutGet<T, A>,
    D,
    Pb,
    U: UnknownStore<A>,
    Ly,
> OneofVariantRef<'a, SingularField<T, Oneof, FIELD, A, L, D>, Pb, A, U, Ly>
where
    T::View<'a, A>: Copy,
    D: HasDefault<T::View<'a, A>>,
    MessageCommon<Pb, A, U, Ly>: MessageCommonBits,
    L::Slot: AddressableSlot,
    <Oneof as FieldPresence>::ValueSlot<L::Slot>: ValueSlot<L::Slot, A>,
{
    pub fn optional(self) -> Optional<T::View<'a, A>, D> {
        match self.field {
            Some(f) => f.bind(self.common).optional(),
            None => Optional::new(None),
        }
    }
}

impl<
    'a,
    T: SingularType,
    const FIELD: u32,
    A: Allocator,
    L: ValueLayoutGet<T, A>,
    D,
    Pb,
    U: UnknownStore<A>,
    Ly,
> OneofVariantRef<'a, SingularField<T, Oneof, FIELD, A, L, D>, Pb, A, U, Ly>
where
    T::View<'a, A>: Copy,
    MessageCommon<Pb, A, U, Ly>: MessageCommonBits,
    L::Slot: AddressableSlot,
    <Oneof as FieldPresence>::ValueSlot<L::Slot>: ValueSlot<L::Slot, A>,
{
    /// Returns the child when this variant is active.
    ///
    /// Unlike [`SingularFieldRef::get`](crate::fields::singular::field::SingularFieldRef::get),
    /// this is `None` when another variant (or none) is selected — oneof
    /// presence is always-initialized, so the field wrapper's `get` is not a
    /// case check.
    pub fn get(self) -> Option<T::View<'a, A>> {
        self.field.map(|f| f.bind(self.common).value())
    }
}

// ---------------------------------------------------------------------------
// Group identity + public bound views
// ---------------------------------------------------------------------------

/// Generated oneof storage: case / projected Ref / Mut, plus the message
/// common-bits and allocator types.
///
/// Implemented on the crate-internal storage alias (e.g. `NotificationStorage`),
/// which is also the type held in [`OneofSlot`]. [`OneofView`] /
/// [`OneofViewMut`] are parametrised by this trait so message accessors need
/// not expose the storage type in their signatures (RPIT).
pub trait OneofGroup
where
    Self: OneofDeallocate<MessageCommon<Self::Bits, Self::Alloc, Self::Unknown, Self::Layout>>,
{
    /// Payload-less discriminant of the active variant.
    type Case: Copy;

    /// Projected shared view of the active variant.
    ///
    /// [`PartialEq`] is required so message equality can compare projected
    /// views without a generated `ref_eq` hook. The bound is gated on
    /// `Self: 'a` (not a blanket `for<'a>`), so reference allocators such as
    /// `A = &Bump` remain usable.
    type Ref<'a>: PartialEq
    where
        Self: 'a;

    /// Projected mutable view of the active variant.
    type Mut<'a>
    where
        Self: 'a;

    /// Per-message common-bits type (may be unused by the group).
    type Bits;

    /// Message allocator type.
    type Alloc: Allocator;

    /// Unknown-field store baked into the parent message.
    type Unknown: UnknownStore<Self::Alloc>;

    /// Parent [`MessageCommon`] ingest layout ([`Eager`] or [`crate::Lazy`]).
    type Layout;

    /// Discriminant for an active storage value.
    fn case(storage: &Self) -> Self::Case;

    /// Project an active storage value to the shared view.
    fn to_ref<'a>(
        storage: &'a Self,
        common: &'a MessageCommon<Self::Bits, Self::Alloc, Self::Unknown, Self::Layout>,
    ) -> Self::Ref<'a>;

    /// Project an active storage value to the mutable view.
    fn to_mut<'a>(
        storage: &'a mut Self,
        common: &'a mut MessageCommon<Self::Bits, Self::Alloc, Self::Unknown, Self::Layout>,
    ) -> Self::Mut<'a>
    where
        Self::Alloc: Clone;

    /// Deep-copies an active storage value into `alloc`.
    fn clone_storage_in(
        storage: &Self,
        common: &MessageCommon<Self::Bits, Self::Alloc, Self::Unknown, Self::Layout>,
        alloc: Self::Alloc,
    ) -> Self
    where
        Self::Alloc: Clone;

    /// Parent-side cleanup after [`OneofDeallocate`].
    ///
    /// Called from [`OneofSlotMut`] after the variant body is freed. Wipes every
    /// bit the group owns so leftover SSO heap-arm bits are not paired with a
    /// fresh empty slot. The active case is not needed: inactive variants'
    /// bits should already be clear, and clearing them again is a no-op.
    /// Default is a no-op. Message [`Drop`] does not call this
    /// ([`FieldDeallocate`] on the slot is enough).
    fn after_deallocate(
        _common: &mut MessageCommon<Self::Bits, Self::Alloc, Self::Unknown, Self::Layout>,
    ) where
        Self::Alloc: Clone,
    {
    }
}

/// Shared bound view of a oneof group (slot + [`MessageCommon`]).
///
/// Returned by generated `notification()`-style accessors even when unset.
pub struct OneofView<'a, G: OneofGroup>
where
    G: OneofDeallocate<MessageCommon<G::Bits, G::Alloc, G::Unknown, G::Layout>>,
{
    slot: &'a OneofSlot<G>,
    common: &'a MessageCommon<G::Bits, G::Alloc, G::Unknown, G::Layout>,
}

impl<'a, G: OneofGroup> OneofView<'a, G>
where
    G: OneofDeallocate<MessageCommon<G::Bits, G::Alloc, G::Unknown, G::Layout>>,
{
    /// Creates a shared group view from a slot and message common state.
    #[inline]
    pub fn new(
        slot: &'a OneofSlot<G>,
        common: &'a MessageCommon<G::Bits, G::Alloc, G::Unknown, G::Layout>,
    ) -> Self {
        Self { slot, common }
    }

    /// Which variant is set (`None` when the group is unset).
    #[inline]
    pub fn case(&self) -> Option<G::Case> {
        self.slot.as_ref().map(G::case)
    }

    /// Projected read view of the active variant, if any.
    #[inline]
    pub fn as_ref(&self) -> Option<G::Ref<'a>> {
        self.slot.as_ref().map(|s| G::to_ref(s, self.common))
    }
}

impl<'a, G: OneofGroup> OneofViewTrait for OneofView<'a, G>
where
    G: OneofDeallocate<MessageCommon<G::Bits, G::Alloc, G::Unknown, G::Layout>>,
{
    type Case = G::Case;
    type Ref = G::Ref<'a>;

    #[inline]
    fn case(&self) -> Option<Self::Case> {
        OneofView::case(self)
    }

    #[inline]
    fn as_ref(&self) -> Option<Self::Ref> {
        OneofView::as_ref(self)
    }
}

/// Mutable bound view of a oneof group (slot + [`MessageCommon`]).
///
/// Returned by generated `notification_mut()`-style accessors even when unset.
pub struct OneofViewMut<'a, G: OneofGroup>
where
    G: OneofDeallocate<MessageCommon<G::Bits, G::Alloc, G::Unknown, G::Layout>>,
{
    slot: &'a mut OneofSlot<G>,
    common: &'a mut MessageCommon<G::Bits, G::Alloc, G::Unknown, G::Layout>,
}

impl<'a, G: OneofGroup> OneofViewMut<'a, G>
where
    G: OneofDeallocate<MessageCommon<G::Bits, G::Alloc, G::Unknown, G::Layout>>,
{
    /// Creates a mutable group view from a slot and message common state.
    #[inline]
    pub fn new(
        slot: &'a mut OneofSlot<G>,
        common: &'a mut MessageCommon<G::Bits, G::Alloc, G::Unknown, G::Layout>,
    ) -> Self {
        Self { slot, common }
    }

    /// Reborrow as a shared bound view (for `case` / `as_ref` while mutating).
    #[inline]
    pub fn as_view<'b>(&'b self) -> OneofView<'b, G> {
        OneofView {
            slot: &*self.slot,
            common: &*self.common,
        }
    }

    /// Which variant is set (`None` when the group is unset).
    #[inline]
    pub fn case(&self) -> Option<G::Case> {
        self.as_view().case()
    }

    /// Projected read view of the active variant, if any (reborrows `self`).
    #[inline]
    pub fn as_ref(&self) -> Option<G::Ref<'_>> {
        self.as_view().as_ref()
    }

    /// Projected mutable view of the *currently active* variant (no switch).
    ///
    /// Consumes this bound view. Returns `None` when the group is unset.
    #[inline]
    pub fn as_mut(self) -> Option<G::Mut<'a>>
    where
        G::Alloc: Clone,
    {
        self.slot.as_mut().map(|s| G::to_mut(s, self.common))
    }

    /// Clears whichever variant is active (freeing it through the message allocator).
    #[inline]
    pub fn clear(self)
    where
        G::Alloc: Clone,
    {
        self.slot.bind_mut(self.common).clear();
    }
}

impl<'a, G: OneofGroup> OneofViewMutTrait for OneofViewMut<'a, G>
where
    G: OneofDeallocate<MessageCommon<G::Bits, G::Alloc, G::Unknown, G::Layout>>,
    G::Alloc: Clone,
{
    type Case = G::Case;

    type Ref<'b>
        = G::Ref<'b>
    where
        Self: 'b;

    type Mut = G::Mut<'a>;

    type Shared<'b>
        = OneofView<'b, G>
    where
        Self: 'b;

    #[inline]
    fn as_view(&self) -> Self::Shared<'_> {
        OneofViewMut::as_view(self)
    }

    #[inline]
    fn case(&self) -> Option<Self::Case> {
        OneofViewMut::case(self)
    }

    #[inline]
    fn as_mut(self) -> Option<Self::Mut> {
        OneofViewMut::as_mut(self)
    }

    #[inline]
    fn clear(self) {
        OneofViewMut::clear(self);
    }
}
