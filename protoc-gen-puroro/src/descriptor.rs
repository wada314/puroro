//! Descriptor subset decoded from `CodeGeneratorRequest`.
//!
//! This is a read-only view of the protobuf descriptors protoc sends — not a
//! faithful reproduction of every `google.protobuf.*` field. Message/enum type
//! names are absolute [`ProtoFqn`] values; resolve the full graph into
//! [`crate::resolved::FileSet`] via [`crate::resolved::resolve`].
//!
//! Wire decoding stays in [`crate::plugin_io`] via [`crate::plugin_io::views`]
//! (`FileDescriptorProto.name`, …). This module is the owned codegen IR;
//! it is not `puroro-types` generated descriptor messages (that crate is a
//! plugin output, not a plugin input).

pub mod features;
mod proto_fqn;

#[cfg(test)]
pub(crate) mod test_helpers;

pub use features::FeatureSet;
pub use proto_fqn::ProtoFqn;

use ::derive_more::TryFrom;

/// Plugin / generate-time metadata (not part of the type graph).
///
/// Passed by reference through the generator; kept separate from
/// [`crate::resolved::FileSet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodegenMeta {
    /// Proto file names that should be generated (`file_to_generate`).
    pub file_to_generate: Vec<String>,
    /// Raw plugin parameter string (`parameter`), if any.
    pub parameter: Option<String>,
}

/// Top-level request derived from `CodeGeneratorRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodegenRequest {
    pub meta: CodegenMeta,
    /// Descriptor set (`proto_file`), in dependency order as provided by protoc.
    pub proto_files: Vec<ProtoFile>,
    /// Raw `FileDescriptorProto` LEN bodies from wire field `proto_file = 15`.
    ///
    /// Same order and length as [`Self::proto_files`] when the request came from
    /// `decode_request`. Empty for hand-built test requests (the IR alone cannot
    /// rebuild a faithful set). Used to emit `descriptors::FILE_DESCRIPTOR_SET`.
    pub proto_file_raw: Vec<Vec<u8>>,
}

/// Language mode of a `.proto` file.
///
/// For Editions, `FileDescriptorProto.syntax` is `"editions"` and the year is
/// in `FileDescriptorProto.edition` (see <https://protobuf.dev/editions/overview/>).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syntax {
    Proto2,
    Proto3,
    Editions(Edition),
}

/// Released protobuf edition (`google.protobuf.Edition`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFrom)]
#[try_from(repr)]
#[repr(i32)]
pub enum Edition {
    /// `edition = "2023"` (`EDITION_2023 = 1000`).
    Edition2023 = 1000,
    /// `edition = "2024"` (`EDITION_2024 = 1001`).
    Edition2024 = 1001,
}

/// Comments attached to a declaration via `SourceCodeInfo.Location`.
///
/// Protoc strips comment markers (`//`, `/* */`) before delivering these
/// strings. Prefer [`Self::doc_text()`] for rustdoc emission.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Comments {
    /// Comments immediately before the declaration.
    pub leading: Option<String>,
    /// Comments on the same line after the declaration.
    pub trailing: Option<String>,
}

impl Comments {
    /// Whether both leading and trailing are absent or empty.
    pub fn is_empty(&self) -> bool {
        self.doc_text().is_none()
    }

    /// Text for generated rustdoc: leading, else trailing.
    ///
    /// Preserves a leading space when protoc left one after stripping `// `
    /// / `/*`, so prettyplease emits idiomatic `/// text` rather than
    /// `///text`.
    pub fn doc_text(&self) -> Option<&str> {
        for candidate in [&self.leading, &self.trailing] {
            if let Some(s) = candidate.as_deref()
                && !s.trim().is_empty()
            {
                return Some(s);
            }
        }
        None
    }

    /// Keep existing text; fill empty slots from `other`.
    pub fn merge(&mut self, other: Self) {
        if self
            .leading
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            self.leading = other.leading;
        }
        if self
            .trailing
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            self.trailing = other.trailing;
        }
    }
}

