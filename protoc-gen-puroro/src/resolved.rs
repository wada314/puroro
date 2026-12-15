//! Resolved type graph built from [`crate::descriptor`].
//!
//! Nodes live in a caller-owned [`Arena`] and refer to each other with ordinary
//! references tied to that arena's lifetime.
//!
//! Parent pointers are ordinary references: each node is allocated before its
//! children. Nested message/enum lists and field [`TypeRef`]s are filled after
//! (children after the parent exists; fields in a later link pass because they
//! may form cycles). Those storage details are not part of the public API.
//!
//! Plugin metadata ([`crate::descriptor::CodegenMeta`]) is intentionally **not**
//! stored here — pass it alongside `&FileSet` by reference.

mod arena;
mod resolve;

pub use arena::Arena;
pub use resolve::{resolve, resolve_with};

use crate::descriptor::features::{EnumType, RepeatedFieldEncoding, Utf8Validation};
use crate::descriptor::{
    BytesLayout, ChildParse, Comments, EnumRepr, MessageLayout, ProtoFqn, StringLayout, Syntax,
    UnknownFieldsPolicy,
};
use crate::proto_ident::ProtoIdent;
use ::std::fmt;

/// Cardinality + singular presence after resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldOccurrence {
    Singular(SingularPresence),
    /// Repeated field with resolved packed/expanded encoding preference.
    ///
    /// Non-packable types (string / bytes / message) still carry a value, but
    /// codegen always emits expanded wire helpers for those.
    Repeated(RepeatedFieldEncoding),
    /// `map<K, V>` — `type_ref` is the synthetic map-entry message.
    Map,
}

/// Presence policy for a singular field (matches puroro-rt markers; no BIT yet).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SingularPresence {
    Implicit,
    Explicit,
    LegacyRequired,
    Oneof,
    /// Singular message / group (pointer presence); matches puroro-rt `Message`.
    Message,
}

/// Resolved root: the set of files and the type graph within one arena.
#[derive(Debug)]
pub struct FileSet<'a> {
    files: Vec<&'a File<'a>>,
}

/// One `.proto` file after resolution.
#[derive(Debug)]
pub struct File<'a> {
    name: String,
    package: String,
    syntax: Syntax,
    dependency: Vec<String>,
    messages: Vec<&'a Message<'a>>,
    enums: Vec<&'a Enum<'a>>,
    /// File-level services (linked after all message FQNs are registered).
    services: Vec<Service<'a>>,
}

/// A gRPC service with resolved request/response message handles.
#[derive(Debug)]
pub struct Service<'a> {
    name: ProtoIdent,
    methods: Vec<Method<'a>>,
    comments: Comments,
}

/// One RPC method on a [`Service`].
#[derive(Debug)]
pub struct Method<'a> {
    name: ProtoIdent,
    input: &'a Message<'a>,
    output: &'a Message<'a>,
    client_streaming: bool,
    server_streaming: bool,
    comments: Comments,
}

/// A message type with resolved field type handles.
pub struct Message<'a> {
    name: ProtoIdent,
    /// Absolute protobuf FQN (e.g. `.example.v1.Task`).
    fqn: ProtoFqn,
    /// Enclosing message, if nested. Known when this node is allocated
    /// (parent is created first).
    parent: Option<&'a Message<'a>>,
    fields: Vec<Field<'a>>,
    nested_messages: Vec<&'a Message<'a>>,
    nested_enums: Vec<&'a Enum<'a>>,
    /// Real oneofs only; proto3 `optional` synthetic groups are dropped.
    oneofs: Vec<Oneof>,
    /// Synthetic map entry (`MessageOptions.map_entry = true`).
    map_entry: bool,
    /// `(puroro.unknown_fields)` — Discard / Reject bake a ZST store.
    unknown_fields: UnknownFieldsPolicy,
    /// `(puroro.child_parse)` on this message. Default for its fields.
    child_parse: ChildParse,
    /// Proto source comments for this message.
    comments: Comments,
}

