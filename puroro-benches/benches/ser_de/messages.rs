//! Minimal `Message` types for ser/de microbenchmarks.

use ::allocator_api2::alloc::{Allocator, Global};
use ::bitvec::array::BitArray;
use ::bitvec::order::Lsb0;
use ::bytes::{Buf, BufMut};
use ::protobuf_core::FieldNumber;
use ::puroro::{DecodeBuf, DecodeError, Message};
use ::puroro_rt::decode::{next_tag, skip_field_and_save};
use ::puroro_rt::{
    Boxed, EncodeCtx, Explicit, FieldDeallocate, FieldEncode, Implicit, Inline, InlineOrHeap,
    Message as MessagePresence, MessageCommon, MessageEncode, MessageMerge, Packed, ProtoBytes,
    ProtoInt32, ProtoMessage, ProtoString, ProtoUInt64, RepeatedField, SingularField,
};

macro_rules! drop_fields {
    ($self:ident, $($field:ident),+ $(,)?) => {{
        $($self.$field.deallocate(&$self._common);)+
        $self._common.deallocate();
    }};
}

// ---------------------------------------------------------------------------
// Flat scalars — many tags / varints
// ---------------------------------------------------------------------------

/// Eight implicit integer fields (varint-heavy).
pub struct FlatScalars<A: Allocator + Clone = Global> {
    _common: MessageCommon<BitArray<[u8; 1], Lsb0>, A>,
    a: SingularField<ProtoInt32, Implicit, 1, A>,
    b: SingularField<ProtoInt32, Implicit, 2, A>,
    c: SingularField<ProtoInt32, Implicit, 3, A>,
    d: SingularField<ProtoInt32, Implicit, 4, A>,
    e: SingularField<ProtoUInt64, Implicit, 5, A>,
    f: SingularField<ProtoUInt64, Implicit, 6, A>,
    g: SingularField<ProtoInt32, Implicit, 7, A>,
    h: SingularField<ProtoInt32, Implicit, 8, A>,
}

impl FlatScalars<Global> {
    pub fn new() -> Self {
        Self::new_in(Global)
    }

    /// Fills every field with non-default values.
    pub fn sample() -> Self {
        Self::sample_in(Global)
    }
}

impl Default for FlatScalars<Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator + Clone> FlatScalars<A> {
    pub fn new_in(alloc: A) -> Self {
        Self {
            _common: MessageCommon::new_in(BitArray::ZERO, alloc.clone()),
            a: SingularField::new_in(alloc.clone()),
            b: SingularField::new_in(alloc.clone()),
            c: SingularField::new_in(alloc.clone()),
            d: SingularField::new_in(alloc.clone()),
            e: SingularField::new_in(alloc.clone()),
            f: SingularField::new_in(alloc.clone()),
            g: SingularField::new_in(alloc.clone()),
            h: SingularField::new_in(alloc),
        }
    }

    /// Fills every field with non-default values.
    pub fn sample_in(alloc: A) -> Self {
        let mut m = Self::new_in(alloc);
        *m.a.bind_mut(&mut m._common).value_mut() = 1;
        *m.b.bind_mut(&mut m._common).value_mut() = 22;
        *m.c.bind_mut(&mut m._common).value_mut() = 333;
        *m.d.bind_mut(&mut m._common).value_mut() = 4444;
        *m.e.bind_mut(&mut m._common).value_mut() = 1 << 20;
        *m.f.bind_mut(&mut m._common).value_mut() = u64::from(u32::MAX) + 99;
        *m.g.bind_mut(&mut m._common).value_mut() = -7;
        *m.h.bind_mut(&mut m._common).value_mut() = 42;
        m
    }
}

impl<A: Allocator + Clone> Drop for FlatScalars<A> {
    fn drop(&mut self) {
        drop_fields!(self, a, b, c, d, e, f, g, h);
    }
}

impl<A: Allocator + Clone> ::unmanaged::DeallocateIn<A> for FlatScalars<A> {
    #[inline]
    unsafe fn deallocate_in(self, _alloc: &A) {
        drop(self);
    }
}

impl<A: Allocator + Clone> MessageEncode for FlatScalars<A> {
    fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
        let c = &self._common;
        self.a.encoded_len(c, ctx)
            + self.b.encoded_len(c, ctx)
            + self.c.encoded_len(c, ctx)
            + self.d.encoded_len(c, ctx)
            + self.e.encoded_len(c, ctx)
            + self.f.encoded_len(c, ctx)
            + self.g.encoded_len(c, ctx)
            + self.h.encoded_len(c, ctx)
            + c.unknown_fields.len()
    }

    fn encode_raw<CA: Allocator + Clone, B: BufMut>(&self, ctx: &mut EncodeCtx<CA>, buf: &mut B) {
        let c = &self._common;
        self.a.encode_raw(c, ctx, buf);
        self.b.encode_raw(c, ctx, buf);
        self.c.encode_raw(c, ctx, buf);
        self.d.encode_raw(c, ctx, buf);
        self.e.encode_raw(c, ctx, buf);
        self.f.encode_raw(c, ctx, buf);
        self.g.encode_raw(c, ctx, buf);
        self.h.encode_raw(c, ctx, buf);
        buf.put_slice(&c.unknown_fields);
    }
}