/// One `.proto` file (`FileDescriptorProto` subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoFile {
    pub name: String,
    pub package: String,
    pub syntax: Syntax,
    /// File-level `options.features` (`FeatureSet`), if any fields were set.
    pub features: FeatureSet,
    pub dependency: Vec<String>,
    pub messages: Vec<MessageDesc>,
    pub enums: Vec<EnumDesc>,
    /// File-level `service` declarations (`FileDescriptorProto.service`).
    pub services: Vec<ServiceDesc>,
}

/// A service (`ServiceDescriptorProto` subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDesc {
    pub name: String,
    pub methods: Vec<MethodDesc>,
    /// Proto source comments for this service declaration.
    pub comments: Comments,
}

/// An RPC method (`MethodDescriptorProto` subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodDesc {
    pub name: String,
    /// Absolute type name (leading `.`), e.g. `.helloworld.HelloRequest`.
    pub input_type: ProtoFqn,
    /// Absolute type name (leading `.`), e.g. `.helloworld.HelloReply`.
    pub output_type: ProtoFqn,
    pub client_streaming: bool,
    pub server_streaming: bool,
    /// Proto source comments for this method declaration.
    pub comments: Comments,
}

/// A message type (`DescriptorProto` subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageDesc {
    pub name: String,
    pub fields: Vec<FieldDesc>,
    pub nested_messages: Vec<MessageDesc>,
    pub nested_enums: Vec<EnumDesc>,
    pub oneofs: Vec<OneofDesc>,
    /// `MessageOptions.map_entry` — synthetic map entry type (not user-facing).
    pub map_entry: bool,
    /// `(puroro.unknown_fields)`, if set. Unspecified / Preserve keep the
    /// default store; Discard bakes `DiscardUnknowns` into the message.
    pub unknown_fields: UnknownFieldsPolicy,
    /// `(puroro.child_parse)` on the message, if set. Default for fields
    /// declared here when the field option is unset.
    pub child_parse: ChildParse,
    /// Message-level `options.features` (`FeatureSet`), if any fields were set.
    /// `json_format` is runtime retention and targets messages, so an explicit
    /// message option reaches the plugin. Naming and visibility are source
    /// retention and usually do not.
    pub features: FeatureSet,
    /// Proto source comments for this message declaration.
    pub comments: Comments,
}

/// A field (`FieldDescriptorProto` subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDesc {
    pub name: String,
    pub number: i32,
    pub label: FieldLabel,
    pub type_: FieldType,
    /// Set for `TYPE_MESSAGE` / `TYPE_ENUM` / `TYPE_GROUP` (absolute FQN).
    pub type_name: Option<ProtoFqn>,
    /// Index into the parent message's `oneofs`, when this field is a oneof member.
    pub oneof_index: Option<i32>,
    pub proto3_optional: bool,
    /// `FieldDescriptorProto.default_value` — textual form from protoc (see descriptor.proto).
    pub default_value: Option<String>,
    /// proto2/proto3 `FieldOptions.packed` (editions uses `features.repeated_field_encoding`).
    pub packed: Option<bool>,
    /// `(puroro.string_layout)`, if set. Singular `string` uses this to pick SSO vs heap.
    pub string_layout: Option<StringLayout>,
    /// `(puroro.bytes_layout)`, if set. Singular `bytes` uses this to pick SSO vs heap.
    pub bytes_layout: Option<BytesLayout>,
    /// `(puroro.message_layout)`, if set. Singular nested messages use this to
    /// pick boxed vs inlined storage.
    pub message_layout: Option<MessageLayout>,
    /// `(puroro.child_parse)`, if set on the field. Wins over the enclosing
    /// message option. Meaningful for message-typed fields (singular, repeated,
    /// map value, oneof variant).
    pub child_parse: Option<ChildParse>,
    /// Field-level `options.features` (`FeatureSet`), if any fields were set.
    pub features: FeatureSet,
    /// Proto source comments for this field declaration.
    pub comments: Comments,
}

