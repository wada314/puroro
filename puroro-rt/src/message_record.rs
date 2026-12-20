//! One shell for every generated message.
//!
//! Generated code defines the field struct and implements [`RecordFields`].
//! [`Record`] owns [`MessageCommon`] plus that struct, and implements the
//! message-wide traits (`Drop`, `Clone`, [`puroro::Message`], …) once.

use ::allocator_api2::alloc::Allocator;
use ::bytes::{Buf, BufMut};
use ::core::fmt::{self, Debug};
use ::core::mem;
use ::core::ops::ControlFlow;
use ::protobuf_core::FieldNumber;
use ::puroro::{DecodeBuf, DecodeError, Message, RECURSION_LIMIT, WireType};

use crate::decode::{next_tag, skip_field_and_save_in};
use crate::fields::shared::{
    BitStorage, CloneBound, DeallocateBound, DebugStructVisitor, EncodeRawVisitor,
    EncodedLenVisitor, FieldDeallocVisitor, FieldEqVisitor, FieldPairVisitor, FieldVisitor,
    FieldVisitorMut, MessageBindingMut, MessageCommon, UnknownStore,
};
use crate::fields::slot_index::{BindField, BindFieldMut, HasField};
use crate::message_encode::{
    EncodeCtx, MessageEncode, encode_message, encode_message_in, encode_message_to_vec,
    encode_message_to_vec_in,
};
use crate::message_merge::{MessageMerge, merge_message};
use crate::{CloneIn, DeallocateIn, DefaultIn};
use ::allocator_api2::vec::Vec as AllocVec;

/// Field payload of one generated message.
pub trait RecordFields<A>: Sized
where
    A: Allocator + Clone,
{
    /// Common-bit storage for this message (`BitArray` or zero-sized unit).
    type Bits: BitStorage + Clone;
    /// Preserve, discard, or reject. Baked into the message alias.
    type Unknown: UnknownStore<A>;

    /// Debug name of this message.
    const DEBUG_NAME: &'static str;
    /// Absolute protobuf type name without a leading `.` (see [`Message::FULL_NAME`]).
    const FULL_NAME: &'static str;
    /// Whether this message or any transitively nested message declares a
    /// `LEGACY_REQUIRED` field (see [`Message::MAY_HAVE_REQUIRED`]).
    const MAY_HAVE_REQUIRED: bool = false;

    /// Empty common bits.
    fn empty_bits() -> Self::Bits;

    /// Field slots only. [`Record::new_in`] builds the common state.
    fn new(alloc: A) -> Self;

    /// Replace `dst`'s slots with clones of `self`. `dst` comes from [`RecordFields::new`].
    fn clone_fields(
        &self,
        dst: &mut Self,
        src_common: &MessageCommon<Self::Bits, A, Self::Unknown>,
        dst_common: &MessageCommon<Self::Bits, A, Self::Unknown>,
        alloc: A,
    );

    /// Immutable field walk (encode, `Debug`).
    fn visit_fields<V: FieldVisitor<MessageCommon<Self::Bits, A, Self::Unknown>>>(
        &self,
        v: &mut V,
    ) -> ControlFlow<V::Break>;

    /// Pair walk (`PartialEq`).
    fn visit_pairs<V: FieldPairVisitor<MessageCommon<Self::Bits, A, Self::Unknown>>>(
        &self,
        other: &Self,
        v: &mut V,
    ) -> ControlFlow<V::Break>;

    /// Teardown walk (`Drop`).
    fn visit_mut<V: FieldVisitorMut<MessageCommon<Self::Bits, A, Self::Unknown>>>(
        &mut self,
        v: &mut V,
    ) -> ControlFlow<V::Break>;

    /// Merge one known field.
    ///
    /// Returns `false` when `field_number` is not a field of this message.
    /// The shell then preserves, discards, or rejects it.
    fn merge_known<B: DecodeBuf>(
        &mut self,
        common: &mut MessageCommon<Self::Bits, A, Self::Unknown>,
        field_number: u32,
        wire_type: WireType,
        buf: &mut B,
        depth: usize,
    ) -> Result<bool, DecodeError>;

    /// `LEGACY_REQUIRED` presence. Default succeeds.
    fn validate(
        &self,
        common: &MessageCommon<Self::Bits, A, Self::Unknown>,
    ) -> Result<(), DecodeError> {
        let _ = common;
        Ok(())
    }
}

/// Generated message: common state plus [`RecordFields`].
///
/// `common` and `fields` are visible to the generated crate. [`Self::field`]
/// binds a field number to `common` for getters. Decode still receives `fields`
/// and `common` apart. User code should call the generated accessors.
pub struct Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    #[doc(hidden)]
    pub common: MessageCommon<F::Bits, A, U>,
    #[doc(hidden)]
    pub fields: F,
}