impl<A: Allocator + Clone> MessageMerge for FlatScalars<A> {
    fn merge_from_with_depth<B: DecodeBuf>(
        &mut self,
        buf: &mut B,
        depth: usize,
        end_group: Option<FieldNumber>,
    ) -> Result<(), DecodeError> {
        if depth >= ::puroro::RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        while let Some((field_number, wire_type)) = next_tag(buf, end_group)? {
            match field_number.as_u32() {
                1 => self
                    .a
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                2 => self
                    .b
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                3 => self
                    .c
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                4 => self
                    .d
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                5 => self
                    .e
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                6 => self
                    .f
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                7 => self
                    .g
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                8 => self
                    .h
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                _ => skip_field_and_save(
                    field_number,
                    wire_type,
                    buf,
                    &mut self._common.unknown_fields,
                    self._common.alloc.clone(),
                )?,
            }
        }
        Ok(())
    }
}

impl<A: Allocator + Clone> ::unmanaged::DefaultIn<A> for FlatScalars<A> {
    #[inline]
    fn default_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }
}

impl<A: Allocator + Clone> Message for FlatScalars<A> {
    type Alloc = A;
    const FULL_NAME: &'static str = "bench.FlatScalars";

    fn new_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }

    fn allocator(&self) -> &A {
        &self._common.alloc
    }

    fn encode<B: BufMut>(&self, buf: &mut B) {
        ::puroro_rt::encode_message(self, buf)
    }

    fn encode_to_vec(&self) -> Vec<u8> {
        ::puroro_rt::encode_message_to_vec(self)
    }

    fn encode_in<B: BufMut>(&self, alloc: A, buf: &mut B)
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_in(self, alloc, buf)
    }

    fn encode_to_vec_in(&self, alloc: A) -> ::allocator_api2::vec::Vec<u8, A>
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_to_vec_in(self, alloc)
    }

    fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
        ::puroro_rt::merge_message(self, buf)
    }

    fn unknown_fields(&self) -> impl Iterator<Item = ::puroro::UnknownField<'_>> + '_ {
        self._common.iter_unknown_fields()
    }

    fn validate(&self) -> Result<(), DecodeError> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Nested messages — ScopedBuf path
// ---------------------------------------------------------------------------

/// Self-referential optional child (field 1) plus a leaf `value`.
///
/// Children are [`Boxed`]: a self-recursive inline child cannot have a finite
/// layout. One-level inline vs boxed is [`WrapInline`] / [`Wrap`].
pub struct Nest<A: Allocator + Clone = Global> {
    _common: MessageCommon<BitArray<[u8; 1], Lsb0>, A>,
    child: SingularField<ProtoMessage<Nest<A>>, MessagePresence, 1, A, Boxed>,
    value: SingularField<ProtoInt32, Implicit, 2, A>,
}

impl Nest<Global> {
    pub fn new() -> Self {
        Self::new_in(Global)
    }

    /// Chain of `depth` nested children; each level sets `value = depth`.
    pub fn sample(depth: usize) -> Self {
        Self::sample_in(Global, depth)
    }
}

impl Default for Nest<Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator + Clone> Nest<A> {
    pub fn new_in(alloc: A) -> Self {
        Self {
            _common: MessageCommon::new_in(BitArray::ZERO, alloc.clone()),
            child: SingularField::new_in(alloc.clone()),
            value: SingularField::new_in(alloc),
        }
    }

    /// Chain of `depth` nested children; each level sets `value = depth`.
    pub fn sample_in(alloc: A, depth: usize) -> Self {
        let mut root = Self::new_in(alloc.clone());
        *root.value.bind_mut(&mut root._common).value_mut() = depth as i32;
        if depth > 0 {
            *root.child.bind_mut(&mut root._common).get_mut() = Self::sample_in(alloc, depth - 1);
        }
        root
    }
}

impl<A: Allocator + Clone> Drop for Nest<A> {
    fn drop(&mut self) {
        drop_fields!(self, child, value);
    }
}

impl<A: Allocator + Clone> ::unmanaged::DeallocateIn<A> for Nest<A> {
    #[inline]
    unsafe fn deallocate_in(self, _alloc: &A) {
        drop(self);
    }
}

