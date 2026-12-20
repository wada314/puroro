//! Proto field → catalog [`FieldKind`] IR.
//!
//! [`plan::plan_fields`] walks a resolved [`Message`],
//! assigns common bit indices (ascending field number, one pass),
//! and produces a [`MessageFieldPlan`] ready for catalog emission.
//!
//! Mapping table: [IMPLEMENTATION.md §8](../../IMPLEMENTATION.md#8-proto-field--catalog-mapping).

mod plan;
mod required;
mod storage;
mod tarjan;

pub use plan::{MessageFieldPlan, MessageMember, PlannedField, PlannedOneof, plan_fields};
pub use required::{RequiredFieldsPlan, plan_may_have_required};
pub use storage::{MessageStoragePlan, plan_message_storage};

use crate::default_value::CustomDefault;
use crate::descriptor::features::{EnumType, RepeatedFieldEncoding, Utf8Validation};
use crate::error::Result;
use crate::proto_ident::{ProtoIdent, RustIdentKind};
use crate::resolved::{Enum, Field, FileSet, Message, SingularPresence, TypeRef};
use ::core::marker::PhantomData;
use ::core::ptr;
use ::std::collections::HashMap;
use ::syn::Ident;

/// Pointer-identity key for an arena-allocated [`Message`].
///
/// Every [`Message`] in a [`FileSet`] is allocated once inside the schema
/// [`Arena`](crate::resolved::Arena) and never moves for `'a`, so its pointer
/// address uniquely identifies the message without cloning or hashing its FQN.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct MessageKey<'a> {
    ptr: *const (),
    _lifetime: PhantomData<&'a Message<'a>>,
}

impl<'a> MessageKey<'a> {
    pub(super) fn of(message: &Message<'a>) -> Self {
        Self {
            ptr: ptr::from_ref(message).cast(),
            _lifetime: PhantomData,
        }
    }
}

/// Map each arena-allocated [`Message`] pointer to its index in `messages`.
pub(super) fn message_index<'a>(messages: &[&'a Message<'a>]) -> HashMap<MessageKey<'a>, usize> {
    let mut index = HashMap::with_capacity(messages.len());
    for (i, &msg) in messages.iter().enumerate() {
        index.insert(MessageKey::of(msg), i);
    }
    index
}

/// Collect every non-map-entry message across all files in `file_set`.
pub(super) fn collect_messages<'a>(file_set: &FileSet<'a>) -> Vec<&'a Message<'a>> {
    let mut out = Vec::new();
    fn walk<'a>(m: &'a Message<'a>, out: &mut Vec<&'a Message<'a>>) {
        if !m.is_map_entry() {
            out.push(m);
        }
        for nested in m.nested_messages() {
            walk(nested, out);
        }
    }
    for file in file_set.files() {
        for m in file.messages() {
            walk(m, &mut out);
        }
    }
    out
}

/// Catalog shape for one generated field (struct member or oneof variant).
#[derive(Debug, Clone)]
pub enum FieldKind<'a> {
    Singular {
        wire: WireTypeKind<'a>,
        presence: PlannedPresence,
        layout: PlannedLayout,
        /// Non-type-zero `[default = …]`; `None` keeps `ProtoDefault`.
        custom_default: Option<CustomDefault>,
    },
    Repeated {
        wire: WireTypeKind<'a>,
        encoding: RepeatedEncodingKind,
    },
    /// `map<K, V>` — key/value wires from the synthetic entry message.
    Map {
        key: WireTypeKind<'a>,
        value: WireTypeKind<'a>,
    },
}

/// Thin `puroro_rt` wire / element marker corresponding to a protobuf type.
#[derive(Debug, Clone, Copy)]
pub enum WireTypeKind<'a> {
    Double,
    Float,
    Int64,
    UInt64,
    Int32,
    Fixed64,
    Fixed32,
    Bool,
    String {
        utf8: Utf8Validation,
    },
    Bytes {
        utf8: Utf8Validation,
    },
    UInt32,
    SFixed32,
    SFixed64,
    SInt32,
    SInt64,
    Message(&'a Message<'a>),
    /// Same storage as [`Self::Message`], framed with `SGroup` / `EGroup`.
    Group(&'a Message<'a>),
    Enum {
        ty: &'a Enum<'a>,
        openness: EnumType,
    },
}

/// Catalog marker for a protobuf `string` field.
///
/// Plan decides the marker; emit only quotes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StringCatalogMarker {
    /// `::puroro_rt::ProtoString` (`utf8_validation=VERIFY`).
    ProtoString,
    /// `::puroro_rt::ProtoStringUnchecked` (`utf8_validation=NONE`).
    /// Bytes views (`&[u8]`); still a valid map key (unlike `bytes`).
    ProtoStringUnchecked,
}

impl StringCatalogMarker {
    pub fn from_utf8(utf8: Utf8Validation) -> Self {
        match utf8 {
            Utf8Validation::Verify => Self::ProtoString,
            Utf8Validation::None => Self::ProtoStringUnchecked,
        }
    }
}

