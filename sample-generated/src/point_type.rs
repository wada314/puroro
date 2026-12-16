//! Sample of a tiny nested message used to exercise **inlined** singular
//! storage (`Explicit` presence bit + [`Inline`] slot = `M`, not `Boxed`).
//!
//! Two IMPLICIT `int32` fields. Unknowns are preserved (default
//! [`MessageCommon`] store). Not part of the DESIGN.md reference schema.
//!
//! The shell matches plugin output: [`PointFields`] holds the slots, and
//! [`Point`] is a newtype over [`puroro_rt::Record`].

use ::allocator_api2::alloc::{Allocator, Global};
use ::bitvec::array::BitArray;
use ::bitvec::order::Lsb0;
use ::core::mem;
use ::core::ops::{ControlFlow, DerefMut};
use ::puroro::{DecodeBuf, DecodeError, WireType};
use ::puroro_rt::{
    FieldCloneIn, FieldDeallocate, FieldPairVisitor, FieldVisitor, FieldVisitorMut, HasField,
    Implicit, MessageCommon, ProtoInt32, Record, RecordFields, SingularField, UnknownFields,
};

use crate::point::{FIELD_X, FIELD_Y};

type Bits = BitArray<[u8; 0], Lsb0>;

pub(crate) struct PointFields<A: Allocator + Clone = Global> {
    x: SingularField<ProtoInt32, Implicit, { FIELD_X }, A>,
    y: SingularField<ProtoInt32, Implicit, { FIELD_Y }, A>,
}

impl<A: Allocator + Clone> HasField<{ FIELD_X }> for PointFields<A> {
    type Ref<'a>
        = &'a SingularField<ProtoInt32, Implicit, { FIELD_X }, A>
    where
        Self: 'a;
    type Mut<'a>
        = &'a mut SingularField<ProtoInt32, Implicit, { FIELD_X }, A>
    where
        Self: 'a;

    fn field<'a>(&'a self) -> Self::Ref<'a> {
        &self.x
    }

    fn field_mut<'a>(&'a mut self) -> Self::Mut<'a> {
        &mut self.x
    }
}

impl<A: Allocator + Clone> HasField<{ FIELD_Y }> for PointFields<A> {
    type Ref<'a>
        = &'a SingularField<ProtoInt32, Implicit, { FIELD_Y }, A>
    where
        Self: 'a;
    type Mut<'a>
        = &'a mut SingularField<ProtoInt32, Implicit, { FIELD_Y }, A>
    where
        Self: 'a;

    fn field<'a>(&'a self) -> Self::Ref<'a> {
        &self.y
    }

    fn field_mut<'a>(&'a mut self) -> Self::Mut<'a> {
        &mut self.y
    }
}

pub struct Point<A: Allocator + Clone = Global> {
    pub(crate) record: Record<PointFields<A>, A, UnknownFields<A>>,
}

::puroro_rt::forward_record!(Point, PointFields);

impl<A: Allocator + Clone> RecordFields<A> for PointFields<A> {
    type Bits = Bits;
    type Unknown = UnknownFields<A>;

    const DEBUG_NAME: &'static str = "Point";
    const FULL_NAME: &'static str = "example.Point";

    fn empty_bits() -> Self::Bits {
        BitArray::ZERO
    }

    fn new(alloc: A) -> Self {
        Self {
            x: SingularField::new_in(alloc.clone()),
            y: SingularField::new_in(alloc),
        }
    }

    fn clone_fields(
        &self,
        dst: &mut Self,
        src_common: &MessageCommon<Self::Bits, A, Self::Unknown>,
        dst_common: &MessageCommon<Self::Bits, A, Self::Unknown>,
        alloc: A,
    ) {
        let new = FieldCloneIn::clone_field(&self.x, src_common, alloc.clone());
        let mut old = mem::replace(&mut dst.x, new);
        FieldDeallocate::deallocate(&mut old, dst_common);
        let new = FieldCloneIn::clone_field(&self.y, src_common, alloc);
        let mut old = mem::replace(&mut dst.y, new);
        FieldDeallocate::deallocate(&mut old, dst_common);
    }

    fn visit_fields<V: FieldVisitor<MessageCommon<Self::Bits, A, Self::Unknown>>>(
        &self,
        v: &mut V,
    ) -> ControlFlow<V::Break> {
        v.visit("x", &self.x)?;
        v.visit("y", &self.y)?;
        ControlFlow::Continue(())
    }

    fn visit_pairs<V: FieldPairVisitor<MessageCommon<Self::Bits, A, Self::Unknown>>>(
        &self,
        other: &Self,
        v: &mut V,
    ) -> ControlFlow<V::Break> {
        v.visit("x", &self.x, &other.x)?;
        v.visit("y", &self.y, &other.y)?;
        ControlFlow::Continue(())
    }

    fn visit_mut<V: FieldVisitorMut<MessageCommon<Self::Bits, A, Self::Unknown>>>(
        &mut self,
        v: &mut V,
    ) -> ControlFlow<V::Break> {
        v.visit("x", &mut self.x)?;
        v.visit("y", &mut self.y)?;
        ControlFlow::Continue(())
    }

    fn merge_known<B: DecodeBuf>(
        &mut self,
        common: &mut MessageCommon<Self::Bits, A, Self::Unknown>,
        field_number: u32,
        wire_type: WireType,
        buf: &mut B,
        depth: usize,
    ) -> Result<bool, DecodeError> {
        match field_number {
            FIELD_X => {
                <Self as HasField<{ FIELD_X }>>::field_mut(self)
                    .bind_mut(common)
                    .merge(wire_type, buf, depth)?;
                Ok(true)
            }
            FIELD_Y => {
                <Self as HasField<{ FIELD_Y }>>::field_mut(self)
                    .bind_mut(common)
                    .merge(wire_type, buf, depth)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

impl<A: Allocator + Clone> Point<A> {
    pub fn x(&self) -> i32 {
        self.record.field::<{ FIELD_X }>().value()
    }

    pub fn y(&self) -> i32 {
        self.record.field::<{ FIELD_Y }>().value()
    }

    pub fn x_mut(&mut self) -> impl DerefMut<Target = i32> + '_ {
        self.record.field_mut::<{ FIELD_X }>().value_mut()
    }

    pub fn clear_x(&mut self) {
        self.record.field_mut::<{ FIELD_X }>().clear();
    }

    pub fn y_mut(&mut self) -> impl DerefMut<Target = i32> + '_ {
        self.record.field_mut::<{ FIELD_Y }>().value_mut()
    }

    pub fn clear_y(&mut self) {
        self.record.field_mut::<{ FIELD_Y }>().clear();
    }
}