impl<A: Allocator + Clone> MessageEncode for Nest<A> {
    fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
        let c = &self._common;
        self.child.encoded_len(c, ctx) + self.value.encoded_len(c, ctx) + c.unknown_fields.len()
    }

    fn encode_raw<CA: Allocator + Clone, B: BufMut>(&self, ctx: &mut EncodeCtx<CA>, buf: &mut B) {
        let c = &self._common;
        self.child.encode_raw(c, ctx, buf);
        self.value.encode_raw(c, ctx, buf);
        buf.put_slice(&c.unknown_fields);
    }
}

impl<A: Allocator + Clone> MessageMerge for Nest<A> {
    fn merge_from_with_depth<B: DecodeBuf>(
        &mut self,
        buf: &mut B,
        depth: usize,
        end_group: Option<FieldNumber>,
    ) -> Result<(), DecodeError> {
        if depth >= ::puroro::RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        while let Some((field_number, wire_type)) = next_tag(buf, end_group)? {
            match field_number.as_u32() {
                1 => self
                    .child
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                2 => self
                    .value
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                _ => skip_field_and_save(
                    field_number,
                    wire_type,
                    buf,
                    &mut self._common.unknown_fields,
                    self._common.alloc.clone(),
                )?,
            }
        }
        Ok(())
    }
}

impl<A: Allocator + Clone> ::unmanaged::DefaultIn<A> for Nest<A> {
    #[inline]
    fn default_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }
}

impl<A: Allocator + Clone> Message for Nest<A> {
    type Alloc = A;
    const FULL_NAME: &'static str = "bench.Nest";

    fn new_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }

    fn allocator(&self) -> &A {
        &self._common.alloc
    }

    fn encode<B: BufMut>(&self, buf: &mut B) {
        ::puroro_rt::encode_message(self, buf)
    }

    fn encode_to_vec(&self) -> Vec<u8> {
        ::puroro_rt::encode_message_to_vec(self)
    }

    fn encode_in<B: BufMut>(&self, alloc: A, buf: &mut B)
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_in(self, alloc, buf)
    }

    fn encode_to_vec_in(&self, alloc: A) -> ::allocator_api2::vec::Vec<u8, A>
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_to_vec_in(self, alloc)
    }

    fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
        ::puroro_rt::merge_message(self, buf)
    }

    fn unknown_fields(&self) -> impl Iterator<Item = ::puroro::UnknownField<'_>> + '_ {
        self._common.iter_unknown_fields()
    }

    fn validate(&self) -> Result<(), DecodeError> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// One-level wrap — boxed vs inline child (self-recursive inline is unsized)
// ---------------------------------------------------------------------------

/// Tiny nested body used as the child of [`Wrap`] / [`WrapInline`].
pub struct Leaf<A: Allocator + Clone = Global> {
    _common: MessageCommon<BitArray<[u8; 1], Lsb0>, A>,
    value: SingularField<ProtoInt32, Implicit, 1, A>,
}

impl Leaf<Global> {
    pub fn new() -> Self {
        Self::new_in(Global)
    }
}

impl Default for Leaf<Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator + Clone> Leaf<A> {
    pub fn new_in(alloc: A) -> Self {
        Self {
            _common: MessageCommon::new_in(BitArray::ZERO, alloc.clone()),
            value: SingularField::new_in(alloc),
        }
    }

    pub fn sample_in(alloc: A, value: i32) -> Self {
        let mut m = Self::new_in(alloc);
        *m.value.bind_mut(&mut m._common).value_mut() = value;
        m
    }
}

impl<A: Allocator + Clone> Drop for Leaf<A> {
    fn drop(&mut self) {
        drop_fields!(self, value);
    }
}

impl<A: Allocator + Clone> ::unmanaged::DeallocateIn<A> for Leaf<A> {
    #[inline]
    unsafe fn deallocate_in(self, _alloc: &A) {
        drop(self);
    }
}

impl<A: Allocator + Clone> ::puroro_rt::DeallocateBound<A> for Leaf<A> {
    #[inline]
    fn deallocate_bound<Cx: ::puroro_rt::MessageBindingMut<A>>(self, common: &Cx) {
        unsafe { ::unmanaged::DeallocateIn::deallocate_in(self, common.alloc()) }
    }
}

impl<A: Allocator + Clone> MessageEncode for Leaf<A> {
    fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
        let c = &self._common;
        self.value.encoded_len(c, ctx) + c.unknown_fields.len()
    }

    fn encode_raw<CA: Allocator + Clone, B: BufMut>(&self, ctx: &mut EncodeCtx<CA>, buf: &mut B) {
        let c = &self._common;
        self.value.encode_raw(c, ctx, buf);
        buf.put_slice(&c.unknown_fields);
    }
}