impl<F, A, U> Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    /// Field `N` already bound to [`Self::common`](Self::common).
    ///
    /// The result is the same view `*Fields`'s projection returns from `bind`.
    /// Callers then use that view's inherent method (`optional`, `value`,
    /// `get`, `as_slice`, …).
    #[inline]
    pub fn field<'a, const N: u32>(
        &'a self,
    ) -> <F::Ref<'a> as BindField<'a, MessageCommon<F::Bits, A, U>>>::Bound
    where
        F: HasField<N>,
        F::Ref<'a>: BindField<'a, MessageCommon<F::Bits, A, U>>,
    {
        self.fields.field().bind_field(&self.common)
    }

    /// Mutable field `N` already bound to [`Self::common`](Self::common).
    #[inline]
    pub fn field_mut<'a, const N: u32>(
        &'a mut self,
    ) -> <F::Mut<'a> as BindFieldMut<'a, 'a, MessageCommon<F::Bits, A, U>>>::Bound
    where
        F: HasField<N>,
        F::Mut<'a>: BindFieldMut<'a, 'a, MessageCommon<F::Bits, A, U>>,
    {
        self.fields.field_mut().bind_field_mut(&mut self.common)
    }
}

impl<F, A, U> Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    /// Empty message using `alloc` for every slot.
    #[inline]
    pub fn new_in(alloc: A) -> Self {
        Self::build_in(alloc)
    }

    fn build_in(alloc: A) -> Self {
        Self {
            fields: F::new(alloc.clone()),
            common: MessageCommon::new_in(F::empty_bits(), alloc),
        }
    }
}

impl<F, A, U> Drop for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    fn drop(&mut self) {
        let mut v = FieldDeallocVisitor::new(&self.common);
        let _ = self.fields.visit_mut(&mut v);
        self.common.deallocate();
    }
}

impl<F, A, U> CloneIn<A> for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    fn clone_in(&self, alloc: A) -> Self {
        let mut dst = Self::build_in(alloc.clone());
        self.fields
            .clone_fields(&mut dst.fields, &self.common, &dst.common, alloc.clone());
        let mut old = mem::replace(&mut dst.common, self.common.clone_in(alloc));
        old.deallocate();
        dst
    }
}

impl<F, A, U> Clone for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    #[inline]
    fn clone(&self) -> Self {
        CloneIn::clone_in(self, self.common.alloc.clone())
    }
}

impl<F, A, U> DefaultIn<A> for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    #[inline]
    fn default_in(alloc: A) -> Self {
        Self::build_in(alloc)
    }
}

impl<F, A, U> Default for Record<F, A, U>
where
    A: Allocator + Clone + Default,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    #[inline]
    fn default() -> Self {
        Self::build_in(A::default())
    }
}

impl<F, A, U> DeallocateIn<A> for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    #[inline]
    unsafe fn deallocate_in(self, _alloc: &A) {
        drop(self);
    }
}

impl<F, A, U> DeallocateBound<A> for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    #[inline]
    fn deallocate_bound<Cx: MessageBindingMut<A>>(self, common: &Cx) {
        unsafe { DeallocateIn::deallocate_in(self, common.alloc()) }
    }
}

impl<F, A, U> CloneBound<A> for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    #[inline]
    fn clone_bound<Cx: MessageBindingMut<A>>(&self, _common: &Cx, alloc: A) -> Self {
        CloneIn::clone_in(self, alloc)
    }
}

impl<F, A, U> PartialEq for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    fn eq(&self, other: &Self) -> bool {
        matches!(
            self.fields.visit_pairs(
                &other.fields,
                &mut FieldEqVisitor::new(&self.common, &other.common),
            ),
            ControlFlow::Continue(())
        ) && self.common.unknown_fields_eq(&other.common)
    }
}

impl<F, A, U> Debug for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut v = DebugStructVisitor::new(f.debug_struct(F::DEBUG_NAME), &self.common);
        let _ = self.fields.visit_fields(&mut v);
        v.finish()
    }
}

impl<F, A, U> MessageEncode for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
        let mut v = EncodedLenVisitor::new(&self.common, ctx);
        let _ = self.fields.visit_fields(&mut v);
        v.len + UnknownStore::as_bytes(&*self.common.unknown_fields).len()
    }

    fn encode_raw<CA: Allocator + Clone, B: BufMut>(&self, ctx: &mut EncodeCtx<CA>, buf: &mut B) {
        let _ = self
            .fields
            .visit_fields(&mut EncodeRawVisitor::new(&self.common, ctx, buf));
        let unknown: &[u8] = UnknownStore::as_bytes(&*self.common.unknown_fields);
        buf.put_slice(unknown);
    }
}