/// Field label (`FieldDescriptorProto.Label`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFrom)]
#[try_from(repr)]
#[repr(i32)]
pub enum FieldLabel {
    Optional = 1,
    Required = 2,
    Repeated = 3,
}

/// Field type (`FieldDescriptorProto.Type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFrom)]
#[try_from(repr)]
#[repr(i32)]
pub enum FieldType {
    Double = 1,
    Float = 2,
    Int64 = 3,
    UInt64 = 4,
    Int32 = 5,
    Fixed64 = 6,
    Fixed32 = 7,
    Bool = 8,
    String = 9,
    Group = 10,
    Message = 11,
    Bytes = 12,
    UInt32 = 13,
    Enum = 14,
    SFixed32 = 15,
    SFixed64 = 16,
    SInt32 = 17,
    SInt64 = 18,
}

/// Field number of `(puroro.string_layout)` on `google.protobuf.FieldOptions`.
///
/// Matches `proto/puroro/options.proto`. Numbers 50000–99999 are the internal
/// custom-option range.
pub const STRING_LAYOUT_OPTION_NUMBER: u32 = 51400;

/// `(puroro.string_layout)` — singular `string` value layout in generated Rust.
///
/// [`Unspecified`](Self::Unspecified) (and an absent option) uses the generator
/// default, currently SSO (`InlineOrHeap`). [`Sso`](Self::Sso) and
/// [`Heap`](Self::Heap) pin the layout (`Inline` + `UnmanagedString` for heap).
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFrom)]
#[try_from(repr)]
#[repr(i32)]
pub enum StringLayout {
    Unspecified = 0,
    Sso = 1,
    Heap = 2,
}

/// Field number of `(puroro.bytes_layout)` on `google.protobuf.FieldOptions`.
///
/// Matches `proto/puroro/options.proto`. Numbers 50000–99999 are the internal
/// custom-option range.
pub const BYTES_LAYOUT_OPTION_NUMBER: u32 = 51401;

/// `(puroro.bytes_layout)` — singular `bytes` value layout in generated Rust.
///
/// [`Unspecified`](Self::Unspecified) (and an absent option) uses the generator
/// default, currently SSO (`InlineOrHeap`). [`Sso`](Self::Sso) and
/// [`Heap`](Self::Heap) pin the layout (`Inline` + `UnmanagedVec` for heap).
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFrom)]
#[try_from(repr)]
#[repr(i32)]
pub enum BytesLayout {
    Unspecified = 0,
    Sso = 1,
    Heap = 2,
}

/// Field number of `(puroro.message_layout)` on `google.protobuf.FieldOptions`.
///
/// Matches `proto/puroro/options.proto`. Numbers 50000–99999 are the internal
/// custom-option range.
pub const MESSAGE_LAYOUT_OPTION_NUMBER: u32 = 51402;

/// `(puroro.message_layout)` — singular nested-message value layout in generated Rust.
///
/// [`Unspecified`](Self::Unspecified) (and an absent option) uses the generator
/// heuristic (tiny scalar-only children inlined, otherwise boxed).
/// [`Inline`](Self::Inline) requests embedding; [`Boxed`](Self::Boxed) pins a
/// heap box. Illegal cases (repeated / map / same-SCC) always box. Oneof
/// message variants follow the same rules as ordinary singular messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, TryFrom)]
#[try_from(repr)]
#[repr(i32)]
pub enum MessageLayout {
    Unspecified = 0,
    Inline = 1,
    Boxed = 2,
}

/// Field number of `(puroro.unknown_fields)` on `google.protobuf.MessageOptions`.
///
/// Matches `proto/puroro/options.proto`.
pub const UNKNOWN_FIELDS_OPTION_NUMBER: u32 = 51403;