impl<A: Allocator + Clone> MessageMerge for Leaf<A> {
    fn merge_from_with_depth<B: DecodeBuf>(
        &mut self,
        buf: &mut B,
        depth: usize,
        end_group: Option<FieldNumber>,
    ) -> Result<(), DecodeError> {
        if depth >= ::puroro::RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        while let Some((field_number, wire_type)) = next_tag(buf, end_group)? {
            match field_number.as_u32() {
                1 => self
                    .value
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                _ => skip_field_and_save(
                    field_number,
                    wire_type,
                    buf,
                    &mut self._common.unknown_fields,
                    self._common.alloc.clone(),
                )?,
            }
        }
        Ok(())
    }
}

impl<A: Allocator + Clone> ::unmanaged::DefaultIn<A> for Leaf<A> {
    #[inline]
    fn default_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }
}

impl<A: Allocator + Clone> Message for Leaf<A> {
    type Alloc = A;
    const FULL_NAME: &'static str = "bench.Leaf";

    fn new_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }

    fn allocator(&self) -> &A {
        &self._common.alloc
    }

    fn encode<B: BufMut>(&self, buf: &mut B) {
        ::puroro_rt::encode_message(self, buf)
    }

    fn encode_to_vec(&self) -> Vec<u8> {
        ::puroro_rt::encode_message_to_vec(self)
    }

    fn encode_in<B: BufMut>(&self, alloc: A, buf: &mut B)
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_in(self, alloc, buf)
    }

    fn encode_to_vec_in(&self, alloc: A) -> ::allocator_api2::vec::Vec<u8, A>
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_to_vec_in(self, alloc)
    }

    fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
        ::puroro_rt::merge_message(self, buf)
    }

    fn unknown_fields(&self) -> impl Iterator<Item = ::puroro::UnknownField<'_>> + '_ {
        self._common.iter_unknown_fields()
    }

    fn validate(&self) -> Result<(), DecodeError> {
        Ok(())
    }
}

/// One-level parent: boxed [`Leaf`] child (field 1) plus `extra` (field 2).
pub struct Wrap<A: Allocator + Clone = Global> {
    _common: MessageCommon<BitArray<[u8; 1], Lsb0>, A>,
    child: SingularField<ProtoMessage<Leaf<A>>, MessagePresence, 1, A, Boxed>,
    extra: SingularField<ProtoInt32, Implicit, 2, A>,
}

/// Same wire as [`Wrap`], with the child stored inline.
pub struct WrapInline<A: Allocator + Clone = Global> {
    _common: MessageCommon<BitArray<[u8; 1], Lsb0>, A>,
    child: SingularField<ProtoMessage<Leaf<A>>, MessagePresence, 1, A, Inline>,
    extra: SingularField<ProtoInt32, Implicit, 2, A>,
}