/// `FieldPresence` marker baked into `SingularField<…, P, …>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedPresence {
    Implicit,
    Explicit {
        bit: usize,
        /// e.g. `BIT_TITLE`
        bit_const: Ident,
    },
    LegacyRequired {
        bit: usize,
        bit_const: Ident,
    },
    /// Variant inside a [`PlannedOneof`] / `OneofSlot`.
    Oneof,
    /// Singular message — pointer presence (`Message` marker).
    Message,
}

/// `ValueLayout` on `SingularField` (`Inline` default vs `Boxed` / `BitPacked` / SSO).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedLayout {
    Inline,
    /// Nested message behind `UnmanagedBox` (`SingularField<…, Boxed>`).
    Boxed,
    BitPacked {
        value_bit: usize,
        /// e.g. `BIT_DONE_VALUE`
        bit_const: Ident,
    },
    /// Singular `string` / `bytes` — heap/inline bit for `InlineOrHeap` (`true` = heap).
    InlineOrHeap {
        /// Index of the `MessageCommon` bit (`1` = heap arm, `0` = inline).
        heap_bit: usize,
        /// e.g. `BIT_TITLE_SSO`
        bit_const: Ident,
    },
}

/// `RepeatedField` encoding parameter (`Packed` / `Expanded`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatedEncodingKind {
    Packed,
    Expanded,
}

impl RepeatedEncodingKind {
    pub fn from_resolved(encoding: RepeatedFieldEncoding) -> Self {
        match encoding {
            RepeatedFieldEncoding::Packed => Self::Packed,
            RepeatedFieldEncoding::Expanded => Self::Expanded,
        }
    }
}

impl<'a> WireTypeKind<'a> {
    pub fn from_field(field: &Field<'a>) -> Self {
        let utf8 = field.utf8_validation();
        match field.type_ref() {
            TypeRef::Double => Self::Double,
            TypeRef::Float => Self::Float,
            TypeRef::Int64 => Self::Int64,
            TypeRef::UInt64 => Self::UInt64,
            TypeRef::Int32 => Self::Int32,
            TypeRef::Fixed64 => Self::Fixed64,
            TypeRef::Fixed32 => Self::Fixed32,
            TypeRef::Bool => Self::Bool,
            TypeRef::String => Self::String {
                utf8: utf8.unwrap_or(Utf8Validation::Verify),
            },
            TypeRef::Bytes => Self::Bytes {
                utf8: utf8.unwrap_or(Utf8Validation::Verify),
            },
            TypeRef::UInt32 => Self::UInt32,
            TypeRef::SFixed32 => Self::SFixed32,
            TypeRef::SFixed64 => Self::SFixed64,
            TypeRef::SInt32 => Self::SInt32,
            TypeRef::SInt64 => Self::SInt64,
            TypeRef::Message(m) => {
                if field.is_group_wire() {
                    Self::Group(m)
                } else {
                    Self::Message(m)
                }
            }
            TypeRef::Enum(e) => Self::Enum {
                ty: e,
                openness: e.openness(),
            },
        }
    }

    /// Nested message type for [`Self::Message`] / [`Self::Group`].
    pub fn as_nested_message(self) -> Option<&'a Message<'a>> {
        match self {
            Self::Message(m) | Self::Group(m) => Some(m),
            _ => None,
        }
    }

    /// Length-prefixed message or group-framed message.
    pub fn is_nested_message(self) -> bool {
        self.as_nested_message().is_some()
    }

    /// Group wire framing (`SGroup` / `EGroup`).
    pub fn is_group(self) -> bool {
        matches!(self, Self::Group(_))
    }

    /// Protobuf map keys are integral, `bool`, or `string`.
    ///
    /// Not floating-point, `bytes`, enum, or message. `string` with
    /// `utf8_validation = NONE` stays a legal key.
    pub fn is_legal_map_key(self) -> bool {
        match self {
            Self::Int32
            | Self::Int64
            | Self::UInt32
            | Self::UInt64
            | Self::SInt32
            | Self::SInt64
            | Self::Fixed32
            | Self::Fixed64
            | Self::SFixed32
            | Self::SFixed64
            | Self::Bool
            | Self::String { .. } => true,
            Self::Double
            | Self::Float
            | Self::Bytes { .. }
            | Self::Message(_)
            | Self::Group(_)
            | Self::Enum { .. } => false,
        }
    }

    /// Whether the type may use packed repeated wire encoding.
    pub fn is_packable(self) -> bool {
        match self {
            Self::String { .. } | Self::Bytes { .. } | Self::Message(_) | Self::Group(_) => false,
            Self::Double
            | Self::Float
            | Self::Int64
            | Self::UInt64
            | Self::Int32
            | Self::Fixed64
            | Self::Fixed32
            | Self::Bool
            | Self::UInt32
            | Self::SFixed32
            | Self::SFixed64
            | Self::SInt32
            | Self::SInt64
            | Self::Enum { .. } => true,
        }
    }
}