/// A field with a resolved [`TypeRef`].
#[derive(Debug, Clone)]
pub struct Field<'a> {
    name: ProtoIdent,
    number: i32,
    occurrence: FieldOccurrence,
    type_ref: TypeRef<'a>,
    /// Index into the parent [`Message`]'s real [`oneofs`](Message::oneofs).
    /// `None` for proto3 `optional` (descriptor synthetic oneof is stripped).
    oneof_index: Option<i32>,
    /// Raw `FieldDescriptorProto.default_value` from protoc, if any.
    default_value: Option<String>,
    /// Set for `string` / `bytes` fields (`VERIFY` / `NONE`).
    utf8_validation: Option<Utf8Validation>,
    /// `(puroro.string_layout)`, if set.
    string_layout: Option<StringLayout>,
    /// `(puroro.bytes_layout)`, if set.
    bytes_layout: Option<BytesLayout>,
    /// `(puroro.message_layout)`, if set.
    message_layout: Option<MessageLayout>,
    /// `(puroro.child_parse)`, if set on the field.
    child_parse: Option<ChildParse>,
    /// proto2 / editions `LEGACY_REQUIRED` (needed when inlining a message).
    legacy_required: bool,
    /// Wire-framed as a group (`TYPE_GROUP` or `message_encoding=DELIMITED`).
    ///
    /// Storage still uses [`TypeRef::Message`]; emit picks `ProtoGroup` when
    /// this is set.
    group_wire: bool,
    /// Proto source comments for this field.
    comments: Comments,
}

/// Resolved type of a field.
#[derive(Clone)]
pub enum TypeRef<'a> {
    Double,
    Float,
    Int64,
    UInt64,
    Int32,
    Fixed64,
    Fixed32,
    Bool,
    String,
    Bytes,
    UInt32,
    SFixed32,
    SFixed64,
    SInt32,
    SInt64,
    Message(&'a Message<'a>),
    Enum(&'a Enum<'a>),
}

/// A oneof declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Oneof {
    name: ProtoIdent,
    /// Proto source comments for this oneof.
    comments: Comments,
}

/// An enum type.
pub struct Enum<'a> {
    name: ProtoIdent,
    fqn: ProtoFqn,
    /// Enclosing message, if nested. `None` for file-level enums.
    parent: Option<&'a Message<'a>>,
    /// Open vs closed (`features.enum_type`, or proto2/proto3 defaults).
    openness: EnumType,
    /// `(puroro.enum_repr)` — newtype (default) vs native Rust `enum`.
    enum_repr: EnumRepr,
    values: Vec<EnumValue>,
    /// Proto source comments for this enum.
    comments: Comments,
}

/// An enum value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumValue {
    name: ProtoIdent,
    number: i32,
    /// Proto source comments for this enumerator.
    comments: Comments,
}

impl<'a> FileSet<'a> {
    pub fn files(&self) -> impl Iterator<Item = &'a File<'a>> + '_ {
        self.files.iter().copied()
    }

    /// First file whose [`File::name`] equals `name`, if any.
    pub fn file(&self, name: &str) -> Option<&'a File<'a>> {
        self.files().find(|f| f.name() == name)
    }
}

impl<'a> File<'a> {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn package(&self) -> &str {
        &self.package
    }

    pub fn syntax(&self) -> Syntax {
        self.syntax
    }

    pub fn dependencies(&self) -> impl Iterator<Item = &str> + '_ {
        self.dependency.iter().map(String::as_str)
    }

    /// File-level messages. Nested types are on the enclosing [`Message`].
    pub fn messages(&self) -> impl Iterator<Item = &'a Message<'a>> + '_ {
        self.messages.iter().copied()
    }

    /// File-level enums. Nested enums are on the enclosing [`Message`].
    pub fn enums(&self) -> impl Iterator<Item = &'a Enum<'a>> + '_ {
        self.enums.iter().copied()
    }

    /// File-level services.
    pub fn services(&self) -> impl Iterator<Item = &Service<'a>> + '_ {
        self.services.iter()
    }
}