/// `(puroro.unknown_fields)` — unknown-field store baked into the message type.
///
/// [`Unspecified`](Self::Unspecified) (and an absent option) preserves
/// unrecognized tags. [`Preserve`](Self::Preserve) pins that.
/// [`Discard`](Self::Discard) emits `MessageCommon<…, DiscardUnknowns>`.
/// [`Reject`](Self::Reject) emits `MessageCommon<…, RejectUnknowns>`.
/// Reject is outside the protobuf spec: a conforming parser preserves
/// unknown field numbers instead of failing decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, TryFrom)]
#[try_from(repr)]
#[repr(i32)]
pub enum UnknownFieldsPolicy {
    #[default]
    Unspecified = 0,
    Preserve = 1,
    Discard = 2,
    Reject = 3,
}

impl UnknownFieldsPolicy {
    /// Whether generated code should bake `DiscardUnknowns`.
    pub fn discard(self) -> bool {
        matches!(self, Self::Discard)
    }

    /// Whether generated code should bake `RejectUnknowns`.
    pub fn reject(self) -> bool {
        matches!(self, Self::Reject)
    }
}

/// Field number of `(puroro.child_parse)` on `FieldOptions` and `MessageOptions`.
///
/// Matches `proto/puroro/options.proto`. The same number is used on both
/// options messages; they are separate extend targets.
pub const CHILD_PARSE_OPTION_NUMBER: u32 = 51404;

/// `(puroro.child_parse)` — eager vs lazy storage of a nested message.
///
/// [`Unspecified`](Self::Unspecified) (and an absent option) defaults to eager
/// parsing. [`Eager`](Self::Eager) selects eager parsing; [`Lazy`](Self::Lazy)
/// wraps non-`oneof` singular length-delimited message fields in
/// `::puroro::Lazy<M>` (`oneof`, `repeated`, `map`, and `DELIMITED` fields
/// reject `LAZY` unless overridden to `Eager`). A message-level value is the
/// default for fields declared on that message, not for every use of the type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, TryFrom)]
#[try_from(repr)]
#[repr(i32)]
pub enum ChildParse {
    #[default]
    Unspecified = 0,
    Eager = 1,
    Lazy = 2,
}

/// Field number of `(puroro.enum_repr)` on `google.protobuf.EnumOptions`.
///
/// Matches `proto/puroro/options.proto`.
pub const ENUM_REPR_OPTION_NUMBER: u32 = 51405;

/// `(puroro.enum_repr)` — Rust representation of a generated protobuf enum.
///
/// [`Unspecified`](Self::Unspecified) (and an absent option) uses the generator
/// default, a newtype-over-`i32`. [`Newtype`](Self::Newtype) pins that.
/// [`RustEnum`](Self::RustEnum) emits a native Rust `enum`. That form rejects
/// duplicate wire numbers at codegen time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, TryFrom)]
#[try_from(repr)]
#[repr(i32)]
pub enum EnumRepr {
    #[default]
    Unspecified = 0,
    Newtype = 1,
    RustEnum = 2,
}

impl EnumRepr {
    /// Whether codegen should emit a native Rust `enum`.
    pub fn is_rust_enum(self) -> bool {
        matches!(self, Self::RustEnum)
    }
}

/// A oneof declaration (`OneofDescriptorProto` subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneofDesc {
    pub name: String,
    /// Proto source comments for this oneof declaration.
    pub comments: Comments,
}

/// An enum type (`EnumDescriptorProto` subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumDesc {
    pub name: String,
    pub values: Vec<EnumValueDesc>,
    /// Enum-level `options.features` (`FeatureSet`), if any fields were set.
    pub features: FeatureSet,
    /// `(puroro.enum_repr)`, if set on the descriptor.
    pub enum_repr: EnumRepr,
    /// Proto source comments for this enum declaration.
    pub comments: Comments,
}

/// An enum value (`EnumValueDescriptorProto` subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumValueDesc {
    pub name: String,
    pub number: i32,
    /// Proto source comments for this enumerator.
    pub comments: Comments,
}