impl PlannedPresence {
    pub fn from_singular(
        presence: SingularPresence,
        proto_name: &ProtoIdent,
        next_bit: &mut usize,
    ) -> Result<Self> {
        Ok(match presence {
            SingularPresence::Implicit => Self::Implicit,
            SingularPresence::Explicit => {
                let bit = *next_bit;
                *next_bit += 1;
                Self::Explicit {
                    bit,
                    bit_const: presence_bit_const(proto_name)?,
                }
            }
            SingularPresence::LegacyRequired => {
                let bit = *next_bit;
                *next_bit += 1;
                Self::LegacyRequired {
                    bit,
                    bit_const: presence_bit_const(proto_name)?,
                }
            }
            SingularPresence::Oneof => Self::Oneof,
            SingularPresence::Message => Self::Message,
        })
    }
}

/// `FIELD_TITLE` from proto field name `title`.
pub fn field_number_const(proto_name: &ProtoIdent) -> Result<Ident> {
    proto_name
        .with_prefix("FIELD_")
        .to_ident(RustIdentKind::Const)
}

/// `BIT_TITLE` — presence bit for EXPLICIT / LEGACY_REQUIRED.
pub fn presence_bit_const(proto_name: &ProtoIdent) -> Result<Ident> {
    proto_name
        .with_prefix("BIT_")
        .to_ident(RustIdentKind::Const)
}

/// `BIT_DONE_VALUE` — bool value bit in `BitPacked`.
pub fn value_bit_const(proto_name: &ProtoIdent) -> Result<Ident> {
    proto_name
        .with_prefix("BIT_")
        .with_suffix("_VALUE")
        .to_ident(RustIdentKind::Const)
}

/// `BIT_TITLE_SSO` — singular string / bytes heap bit in `InlineOrHeap` (`1` = heap).
pub fn sso_bit_const(proto_name: &ProtoIdent) -> Result<Ident> {
    proto_name
        .with_prefix("BIT_")
        .with_suffix("_SSO")
        .to_ident(RustIdentKind::Const)
}

/// How a nested message is stored relative to its parent.
///
/// Field option wins, then the enclosing message option, otherwise
/// [`Follow`](Self::Follow).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedChildParse {
    Follow,
    Eager,
    Lazy,
}

/// Resolve `(puroro.child_parse)` for `field` declared on `owner`.
pub fn resolve_child_parse(owner: &Message<'_>, field: &Field<'_>) -> ResolvedChildParse {
    use crate::descriptor::ChildParse;
    match field.child_parse().unwrap_or(ChildParse::Unspecified) {
        ChildParse::Eager => ResolvedChildParse::Eager,
        ChildParse::Lazy => ResolvedChildParse::Lazy,
        ChildParse::Unspecified => match owner.child_parse() {
            ChildParse::Eager => ResolvedChildParse::Eager,
            ChildParse::Lazy => ResolvedChildParse::Lazy,
            ChildParse::Unspecified => ResolvedChildParse::Follow,
        },
    }
}

/// Byte length of `BitArray<[u8; N], Lsb0>` for `bit_count` bits (`N == 0` allowed).
pub fn bit_array_byte_len(bit_count: usize) -> usize {
    bit_count.div_ceil(8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legal_map_keys_are_integral_bool_and_string() {
        assert!(WireTypeKind::Int32.is_legal_map_key());
        assert!(WireTypeKind::Int64.is_legal_map_key());
        assert!(WireTypeKind::UInt32.is_legal_map_key());
        assert!(WireTypeKind::UInt64.is_legal_map_key());
        assert!(WireTypeKind::SInt32.is_legal_map_key());
        assert!(WireTypeKind::SInt64.is_legal_map_key());
        assert!(WireTypeKind::Fixed32.is_legal_map_key());
        assert!(WireTypeKind::Fixed64.is_legal_map_key());
        assert!(WireTypeKind::SFixed32.is_legal_map_key());
        assert!(WireTypeKind::SFixed64.is_legal_map_key());
        assert!(WireTypeKind::Bool.is_legal_map_key());
        assert!(
            WireTypeKind::String {
                utf8: Utf8Validation::Verify
            }
            .is_legal_map_key()
        );
        assert!(
            WireTypeKind::String {
                utf8: Utf8Validation::None
            }
            .is_legal_map_key()
        );
        assert!(!WireTypeKind::Float.is_legal_map_key());
        assert!(!WireTypeKind::Double.is_legal_map_key());
        assert!(
            !WireTypeKind::Bytes {
                utf8: Utf8Validation::Verify
            }
            .is_legal_map_key()
        );
        assert!(
            !WireTypeKind::Bytes {
                utf8: Utf8Validation::None
            }
            .is_legal_map_key()
        );
    }

    #[test]
    fn string_catalog_marker_follows_utf8_validation() {
        assert_eq!(
            StringCatalogMarker::from_utf8(Utf8Validation::Verify),
            StringCatalogMarker::ProtoString
        );
        assert_eq!(
            StringCatalogMarker::from_utf8(Utf8Validation::None),
            StringCatalogMarker::ProtoStringUnchecked
        );
    }
}