impl<F, A, U> MessageMerge for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    fn merge_from_with_depth<B: DecodeBuf>(
        &mut self,
        buf: &mut B,
        depth: usize,
        end_group: Option<FieldNumber>,
    ) -> Result<(), DecodeError> {
        if depth >= RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        while let Some((field_number, wire_type)) = next_tag(buf, end_group)? {
            if !self.fields.merge_known(
                &mut self.common,
                field_number.as_u32(),
                wire_type,
                buf,
                depth,
            )? {
                skip_field_and_save_in(
                    field_number,
                    wire_type,
                    buf,
                    &mut *self.common.unknown_fields,
                    self.common.alloc.clone(),
                )?;
            }
        }
        Ok(())
    }
}

impl<F, A, U> Message for Record<F, A, U>
where
    A: Allocator + Clone,
    U: UnknownStore<A>,
    F: RecordFields<A, Unknown = U>,
{
    type Alloc = A;
    const FULL_NAME: &'static str = F::FULL_NAME;
    const MAY_HAVE_REQUIRED: bool = F::MAY_HAVE_REQUIRED;

    fn new_in(alloc: A) -> Self
    where
        A: Clone,
    {
        Self::build_in(alloc)
    }

    #[inline]
    fn allocator(&self) -> &A {
        &self.common.alloc
    }

    fn encode<B: BufMut>(&self, buf: &mut B) {
        encode_message(self, buf);
    }

    fn encode_in<B: BufMut>(&self, alloc: A, buf: &mut B)
    where
        A: Clone,
    {
        encode_message_in(self, alloc, buf);
    }

    fn encode_to_vec(&self) -> Vec<u8> {
        encode_message_to_vec(self)
    }

    fn encode_to_vec_in(&self, alloc: A) -> AllocVec<u8, A>
    where
        A: Clone,
    {
        encode_message_to_vec_in(self, alloc)
    }

    fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError>
    where
        A: Clone,
    {
        merge_message(self, buf)
    }

    #[inline]
    fn __merge_from_slice_with_depth(
        &mut self,
        slice: &[u8],
        depth: usize,
    ) -> Result<(), DecodeError>
    where
        A: Clone,
    {
        MessageMerge::merge_from_slice(self, slice, depth)
    }

    fn unknown_fields(&self) -> impl Iterator<Item = ::puroro::UnknownField<'_>> + '_ {
        self.common.iter_unknown_fields()
    }

    fn validate(&self) -> Result<(), DecodeError> {
        self.fields.validate(&self.common)
    }
}

