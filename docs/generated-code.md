# Generated code reference

This guide describes the Rust modules, types, methods, constants, and options emitted by `protoc-gen-puroro`.

Each `protoc --puroro_out=<dir>` run writes two files:

- `Cargo.toml` — a standalone crate manifest whose `[package] name` is set by `--puroro_opt=crate_name=<name>`, defaulting to `generated`. It defines an opt-in `descriptors` feature, plus `tonic`, `rpc`, and `rpc-h2` features when gRPC service stubs are emitted.
- `lib.rs` — the generated crate root, re-exporting the `puroro` runtime as `pub use ::puroro;`, optional `descriptors::FILE_DESCRIPTOR_SET`, package modules, message structs, companion modules, enums, and gRPC stubs.

## Live generated rustdoc examples

The sibling [`puroro-types`](https://wada314.github.io/puroro/puroro_types/index.html) crate is compiled directly from `google/protobuf/*.proto` by `protoc-gen-puroro` and published to GitHub Pages. It is the quickest way to browse real generated signatures:

- [`FileDescriptorProto`](https://wada314.github.io/puroro/puroro_types/google/protobuf/struct.FileDescriptorProto.html) — explicit-presence `Option<T>` fields, repeated fields, and nested messages, plus its [`file_descriptor_proto`](https://wada314.github.io/puroro/puroro_types/google/protobuf/file_descriptor_proto/index.html) submodule containing field-number constants
- [`FileOptions`](https://wada314.github.io/puroro/puroro_types/google/protobuf/struct.FileOptions.html) — explicit-presence `Option<T>` fields alongside custom-default `Optional<T, D>` fields such as `cc_enable_arenas()`
- [`Struct`](https://wada314.github.io/puroro/puroro_types/google/protobuf/struct.Struct.html) — a `map<string, Value>` field returning map view and mutator handles
- [`Value`](https://wada314.github.io/puroro/puroro_types/google/protobuf/struct.Value.html) — a `oneof` group with group view and variant accessors
- [`Timestamp`](https://wada314.github.io/puroro/puroro_types/google/protobuf/struct.Timestamp.html) — singular scalar fields without presence tracking
- [`field_descriptor_proto::Type`](https://wada314.github.io/puroro/puroro_types/google/protobuf/field_descriptor_proto/struct.Type.html) — a nested enum inside a message's `snake_case` submodule
- [`descriptors::FILE_DESCRIPTOR_SET`](https://wada314.github.io/puroro/puroro_types/descriptors/constant.FILE_DESCRIPTOR_SET.html) — an opt-in embedded `FileDescriptorSet` byte slice

## Crate and module layout

- **Crate root (`pub use ::puroro;`)** — application code depends on the generated crate and imports runtime traits and types such as `Message`, `Optional`, `StringMut`, and `DecodeError` from `<crate>::puroro::*`. You do not need to import `puroro-rt` directly.
- **Embedded descriptors** — enabling the generated crate's `descriptors` feature exposes:
  ```rust,ignore
  #[cfg(feature = "descriptors")]
  pub mod descriptors {
      pub const FILE_DESCRIPTOR_SET: &'static [u8] = b"...";
  }
  ```
- **Packages** — each dot-separated segment of `package` becomes a nested `snake_case` module, so `package foo.bar` becomes `foo::bar`. Files without a `package` emit items at the crate root. Input `.proto` filenames do not create modules.
- **Message companion module** — every `message FooBar` emits `pub struct FooBar<A = Global>` in its parent module. Non-empty messages, meaning those with fields or nested types, also emit a `snake_case` companion module `pub mod foo_bar` containing:
  - nested messages and enums declared inside `FooBar`
  - `pub const FIELD_<NAME>: u32 = <number>;` for every field, including each `oneof` variant
  - `pub const BIT_*: usize = ...;` — internal indices used by generated code. Do not read these directly; check field presence with `.is_some()` and `.is_none()`.
  - re-exported `oneof` enums: `<Oneof>Case`, a payload-less discriminant enum identifying which variant is active, and `<Oneof><T0, T1, …>`, a generic payload-carrying enum instantiated with shared references when reading the active variant.

```text
edition = "2023";
package demo;
message OrderItem {
  int32 quantity = 1;
  oneof target {
    string sku = 2;
    int32 bundle_id = 3;
  }
}
```

Maps to:

```text
demo::OrderItem<A = Global>
demo::order_item::FIELD_QUANTITY       // u32 = 1
demo::order_item::FIELD_SKU            // u32 = 2
demo::order_item::FIELD_BUNDLE_ID      // u32 = 3
demo::order_item::Target<T0, T1>       // generic payload enum for as_ref()
demo::order_item::TargetCase           // { Sku, BundleId }
```

## Naming and identifier rules

Proto names must be ASCII simple identifiers (`^[A-Za-z_][A-Za-z0-9_]*$`). Words are split on `_` and ASCII case boundaries, dropping leading, trailing, and repeated underscores, and then converted according to the target Rust syntactic context:

| Target Rust context | Generated items | Case rule |
|---|---|---|
| Types | message structs, enum types, `oneof` payload / `*Case` enums, RPC service traits & stubs | `UpperCamelCase` |
| Modules | package segments, message companion modules, RPC stub modules | `snake_case` |
| Methods | field getters, `*_mut`, `clear_*`, `set_*`, `oneof` accessors, RPC methods | `snake_case` |
| Constants | `FIELD_*`, `BIT_*`, enum value constants, native Rust enum variants | `UPPER_SNAKE_CASE` |

- **Rust keywords** — strict and reserved keywords are escaped as raw identifiers such as `r#type`, `r#match`, and `r#async`. Four keywords that Rust forbids even as raw identifiers—`self`, `Self`, `super`, and `crate`—as well as lone underscore identifiers and derived identifiers starting with a digit, are rejected at codegen time.
- **Reserved crate-root names** — `puroro` and `descriptors` cannot appear as a top-level package segment or package-less message name at the generated crate root. Nested packages such as `package shop.puroro`, package-less enums, and field, method, or value names are allowed.
- **Enum value prefixes** — enum value constants and native enum variants strip a redundant `<ENUM_NAME>_` prefix when the remainder is a valid identifier. For example, `STATUS_UNSPECIFIED` on `Status` becomes `Status::UNSPECIFIED`, whereas `EDITION_2023` stays `EDITION_2023` because `2023` starts with a digit.

## Message structs, allocators, and traits

Every generated message is generic over one allocator type parameter defaulting to `Global`:

```rust,ignore
pub struct Name<A: ::allocator_api2::alloc::Allocator + Clone = ::allocator_api2::alloc::Global> {
    // private storage
}
```

- **Constructors** — `Name::new() -> Name<Global>` and `Name::new_in(alloc: A) -> Name<A>`.
- **Associated constants** — [`Message::FULL_NAME`](https://docs.rs/puroro/latest/puroro/message/trait.Message.html#associatedconstant.FULL_NAME) holds `"package.Message"` without a leading dot and is always available without enabling `descriptors`. [`Message::MAY_HAVE_REQUIRED`](https://docs.rs/puroro/latest/puroro/message/trait.Message.html#associatedconstant.MAY_HAVE_REQUIRED) reports whether this message or any transitively nested message declares a required field, meaning proto2 `required` or editions `features.field_presence = LEGACY_REQUIRED`.
- **Trait impls** — [`puroro::Message`](https://docs.rs/puroro/latest/puroro/message/trait.Message.html), `Clone`, `PartialEq`, `Debug`, `Default` when `A: Default`, and the allocator-parameterized lifecycle traits `unmanaged::{CloneIn, DefaultIn, DeallocateIn}` for cloning, default-constructing, and releasing values in an explicit allocator `A`.
- **Inherent accessors and method resolution** — proto field accessors are inherent methods on the generated struct, so proto field names like `validate` or `encode` never collide with [`Message`](https://docs.rs/puroro/latest/puroro/message/trait.Message.html). Call trait methods with fully qualified syntax when a field shadows the name, such as `Message::validate(&msg)`.
- **Type inference with `decode`** — because `A` is a struct type parameter with a default, annotate the target type when Rust cannot infer `A`, such as `let msg: Shelf = Shelf::decode(&bytes[..])?;` or `Shelf::<Global>::decode(&bytes[..])?`.

## Field accessors

Generated messages do **not** emit `has_*` methods. Check presence with `Option::is_some()` / `Option::is_none()`, [`Optional::is_some()` / `Optional::is_none()`](https://docs.rs/puroro/latest/puroro/optional/struct.Optional.html), or [`OneofView::case()`](https://docs.rs/puroro/latest/puroro/oneof/trait.OneofView.html).

**Explicit-presence fields**—editions singular fields by default (including required fields configured with `features.field_presence = LEGACY_REQUIRED`), proto3 `optional` fields, and proto2 `optional` and `required` fields—as well as `oneof` non-message variants return `Option<T>` whenever their effective default equals `T::default()`, including redundant defaults such as `[default = 0]`, `false`, `""`, `+0.0`, or an alias of the first enumerator. They return [`Optional<T, impl HasDefault<T> + use<…>>`](https://docs.rs/puroro/latest/puroro/optional/struct.Optional.html) only when `[default = …]` differs from `T::default()`. `Optional` provides `is_some()`, `is_none()`, and `unwrap_or_default()` to match `Option`; `get()` exists only on `Optional` so callers relying specifically on a custom default fail to compile if `[default = …]` is removed.

**Implicit-presence fields**—proto3 singular non-`optional` scalars, strings, bytes, and open enums, as well as editions fields with `features.field_presence = IMPLICIT`—return bare `T` and reject `[default = …]` at codegen time.

In the table below, `Vec<T, A>` refers to `::allocator_api2::vec::Vec<T, A>`. Singular `string` and `bytes` fields use inline small-string optimization (SSO) by default, storing short values inside the message struct before allocating from `A`, unless pinned to heap storage with `(puroro.string_layout) = STRING_LAYOUT_HEAP` or `(puroro.bytes_layout) = BYTES_LAYOUT_HEAP`. Singular length-delimited message fields parse eagerly by default, or use `Lazy<Child<A>>` when configured with `(puroro.child_parse) = CHILD_PARSE_LAZY`. See [Custom `.proto` options](#custom-proto-options-purorooptionsproto) for these options.

| Field kind | Getter | Mutator | Clear / Set |
|---|---|---|---|
| Singular scalar or open enum (implicit presence) | `field(&self) -> T` | `field_mut(&mut self) -> impl DerefMut<Target = T> + '_` | `clear_field(&mut self)` |
| Singular scalar or enum (explicit presence, effective default == `T::default()`) | `field(&self) -> Option<T>` | `field_mut(&mut self) -> impl DerefMut<Target = T> + '_` | `clear_field(&mut self)` |
| Singular scalar or enum (explicit presence, custom `[default = …]` != `T::default()`) | `field(&self) -> Optional<T, impl HasDefault<T> + use<A>>` | `field_mut(&mut self) -> impl DerefMut<Target = T> + '_` | `clear_field(&mut self)` |
| Singular `string` (`features.utf8_validation = VERIFY`, or proto2 with `proto2_utf8=verify`) | `&str` (implicit presence); `Option<&str>` (explicit presence, default `""`); `Optional<&'a str, impl HasDefault<&'a str> + use<'a, A>>` (explicit presence, non-empty `[default = …]`) | `impl StringMut<A> + '_` (default SSO); `impl DerefMut<Target = puroro::String<A>> + '_` (`(puroro.string_layout) = STRING_LAYOUT_HEAP`) | `clear_field(&mut self)` |
| Singular `bytes`, or singular `string` (`features.utf8_validation = NONE`, the proto2 default) | `&[u8]` (implicit presence); `Option<&[u8]>` (explicit presence, default `&[]`); `Optional<&'a [u8], impl HasDefault<&'a [u8]> + use<'a, A>>` (explicit presence, non-empty `[default = …]`) | `impl BytesMut<A> + '_` (default SSO); `impl DerefMut<Target = Vec<u8, A>> + '_` (`(puroro.bytes_layout) = BYTES_LAYOUT_HEAP` or `(puroro.string_layout) = STRING_LAYOUT_HEAP`) | `clear_field(&mut self)` |
| Singular nested message (eager, the default) | `field(&self) -> Option<&Child<A>>` | `field_mut(&mut self) -> &mut Child<A>` | `set_field(&mut self, src: Child<A>)`, `clear_field(&mut self)` |
| Singular nested message (lazy: `(puroro.child_parse) = CHILD_PARSE_LAZY`) | `field(&self) -> Option<&Lazy<Child<A>>>` | `field_mut(&mut self) -> &mut Lazy<Child<A>>` | `set_field(&mut self, src: Child<A>)`, `clear_field(&mut self)` |
| Repeated scalar, enum, or message | `field(&self) -> &[T]` | `field_mut(&mut self) -> impl DerefMut<Target = Vec<T, A>> + '_` | `clear_field(&mut self)` |
| Repeated `string` (`features.utf8_validation = VERIFY`, or proto2 with `proto2_utf8=verify`) | `field(&self) -> &[impl Deref<Target = str>]` | `field_mut(&mut self) -> impl RepeatedStringMut<A> + '_` | `clear_field(&mut self)` |
| Repeated `bytes`, or repeated `string` (`features.utf8_validation = NONE`, the proto2 default) | `field(&self) -> &[impl Deref<Target = [u8]>]` | `field_mut(&mut self) -> impl RepeatedBytesMut<A> + '_` | `clear_field(&mut self)` |
| Map (`map<K, V>`) | `field(&self) -> impl MapRef<KView, VView> + '_` | `field_mut(&mut self) -> impl MapMut<KView, VView, MutTarget = VMut> + '_` | `clear_field(&mut self)` |
| Oneof group (`oneof <oneof> { … }`) | `<oneof>(&self) -> impl OneofView<Case = companion::<Oneof>Case, Ref = companion::<Oneof><...>> + '_` | `<oneof>_mut(&mut self) -> impl OneofViewMut<Case = companion::<Oneof>Case> + '_` | `clear_<oneof>(&mut self)` |
| Oneof value variant (scalar, enum, `string`, or `bytes`) | `Option<T>` (effective default == `T::default()`); `Optional<T, impl HasDefault<T> + use<…>>` (custom `[default = …]` != `T::default()`) | `variant_mut(&mut self)` (switches active variant; same mutator shape as singular) | `clear_<oneof>(&mut self)` |
| Oneof message variant | `variant(&self) -> Option<&Child<A>>` | `variant_mut(&mut self) -> &mut Child<A>` (switches active variant) | `clear_<oneof>(&mut self)` |

Notes on generated accessors:

- Calling `field_mut()` on an unset singular nested message field, whether eager or `Lazy`, initializes it to its empty default value and marks the field present.
- Proto2 `group` fields and editions message fields with `features.message_encoding = DELIMITED` expose the same Rust accessors as length-delimited message fields. They differ only in wire framing and do not support lazy parsing.
- For a oneof declaration `oneof <oneof> { … }`, `<oneof>().as_ref()` returns `Option<companion::<Oneof><…>>` so you can match on the active variant by shared reference. By contrast, `<oneof>_mut()` returns `impl OneofViewMut<Case = companion::<Oneof>Case>` without binding `OneofViewMut::Mut` to a concrete enum, so you cannot match on `<oneof>_mut().as_mut()`—use `<oneof>_mut()` only for group-level operations such as `case()` or `clear()`. To initialize, switch, or mutate a variant, call its per-variant `<variant>_mut()` method on the message; to clear the active variant, call `clear_<oneof>()`. Oneof message variants do not emit `set_<variant>()`.
- Map key and value view types use unsized views such as `str` and `[u8]` for strings and bytes, and concrete types for scalars, enums, and messages. For `string` and `bytes` map values, `MutTarget` is `puroro::String<A>` and `Vec<u8, A>`.

Links to the runtime trait docs: [`Optional`](https://docs.rs/puroro/latest/puroro/optional/struct.Optional.html), [`HasDefault`](https://docs.rs/puroro/latest/puroro/optional/trait.HasDefault.html), [`StringMut`](https://docs.rs/puroro/latest/puroro/trait.StringMut.html), [`BytesMut`](https://docs.rs/puroro/latest/puroro/trait.BytesMut.html), [`RepeatedStringMut`](https://docs.rs/puroro/latest/puroro/repeated/trait.RepeatedStringMut.html), [`RepeatedBytesMut`](https://docs.rs/puroro/latest/puroro/repeated/trait.RepeatedBytesMut.html), [`MapRef`](https://docs.rs/puroro/latest/puroro/map/trait.MapRef.html), [`MapMut`](https://docs.rs/puroro/latest/puroro/map/trait.MapMut.html), [`OneofView`](https://docs.rs/puroro/latest/puroro/oneof/trait.OneofView.html), [`OneofViewMut`](https://docs.rs/puroro/latest/puroro/oneof/trait.OneofViewMut.html), [`Lazy`](https://docs.rs/puroro/latest/puroro/lazy/struct.Lazy.html), and [`DecodeError`](https://docs.rs/puroro/latest/puroro/error/enum.DecodeError.html).

### Scalar type mapping

| Proto type | Rust type | Wire type |
|---|---|---|
| `int32`, `sint32`, `sfixed32` | `i32` | VARINT / VARINT (ZigZag) / I32 |
| `int64`, `sint64`, `sfixed64` | `i64` | VARINT / VARINT (ZigZag) / I64 |
| `uint32`, `fixed32` | `u32` | VARINT / I32 |
| `uint64`, `fixed64` | `u64` | VARINT / I64 |
| `bool` | `bool` | VARINT |
| `float` | `f32` | I32 |
| `double` | `f64` | I64 |

### Example usage

Given the following `.proto` schema compiled into crate `my_crate`:

```text
edition = "2023";

package example;

message Task {
  string title = 1;
  int32 max_retries = 2 [default = 3];
  repeated string labels = 3;
  map<string, int32> attributes = 4;
  oneof notification {
    string email_address = 5;
  }
}
```

```rust,ignore
use my_crate::puroro::{MapMut, MapRef, OneofView, RepeatedStringMut, StringMut};
use my_crate::example::{Task, task::Notification};

let mut task = Task::new();

// Explicit-presence string with default "" (`Option<&str>` + `StringMut`)
if task.title().is_none() {
    task.title_mut().push_str("Fix bug");
}
assert_eq!(task.title(), Some("Fix bug"));

// Explicit-presence scalar with custom `[default = 3]` (`Optional<i32, _>`)
assert!(task.max_retries().is_none());
assert_eq!(task.max_retries().get(), 3);
assert_eq!(task.max_retries().unwrap_or_default(), 3);

// Repeated string (`RepeatedStringMut`)
task.labels_mut().push().push_str("urgent");

// Map (`MapMut` / `MapRef`)
*task.attributes_mut().entry_mut("priority") = 1;
assert_eq!(task.attributes().get("priority"), Some(&1));

// Oneof (`OneofView`)
task.email_address_mut().set("dev@example.com");
if let Some(Notification::EmailAddress(addr)) = task.notification().as_ref() {
    assert_eq!(addr, "dev@example.com");
}
```

## Enums

- **Default newtype representation** — `#[repr(transparent)] pub struct Name(i32)` with associated `pub const` values for each enumerator. `Default` returns the first defined enumerator; for open enums, Protocol Buffers requires that first value to have wire number `0`.
- **Open enums** — the default in proto3 and editions, `features.enum_type = OPEN`. Construct from any `i32` via `From<i32>`. Converting back via `TryFrom<Name> for i32` with `Error = i32` returns `Ok(n)` when `n` matches a declared enumerator, and `Err(n)` carrying the raw `i32` when `n` is unrecognized. Unrecognized wire values are preserved in the field.
- **Closed enums** — the default in proto2, `features.enum_type = CLOSED`. Construct fallibly via `TryFrom<i32>` with `Error = i32`, which returns `Err(n)` for unknown numbers, and convert back infallibly via `From<Name> for i32`. Unrecognized wire values are diverted into the message's unknown-field set on decode.
- **Native Rust `enum` opt-in** — setting `option (puroro.enum_repr) = ENUM_REPR_RUST_ENUM;` emits a Rust `enum` with `UPPER_SNAKE_CASE` variants so you can match exhaustively. Open enums add an `_Unknown(i32)` variant; closed enums contain only the declared variants. Enums where multiple enumerators share the same wire number—that is, `allow_alias = true` with duplicate numbers—are rejected when `ENUM_REPR_RUST_ENUM` is set.

## Custom `.proto` options (`puroro/options.proto`)

[`proto/puroro/options.proto`](https://github.com/wada314/puroro/blob/master/proto/puroro/options.proto) in the puroro repository defines puroro-specific code generation controls. Add that `proto/` directory, or a vendored copy preserving the `puroro/options.proto` path, to `protoc`'s `-I` include path and import `puroro/options.proto` in your schema:

| Scope | Option | Values / Notes |
|---|---|---|
| Field | `(puroro.string_layout)` | `STRING_LAYOUT_UNSPECIFIED`, `STRING_LAYOUT_SSO` as the default storing short strings inline, or `STRING_LAYOUT_HEAP` for always heap-allocated `puroro::String<A>` |
| Field | `(puroro.bytes_layout)` | `BYTES_LAYOUT_UNSPECIFIED`, `BYTES_LAYOUT_SSO` as the default storing short byte slices inline, or `BYTES_LAYOUT_HEAP` for always heap-allocated `Vec<u8, A>` |
| Field | `(puroro.message_layout)` | `MESSAGE_LAYOUT_UNSPECIFIED` as the default embedding small scalar-only eager messages directly in the parent struct and boxing all others, `MESSAGE_LAYOUT_INLINE` to embed directly in the parent struct, or `MESSAGE_LAYOUT_BOXED` to store behind an allocator-backed box. Repeated, map, and recursive fields are always boxed. |
| Field | `(puroro.child_parse)` | `CHILD_PARSE_UNSPECIFIED`, `CHILD_PARSE_EAGER`, or `CHILD_PARSE_LAZY` for non-`oneof` singular length-delimited message fields; see [`Lazy`](https://docs.rs/puroro/latest/puroro/lazy/struct.Lazy.html) |
| Message | `(puroro.message_child_parse)` | Same `ChildParse` enum; sets the default for fields declared directly on that message, and field options override it |
| Message | `(puroro.unknown_fields)` | `UNKNOWN_FIELDS_UNSPECIFIED`, `UNKNOWN_FIELDS_PRESERVE` as the spec-conformant default, `UNKNOWN_FIELDS_DISCARD` to drop unknown bytes, or `UNKNOWN_FIELDS_REJECT` to fail decode with `DecodeError::UnrecognizedField`, which is outside the protobuf spec |
| Enum | `(puroro.enum_repr)` | `ENUM_REPR_UNSPECIFIED`, `ENUM_REPR_NEWTYPE` as the default, or `ENUM_REPR_RUST_ENUM` |

## Descriptors and gRPC stubs

- **Embedded descriptors** — enabling the generated crate's opt-in `descriptors` feature exposes `descriptors::FILE_DESCRIPTOR_SET: &'static [u8]`. See [Embedded descriptors](https://github.com/wada314/puroro/blob/master/README.md#embedded-descriptors) for a complete example, or browse [`puroro-types`](https://wada314.github.io/puroro/puroro_types/descriptors/constant.FILE_DESCRIPTOR_SET.html).
- **gRPC stubs** — when a `.proto` file declares `service` / `rpc`, `protoc-gen-puroro` can emit cfg-gated `tonic` stubs via the `tonic` feature, and experimental allocator-aware `puroro-rpc` stubs via the `rpc` and `rpc-h2` features. Avoid defining a package-level message or subpackage named `tonic` or `rpc`, or two services in the same package whose stub module names normalize to the same identifier; both collisions are rejected at codegen time. See [gRPC stubs (tonic)](https://github.com/wada314/puroro/blob/master/README.md#grpc-stubs-tonic) and [Allocator-aware gRPC with `puroro-rpc`](https://github.com/wada314/puroro/blob/master/README.md#allocator-aware-grpc-with-puroro-rpc-experimental) for setup and usage walkthroughs.