macro_rules! impl_wrap_message {
    ($ty:ident) => {
        impl $ty<Global> {
            pub fn new() -> Self {
                Self::new_in(Global)
            }

            pub fn sample() -> Self {
                Self::sample_in(Global)
            }
        }

        impl Default for $ty<Global> {
            fn default() -> Self {
                Self::new()
            }
        }

        impl<A: Allocator + Clone> $ty<A> {
            pub fn new_in(alloc: A) -> Self {
                Self {
                    _common: MessageCommon::new_in(BitArray::ZERO, alloc.clone()),
                    child: SingularField::new_in(alloc.clone()),
                    extra: SingularField::new_in(alloc),
                }
            }

            pub fn sample_in(alloc: A) -> Self {
                let mut m = Self::new_in(alloc.clone());
                *m.extra.bind_mut(&mut m._common).value_mut() = 99;
                *m.child.bind_mut(&mut m._common).get_mut() = Leaf::sample_in(alloc, 7);
                m
            }
        }

        impl<A: Allocator + Clone> Drop for $ty<A> {
            fn drop(&mut self) {
                drop_fields!(self, child, extra);
            }
        }

        impl<A: Allocator + Clone> ::unmanaged::DeallocateIn<A> for $ty<A> {
            #[inline]
            unsafe fn deallocate_in(self, _alloc: &A) {
                drop(self);
            }
        }

        impl<A: Allocator + Clone> MessageEncode for $ty<A> {
            fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
                let c = &self._common;
                self.child.encoded_len(c, ctx)
                    + self.extra.encoded_len(c, ctx)
                    + c.unknown_fields.len()
            }

            fn encode_raw<CA: Allocator + Clone, B: BufMut>(
                &self,
                ctx: &mut EncodeCtx<CA>,
                buf: &mut B,
            ) {
                let c = &self._common;
                self.child.encode_raw(c, ctx, buf);
                self.extra.encode_raw(c, ctx, buf);
                buf.put_slice(&c.unknown_fields);
            }
        }

        impl<A: Allocator + Clone> MessageMerge for $ty<A> {
            fn merge_from_with_depth<B: DecodeBuf>(
                &mut self,
                buf: &mut B,
                depth: usize,
                end_group: Option<FieldNumber>,
            ) -> Result<(), DecodeError> {
                if depth >= ::puroro::RECURSION_LIMIT {
                    return Err(DecodeError::RecursionLimitExceeded);
                }
                while let Some((field_number, wire_type)) = next_tag(buf, end_group)? {
                    match field_number.as_u32() {
                        1 => self
                            .child
                            .bind_mut(&mut self._common)
                            .merge(wire_type, buf, depth)?,
                        2 => self
                            .extra
                            .bind_mut(&mut self._common)
                            .merge(wire_type, buf, depth)?,
                        _ => skip_field_and_save(
                            field_number,
                            wire_type,
                            buf,
                            &mut self._common.unknown_fields,
                            self._common.alloc.clone(),
                        )?,
                    }
                }
                Ok(())
            }
        }

        impl<A: Allocator + Clone> ::unmanaged::DefaultIn<A> for $ty<A> {
            #[inline]
            fn default_in(alloc: A) -> Self {
                Self::new_in(alloc)
            }
        }

        impl<A: Allocator + Clone> Message for $ty<A> {
            type Alloc = A;
            const FULL_NAME: &'static str = "bench.MacroMsg";

            fn new_in(alloc: A) -> Self {
                Self::new_in(alloc)
            }

            fn allocator(&self) -> &A {
                &self._common.alloc
            }

            fn encode<B: BufMut>(&self, buf: &mut B) {
                ::puroro_rt::encode_message(self, buf)
            }

            fn encode_in<B: BufMut>(&self, alloc: A, buf: &mut B)
            where
                A: Clone,
            {
                ::puroro_rt::encode_message_in(self, alloc, buf)
            }

            fn encode_to_vec(&self) -> Vec<u8> {
                ::puroro_rt::encode_message_to_vec(self)
            }

            fn encode_to_vec_in(&self, alloc: A) -> ::allocator_api2::vec::Vec<u8, A>
            where
                A: Clone,
            {
                ::puroro_rt::encode_message_to_vec_in(self, alloc)
            }

            fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
                ::puroro_rt::merge_message(self, buf)
            }

            fn unknown_fields(&self) -> impl Iterator<Item = ::puroro::UnknownField<'_>> + '_ {
                self._common.iter_unknown_fields()
            }

            fn validate(&self) -> Result<(), DecodeError> {
                Ok(())
            }
        }
    };
}

impl_wrap_message!(Wrap);
impl_wrap_message!(WrapInline);

// ---------------------------------------------------------------------------
// Packed repeated — large packed varint payload
// ---------------------------------------------------------------------------

pub struct PackedInts<A: Allocator + Clone = Global> {
    _common: MessageCommon<BitArray<[u8; 1], Lsb0>, A>,
    values: RepeatedField<ProtoInt32, Packed, 1, A>,
}

impl PackedInts<Global> {
    pub fn new() -> Self {
        Self::new_in(Global)
    }

    pub fn sample(n: usize) -> Self {
        Self::sample_in(Global, n)
    }
}

impl Default for PackedInts<Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator + Clone> PackedInts<A> {
    pub fn new_in(alloc: A) -> Self {
        Self {
            _common: MessageCommon::new_in(BitArray::ZERO, alloc.clone()),
            values: RepeatedField::new_in(alloc),
        }
    }

    pub fn sample_in(alloc: A, n: usize) -> Self {
        let mut m = Self::new_in(alloc);
        {
            let mut g = m.values.bind_mut(&mut m._common).values_mut();
            for i in 0..n {
                g.push(i as i32);
            }
        }
        m
    }
}

impl<A: Allocator + Clone> Drop for PackedInts<A> {
    fn drop(&mut self) {
        drop_fields!(self, values);
    }
}

impl<A: Allocator + Clone> ::unmanaged::DeallocateIn<A> for PackedInts<A> {
    #[inline]
    unsafe fn deallocate_in(self, _alloc: &A) {
        drop(self);
    }
}

impl<A: Allocator + Clone> MessageEncode for PackedInts<A> {
    fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
        let c = &self._common;
        self.values.encoded_len(c, ctx) + c.unknown_fields.len()
    }

    fn encode_raw<CA: Allocator + Clone, B: BufMut>(&self, ctx: &mut EncodeCtx<CA>, buf: &mut B) {
        let c = &self._common;
        self.values.encode_raw(c, ctx, buf);
        buf.put_slice(&c.unknown_fields);
    }
}