impl<'a> Service<'a> {
    pub fn name(&self) -> &ProtoIdent {
        &self.name
    }

    pub fn methods(&self) -> impl Iterator<Item = &Method<'a>> + '_ {
        self.methods.iter()
    }

    pub fn comments(&self) -> &Comments {
        &self.comments
    }
}

impl<'a> Method<'a> {
    pub fn name(&self) -> &ProtoIdent {
        &self.name
    }

    pub fn input(&self) -> &'a Message<'a> {
        self.input
    }

    pub fn output(&self) -> &'a Message<'a> {
        self.output
    }

    pub fn client_streaming(&self) -> bool {
        self.client_streaming
    }

    pub fn server_streaming(&self) -> bool {
        self.server_streaming
    }

    pub fn comments(&self) -> &Comments {
        &self.comments
    }
}

impl<'a> Message<'a> {
    pub fn name(&self) -> &ProtoIdent {
        &self.name
    }

    pub fn fqn(&self) -> &ProtoFqn {
        &self.fqn
    }

    /// Enclosing message, if this type is nested.
    pub fn parent(&self) -> Option<&'a Message<'a>> {
        self.parent
    }

    pub fn fields(&self) -> impl Iterator<Item = &Field<'a>> + '_ {
        self.fields.iter()
    }

    pub fn nested_messages(&self) -> impl Iterator<Item = &'a Message<'a>> + '_ {
        self.nested_messages.iter().copied()
    }

    pub fn nested_enums(&self) -> impl Iterator<Item = &'a Enum<'a>> + '_ {
        self.nested_enums.iter().copied()
    }

    pub fn oneofs(&self) -> impl Iterator<Item = &Oneof> + '_ {
        self.oneofs.iter()
    }

    /// Whether this is a synthetic map-entry message (not emitted as a user type).
    pub fn is_map_entry(&self) -> bool {
        self.map_entry
    }

    /// `(puroro.unknown_fields)` (`Unspecified` if absent).
    pub fn unknown_fields(&self) -> UnknownFieldsPolicy {
        self.unknown_fields
    }

    /// `(puroro.child_parse)` on this message (`Unspecified` if absent).
    pub fn child_parse(&self) -> ChildParse {
        self.child_parse
    }

    /// Proto source comments for this message declaration.
    pub fn comments(&self) -> &Comments {
        &self.comments
    }
}

impl<'a> Field<'a> {
    pub fn name(&self) -> &ProtoIdent {
        &self.name
    }

    pub fn number(&self) -> i32 {
        self.number
    }

    pub fn occurrence(&self) -> FieldOccurrence {
        self.occurrence
    }

    pub fn type_ref(&self) -> &TypeRef<'a> {
        &self.type_ref
    }

    pub fn oneof_index(&self) -> Option<i32> {
        self.oneof_index
    }

    /// Raw proto default text from the descriptor, if `[default = …]` was set.
    pub fn default_value(&self) -> Option<&str> {
        self.default_value.as_deref()
    }

    /// UTF-8 policy for `string` / `bytes`; `None` for other types.
    pub fn utf8_validation(&self) -> Option<Utf8Validation> {
        self.utf8_validation
    }

    /// `(puroro.string_layout)`, if set on the descriptor.
    pub fn string_layout(&self) -> Option<StringLayout> {
        self.string_layout
    }

    /// `(puroro.bytes_layout)`, if set on the descriptor.
    pub fn bytes_layout(&self) -> Option<BytesLayout> {
        self.bytes_layout
    }

    /// `(puroro.message_layout)`, if set on the descriptor.
    pub fn message_layout(&self) -> Option<MessageLayout> {
        self.message_layout
    }

    /// `(puroro.child_parse)`, if set on the field.
    pub fn child_parse(&self) -> Option<ChildParse> {
        self.child_parse
    }

    /// Whether this field is proto2 / editions `LEGACY_REQUIRED`.
    pub fn is_legacy_required(&self) -> bool {
        self.legacy_required
    }

    /// Whether the field uses group framing on the wire (`SGroup` / `EGroup`).
    pub fn is_group_wire(&self) -> bool {
        self.group_wire
    }

    /// Proto source comments for this field declaration.
    pub fn comments(&self) -> &Comments {
        &self.comments
    }
}