/// Forward shell traits from a generated newtype onto its [`Record`] field.
///
/// The newtype is local to the generated crate, so field getters can be
/// inherent methods. [`Record`] is not, so those getters cannot be inherent
/// impls on it. The newtype is:
///
/// ```ignore
/// pub struct Task<A: Allocator + Clone = Global> {
///     record: Record<TaskFields<A>, A, UnknownFields<A>>,
/// }
/// ```
///
/// `$fields` is the catalog type (`TaskFields`); [`Message::FULL_NAME`] comes
/// from [`RecordFields::FULL_NAME`] on `$fields<A>` so the protobuf type name
/// is written once.
#[macro_export]
macro_rules! forward_record {
    ($name:ident, $fields:ident) => {
        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> $name<A> {
            /// Empty message using `alloc` for every slot.
            #[inline]
            pub fn new_in(alloc: A) -> Self {
                Self {
                    record: $crate::Record::new_in(alloc),
                }
            }
        }

        impl $name<::allocator_api2::alloc::Global> {
            /// Empty message using [`allocator_api2::alloc::Global`].
            #[inline]
            pub fn new() -> Self {
                Self {
                    record: $crate::Record::new_in(::allocator_api2::alloc::Global),
                }
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> ::core::clone::Clone
            for $name<A>
        {
            #[inline]
            fn clone(&self) -> Self {
                Self {
                    record: ::core::clone::Clone::clone(&self.record),
                }
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> ::core::cmp::PartialEq
            for $name<A>
        {
            #[inline]
            fn eq(&self, other: &Self) -> bool {
                self.record == other.record
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> ::core::fmt::Debug
            for $name<A>
        {
            #[inline]
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                ::core::fmt::Debug::fmt(&self.record, f)
            }
        }

        impl<
            A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone + ::core::default::Default,
        > ::core::default::Default for $name<A>
        {
            #[inline]
            fn default() -> Self {
                Self {
                    record: ::core::default::Default::default(),
                }
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> $crate::CloneIn<A>
            for $name<A>
        {
            #[inline]
            fn clone_in(&self, alloc: A) -> Self {
                Self {
                    record: $crate::CloneIn::clone_in(&self.record, alloc),
                }
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> $crate::DefaultIn<A>
            for $name<A>
        {
            #[inline]
            fn default_in(alloc: A) -> Self {
                Self {
                    record: $crate::DefaultIn::default_in(alloc),
                }
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> $crate::DeallocateIn<A>
            for $name<A>
        {
            #[inline]
            unsafe fn deallocate_in(self, alloc: &A) {
                unsafe { $crate::DeallocateIn::deallocate_in(self.record, alloc) }
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone>
            $crate::DeallocateBound<A> for $name<A>
        {
            #[inline]
            fn deallocate_bound<Cx: $crate::MessageBindingMut<A>>(self, common: &Cx) {
                unsafe { $crate::DeallocateIn::deallocate_in(self, common.alloc()) }
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> $crate::CloneBound<A>
            for $name<A>
        {
            #[inline]
            fn clone_bound<Cx: $crate::MessageBindingMut<A>>(
                &self,
                _common: &Cx,
                alloc: A,
            ) -> Self {
                $crate::CloneIn::clone_in(self, alloc)
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> $crate::MessageEncode
            for $name<A>
        {
            #[inline]
            fn encoded_len<CA: ::allocator_api2::alloc::Allocator + ::core::clone::Clone>(
                &self,
                ctx: &mut $crate::EncodeCtx<CA>,
            ) -> usize {
                $crate::MessageEncode::encoded_len(&self.record, ctx)
            }

            #[inline]
            fn encode_raw<
                CA: ::allocator_api2::alloc::Allocator + ::core::clone::Clone,
                Out: ::bytes::BufMut,
            >(
                &self,
                ctx: &mut $crate::EncodeCtx<CA>,
                buf: &mut Out,
            ) {
                $crate::MessageEncode::encode_raw(&self.record, ctx, buf)
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> $crate::MessageMerge
            for $name<A>
        {
            #[inline]
            fn merge_from_with_depth<In: ::puroro::DecodeBuf>(
                &mut self,
                buf: &mut In,
                depth: usize,
                end_group: Option<$crate::FieldNumber>,
            ) -> ::core::result::Result<(), ::puroro::DecodeError> {
                $crate::MessageMerge::merge_from_with_depth(&mut self.record, buf, depth, end_group)
            }
        }

        impl<A: ::allocator_api2::alloc::Allocator + ::core::clone::Clone> ::puroro::Message
            for $name<A>
        {
            type Alloc = A;
            const FULL_NAME: &'static str = <$fields<A> as $crate::RecordFields<A>>::FULL_NAME;
            const MAY_HAVE_REQUIRED: bool =
                <$fields<A> as $crate::RecordFields<A>>::MAY_HAVE_REQUIRED;

            #[inline]
            fn new_in(alloc: A) -> Self
            where
                A: ::core::clone::Clone,
            {
                Self {
                    record: $crate::Record::new_in(alloc),
                }
            }

            #[inline]
            fn allocator(&self) -> &A {
                ::puroro::Message::allocator(&self.record)
            }

            #[inline]
            fn encode<Out: ::bytes::BufMut>(&self, buf: &mut Out) {
                ::puroro::Message::encode(&self.record, buf)
            }

            #[inline]
            fn encode_in<Out: ::bytes::BufMut>(&self, alloc: A, buf: &mut Out)
            where
                A: ::core::clone::Clone,
            {
                ::puroro::Message::encode_in(&self.record, alloc, buf)
            }

            #[inline]
            fn encode_to_vec(&self) -> ::std::vec::Vec<u8> {
                ::puroro::Message::encode_to_vec(&self.record)
            }

            #[inline]
            fn encode_to_vec_in(&self, alloc: A) -> ::allocator_api2::vec::Vec<u8, A>
            where
                A: ::core::clone::Clone,
            {
                ::puroro::Message::encode_to_vec_in(&self.record, alloc)
            }

            #[inline]
            fn merge_from<In: ::bytes::Buf>(
                &mut self,
                buf: &mut In,
            ) -> ::core::result::Result<(), ::puroro::DecodeError>
            where
                A: ::core::clone::Clone,
            {
                ::puroro::Message::merge_from(&mut self.record, buf)
            }

            #[inline]
            fn __merge_from_slice_with_depth(
                &mut self,
                slice: &[u8],
                depth: usize,
            ) -> ::core::result::Result<(), ::puroro::DecodeError>
            where
                A: ::core::clone::Clone,
            {
                ::puroro::Message::__merge_from_slice_with_depth(&mut self.record, slice, depth)
            }

            #[inline]
            fn unknown_fields(
                &self,
            ) -> impl ::core::iter::Iterator<Item = ::puroro::UnknownField<'_>> + '_ {
                ::puroro::Message::unknown_fields(&self.record)
            }

            #[inline]
            fn validate(&self) -> ::core::result::Result<(), ::puroro::DecodeError> {
                ::puroro::Message::validate(&self.record)
            }
        }
    };
}