impl<A: Allocator + Clone> MessageMerge for PackedInts<A> {
    fn merge_from_with_depth<B: DecodeBuf>(
        &mut self,
        buf: &mut B,
        depth: usize,
        end_group: Option<FieldNumber>,
    ) -> Result<(), DecodeError> {
        if depth >= ::puroro::RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        while let Some((field_number, wire_type)) = next_tag(buf, end_group)? {
            match field_number.as_u32() {
                1 => self
                    .values
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                _ => skip_field_and_save(
                    field_number,
                    wire_type,
                    buf,
                    &mut self._common.unknown_fields,
                    self._common.alloc.clone(),
                )?,
            }
        }
        Ok(())
    }
}

impl<A: Allocator + Clone> ::unmanaged::DefaultIn<A> for PackedInts<A> {
    #[inline]
    fn default_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }
}

impl<A: Allocator + Clone> Message for PackedInts<A> {
    type Alloc = A;
    const FULL_NAME: &'static str = "bench.PackedInts";

    fn new_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }

    fn allocator(&self) -> &A {
        &self._common.alloc
    }

    fn encode<B: BufMut>(&self, buf: &mut B) {
        ::puroro_rt::encode_message(self, buf)
    }

    fn encode_to_vec(&self) -> Vec<u8> {
        ::puroro_rt::encode_message_to_vec(self)
    }

    fn encode_in<B: BufMut>(&self, alloc: A, buf: &mut B)
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_in(self, alloc, buf)
    }

    fn encode_to_vec_in(&self, alloc: A) -> ::allocator_api2::vec::Vec<u8, A>
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_to_vec_in(self, alloc)
    }

    fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
        ::puroro_rt::merge_message(self, buf)
    }

    fn unknown_fields(&self) -> impl Iterator<Item = ::puroro::UnknownField<'_>> + '_ {
        self._common.iter_unknown_fields()
    }

    fn validate(&self) -> Result<(), DecodeError> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Strings / bytes — LEN copy + UTF-8
// ---------------------------------------------------------------------------

pub struct StringHeavy<A: Allocator + Clone = Global> {
    _common: MessageCommon<BitArray<[u8; 2], Lsb0>, A>,
    s0: SingularField<ProtoString, Explicit<0>, 1, A, InlineOrHeap<1>>,
    s1: SingularField<ProtoString, Explicit<2>, 2, A, InlineOrHeap<3>>,
    s2: SingularField<ProtoString, Explicit<4>, 3, A, InlineOrHeap<5>>,
    s3: SingularField<ProtoString, Explicit<6>, 4, A, InlineOrHeap<7>>,
    blob: SingularField<ProtoBytes, Explicit<8>, 5, A>,
}

/// Eight short singular strings (SSO-friendly decode path).
pub struct ShortStrings<A: Allocator + Clone = Global> {
    _common: MessageCommon<BitArray<[u8; 2], Lsb0>, A>,
    s0: SingularField<ProtoString, Explicit<0>, 1, A, InlineOrHeap<1>>,
    s1: SingularField<ProtoString, Explicit<2>, 2, A, InlineOrHeap<3>>,
    s2: SingularField<ProtoString, Explicit<4>, 3, A, InlineOrHeap<5>>,
    s3: SingularField<ProtoString, Explicit<6>, 4, A, InlineOrHeap<7>>,
    s4: SingularField<ProtoString, Explicit<8>, 5, A, InlineOrHeap<9>>,
    s5: SingularField<ProtoString, Explicit<10>, 6, A, InlineOrHeap<11>>,
    s6: SingularField<ProtoString, Explicit<12>, 7, A, InlineOrHeap<13>>,
    s7: SingularField<ProtoString, Explicit<14>, 8, A, InlineOrHeap<15>>,
}

impl StringHeavy<Global> {
    pub fn new() -> Self {
        Self::new_in(Global)
    }

    pub fn sample() -> Self {
        Self::sample_in(Global)
    }
}

impl Default for StringHeavy<Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator + Clone> StringHeavy<A> {
    pub fn new_in(alloc: A) -> Self {
        Self {
            _common: MessageCommon::new_in(BitArray::ZERO, alloc.clone()),
            s0: SingularField::new_in(alloc.clone()),
            s1: SingularField::new_in(alloc.clone()),
            s2: SingularField::new_in(alloc.clone()),
            s3: SingularField::new_in(alloc.clone()),
            blob: SingularField::new_in(alloc),
        }
    }

    pub fn sample_in(alloc: A) -> Self {
        let mut m = Self::new_in(alloc);
        m.s0.bind_mut(&mut m._common)
            .value_mut()
            .push_str("alpha-benchmark-string-000");
        m.s1.bind_mut(&mut m._common)
            .value_mut()
            .push_str("bravo-benchmark-string-111");
        m.s2.bind_mut(&mut m._common)
            .value_mut()
            .push_str("charlie-benchmark-string-222");
        m.s3.bind_mut(&mut m._common)
            .value_mut()
            .push_str("delta-benchmark-string-333");
        m.blob
            .bind_mut(&mut m._common)
            .value_mut()
            .extend_from_slice(&[0u8; 64]);
        m
    }
}