impl Oneof {
    pub fn name(&self) -> &ProtoIdent {
        &self.name
    }

    /// Proto source comments for this oneof declaration.
    pub fn comments(&self) -> &Comments {
        &self.comments
    }
}

impl<'a> Enum<'a> {
    pub fn name(&self) -> &ProtoIdent {
        &self.name
    }

    pub fn fqn(&self) -> &ProtoFqn {
        &self.fqn
    }

    /// Enclosing message, if this enum is nested.
    pub fn parent(&self) -> Option<&'a Message<'a>> {
        self.parent
    }

    pub fn openness(&self) -> EnumType {
        self.openness
    }

    pub fn enum_repr(&self) -> EnumRepr {
        self.enum_repr
    }

    pub fn values(&self) -> impl Iterator<Item = &EnumValue> + '_ {
        self.values.iter()
    }

    /// Proto source comments for this enum declaration.
    pub fn comments(&self) -> &Comments {
        &self.comments
    }
}

impl EnumValue {
    pub fn name(&self) -> &ProtoIdent {
        &self.name
    }

    pub fn number(&self) -> i32 {
        self.number
    }

    /// Proto source comments for this enumerator.
    pub fn comments(&self) -> &Comments {
        &self.comments
    }
}

impl<'a> TypeRef<'a> {
    pub fn as_message(&self) -> Option<&'a Message<'a>> {
        match self {
            Self::Message(m) => Some(*m),
            _ => None,
        }
    }

    pub fn as_enum(&self) -> Option<&'a Enum<'a>> {
        match self {
            Self::Enum(e) => Some(*e),
            _ => None,
        }
    }
}

impl fmt::Debug for Message<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("fqn", &self.fqn)
            .field("parent", &self.parent().map(|m| m.fqn()))
            .field("fields", &self.fields)
            .field(
                "nested_messages",
                &self
                    .nested_messages
                    .iter()
                    .map(|m| m.fqn())
                    .collect::<Vec<_>>(),
            )
            .field(
                "nested_enums",
                &self
                    .nested_enums
                    .iter()
                    .map(|e| e.fqn())
                    .collect::<Vec<_>>(),
            )
            .field("oneofs", &self.oneofs)
            .finish()
    }
}

impl fmt::Debug for Enum<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Enum")
            .field("fqn", &self.fqn)
            .field("parent", &self.parent().map(|m| m.fqn()))
            .field("openness", &self.openness)
            .field("enum_repr", &self.enum_repr)
            .field("values", &self.values)
            .finish()
    }
}

impl fmt::Debug for TypeRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Double => write!(f, "Double"),
            Self::Float => write!(f, "Float"),
            Self::Int64 => write!(f, "Int64"),
            Self::UInt64 => write!(f, "UInt64"),
            Self::Int32 => write!(f, "Int32"),
            Self::Fixed64 => write!(f, "Fixed64"),
            Self::Fixed32 => write!(f, "Fixed32"),
            Self::Bool => write!(f, "Bool"),
            Self::String => write!(f, "String"),
            Self::Bytes => write!(f, "Bytes"),
            Self::UInt32 => write!(f, "UInt32"),
            Self::SFixed32 => write!(f, "SFixed32"),
            Self::SFixed64 => write!(f, "SFixed64"),
            Self::SInt32 => write!(f, "SInt32"),
            Self::SInt64 => write!(f, "SInt64"),
            Self::Message(m) => write!(f, "Message({})", m.fqn()),
            Self::Enum(e) => write!(f, "Enum({})", e.fqn()),
        }
    }
}
