# Generated code reference

This guide describes the Rust modules, types, methods, constants, and options emitted by `protoc-gen-puroro`.

Each `protoc --puroro_out=<dir>` run writes two files:

- `Cargo.toml` — a standalone crate manifest whose `[package] name` is set by `--puroro_opt=crate_name=<name>`, defaulting to `generated`. It defines an opt-in `descriptors` feature, plus `tonic`, `rpc`, and `rpc-h2` features when gRPC service stubs are emitted.
- `lib.rs` — the generated crate root, re-exporting the `puroro` runtime as `pub use ::puroro;`, optional `descriptors::FILE_DESCRIPTOR_SET`, package modules, message structs, companion modules, enums, and gRPC stubs.

## Live generated rustdoc examples

The sibling [`puroro-types`](https://wada314.github.io/puroro/puroro_types/index.html) crate is compiled directly from `google/protobuf/*.proto` by `protoc-gen-puroro` and published to GitHub Pages. It is the quickest way to browse real generated signatures:

- [`FileDescriptorProto`](https://wada314.github.io/puroro/puroro_types/google/protobuf/struct.FileDescriptorProto.html) — explicit-presence `Option<T>` fields, repeated fields, and nested messages (see companion module [`file_descriptor_proto`](https://wada314.github.io/puroro/puroro_types/google/protobuf/file_descriptor_proto/index.html) for `FIELD_*` constants)
- [`FileOptions`](https://wada314.github.io/puroro/puroro_types/google/protobuf/struct.FileOptions.html) — explicit-presence `Option<T>` alongside custom-default `Optional<T, D>` (for example `cc_enable_arenas()`)
- [`Struct`](https://wada314.github.io/puroro/puroro_types/google/protobuf/struct.Struct.html) — `map<string, Value>` fields (`MapRef` / `MapMut`)
- [`Value`](https://wada314.github.io/puroro/puroro_types/google/protobuf/struct.Value.html) — `oneof` group and variant accessors (`OneofView` / `OneofViewMut`)
- [`Timestamp`](https://wada314.github.io/puroro/puroro_types/google/protobuf/struct.Timestamp.html) — implicit-presence scalar fields
- [`field_descriptor_proto::Type`](https://wada314.github.io/puroro/puroro_types/google/protobuf/field_descriptor_proto/struct.Type.html) — nested enum inside a message's `snake_case` submodule
- [`descriptors::FILE_DESCRIPTOR_SET`](https://wada314.github.io/puroro/puroro_types/descriptors/constant.FILE_DESCRIPTOR_SET.html) — opt-in embedded `FileDescriptorSet` byte slice

## Crate and module layout

- **Crate root (`pub use ::puroro;`)** — application code depends on the generated crate and imports runtime traits and types from `<crate>::puroro::*` (for example `Message`, `Optional`, `StringMut`, `DecodeError`). You do not need to import `puroro-rt` directly.
- **Embedded descriptors** — enabling the generated crate's `descriptors` feature exposes:
  ```rust,ignore
  #[cfg(feature = "descriptors")]
  pub mod descriptors {
      pub const FILE_DESCRIPTOR_SET: &'static [u8] = b"...";
  }
  ```
- **Packages** — each dot-separated segment of `package` becomes a nested `snake_case` module (`package foo.bar` → `foo::bar`). Files without a `package` emit items at the crate root. Input `.proto` filenames do not create modules.
- **Message companion module** — every `message FooBar` emits `pub struct FooBar<A = Global>` in its parent module. Non-empty messages (those with fields or nested types) also emit a `snake_case` companion module `pub mod foo_bar` containing:
  - nested messages and enums declared inside `FooBar`
  - `pub const FIELD_<NAME>: u32 = <number>;` for every field (including each `oneof` variant)
  - `pub const BIT_*: usize = ...;` — internal bitfield index constants used by generated runtime wiring for tracked presence bits, bit-packed `bool` values, and inline small-string optimization (SSO) flags. Application code checks presence via `.is_some()` / `.is_none()` rather than reading `BIT_*` directly.
  - re-exported `oneof` enums: `<Oneof>Case`, a payload-less discriminant enum identifying which variant is active (returned by `OneofView::case()`), and `<Oneof><T0, T1, …>`, a generic payload-carrying enum instantiated with shared references by `OneofView::as_ref()`. Generated `group_mut()` leaves `OneofViewMut::Mut` opaque; use per-variant `variant_mut()` methods to mutate a variant.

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

- **Rust keywords** — strict and reserved keywords are escaped as raw identifiers (`r#type`, `r#match`, `r#async`). Four keywords that Rust forbids even as raw identifiers (`self`, `Self`, `super`, `crate`), lone `_` (underscores only), and derived identifiers starting with a digit are rejected at codegen time.
- **Reserved crate-root names** — `puroro` and `descriptors` cannot appear as a top-level package segment or package-less message name at the generated crate root. Nested packages (such as `package shop.puroro`), package-less enums, and field/method/value names are allowed.
- **Enum value prefixes** — enum value constants and native enum variants strip a redundant `<ENUM_NAME>_` prefix when the remainder is a valid identifier. For example, `STATUS_UNSPECIFIED` on `Status` becomes `Status::UNSPECIFIED`, whereas `EDITION_2023` stays `EDITION_2023` because `2023` starts with a digit.

## Message structs, allocators, and traits

Every generated message is generic over one allocator type parameter defaulting to `Global`:

```rust,ignore
pub struct Name<A: ::allocator_api2::alloc::Allocator + Clone = ::allocator_api2::alloc::Global> {
    // private storage
}
```

- **Constructors** — `Name::new() -> Name<Global>` and `Name::new_in(alloc: A) -> Name<A>`.
- **Associated constants** — [`Message::FULL_NAME`](https://docs.rs/puroro/latest/puroro/message/trait.Message.html#associatedconstant.FULL_NAME) holds `"package.Message"` without a leading dot (always available without enabling `descriptors`), and [`Message::MAY_HAVE_REQUIRED`](https://docs.rs/puroro/latest/puroro/message/trait.Message.html#associatedconstant.MAY_HAVE_REQUIRED) reports whether this message or any transitively nested message declares a proto2 `required` (`LEGACY_REQUIRED`) field.
- **Trait impls** — [`puroro::Message`](https://docs.rs/puroro/latest/puroro/message/trait.Message.html), `Clone`, `PartialEq`, `Debug`, `Default` when `A: Default`, and the allocator-parameterized lifecycle traits `unmanaged::{CloneIn, DefaultIn, DeallocateIn}` for cloning, default-constructing, and releasing values in an explicit allocator `A`.
- **Inherent accessors and method resolution** — proto field accessors are inherent methods on the generated struct, so proto field names like `validate` or `encode` never collide with [`Message`](https://docs.rs/puroro/latest/puroro/message/trait.Message.html). Call trait methods with fully qualified syntax when a field shadows the name, such as `Message::validate(&msg)`.
- **Type inference with `decode`** — because `A` is a struct type parameter with a default, annotate the target type when Rust cannot infer `A`, such as `let msg: Shelf = Shelf::decode(&bytes[..])?;` or `Shelf::<Global>::decode(&bytes[..])?`.

## Field accessors

Generated messages do **not** emit `has_*` methods. Check presence with `Option::is_some()` / `Option::is_none()`, [`Optional::is_some()` / `Optional::is_none()`](https://docs.rs/puroro/latest/puroro/optional/struct.Optional.html), or [`OneofView::case()`](https://docs.rs/puroro/latest/puroro/oneof/trait.OneofView.html).

Explicit-presence and `oneof` non-message fields return `Option<T>` whenever the effective default equals `T::default()`, including redundant defaults such as `[default = 0]`, `false`, `""`, `+0.0`, or an alias of the first enumerator. They return [`Optional<T, impl HasDefault<T> + use<…>>`](https://docs.rs/puroro/latest/puroro/optional/struct.Optional.html) only when `[default = …]` differs from `T::default()`. Implicit-presence fields (including open enums) return bare `T` and reject `[default = …]` at codegen time. `Optional` provides `is_some()`, `is_none()`, and `unwrap_or_default()` to match `Option`; `get()` exists only on `Optional` so callers relying specifically on a custom default fail to compile if `[default = …]` is removed.

| Field kind | Getter | Mutator | Clear / Set |
|---|---|---|---|
| Implicit-presence scalar / open enum | `field(&self) -> T` (`i32`, `bool`, `E`, …) | `field_mut(&mut self) -> impl DerefMut<Target = T> + '_` | `clear_field(&mut self)` |
| Explicit-presence / `LEGACY_REQUIRED` scalar / enum (effective default == `T::default()`) | `field(&self) -> Option<T>` | `field_mut(&mut self) -> impl DerefMut<Target = T> + '_` | `clear_field(&mut self)` |
| Explicit-presence / `LEGACY_REQUIRED` scalar / enum (custom `[default = …]` != `T::default()`) | `field(&self) -> Optional<T, impl HasDefault<T> + use<A>>` | `field_mut(&mut self) -> impl DerefMut<Target = T> + '_` | `clear_field(&mut self)` |
| Singular `string` (`utf8_validation = VERIFY` / proto2 with `proto2_utf8=verify`) | `&str` (implicit), `Option<&str>` (explicit / `LEGACY_REQUIRED`, default `""`), or `field<'a>(&'a self) -> Optional<&'a str, impl HasDefault<&'a str> + use<'a, A>>` (non-empty `[default = …]`) | `impl StringMut<A> + '_` (default SSO) or `impl DerefMut<Target = puroro::String<A>> + '_` (`STRING_LAYOUT_HEAP`) | `clear_field(&mut self)` |
| Singular `bytes` (and `string` with `utf8_validation = NONE`, the proto2 default) | `&[u8]` (implicit), `Option<&[u8]>` (explicit / `LEGACY_REQUIRED`, default `&[]`), or `field<'a>(&'a self) -> Optional<&'a [u8], impl HasDefault<&'a [u8]> + use<'a, A>>` (non-empty `[default = …]`) | `impl BytesMut<A> + '_` (default SSO) or `impl DerefMut<Target = Vec<u8, A>> + '_` (`BYTES_LAYOUT_HEAP` for `bytes`, `STRING_LAYOUT_HEAP` for unchecked `string`) | `clear_field(&mut self)` |
| Singular nested message (eager) | `field(&self) -> Option<&Child<A>>` | `field_mut(&mut self) -> &mut Child<A>` | `set_field(&mut self, src: Child<A>)`, `clear_field(&mut self)` |
| Singular nested message (lazy, `CHILD_PARSE_LAZY`) | `field(&self) -> Option<&Lazy<Child<A>>>` | `field_mut(&mut self) -> &mut Lazy<Child<A>>` | `set_field(&mut self, src: Child<A>)`, `clear_field(&mut self)` |
| Repeated scalar / enum / message | `field(&self) -> &[T]` | `field_mut(&mut self) -> impl DerefMut<Target = Vec<T, A>> + '_` | `clear_field(&mut self)` |
| Repeated `string` (`VERIFY`) / `bytes` (or unchecked `string`) | `&[impl Deref<Target = str>]` / `&[impl Deref<Target = [u8]>]` | `impl RepeatedStringMut<A> + '_` / `impl RepeatedBytesMut<A> + '_` | `clear_field(&mut self)` |
| Map (`map<K, V>`) | `field(&self) -> impl MapRef<KView, VView> + '_` | `field_mut(&mut self) -> impl MapMut<KView, VView, MutTarget = VMut> + '_` | `clear_field(&mut self)` |
| Oneof group | `group(&self) -> impl OneofView<Case = companion::GroupCase, Ref = companion::Group<...>> + '_` | `group_mut(&mut self) -> impl OneofViewMut<Case = companion::GroupCase> + '_` | `clear_group(&mut self)` |
| Oneof variant (value) | `Option<T>` (effective default == `T::default()`) or `Optional<T, impl HasDefault<T> + use<…>>` (non-type-default `[default = …]`) | `variant_mut(&mut self)` (switches active variant; same mutator shape as singular) | `clear_group(&mut self)` |
| Oneof variant (message) | `variant(&self) -> Option<&Child<A>>` | `variant_mut(&mut self) -> &mut Child<A>` (switches active variant) | `clear_group(&mut self)` |

In the table above, `Vec<T, A>` refers to `::allocator_api2::vec::Vec<T, A>`. SSO stands for small-string optimization, storing short `string` and `bytes` values inline inside the message struct before allocating from `A`; see "Custom `.proto` options" below for `STRING_LAYOUT_HEAP`, `BYTES_LAYOUT_HEAP`, and `CHILD_PARSE_LAZY`. Calling `field_mut()` on an unset singular nested message field (eager or `Lazy`) initializes it to its empty default value and marks the field present. Oneof message variants do not emit `set_<variant>()`; call `variant_mut()` to switch to or initialize a variant and `clear_<group>()` to clear the group. Proto2 `group` fields and editions `DELIMITED` message fields expose the exact same Rust accessors as length-delimited message fields; they differ only in wire framing and do not support `CHILD_PARSE_LAZY`. Key/value view types for maps use unsized views for strings/bytes (`str`, `[u8]`) and concrete types for scalars/enums/messages. For `string` / `bytes` map values, `MutTarget` is `puroro::String<A>` / `Vec<u8, A>`.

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
- **Open enums** (`enum_type = OPEN`, the proto3 and editions default) — accept any `i32` via `From<i32>`. Converting back via `TryFrom<Name> for i32` (with `Error = i32`) returns `Ok(n)` when `n` matches a declared enumerator and `Err(n)` carrying the raw `i32` when `n` is unrecognized. Unrecognized wire values are preserved in the field.
- **Closed enums** (`enum_type = CLOSED`, the proto2 default) — construct fallibly via `TryFrom<i32>` (with `Error = i32`, returning `Err(n)` for unknown numbers) and convert back infallibly via `From<Name> for i32`. Unrecognized wire values are diverted into the message's unknown-field set on decode.
- **Native Rust `enum` opt-in** — setting `option (puroro.enum_repr) = ENUM_REPR_RUST_ENUM;` emits a Rust `enum` with `UPPER_SNAKE_CASE` variants so you can match exhaustively. Open enums add an `_Unknown(i32)` variant; closed enums contain only the declared variants. Enums where multiple enumerators share the same wire number (`allow_alias = true` with duplicate numbers) are rejected when `ENUM_REPR_RUST_ENUM` is set.

## Custom `.proto` options (`puroro/options.proto`)

[`proto/puroro/options.proto`](https://github.com/wada314/puroro/blob/master/proto/puroro/options.proto) in the puroro repository defines puroro-specific code generation controls. Add that `proto/` directory (or a vendored copy preserving the `puroro/options.proto` path) to `protoc`'s `-I` include path and import `puroro/options.proto` in your schema:

| Scope | Option | Values / Notes |
|---|---|---|
| Field | `(puroro.string_layout)` | `STRING_LAYOUT_UNSPECIFIED`, `STRING_LAYOUT_SSO` (default; stores short strings inline), `STRING_LAYOUT_HEAP` (always heap-allocated `puroro::String<A>`) |
| Field | `(puroro.bytes_layout)` | `BYTES_LAYOUT_UNSPECIFIED`, `BYTES_LAYOUT_SSO` (default; stores short byte slices inline), `BYTES_LAYOUT_HEAP` (always heap-allocated `Vec<u8, A>`) |
| Field | `(puroro.message_layout)` | `MESSAGE_LAYOUT_UNSPECIFIED` (default; embeds small scalar-only eager messages directly in the parent struct and boxes all others), `MESSAGE_LAYOUT_INLINE` (embeds directly in the parent struct), `MESSAGE_LAYOUT_BOXED` (stores behind an allocator-backed box; repeated, map, and recursive fields are always boxed) |
| Field | `(puroro.child_parse)` | `CHILD_PARSE_UNSPECIFIED`, `CHILD_PARSE_EAGER`, `CHILD_PARSE_LAZY` (non-`oneof` singular length-delimited message fields; see [`Lazy`](https://docs.rs/puroro/latest/puroro/lazy/struct.Lazy.html)) |
| Message | `(puroro.message_child_parse)` | Same `ChildParse` enum; sets the default for fields declared directly on that message (field option overrides it) |
| Message | `(puroro.unknown_fields)` | `UNKNOWN_FIELDS_UNSPECIFIED`, `UNKNOWN_FIELDS_PRESERVE` (default, spec-conformant), `UNKNOWN_FIELDS_DISCARD` (drops unknown bytes), `UNKNOWN_FIELDS_REJECT` (outside the protobuf spec; fails decode with `DecodeError::UnrecognizedField`) |
| Enum | `(puroro.enum_repr)` | `ENUM_REPR_UNSPECIFIED`, `ENUM_REPR_NEWTYPE` (default), `ENUM_REPR_RUST_ENUM` |

## Descriptors and gRPC stubs

- **Embedded descriptors** — enabling the generated crate's opt-in `descriptors` feature exposes `descriptors::FILE_DESCRIPTOR_SET: &'static [u8]`. See [Embedded descriptors](https://github.com/wada314/puroro/blob/master/README.md#embedded-descriptors) for a complete example, or browse [`puroro-types`](https://wada314.github.io/puroro/puroro_types/descriptors/constant.FILE_DESCRIPTOR_SET.html).
- **gRPC stubs** — when a `.proto` file declares `service` / `rpc`, `protoc-gen-puroro` can emit cfg-gated `tonic` stubs (feature `tonic`) and experimental allocator-aware `puroro-rpc` stubs (features `rpc` / `rpc-h2`). Avoid defining a package-level message or subpackage named `tonic` or `rpc`, or two services in the same package whose stub module names normalize to the same identifier; both collisions are rejected at codegen time. See [gRPC stubs (tonic)](https://github.com/wada314/puroro/blob/master/README.md#grpc-stubs-tonic) and [Allocator-aware gRPC with `puroro-rpc`](https://github.com/wada314/puroro/blob/master/README.md#allocator-aware-grpc-with-puroro-rpc-experimental) for setup and usage walkthroughs.