impl<A: Allocator + Clone> Drop for StringHeavy<A> {
    fn drop(&mut self) {
        drop_fields!(self, s0, s1, s2, s3, blob);
    }
}

impl<A: Allocator + Clone> ::unmanaged::DeallocateIn<A> for StringHeavy<A> {
    #[inline]
    unsafe fn deallocate_in(self, _alloc: &A) {
        drop(self);
    }
}

impl<A: Allocator + Clone> MessageEncode for StringHeavy<A> {
    fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
        let c = &self._common;
        self.s0.encoded_len(c, ctx)
            + self.s1.encoded_len(c, ctx)
            + self.s2.encoded_len(c, ctx)
            + self.s3.encoded_len(c, ctx)
            + self.blob.encoded_len(c, ctx)
            + c.unknown_fields.len()
    }

    fn encode_raw<CA: Allocator + Clone, B: BufMut>(&self, ctx: &mut EncodeCtx<CA>, buf: &mut B) {
        let c = &self._common;
        self.s0.encode_raw(c, ctx, buf);
        self.s1.encode_raw(c, ctx, buf);
        self.s2.encode_raw(c, ctx, buf);
        self.s3.encode_raw(c, ctx, buf);
        self.blob.encode_raw(c, ctx, buf);
        buf.put_slice(&c.unknown_fields);
    }
}

impl<A: Allocator + Clone> MessageMerge for StringHeavy<A> {
    fn merge_from_with_depth<B: DecodeBuf>(
        &mut self,
        buf: &mut B,
        depth: usize,
        end_group: Option<FieldNumber>,
    ) -> Result<(), DecodeError> {
        if depth >= ::puroro::RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        while let Some((field_number, wire_type)) = next_tag(buf, end_group)? {
            match field_number.as_u32() {
                1 => self
                    .s0
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                2 => self
                    .s1
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                3 => self
                    .s2
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                4 => self
                    .s3
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                5 => self
                    .blob
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                _ => skip_field_and_save(
                    field_number,
                    wire_type,
                    buf,
                    &mut self._common.unknown_fields,
                    self._common.alloc.clone(),
                )?,
            }
        }
        Ok(())
    }
}

impl<A: Allocator + Clone> ::unmanaged::DefaultIn<A> for StringHeavy<A> {
    #[inline]
    fn default_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }
}

impl<A: Allocator + Clone> Message for StringHeavy<A> {
    type Alloc = A;
    const FULL_NAME: &'static str = "bench.StringHeavy";

    fn new_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }

    fn allocator(&self) -> &A {
        &self._common.alloc
    }

    fn encode<B: BufMut>(&self, buf: &mut B) {
        ::puroro_rt::encode_message(self, buf)
    }

    fn encode_to_vec(&self) -> Vec<u8> {
        ::puroro_rt::encode_message_to_vec(self)
    }

    fn encode_in<B: BufMut>(&self, alloc: A, buf: &mut B)
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_in(self, alloc, buf)
    }

    fn encode_to_vec_in(&self, alloc: A) -> ::allocator_api2::vec::Vec<u8, A>
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_to_vec_in(self, alloc)
    }

    fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
        ::puroro_rt::merge_message(self, buf)
    }

    fn unknown_fields(&self) -> impl Iterator<Item = ::puroro::UnknownField<'_>> + '_ {
        self._common.iter_unknown_fields()
    }

    fn validate(&self) -> Result<(), DecodeError> {
        Ok(())
    }
}

impl ShortStrings<Global> {
    pub fn new() -> Self {
        Self::new_in(Global)
    }

    pub fn sample() -> Self {
        Self::sample_in(Global)
    }
}

impl Default for ShortStrings<Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator + Clone> ShortStrings<A> {
    pub fn new_in(alloc: A) -> Self {
        Self {
            _common: MessageCommon::new_in(BitArray::ZERO, alloc.clone()),
            s0: SingularField::new_in(alloc.clone()),
            s1: SingularField::new_in(alloc.clone()),
            s2: SingularField::new_in(alloc.clone()),
            s3: SingularField::new_in(alloc.clone()),
            s4: SingularField::new_in(alloc.clone()),
            s5: SingularField::new_in(alloc.clone()),
            s6: SingularField::new_in(alloc.clone()),
            s7: SingularField::new_in(alloc),
        }
    }

    pub fn sample_in(alloc: A) -> Self {
        let mut m = Self::new_in(alloc);
        m.s0.bind_mut(&mut m._common).value_mut().set("id");
        m.s1.bind_mut(&mut m._common).value_mut().set("ok");
        m.s2.bind_mut(&mut m._common).value_mut().set("us");
        m.s3.bind_mut(&mut m._common).value_mut().set("v1");
        m.s4.bind_mut(&mut m._common).value_mut().set("name");
        m.s5.bind_mut(&mut m._common).value_mut().set("code");
        m.s6.bind_mut(&mut m._common).value_mut().set("short");
        m.s7.bind_mut(&mut m._common).value_mut().set("label");
        m
    }
}

impl<A: Allocator + Clone> Drop for ShortStrings<A> {
    fn drop(&mut self) {
        drop_fields!(self, s0, s1, s2, s3, s4, s5, s6, s7);
    }
}

impl<A: Allocator + Clone> ::unmanaged::DeallocateIn<A> for ShortStrings<A> {
    #[inline]
    unsafe fn deallocate_in(self, _alloc: &A) {
        drop(self);
    }
}

impl<A: Allocator + Clone> MessageEncode for ShortStrings<A> {
    fn encoded_len<CA: Allocator + Clone>(&self, ctx: &mut EncodeCtx<CA>) -> usize {
        let c = &self._common;
        self.s0.encoded_len(c, ctx)
            + self.s1.encoded_len(c, ctx)
            + self.s2.encoded_len(c, ctx)
            + self.s3.encoded_len(c, ctx)
            + self.s4.encoded_len(c, ctx)
            + self.s5.encoded_len(c, ctx)
            + self.s6.encoded_len(c, ctx)
            + self.s7.encoded_len(c, ctx)
            + c.unknown_fields.len()
    }

    fn encode_raw<CA: Allocator + Clone, B: BufMut>(&self, ctx: &mut EncodeCtx<CA>, buf: &mut B) {
        let c = &self._common;
        self.s0.encode_raw(c, ctx, buf);
        self.s1.encode_raw(c, ctx, buf);
        self.s2.encode_raw(c, ctx, buf);
        self.s3.encode_raw(c, ctx, buf);
        self.s4.encode_raw(c, ctx, buf);
        self.s5.encode_raw(c, ctx, buf);
        self.s6.encode_raw(c, ctx, buf);
        self.s7.encode_raw(c, ctx, buf);
        buf.put_slice(&c.unknown_fields);
    }
}

impl<A: Allocator + Clone> MessageMerge for ShortStrings<A> {
    fn merge_from_with_depth<B: DecodeBuf>(
        &mut self,
        buf: &mut B,
        depth: usize,
        end_group: Option<FieldNumber>,
    ) -> Result<(), DecodeError> {
        if depth >= ::puroro::RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        while let Some((field_number, wire_type)) = next_tag(buf, end_group)? {
            match field_number.as_u32() {
                1 => self
                    .s0
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                2 => self
                    .s1
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                3 => self
                    .s2
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                4 => self
                    .s3
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                5 => self
                    .s4
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                6 => self
                    .s5
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                7 => self
                    .s6
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                8 => self
                    .s7
                    .bind_mut(&mut self._common)
                    .merge(wire_type, buf, depth)?,
                _ => skip_field_and_save(
                    field_number,
                    wire_type,
                    buf,
                    &mut self._common.unknown_fields,
                    self._common.alloc.clone(),
                )?,
            }
        }
        Ok(())
    }
}

impl<A: Allocator + Clone> ::unmanaged::DefaultIn<A> for ShortStrings<A> {
    #[inline]
    fn default_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }
}

impl<A: Allocator + Clone> Message for ShortStrings<A> {
    type Alloc = A;
    const FULL_NAME: &'static str = "bench.ShortStrings";

    fn new_in(alloc: A) -> Self {
        Self::new_in(alloc)
    }

    fn allocator(&self) -> &A {
        &self._common.alloc
    }

    fn encode<B: BufMut>(&self, buf: &mut B) {
        ::puroro_rt::encode_message(self, buf)
    }

    fn encode_to_vec(&self) -> Vec<u8> {
        ::puroro_rt::encode_message_to_vec(self)
    }

    fn encode_in<B: BufMut>(&self, alloc: A, buf: &mut B)
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_in(self, alloc, buf)
    }

    fn encode_to_vec_in(&self, alloc: A) -> ::allocator_api2::vec::Vec<u8, A>
    where
        A: Clone,
    {
        ::puroro_rt::encode_message_to_vec_in(self, alloc)
    }

    fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
        ::puroro_rt::merge_message(self, buf)
    }

    fn unknown_fields(&self) -> impl Iterator<Item = ::puroro::UnknownField<'_>> + '_ {
        self._common.iter_unknown_fields()
    }

    fn validate(&self) -> Result<(), DecodeError> {
        Ok(())
    }
}
