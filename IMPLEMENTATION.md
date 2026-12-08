# puroro — Implementation Notes

Internal implementation of **generated** protobuf message code: storage, wire I/O, and the `puroro-rt` field catalog. The stable public API is [DESIGN.md](DESIGN.md).

> **Note:** DESIGN.md accessors stay stable even if internals change (e.g. bitfield layout).

**Canonical examples:** `Task` and `Address` from [DESIGN.md §4](DESIGN.md#reference-schema), plus sample-only `School` → `Student` → `Point`. Working code: [`sample-generated/`](sample-generated/).

---

## Table of contents

**Part I — Overview**

1. [Project context](#1-project-context)
2. [Architecture overview](#2-architecture-overview)
3. [Implementation status](#3-implementation-status)

**Part II — Runtime catalog (`puroro_rt::fields`)**

4. [Shared infrastructure](#4-shared-infrastructure)
5. [Wire encoding traits](#5-wire-encoding-traits)
6. [Presence policy](#6-presence-policy)
7. [Field wrappers](#7-field-wrappers)
8. [Proto field → catalog mapping](#8-proto-field--catalog-mapping)

**Part III — Generated message**

9. [Struct layout](#9-struct-layout)
10. [Common bit indices](#10-common-bit-indices)
11. [Constructors & allocator](#11-constructors--allocator)
12. [Message-level wire I/O](#12-message-level-wire-io)
13. [Derived traits](#13-derived-traits)

**Part IV — Field behaviour**

14. [Singular fields](#14-singular-fields)
15. [Repeated fields](#15-repeated-fields)
    - 15.1 [Map fields](#151-map-fields)
16. [Nested messages, oneof, unknown fields](#16-nested-messages-oneof-unknown-fields)

**Part V — Future work**

17. [Planned optimisations & runtime gaps](#17-planned-optimisations--runtime-gaps)
    - 17.1 [Submessage inline optimisation](#171-submessage-inline-optimisation)
    - 17.2 [String / Bytes inline optimisation](#172-string--bytes-inline-optimisation)

---

## Part I — Overview

## 1. Project context

| Crate | Responsibility |
|---|---|
| **`protobuf-core`** | Wire primitives (`Varint`, `Tag`, `WireType`). Used by `puroro` and `puroro-rt`; generated code does not import it. |
| **`puroro`** | Stable user API: `Message`, `Optional`, `HasDefault`, errors, `WireType`, `UnknownField`. |
| **`puroro-rt`** | Generated-code runtime: [`fields`](puroro-rt/src/fields.rs), wire `encode` / `decode` helpers, `ProtoDefault`. Depends on `puroro` for shared types. |
| **`protoc-gen-puroro`** | `protoc` plugin: decode `CodeGeneratorRequest`, resolve types, generate Rust per [DESIGN.md §0](DESIGN.md#0-project-architecture). |

---

## 2. Architecture overview

Protobuf fields (except **oneof**) are **independent**: each getter/setter/encode/merge arm touches only its own struct member plus shared [`MessageCommon`](#4-shared-infrastructure). The plugin **composes** runtime catalog types — it does not hand-write per-field logic.

### Generator layer stack

`generate()` orchestrates (including plugin `parameter` knobs such as `proto2_utf8`); `emit` only prepares `syn::Item` / `Prepared*` and installs them into the forest.

```
plugin_io          CodeGeneratorRequest / Response (wire)     plugin_io.rs
  │
descriptor         protoc subset (FQN strings, sparse features)  descriptor.rs
  │
resolved           type graph, occurrence, edition features  resolved.rs / resolve.rs / arena.rs
  │
plan               per-message catalog shape + bits + member order  field_kind.rs / plan.rs / storage.rs
  │
prepare (emit)     plan + names → syn::Item + Prepared*
                   emit.rs, emit/message.rs, emit/lazy.rs, emit/layout.rs,
                   emit/oneof.rs, emit/enumeration.rs, emit/defaults.rs
  │
forest + layout    ModuleForest → prettyprinted files  module_tree.rs
```

### Runtime layer stack

```
protoc plugin
    │  proto field → catalog type + const FIELD / BIT
    │  emits ::puroro::… (traits, Optional, errors)
    │       ::puroro_rt::… (catalog, wire helpers)
    ▼
puroro_rt::fields       SingularField<T, P, FIELD> (T includes ProtoMessage), …
    │  shared/ — MessageCommon, FieldPresence, ValueSlot,
    │            DefaultIn / DeallocateIn / ProtoEmpty
    │  wire/   — WirePayload (wire shape); EncodeType + encode_field;
    │            SingularType; RepeatedElement; MapKey;
    │            Numerical<C> / LenScalar<C> (+ NumericalType / LenCodec)
    │  singular/, repeated/, oneof/
    │  T: SingularType marker (ProtoInt32, ProtoString, … aliases)
    │  P: FieldPresence (Implicit / Explicit<BIT> / LegacyRequired<BIT> / Oneof)
    ▼
puroro_rt::encode/decode   Buf adapters, LEN framing, unknown-field helpers
    │  (DecodeError, WireType from puroro)
    ▼
puroro                  Message, Optional, errors
    ▼
protobuf-core           Varint, Tag, WireType
```

### Design goals

| Goal | Approach |
|---|---|
| Minimal generated logic | Message `impl` = thin delegates + `match` dispatch |
| One impl per pattern | Wire trait × presence marker × type marker |
| Monomorphised hot path | `const FIELD` on wrappers; `BIT` on `Explicit<BIT>` / `LegacyRequired<BIT>` |
| Stable public API | `task.title()` unchanged; internals evolve freely |

### Field independence

| Field kind | Touches other members? | Touches `_common`? |
|---|---|---|
| Singular scalar / string / bytes | No | presence ± alloc |
| Repeated | No | alloc |
| Map | No | alloc (map also owns its own `A`) |
| Nested message | No | alloc |
| Closed enum | No | presence + unknown buffer |
| Open enum (explicit) | No | presence |
| **Oneof** | **Yes** (replaces slot) | alloc |
| Unknown tags | No | unknown buffer |

`TaskLazy<A>` layout: [DESIGN.md §8](DESIGN.md#tasklaya--lazy-parse-timing). The rejected per-field `FieldCache` machine is not the implementation.

---

## 3. Implementation status

| Component | Status |
|---|---|
| `MessageCommon`, `MessageCommonBits`, `MessageCommonAlloc`, `FieldDeallocate`, `DeallocateBound` / `CloneBound`, `OneofSlot` | **Done** |
| `SingularType` + `Numerical` / `LenScalar` markers + `ProtoMessage` | **Done** |
| `NumericalType` / `LenCodec` (codec traits under Method 1 blankets) | **Done** |
| `RepeatedElement` / `RepeatedElementMerge` / `PackableRepeatedElement` / `RepeatedVecMut` | **Done** |
| `MapKey` + `MapField` (map entry wire encode/merge) | **Done** |
| `FieldPresence` (`Implicit` / `Explicit` / `LegacyRequired` / `Oneof`) | **Done** |
| `ValueSlot`, `SlotInitView` / `SlotInitMut`, `DefaultIn` / `DeallocateIn` / `ProtoEmpty` | **Done** |
| `SingularField<T, P, FIELD>`  | **Done** |
| `ProtoBool` + `BitPacked<VALUE_BIT>` (generated default) or `Inline` on `SingularField` | **Done** |
| `ValueLayout` / `Inline` / `Boxed` / `PayloadAccess` | **Done** |
| Closed-enum unknown → `DecodeError::UnknownClosedEnum` → unknown fields, `validate_required` | **Done** |
| Nested message via `ProtoMessage<M>` (sample `origin` / `assignee` / `postal`) | **Done** |
| Nested message via `SingularField<ProtoMessage<…>, …>` (repeated / fixtures) | **Done** |
| [`sample-generated`](sample-generated/) (`Task` / `TaskLazy`, `Address` / `AddressLazy`, `School`) | **Done** — hand-written `*Fields` + `Record` newtypes, matching the plugin shell |
| `Fixed*` / float / double markers on `SingularField` / `RepeatedField` (via `NumericalType`) | **Done** |
| Repeated catalog (`RepeatedField<T, E, FIELD>`) | **Done** |
| `protoc-gen-puroro` plugin I/O (`CodeGeneratorRequest` / `Response`) | **Done** |
| Descriptor decode (messages / fields / enums / oneofs / services / features subset) | **Done** (intentional subset; `default_value` and `map_entry` decoded; extensions not in IR yet) |
| Type resolve (`FileSet`, `TypeRef`, presence / occurrence) | **Done** — [`generate()`](protoc-gen-puroro/src/generate.rs) resolves the full request, then prepare / forest / layout |
| Editions features in resolve / FieldKind | **Partial** — `field_presence`, `enum_type`, `repeated_field_encoding`, `utf8_validation` resolved and emitted (`ProtoString` / `ProtoStringUnchecked`); `message_encoding=DELIMITED` / proto2 `group` emit `ProtoGroup`; JSON / naming / visibility still traps |
| Module forest + `ModuleLayout::SingleFile` | **Done** (`FileTree` deferred) |
| Empty-message emission (no fields / nested types) | **Done** — compile-tested via [`puroro-codegen-tests`](puroro-codegen-tests/) (`protoc` + plugin) |
| FieldKind IR (`plan_fields`, bit assignment, catalog kind) | **Done** — scalars / repeated / enum / oneof / map / custom defaults; synthetic `map_entry` messages planned as `FieldKind::Map` (not emitted as structs) |
| FieldKind → catalog emission (struct members, accessors, visitors) | **Done** — `NameFields<A, L>` plus newtypes `Name<A>` / `NameLazy<A>` around `puroro_rt::Record` (`forward_record!` forwards the shell traits); singular + repeated scalar / string / bytes / bool / enum / message; real oneof groups; maps; `[default = …]` markers (`mod defaults` + `SingularField` `D`); `(puroro.child_parse)` / `(puroro.message_child_parse)`; `(puroro.enum_repr)` (newtype default / native Rust `enum`, alias numbers rejected); nested message/enum decls; zero-less enums (`Type`/`Label`); official `descriptor.proto`+`plugin.proto` compile-tested. `MessageFallible` is not emitted. Typed extensions not yet |
| Service / RPC stub emission (tonic) | **Done (v1)** — `FileDescriptorProto.service` → resolve → `tonic-build` client/server modules with `::puroro::tonic::PuroroCodec`; cfg-gated by generated-crate feature `tonic`. Stubs always use `Global` (custom allocators unsupported: tonic `Default` + `Send + 'static`). `grpc_helloworld` exercises unary and server-streaming loopback under `--features tonic`. Deferred: stub/message module-name clash guard ([plan decision](.cursor/plans/service-rpc-stub-codegen.md#decision-tonic-vs-allocator-first-grpc)) |
| Allocator-aware gRPC companion (`puroro-rpc`) | **Phases 2–5 + bidi + client-streaming done** — framing, `Request`/`Response`/`Status`, type-state [`Server`](puroro-rpc/src/server.rs), open-stream [`RoutedService::call`](puroro-rpc/src/service.rs) (+ `invoke_unary` / `invoke_server_streaming` / `invoke_client_streaming` / `invoke_bidi`), buffered [`Server::handle`](puroro-rpc/src/server.rs) / [`UnaryIncoming`](puroro-rpc/src/transport.rs) mocks, codegen `{service}_rpc`, feature `h2` TCP adapter (`h2::serve_h2_connection` / `Channel::connect`, loopback tests 10–12 + bidi + client-streaming). Remaining: user docs; GAT / borrow-into-stream. |

Each successful plugin run also writes `Cargo.toml` beside `lib.rs` (`--puroro_opt=crate_name` sets the crate name, the `name` value under `[package]`; if omitted, that name is the string `generated`; `[lib] path = "lib.rs"`). `protoc` overwrites both files.

Live plugin emits eager `Name` by default; with `--puroro_opt=lazy=true` it also emits experimental `NameLazy` (each a newtype over `Record<NameFields<A, …>, …>`) via `resolved::resolve` + [`field_kind::plan_fields`](protoc-gen-puroro/src/field_kind.rs): singular / repeated / enum / message / real oneof / map / custom defaults, plus `(puroro.child_parse)` / `(puroro.message_child_parse)`. The struct bound is `A: Allocator + Clone` on the field struct and both newtypes ([DESIGN.md](DESIGN.md#why-a-clone-is-a-struct-bound)). The hand-written sample uses the same newtypes. Coverage is split across [`puroro-codegen-tests`](puroro-codegen-tests/) fixtures (`scalars`, `oneof_basic`, `map_basic`, `custom_defaults`, `utf8_validation`, `lazy_basic`, `enums_open`, `enums_closed`, `enum_aliases`, `enums_rust_enum_open`, `enums_rust_enum_closed`, …; official `descriptor.proto` / `plugin.proto` by `official_plugin`). Deliberate differences from the hand-written sample — flat module layout, short-name `use`s, omitted `@generated` headers — are documented in [§9](#9-struct-layout) / [§17.1](#171-submessage-inline-optimisation); they are not missing field features. Remaining generator gaps outside the sample surface: typed extensions, services, `FileTree` layout.

---

## Part II — Runtime catalog (`puroro_rt::fields`)

### Module layout (`puroro-rt/src/fields/`)

| Path | Contents |
|---|---|
| [`lib.rs`](puroro-rt/src/lib.rs) | Crate-root re-exports: symbols the generator names as `::puroro_rt::…` |
| [`fields.rs`](puroro-rt/src/fields.rs) | Module root (`pub(crate)`; `pub mod` only) |
| [`shared.rs`](puroro-rt/src/fields/shared.rs) | `MessageCommon<B, A, U, L = Eager>` (`lazy: L`), `LazyMessageCommon`, `MessageCommonBits`, `MessageCommonAlloc`, `DefaultIn`, `DeallocateIn`, `ProtoEmpty` |
| [`shared/field_presence.rs`](puroro-rt/src/fields/shared/field_presence.rs) | `FieldPresence` markers |
| [`shared/field_deallocate.rs`](puroro-rt/src/fields/shared/field_deallocate.rs) | `FieldDeallocate` — catalog wrappers, `deallocate(&mut self, &common)` |
| [`shared/field_inspect.rs`](puroro-rt/src/fields/shared/field_inspect.rs) | `FieldCloneIn`, encode / eq / debug / dealloc visitors |
| [`shared/slot_bound.rs`](puroro-rt/src/fields/shared/slot_bound.rs) | `DeallocateBound` / `CloneBound` — extracted slot |
| [`shared/slot_init.rs`](puroro-rt/src/fields/shared/slot_init.rs) | `SlotInitView` / `SlotInitMut` init-state handles |
| [`shared/value_slot.rs`](puroro-rt/src/fields/shared/value_slot.rs) | `ValueSlot` / `ValueSlotRefAccess` / `ValueSlotMutAccess` |
| [`wire.rs`](puroro-rt/src/fields/wire.rs) | Wire-family re-exports |
| [`wire/encode_type.rs`](puroro-rt/src/fields/wire/encode_type.rs) | `EncodeType` + `encode_field` / `encoded_len_field` (tagged framing) |
| [`wire/wire_payload.rs`](puroro-rt/src/fields/wire/wire_payload.rs) | `WirePayload` / `CopyWirePayload` (Varint / Fixed32 / Fixed64 / Len bodies) |
| [`wire/singular_type.rs`](puroro-rt/src/fields/wire/singular_type.rs) | `SingularType` marker + `PayloadAccess` (`Slot` / `Mut` / `Written` for inline) |
| [`shared/value_layout.rs`](puroro-rt/src/fields/shared/value_layout.rs) | `ValueLayout` (`Slot` / `Mut`), `Inline`, `Boxed`, `BitPacked`, `InlineOrHeap` |
| [`wire/repeated_element.rs`](puroro-rt/src/fields/wire/repeated_element.rs) | `RepeatedElement` / `RepeatedElementMerge` (`Element` for repeated buffers) |
| [`wire/wire_or_sso.rs`](puroro-rt/src/fields/wire/wire_or_sso.rs) | `WireOrSso` / `WireOrSsoKind` — owned lazy singular string / bytes span vs SSO |
| [`wire/span_only.rs`](puroro-rt/src/fields/wire/span_only.rs) | `SpanOnly` — borrowed / no-cache lazy LEN slot (`WireSpan` only) |
| [`wire/lazy_len.rs`](puroro-rt/src/fields/wire/lazy_len.rs) | `LazyLenStore` / `LazyStringGet` / `LazyBytesGet` — ingest + get policies |
| [`wire/proto_ref_ops.rs`](puroro-rt/src/fields/wire/proto_ref_ops.rs) | `PartialEq` / `Debug` for `EncodeType::View` without `A: 'static` |
| [`wire/proto_message.rs`](puroro-rt/src/fields/wire/proto_message.rs) | `ProtoMessage` (slot = `M` or `UnmanagedBox<M>`, `View = &M`) |
| [`wire/numerical.rs`](puroro-rt/src/fields/wire/numerical.rs) | `Numerical<C>`, `NumericalType` codecs, `ProtoInt32` / … / fixed / `ProtoEnum` + enum kind traits |
| [`wire/len.rs`](puroro-rt/src/fields/wire/len.rs) | `LenScalar<C>`, `LenCodec`, `ProtoString`, `ProtoBytes` |
| [`wire/sso_buf.rs`](puroro-rt/src/fields/wire/sso_buf.rs) | Shared 3-word untagged SSO union (`SsoBuf`) |
| [`wire/sso_string.rs`](puroro-rt/src/fields/wire/sso_string.rs) | `SsoString` / `SsoStringMut` |
| [`wire/sso_bytes.rs`](puroro-rt/src/fields/wire/sso_bytes.rs) | `SsoBytes` / `SsoBytesMut` |
| [`singular.rs`](puroro-rt/src/fields/singular.rs) | Singular field re-exports |
| [`singular/field.rs`](puroro-rt/src/fields/singular/field.rs) | `SingularField` — `T: SingularType`, stores `L::Slot`; lazy numerics use `merge_scanned` |
| [`repeated.rs`](puroro-rt/src/fields/repeated.rs) | Repeated field re-exports |
| [`repeated/encoding.rs`](puroro-rt/src/fields/repeated/encoding.rs) | `Packed` / `Expanded` (`RepeatedEncoding`) |
| [`repeated/field.rs`](puroro-rt/src/fields/repeated/field.rs) | `RepeatedField` — `T: RepeatedElement`; eager `RepeatedReady` / lazy `RepeatedSpans`; numeric `merge_scanned` |
| [`repeated/container.rs`](puroro-rt/src/fields/repeated/container.rs) | Repeated mut container helpers |
| [`map.rs`](puroro-rt/src/fields/map.rs) | Map field re-exports; `MapKey: RepeatedElement` |
| [`map/entry.rs`](puroro-rt/src/fields/map/entry.rs) | Map-entry wire encode / decode (`key=1`, `value=2`) |
| [`map/field.rs`](puroro-rt/src/fields/map/field.rs) | `MapField` — `K: MapKey`, `V: RepeatedElement`; eager `MapReady` / lazy `MapSpans`; owns `HashMap` of elements |
| [`oneof.rs`](puroro-rt/src/fields/oneof.rs) | `OneofSlot` / `OneofGroup` / `after_deallocate` |
| [`oneof_variant.rs`](puroro-rt/src/fields/oneof_variant.rs) | `OneofVariant` payload helpers |
| [`message_encode.rs`](puroro-rt/src/message_encode.rs) | `MessageEncode` / `EncodeCtx` / `encode_message` |
| [`message_merge.rs`](puroro-rt/src/message_merge.rs) | `MessageMerge` / `merge_message` |
| [`decode.rs`](puroro-rt/src/decode.rs) | Tag / skip / unknown-field helpers |
| [`decode/lazy_scan.rs`](puroro-rt/src/decode/lazy_scan.rs) | `Eager` / `Lazy<A, P>` / `MessageScan` / `LazyScan` / `LazyMessage` / `open` |
| [`decode/wire_buf.rs`](puroro-rt/src/decode/wire_buf.rs) | `WireBuf` / `WireAppend` (`Bytes`, `&[u8]`) |
| [`decode/record.rs`](puroro-rt/src/decode/record.rs) | `RecordScanner` / `ScannedRecord` / `ScannedValue` (numerics use catalog `merge_scanned`) |
| [`decode/varint.rs`](puroro-rt/src/decode/varint.rs) | Pluggable `VarintDecoder` / chunked varint scan. `decode_varint_with_raw()` is the production read; `decode_varint()` calls it and drops the wire bytes |

The table above is the `fields/` catalog plus the encode/decode modules that generated messages call. Lazy ingest behaviour is specified in [DESIGN.md §8](DESIGN.md#tasklaya--lazy-parse-timing) and locked in [`.cursor/plans/lazy-decoder.md`](.cursor/plans/lazy-decoder.md); Parts II–IV below describe the **eager** catalog path unless noted.

---

## 4. Shared infrastructure

[`MessageCommon<B, A, U = UnknownFields<A>, L = Eager>`](puroro-rt/src/fields/shared.rs) — one per generated message (owned or inlined). It is **not** shared with inlined children; each child is a full `M` with its own common. A parent-`Window` + child-`Body` design (`SharedMessage` / `*Bound` / `*View`) was tried and **taken down** — see [§17.1](#171-submessage-inline-optimisation). Lazy messages use [`LazyMessageCommon`](puroro-rt/src/fields/shared.rs) (`L = Lazy<A>`).

| Member | Role |
|---|---|
| `bits: B` | `BitArray<[u8; N], Lsb0>` **common bits** (eager) or [`InteriorBitArray`](puroro-rt/src/fields/shared.rs) (lazy): EXPLICIT / LEGACY_REQUIRED presence, packed bool values, string / bytes SSO heap-arm bits, and lazy `WireOrSso` kind bits |
| `unknown_fields: ManuallyDrop<U>` | [`UnknownStore`](puroro-rt/src/unknown_fields.rs). Default `U = UnknownFields<A>`: empty ≈ 1 word; first use allocates this message’s wire blob. [`DiscardUnknowns`](puroro-rt/src/unknown_fields.rs) and [`RejectUnknowns`](puroro-rt/src/unknown_fields.rs) are ZSTs (omit the word). Reject fails decode on an unrecognized tag. Public iterator parses `U::as_bytes()`. Generated / sample messages bake `U` into `Foo<A>` (`impl<A>` only). Lazy preserve `Message::unknown_fields()` parses `_wire` spans (not the store). Discard and reject stay empty and omit those records on encode. Reject still fails the lazy scan of that message. A lazy parent does not scan a nested reject child at ingest; infallible encode of the deferred child omits the tag |
| `alloc: A` | The single canonical allocator instance; cloned (by value) into every field operation that (de)allocates |
| `lazy: L` | [`Eager`](puroro-rt/src/decode/lazy_scan.rs) (ZST) or [`Lazy<A, P>`](puroro-rt/src/decode/lazy_scan.rs) (`LazyScan` island buffer / leftover; `P: LazyProfile`, `P::Buf: WireBuf`) |

Field catalog methods take `&MessageCommon` / `&mut MessageCommon`, not `&Task`, so wrappers stay decoupled from the parent message type.

[`FieldDeallocate`](puroro-rt/src/fields/shared/field_deallocate.rs) — every catalog field (and [`OneofSlot`](puroro-rt/src/fields/oneof.rs)) implements `deallocate(&mut self, common: &MessageCommon<…>)`. Generated message `Drop` calls this on **each direct child** with the same shape. Copy / bit-packed fields are no-ops. Oneof **variants** are released inside the group's deallocate via [`OneofDeallocate`](puroro-rt/src/fields/oneof.rs) (`deallocate(self, common)`), which forwards to the same field `deallocate(common)`. Switching the active variant from [`OneofSlotMut`](puroro-rt/src/fields/oneof.rs) then runs [`OneofGroup::after_deallocate`](puroro-rt/src/fields/oneof.rs), which clears **every** bit the group owns (not a per-case match; do not zero neighbouring non-oneof bits such as `done` / `flag`). `Drop` does not call `after_deallocate` (the whole common is going away).

[`DeallocateBound`](puroro-rt/src/fields/shared/slot_bound.rs) / [`CloneBound`](puroro-rt/src/fields/shared/slot_bound.rs) — teardown / deep-copy of an **extracted** slot value (`take_value`), not of a catalog wrapper. `Cx` is a method parameter so [`Inline`](puroro-rt/src/fields/shared/value_layout.rs) can require `Slot: DeallocateBound<A>` while [`InlineOrHeap`](puroro-rt/src/fields/shared/value_layout.rs) does not (SSO arm selection is `HEAP_BIT`). Owned nested messages use [`impl_owned_slot_bounds`](puroro-rt/src/fields/shared/slot_bound.rs) (`DeallocateIn` / `CloneIn`). There is no blanket over `DeallocateIn`.

[`MessageCommonBits`](puroro-rt/src/fields/shared.rs) / [`MessageCommonAlloc`](puroro-rt/src/fields/shared.rs) — catalog bounds on the common context (not on the bit-storage type). Common bits cover EXPLICIT / LEGACY_REQUIRED **presence**, packed **bool values**, and string / bytes **SSO heap-arm** bits. `MessageCommon` implements both; inherent `is_bit_set` / `set_bit` / `bit_mut` forward to `MessageCommonBits` (`bit_mut` returns bitvec's `BitRef<'_, Mut, u8, Lsb0>`). Generated messages store `BitArray<[u8; N], Lsb0>` in `_common.bits` with no per-message newtype.

[`ValueSlot<T>`](puroro-rt/src/fields/shared/value_slot.rs) — singular **slot** storage behind a GAT on [`FieldPresence`](puroro-rt/src/fields/shared/field_presence.rs): always-initialized `T` for `Implicit` / `Oneof`; `MaybeUninit<T>` for `Explicit` / `LegacyRequired`; `Option<T>` for `Message` (pointer presence). Here `T` is [`ValueLayout::Slot`](puroro-rt/src/fields/shared/value_layout.rs) (bare `i32` / `()`, [`SsoString`](puroro-rt/src/fields/wire/sso_string.rs) / [`SsoBytes`](puroro-rt/src/fields/wire/sso_bytes.rs), heap `UnmanagedString` / `UnmanagedVec`, nested `M` for inlined messages, or `UnmanagedBox<M, A>` for boxed messages). Construction uses [`DefaultIn<A>`](puroro-rt/src/fields/shared.rs). Drop / clone extract a live payload via `take_value` / `get_value` / `from_optional`; [`ValueLayout`](puroro-rt/src/fields/shared/value_layout.rs) frees it ([`DeallocateBound`](puroro-rt/src/fields/shared/slot_bound.rs) for inline slots whose bits live on `common`, `DeallocateIn` for boxed `UnmanagedBox`, heap bit + SSO `deallocate` for SSO) and [`ValueLayoutClone`](puroro-rt/src/fields/shared/value_layout.rs) deep-copies it. Reads and mutation go through short-lived views: `slot.with(init, common)` → [`ValueSlotRefAccess`](puroro-rt/src/fields/shared/value_slot.rs) / `slot.with_mut(init, common)` → [`ValueSlotMutAccess`](puroro-rt/src/fields/shared/value_slot.rs) (`get` / `get_mut` / `replace` / `take_clear`). Init markers ([`AlwaysInitialized`](puroro-rt/src/fields/shared/slot_init.rs) / [`BitInit`](puroro-rt/src/fields/shared/slot_init.rs)) are borrow-free; they read/update state through the passed [`MessageCommon`](puroro-rt/src/fields/shared.rs). Slot payloads use [`AddressableSlot`](puroro-rt/src/fields/shared/value_slot.rs); logical bool values are read/written via [`SingularType`](puroro-rt/src/fields/wire/singular_type.rs) against `_common.bits`. Singular IMPLICIT omit goes through [`ValueLayout::is_proto_empty`](puroro-rt/src/fields/shared/value_layout.rs).

[`SingularField::bind`](puroro-rt/src/fields/singular/field.rs) / [`bind_mut`](puroro-rt/src/fields/singular/field.rs) — inherent MessageCommon binding → [`SingularFieldRef`](puroro-rt/src/fields/singular/field.rs) / [`SingularFieldMut`](puroro-rt/src/fields/singular/field.rs). Repeated fields and [`OneofSlot`](puroro-rt/src/fields/oneof.rs) use the same inherent `bind` / `bind_mut` call shape. Getter / `_mut` payload types are [`EncodeType::View`](puroro-rt/src/fields/wire/encode_type.rs) / [`ValueLayout::Mut`](puroro-rt/src/fields/shared/value_layout.rs).

---

## 5. Wire encoding traits

Encode responsibilities are layered (omit stays at the catalog):

```text
Message encode
  → FieldEncode / OneofEncodable   (omit / empty / oneof match)
       → encode_field / encoded_len_field   (tag + untagged wire body)
            → EncodeType                   (proto type → complete wire body)
                 → WirePayload             (wire shape: Varint / Fixed32 / Fixed64 / Len)
```

Packed repeated fields concatenate scalar [`NumericalType`](puroro-rt/src/fields/wire/numerical.rs) /
[`EncodeType`](puroro-rt/src/fields/wire/encode_type.rs) bodies (via
[`PackableRepeatedElement`](puroro-rt/src/fields/wire/repeated_element.rs)), then wrap once with
Len framing in the repeated encoder (not via per-element `Len` `WirePayload`).

One marker + trait per protobuf **type** (e.g. `int32`, `string`). Wire-shape read/write lives on
[`WirePayload`](puroro-rt/src/fields/wire/wire_payload.rs). Semantic conversions delegate to
**`protobuf-core`** (`puroro-rt` does not reimplement zigzag/varint).

### Wire shape ([`wire/wire_payload.rs`](puroro-rt/src/fields/wire/wire_payload.rs))

[`WirePayload`](puroro-rt/src/fields/wire/wire_payload.rs) is the complete **tag-free** body for a
**wire type** (`Varint` / `Int32` / `Int64` / `Len`). `Len` encode (length varint + content) lives on
[`EncodeType`](puroro-rt/src/fields/wire/encode_type.rs) for string / bytes / message; this module
keeps owned [`LenPayload`](puroro-rt/src/fields/wire/wire_payload.rs) for decode. Copy numericals also
implement [`CopyWirePayload`](puroro-rt/src/fields/wire/wire_payload.rs) (`decode` without an
allocator, `decode_body` for packed inners, plus `from_scanned` so lazy apply can skip a rematch).

### Proto-type encode + tagged framing ([`wire/encode_type.rs`](puroro-rt/src/fields/wire/encode_type.rs))

[`EncodeType`](puroro-rt/src/fields/wire/encode_type.rs) is implemented by proto **type** markers
(`ProtoInt32`, `ProtoString`, `ProtoMessage<M>`, …). `View` is both the singular getter view and the
tagged-encode input, and is always `Copy`. `payload_len` / `encode_payload` emit the complete
untagged wire body (for `Len`: length + content; numericals via [`WirePayload`](puroro-rt/src/fields/wire/wire_payload.rs)).
Free helpers [`encode_field`](puroro-rt/src/fields/wire/encode_type.rs) /
[`encoded_len_field`](puroro-rt/src/fields/wire/encode_type.rs) add only the tag — they do **not**
apply presence omit. [`SingularType`](puroro-rt/src/fields/wire/singular_type.rs) extends
`EncodeType` as a singular-type marker (no storage GATs). Slot / mutator types
live on [`ValueLayout`](puroro-rt/src/fields/shared/value_layout.rs);
[`PayloadAccess`](puroro-rt/src/fields/wire/singular_type.rs) supplies the inline
`Slot` / `Mut` / `Written` that `Inline` aliases.

### Singular field type markers ([`wire/singular_type.rs`](puroro-rt/src/fields/wire/singular_type.rs))

[`SingularType`](puroro-rt/src/fields/wire/singular_type.rs) is the trait consumed by [`SingularField`](puroro-rt/src/fields/singular/field.rs) (including nested messages via [`ProtoMessage`](puroro-rt/src/fields/wire/proto_message.rs)). Markers are **allocator-free**; physical storage / views are GATs over `A`. Singular slots use bare wire values (`i32`, `()`, …) / `SsoString` / `SsoBytes` (singular string / bytes) / `UnmanagedString` (repeated string) / nested `M` ([`Inline`](puroro-rt/src/fields/shared/value_layout.rs)) or `UnmanagedBox<M, A>` ([`Boxed`](puroro-rt/src/fields/shared/value_layout.rs)):

```rust
pub trait SingularType: EncodeType {}
// Getter view = EncodeType::View
// PayloadAccess: Slot / Mut / Written + get / with_mut / write / clear / merge
// ValueLayout<T, A>: Slot / Mut (Inline aliases PayloadAccess; Boxed / BitPacked / InlineOrHeap choose their own)
// SingularField::FieldEncode calls encode_field after FieldPresence::should_emit
// Repeated / map use RepeatedElement: EncodeType (not SingularType)
```

Singular wire decode is **merge-into only** (`PayloadAccess::merge` / `BitPacked::merge`). There is no `SingularType::decode → Written`; nested messages merge into the present child via `Message::merge_from`.

Singular / oneof `bool` uses allocator-free [`ProtoBool`](puroro-rt/src/fields/wire/numerical.rs) plus [`BitPacked<VALUE_BIT>`](puroro-rt/src/fields/shared/value_layout.rs) as the field's [`ValueLayout`](puroro-rt/src/fields/shared/value_layout.rs) (orthogonal to presence `P`). Inline payloads use default `L = Inline` via [`PayloadAccess`](puroro-rt/src/fields/wire/singular_type.rs). Allocator `A` lives on [`SingularField`](puroro-rt/src/fields/singular/field.rs) / [`RepeatedField`](puroro-rt/src/fields/repeated/field.rs). Slot construction uses [`DefaultIn<A>`](puroro-rt/src/fields/shared.rs) (allocator as a **trait parameter**, not an associated type), so bare `i32` / `()` work without slot newtypes. Inline payload teardown uses [`DeallocateIn<A>`](puroro-rt/src/fields/shared.rs); SSO teardown uses the heap bit.

### Repeated elements (`RepeatedElement`)

[`RepeatedElement`](puroro-rt/src/fields/wire/repeated_element.rs) extends [`EncodeType`](puroro-rt/src/fields/wire/encode_type.rs) (not [`SingularType`](puroro-rt/src/fields/wire/singular_type.rs)) with GAT `Element<A>`, [`wire_view`](puroro-rt/src/fields/wire/repeated_element.rs) (`Element` → `View`), and deallocate. Dual-use markers implement both `SingularType` and `RepeatedElement`. Expanded / map-entry tagged encode call `encode_field(T::wire_view(elem), …)`. Decode / merge live on [`RepeatedElementMerge<A>`](puroro-rt/src/fields/wire/repeated_element.rs) so nested messages can require `M: Message<Alloc = A>`. That trait also provides `default_element` / `decode_element` (singular occurrence; packed `Len` rejected) for map-entry interiors. Singular fields store `Slot<A>`; repeated fields store `Element<A>` (not always the same — nested-message repeated uses `Element = M`; singular `ProtoMessage` uses `Slot = M` when inlined and `Slot = UnmanagedBox<M, A>` when boxed).

| Marker | `Element<A>` | Packable | Public mutation |
|---|---|---|---|
| Addressable varint / enum / fixed | `NumericalType::NativeType` (`i32`, …) | yes (`PackableRepeatedElement`) | `values_mut` → `RepeatedVecMut` |
| `ProtoString` / `ProtoBytes` | `UnmanagedString<A>` / `UnmanagedVec<u8, A>` | no | `container_mut` → `RepeatedElementsMut` (`push` then fill) |
| `ProtoMessage<M>` | `M` (inline; use site `M::Alloc = A`) | no | `values_mut` → `RepeatedVecMut` |
| `ProtoBool` | `bool` (plain; not `BitPacked`) | yes (`PackableRepeatedElement`) | `values_mut` → `RepeatedVecMut` |

[`MapKey`](puroro-rt/src/fields/map.rs) is an empty marker over `RepeatedElement` restricted to valid protobuf map keys (integrals / `bool` / `string`). Map **values** use `RepeatedElement` directly (anything except another map).

### Numerical / LEN Method 1 markers

Public codegen uses aliases such as [`ProtoInt32`](puroro-rt/src/fields/wire/numerical.rs) /
[`ProtoString`](puroro-rt/src/fields/wire/len.rs). Internally these are
[`Numerical`](puroro-rt/src/fields/wire/numerical.rs)`<C>` /
[`LenScalar`](puroro-rt/src/fields/wire/len.rs)`<C>` over codec traits
[`NumericalType`](puroro-rt/src/fields/wire/numerical.rs) /
[`LenCodec`](puroro-rt/src/fields/wire/len.rs) (blankets on the wrappers, not on each alias).
`Numerical` / `LenScalar` / codecs are `pub` for coherence but **not** crate-root re-exported.

[`NumericalType`](puroro-rt/src/fields/wire/numerical.rs) maps `NativeType` ↔
[`CopyWirePayload`](puroro-rt/src/fields/wire/wire_payload.rs) via `to_wire_body` /
`from_wire_body` (lazy apply uses `from_scanned` then `from_wire_body`). `NativeType` is the **logical** copy value for encode/decode and field
get/set — not a storage contract. Inline singular storage (`AddressableSlot`,
`Slot = NativeType` for addressable markers) lives on
[`PayloadAccess`](puroro-rt/src/fields/wire/singular_type.rs); singular
[`ProtoBool`](puroro-rt/src/fields/wire/numerical.rs) uses that path with
[`Inline`](puroro-rt/src/fields/shared/value_layout.rs) (`Slot = bool`) or
[`BitPacked`](puroro-rt/src/fields/shared/value_layout.rs) (`Slot = ()`; generated default).
Tagged encode / packed repeated merge live on blankets over `Numerical<C>` /
`LenScalar<C>` (`EncodeType`, `RepeatedElementMerge`, `PackableRepeatedElement`).

| Helper | Wire | Markers | Status |
|---|---|---|---|
| `WirePayload` | VARINT / I32 / I64 / LEN | [`wire/wire_payload.rs`](puroro-rt/src/fields/wire/wire_payload.rs) | **Done** |
| `Numerical` + `NumericalType` | VARINT / I32 / I64 | `ProtoInt32`, …, bool, enums, fixed ([`wire/numerical.rs`](puroro-rt/src/fields/wire/numerical.rs)) | **Done** |
| `EncodeType` (blanket) | same | via `Numerical` / `LenScalar` | **Done** |
| `LenScalar` + `LenCodec` | LEN | `ProtoString`, `ProtoBytes` ([`wire/len.rs`](puroro-rt/src/fields/wire/len.rs)) | **Done** |
| Fixed (via `Numerical`) | I32 / I64 | `ProtoFixed*` / `ProtoFloat` / `ProtoDouble` | **Done** |

Float [`ProtoEmpty`](puroro-rt/src/fields/shared.rs) uses Rust `== 0.0` (`-0.0` is empty; `NaN` is non-empty).

Rust payload type alone does **not** identify protobuf encoding (`i32` can be int32 or sint32). Distinct type aliases (`ProtoInt32` vs `ProtoSInt32`) are the source of truth.

---

## 6. Presence policy

[`FieldPresence`](puroro-rt/src/fields/shared/field_presence.rs) — ZST markers composed into singular wrappers as type param `P`:

| Method / GAT | Role |
|---|---|
| `ValueSlot<T>` | `T` for `Implicit` / `Oneof`; `MaybeUninit<T>` for `Explicit` / `LegacyRequired` |
| `slot_init_mut` / `slot_init_view` | Borrow-free init markers for [`ValueSlot`](puroro-rt/src/fields/shared/value_slot.rs) |
| `should_emit(common, is_payload_empty)` | Encode omit rule |
| `is_set(common, is_payload_empty)` | `Optional::is_set` / presence checks |
| `payload_is_empty(slot)` | Empty / type-zero check via `ProtoEmpty` (`Implicit` only) |

| Marker | Encode | Slot init | Bitfield | Accessors |
|---|---|---|---|---|
| `Implicit` | Omit when payload empty / type-zero | Always initialized | No-op | `value()` |
| `Explicit<BIT>` | Omit when bit unset | Lazy via `with_mut(...).get_mut()` | Set on `set` / `merge` / `value_mut` | `optional`, `clear` |
| `LegacyRequired<BIT>` | Same as `Explicit` | Same as `Explicit` | Same as `Explicit` | Same + `validate_required` |
| `Oneof` | Always emit when variant active | Always initialized | No-op (slot tracks presence) | `value()` / `value_mut()` |

[`RequiredFieldPresence`](puroro-rt/src/fields/shared/field_presence.rs) adds `validate_present` for `LegacyRequired`.

`BIT` is a **const generic on the marker type** (`Explicit<3>`, `LegacyRequired<1>`, …), not a runtime parameter to `bind`.

---

## 7. Field wrappers

**“Singular” means non-repeated** — both presence-tracked (“optional” / `EXPLICIT`) and non-presence-tracked (`IMPLICIT`) fields. It is *not* limited to proto `optional`. Cardinality is singular vs repeated; presence is a separate axis (`FieldPresence`).

Varint and LEN singular scalars share one wrapper, parametrised by [`SingularType`](puroro-rt/src/fields/wire/singular_type.rs) `T`, presence `P`, and allocator `A`. `FIELD: u32` is a **struct** const generic; `BIT` lives on `Explicit<BIT>` / `LegacyRequired<BIT>`. Markers (`ProtoString`, `ProtoInt32`, …) are allocator-free; `A` sits on the field wrapper. Nested messages use the same wrapper with [`ProtoMessage<M>`](puroro-rt/src/fields/wire/proto_message.rs): boxed `SingularField<ProtoMessage<M>, Message, FIELD, A, Boxed>` (`Slot = UnmanagedBox<M, A>`); inlined singular `SingularField<ProtoMessage<M>, Explicit<BIT>, FIELD, A>` (`Slot = M`); inlined oneof `SingularField<ProtoMessage<M>, Oneof, FIELD, A>` (`Slot = M`). Catalog `View` / `Mut` are `&M` / `&mut M`.

| Wrapper | Module | Params | Aliases (ergonomics) |
|---|---|---|---|
| `SingularField<T, P, FIELD, A, L, D>` | [`singular/field.rs`](puroro-rt/src/fields/singular/field.rs) | `T: SingularType`, `L: ValueLayout<T, A>` (default `Inline`), stores `P::ValueSlot<L::Slot>` | — |
| `SingularField<ProtoBool, P, FIELD, A, BitPacked<VALUE_BIT>>` | same | `Slot = ()`; value at `VALUE_BIT` via layout | — |
| `SingularField<ProtoMessage<M>, Message, FIELD, A, Boxed>` | same | `Slot = UnmanagedBox<M, A>`; `View = &M` | boxed singular (`Task.assignee`, fixtures) |
| `SingularField<ProtoMessage<M>, Explicit<BIT>, FIELD, A>` | same | `Slot = M`; presence bit + `MaybeUninit<M>` | inlined singular (`Task.origin`) |
| `SingularField<ProtoMessage<M>, Oneof, FIELD, A, Boxed>` | same | always-present `UnmanagedBox<M, A>` | boxed oneof message variant |
| `SingularField<ProtoMessage<M>, Oneof, FIELD, A>` | same | always-present `M` | inlined oneof (`notification.postal`) |
| `RepeatedField<T, E, FIELD, A>` | [`repeated/field.rs`](puroro-rt/src/fields/repeated/field.rs) | `T: RepeatedElement`, `E: RepeatedEncoding<T, A>`, stores `T::Element<A>` | — |
| `MapField<K, V, FIELD, A>` | [`map/field.rs`](puroro-rt/src/fields/map/field.rs) | `K: MapKey`, `V: RepeatedElement`, stores `HashMap<K::Element, V::Element, A>` | — |
| `OneofSlot<E>` | [`oneof.rs`](puroro-rt/src/fields/oneof.rs) | mutually exclusive variants | — |

**Closed enum:** `SingularField<ProtoEnum<E, Closed>, Explicit, FIELD>::bind(…).merge(…)` — `decode` yields `UnknownClosedEnum { raw }`, which `merge` diverts → `unknown_fields`, bit not set.

**LEGACY_REQUIRED:** `SingularField<…, LegacyRequired<BIT>, FIELD>::validate_required`.

Adding a singular wire type = one new codec + `Numerical` / `LenScalar` alias (blankets already cover `SingularType` / `EncodeType`). Adding a presence mode = one new `FieldPresence` impl.

---

## 8. Proto field → catalog mapping

| Proto field | Generated member type |
|---|---|
| `IMPLICIT int32` | `SingularField<ProtoInt32, Implicit, FIELD, A>` |
| `EXPLICIT int32` | `SingularField<ProtoInt32, Explicit<BIT>, FIELD, A>` |
| `EXPLICIT int32` + `[default = N]` | `SingularField<ProtoInt32, Explicit<BIT>, FIELD, A, Inline, D>` (`D: HasDefault`) |
| `IMPLICIT sint32` | `SingularField<ProtoSInt32, Implicit, FIELD, A>` |
| `IMPLICIT bool` | `SingularField<ProtoBool, Implicit, FIELD, A, BitPacked<VALUE_BIT>>` |
| `EXPLICIT bool` | `SingularField<ProtoBool, Explicit<PRESENCE_BIT>, FIELD, A, BitPacked<VALUE_BIT>>` |
| `LEGACY_REQUIRED bool` | `SingularField<ProtoBool, LegacyRequired<PRESENCE_BIT>, FIELD, A, BitPacked<VALUE_BIT>>` |
| oneof `bool` | `SingularField<ProtoBool, Oneof, FIELD, A, BitPacked<VALUE_BIT>>` inside the oneof storage enum |
| `IMPLICIT open enum` | `SingularField<ProtoEnum<E, Open>, Implicit, FIELD, A>` |
| `EXPLICIT closed enum` | `SingularField<ProtoEnum<E, Closed>, Explicit<BIT>, FIELD, A>` (same `.merge`) |
| `IMPLICIT string` | `SingularField<ProtoString, Implicit, FIELD, A, InlineOrHeap<SSO_BIT>>` (`VERIFY`) |
| `IMPLICIT string` + `utf8_validation=NONE` | `SingularField<ProtoStringUnchecked, Implicit, FIELD, A, InlineOrHeap<SSO_BIT>>` (bytes views / `BytesMut`) |
| `EXPLICIT string` | `SingularField<ProtoString, Explicit<BIT>, FIELD, A, InlineOrHeap<SSO_BIT>>` |
| `LEGACY_REQUIRED string` | `SingularField<ProtoString, LegacyRequired<BIT>, FIELD, A, InlineOrHeap<SSO_BIT>>` |
| `IMPLICIT` / `EXPLICIT bytes` | `SingularField<ProtoBytes, P, FIELD, A, InlineOrHeap<SSO_BIT>>` |
| `EXPLICIT fixed32` | `SingularField<ProtoFixed32, Explicit<BIT>, FIELD, A>` |
| `EXPLICIT float` / `double` | `SingularField<ProtoFloat, …, A>` / `SingularField<ProtoDouble, …, A>` |
| `repeated int32 PACKED` | `RepeatedField<ProtoInt32, Packed, FIELD, A>` |
| `repeated fixed32` / `double` PACKED | `RepeatedField<ProtoFixed32, Packed, FIELD, A>` / `RepeatedField<ProtoDouble, Packed, FIELD, A>` |
| `repeated int32 EXPANDED` | `RepeatedField<ProtoInt32, Expanded, FIELD, A>` |
| `repeated string` | `RepeatedField<ProtoString, Expanded, FIELD, A>` (`VERIFY`; `NONE` uses `ProtoStringUnchecked` + `RepeatedBytesMut`) |
| `repeated bytes` | `RepeatedField<ProtoBytes, Expanded, FIELD, A>` |
| `map<string, int32>` | `MapField<ProtoString, ProtoInt32, FIELD, A>` |
| `map<int32, Address>` | `MapField<ProtoInt32, ProtoMessage<Address<A>>, FIELD, A>` |
| nested message (boxed) | `SingularField<ProtoMessage<M>, Message, FIELD, A, Boxed>` (sample `Task.assignee` is `M = AddressLazy<A>`) |
| nested message (inlined) | `SingularField<ProtoMessage<M>, Explicit<BIT>, FIELD, A>` (`Slot = M`; sample `Task.origin`) |
| oneof nested message (inlined) | `SingularField<ProtoMessage<M>, Oneof, FIELD, A>` (sample `notification.postal`) |
| `oneof` | `OneofSlot<E>` — not a singular catalog entry |

Full singular signature: `SingularField<T, P, FIELD, A, L = Inline, D = ProtoDefault>`.

The rows above are the **eager** layouts. On `NameLazy`, companion [`Layout`](protoc-gen-puroro/src/emit/layout.rs) associated types swap LEN / repeated / map slots: singular string / bytes use `P::StringLen` / `P::BytesLen` (`Owned` → `WireOrSso<KIND>` with 2-bit kind on the common bits; `Borrowed` → `SpanOnly`, which ignores `KIND`) instead of `InlineOrHeap<SSO_BIT>`; repeated LEN uses `RepeatedSpans`; maps use `MapSpans`. Numericals / enums / bools keep the eager catalog slots. Pinned children (`(puroro.child_parse) = LAZY`) are a concrete type on both messages (sample `assignee` is `ProtoMessage<AddressLazy<A>>`).

---

## Part III — Generated message

## 9. Struct layout

```rust
pub(crate) struct TaskFields<A: Allocator + Clone = Global, L: task::Layout<A> = Eager> {
    title: SingularField<ProtoString, Explicit<{ BIT_TITLE }>, { FIELD_TITLE }, A, L::TitleLen>,
    score: SingularField<ProtoInt32, Implicit, { FIELD_SCORE }, A>,
    // … remaining slots, then:
    _layout: PhantomData<(A, L)>,
}

pub struct Task<A: Allocator + Clone = Global> {
    record: puroro_rt::Record<TaskFields<A, Eager>, A, Eager, UnknownFields<A>>,
}
pub struct TaskLazy<A: Allocator + Clone = Global, P: LazyProfile = Owned> {
    record: puroro_rt::Record<TaskFields<A, Lazy<A, P>>, A, Lazy<A, P>, UnknownFields<A>>,
}
```

The sample and plugin both use that shell (`P` default `Owned`). `Clone`, `Drop`, `Message`, and the other shell traits are implemented once on `Record` and forwarded by `puroro_rt::forward_record!` (`Message` / `new` require `P::Buf: WireAppend`). Getters stay inherent on `Task` / `TaskLazy`. Eager getters, lazy numeric getters, and lazy message getters call `self.record.field::<{FIELD}>()` / `field_mut::<{FIELD}>()`. That projects `TaskFields` through [`HasField`](puroro-rt/src/fields/slot_index.rs) and binds `record.common`. Lazy string / bytes getters call `profile_str` / `profile_bytes` (`Owned` → `WireOrSso` promote, `Borrowed` → `SpanOnly` peek). Map message values materialise as `NameLazy<A>` (`Owned`), not `NameLazy<A, P>`. A lazy repeated span calls `RepeatedField::bind(wire, common)`, and a lazy map calls `MapField::bind(wire, common)`. `Record` does not implement `HasField`. `TaskFields` is `pub(crate)`. Decode still receives `fields` and `common` as separate arguments.

Plugin output keeps `record` private because the getters live in the same module. The sample splits lazy getters into `*/lazy.rs`, so its `record` is `pub(crate)`. The oneof group slot (`notification`) is also `pub(crate)` there: a group is not one field number, so the lazy `notification()` case read names the slot. `School`, `Student`, and `Marker` are eager-only (`forward_record!(eager …)`, no `*Lazy` alias). `task::MessageFallible` is sample-only.

`Record` owns `common` and calls `EagerRecordFields::visit_fields` / `RecordFields::visit_mut`. Snippets below that write `common` are that state, not a field of `Task`.

Every generated message struct is `A: Allocator + Clone` (eager and lazy). Why that bound is on the struct — owned `A` by value, lazy [`WireBuf`](puroro-rt/src/decode/wire_buf.rs) handles, and a uniform bound so callers do not observe laziness — is [DESIGN.md](DESIGN.md#why-a-clone-is-a-struct-bound). `Record`'s `Drop` frees the unknown store and walks field slots through `RecordFields::visit_mut`. Heap payloads use `unmanaged` types parameterized by `A` plus `PhantomData<A>` (no allocator *instance* in the field, except maps — see below). Protobuf markers are allocator-free; field wrappers carry `A` so slots/`DefaultIn<A>` / `DeallocateIn<A>` associate against `MessageCommon<B, A>`. Singular `bool` uses `SingularField<ProtoBool, …, A, BitPacked<VALUE_BIT>>` with ZST `Slot = ()`; the value lives in the common bits.

**Owned `A` instances:** the common `alloc`, plus one embedded `A` per `MapField` (`hashbrown::HashMap` owns its allocator).

### Storage summary

| Field kind | Inside catalog wrapper | Presence / value bits |
|---|---|---|
| IMPLICIT varint / open enum / LEN | `ManuallyDrop<T>` (always initialized) | — |
| EXPLICIT / LEGACY_REQUIRED scalar or LEN | `ManuallyDrop<MaybeUninit<T>>` | presence bit in `_common.bits` |
| Singular / oneof `bool` | `SingularField` + `ProtoBool` + `BitPacked<VALUE_BIT>` (`Slot = ()`) | value bit (+ presence bit for EXPLICIT / LEGACY_REQUIRED) in `_common.bits` |
| Repeated | `RepeatedField<T, E, FIELD, A>` (`UnmanagedVec<T::Element<A>>`) | empty = absent |
| Map | `MapField<K, V, FIELD, A>` (`HashMap` of elements, owns `A`) | empty = absent |
| Nested message (boxed) | `Option<UnmanagedBox<M, A>>` (`ProtoMessage` + `Message` + `Boxed`) | `Option`, not bitfield |
| Nested message (inlined) | `MaybeUninit<M>` (`ProtoMessage` + `Explicit` + `Inline`) | parent presence bit only; child bits live on `M` |
| Oneof (non-bool) | `Option<E>` in slot | `Option`; SSO bits still in `_common.bits` |

Unset EXPLICIT slots are uninitialized (`MaybeUninit`); **only the bit** means "set". Singular string / bytes storage is `SsoString` / `SsoBytes` (+ `InlineOrHeap` tag bit); repeated string / bytes use `UnmanagedString` / `UnmanagedVec<u8>`.

Eager accessors and lazy accessors that only need `common` call `self.record.field::<{FIELD}>()` / `field_mut::<{FIELD}>()`. A lazy string, bytes, repeated span, or map passes the stored wire into `profile_str`, `profile_bytes`, or `bind`. `Drop` is `Record`'s walk through `RecordFields::visit_mut`. [`FieldDeallocate`](puroro-rt/src/fields/shared/field_deallocate.rs) on [`OneofSlot`](puroro-rt/src/fields/oneof.rs) does **not** run `after_deallocate`.

### Codegen emission per message

1. `NameFields<A, L>` (`pub(crate)`) — catalog members + `PhantomData<(A, L)>` + `OneofSlot` per oneof. `Name<A>` / `NameLazy<A>` are newtypes around `Record<NameFields<…>>`.
2. **Module-level** `pub const FIELD_*` / `BIT_*` (usable as `match` patterns). `BIT_*` is baked into each `Explicit<BIT>` / `LegacyRequired<BIT>` / `BitPacked<BIT>` field type; `FIELD` is a struct const generic on the wrapper.
3. Inherent accessor delegates ([DESIGN.md §4.0](DESIGN.md#40-inherent-accessors-current))
4. `forward_record!` forwards `Message`, `Clone` / `PartialEq` / `Debug` / `Drop` onto the newtypes. The bodies live on `Record`. Field walks (`RecordFields`, `ConstructRecordFields`, `CloneRecordFields`, `EagerRecordFields`, `LazyRecordApply`) are implemented on `NameFields`.
5. Child modules — nested types and oneof submodules named after the oneof (under the message **companion** module; the struct itself lives in the parent package / enclosing companion — see below)

IR step: `ProtoField → FieldKind → catalog type + const args` — implemented as [`protoc-gen-puroro::field_kind`](protoc-gen-puroro/src/field_kind.rs) (`plan_fields` assigns `FIELD_*` / `BIT_*` and builds [`MessageFieldPlan`](protoc-gen-puroro/src/field_kind/plan.rs)).

**Module tree.** Production layout follows [DESIGN.md §4 — Module layout and naming](DESIGN.md#module-layout-and-naming): `package` → nested Rust modules; each message struct is defined in that parent module; a snake_case companion holds `FIELD_*` / `BIT_*`, nested types, and oneofs (omitted when empty). Distinct proto identities that map to the same companion path are **merged**; item-level clashes are left to `rustc`. Deliberate path changes use a **generate-time rename** (plugin option / config — not a `.proto` option). Cross-forest references use `self::_root::…` ([Path qualification](DESIGN.md#path-qualification)). [`sample-generated/`](sample-generated/) remains flat (no package prefix) as a readable stand-in.

### Path qualification (naming)

Generated code must not rely on ambient `use` imports for the items it references. A `.proto` schema can introduce almost any identifier, so short names risk colliding with user code in the same scope.

**External crates** use leading-`::` absolute paths — `::puroro::Message`, `::puroro_rt::SingularField`, `::core::ops::DerefMut`, `::allocator_api2::alloc::Allocator`, … — and must not be pulled in with `use`.

**Names inside the generated module forest** use `self::_root::…` (e.g. `self::_root::example::v1::Address`). They must **not** use leading `::` or `crate::`, because the forest may be embedded as a submodule of an application crate; those prefixes would resolve to the **host** crate root. Layout injects a private `mod _root` into every forest module so `self::_root` means the forest root at any depth:

```rust
// Forest root
mod _root { pub(super) use super::*; }

// Nested modules
mod _root { pub(super) use super::super::_root::*; }
```

Nearby relatives in the same parent (sibling structs, child `mod` names) may stay relative. Generator-reserved `_`-prefixed names (`_root`, `_common`, …) are exempt from proto-derived naming.

Normative wording: [DESIGN.md — Path qualification](DESIGN.md#path-qualification).

**Crate split.** Items from [DESIGN.md §3](DESIGN.md#3-runtime-trait-api) (`Message`, `Optional`, `HasDefault`, `DecodeError`, …) are emitted as `::puroro::…`. The forest root also has `pub use ::puroro;`, so callers write `<crate>::puroro::Message`. The root name `puroro` is reserved. Accepted and rejected proto names: [DESIGN.md](DESIGN.md#allowed-and-disallowed-names). Field catalog types, `MessageCommon`, wire helpers, and `ProtoDefault` are emitted as `::puroro_rt::…`. A generated crate's `Cargo.toml` lists both dependencies; end-user application code should not add `puroro-rt` directly.

**Public signatures must not surface `puroro-rt`.** Fully-qualified `::puroro_rt::…` paths are fine in **private** / `pub(crate)` storage and `impl` bodies. They must **not** appear in public function signatures, public type aliases, or other API that forces library users to name `puroro-rt` (use `puroro` traits, RPIT, or concrete user-facing types instead). Normative rule: [DESIGN.md §4 — Public signatures must not surface `puroro-rt`](DESIGN.md#public-signatures-must-not-surface-puroro-rt).

**The checked-in [`sample-generated/`](sample-generated/) deliberately relaxes path qualification for readability.** It pulls names in with `use` and refers to them by short name (`SingularField`, `Allocator`, `MessageCommon`, …) so the reference output stays easy to read and review. Read those short names as stand-ins for the production spellings (`::puroro_rt::…` / `self::_root::…`). The sample still aims to obey the **no public `puroro-rt` in signatures** rule above.

### Generated headers

Navigational comments in generated Rust (section banners, per-field `// proto: …` labels, merge-arm notes, synthesized accessor docs) are **not required**. Semantics live in `puroro` / `puroro-rt` rustdoc and in DESIGN / this document. The hand-written [`sample-generated/`](sample-generated/) may keep informal comments for human review of the reference shape; that is not a codegen contract.

**Proto source comments** (`SourceCodeInfo.Location.leading_comments` / `trailing_comments`) are forwarded onto user-facing generated items as rustdoc (`#[doc = …]`): message / enum types, field getters, oneof group / variant getters, and enum values. Internal catalog items (`*Fields`, `FIELD_*` / `BIT_*`, merge arms) stay undocumented. Detached comments are ignored. Comment text is not rewritten for doctest safety; the generated `Cargo.toml` sets `[lib] doctest = false` because proto examples are not Rust. Host crates that `include!` generated sources (for example `puroro-types`, `puroro-codegen-tests`) need the same `doctest = false` on their own `[lib]`.

**File header** — every **real** plugin module carries a machine marker and the source message:

```rust
/*!
@generated — do not edit
- `example.proto`
*/
```

Tooling uses `@generated` to collapse/skip generated files. The checked-in [`sample-generated/`](sample-generated/) intentionally **omits** it — those files are a hand-maintained reference, and an `@generated`/`do not edit` banner there would wrongly imply they are tool-generated.

**Constants** — `FIELD_*` / `BIT_*` are **module-level** `pub const` on the message companion (not associated constants). Module-level consts are valid `match` patterns; associated consts are not. Inside the message `impl` (in the parent module), arms qualify them (`task::FIELD_TITLE => …`) or `use` the companion.

Every field kind merges through the same bound-view shape — `<Self as HasField<{FIELD}>>::field_mut(self).bind_mut(common).merge(wire_type, buf, depth)?` — so the code generator emits one form. Oneof variant arms use the variant's field number. `HasField` for a oneof member returns `OneofFieldMut`, whose `bind_mut` installs that variant.

---

## 10. Common bit indices

Tracked bits use [`bitvec::BitArray`](https://docs.rs/bitvec) inline in the message (`BitVec` is heap-only and incompatible with custom `A`). Store them in `MessageCommon.bits` as `BitArray<[u8; N], Lsb0>`; catalog code indexes them through [`MessageCommonBits`](puroro-rt/src/fields/shared.rs) on [`MessageCommon`](puroro-rt/src/fields/shared.rs).

**Assignment (one pass, ascending field number):**

1. For each `EXPLICIT` / `LEGACY_REQUIRED` singular field (including `bool`), allocate one **presence** bit.
2. For each singular or oneof `string` / `bytes` field that uses SSO (the default; not `(puroro.*_layout) = HEAP`), allocate one **heap-arm** bit (`BIT_*_SSO`) on the **eager** alias.
3. For each singular or oneof `bool` field, allocate one **value** bit.
4. **Inlined** nested messages do **not** occupy parent bits for the child's own presence / SSO / bools. Those live on the child's `MessageCommon`. The parent only allocates its own field bits (Explicit presence for `origin`; oneof `postal` has no parent presence bit). Boxed children add 0.
5. On the **lazy** alias, each `WireOrSso` arm (singular / oneof string / bytes) allocates **two** kind bits (`lazy_kind_bit` in [`field_kind/plan.rs`](protoc-gen-puroro/src/field_kind/plan.rs)) instead of one SSO heap-arm bit. Lazy bits use [`InteriorBitArray`](puroro-rt/src/fields/shared.rs).

Gaps in field numbers do not create gaps in bit indices. Oneof non-bool variants do not take a presence bit (presence stays on `OneofSlot`) but string / bytes variants still take an SSO heap bit.

| Kind | Bits |
|---|---|
| Implicit bool | value 1 |
| Explicit / LegacyRequired bool | presence 1 + value 1 |
| Oneof bool | value 1 |
| Explicit non-bool | presence 1 |
| Singular / oneof SSO `string` / `bytes` | heap-arm 1 |
| Inlined nested message | parent presence only if Explicit; child's bits stay on the child |

### `Task` — fifteen bits → `BitArray<[u8; 2], Lsb0>`

| Field | # | Role | `BIT_*` |
|---|---|---|---|
| `title` | 1 | EXPLICIT presence | `0` |
| `title` | 1 | SSO heap | `1` (`BIT_TITLE_SSO`) |
| `max_retries` | 3 | EXPLICIT presence | `2` |
| `owner_id` | 4 | LEGACY_REQUIRED presence | `3` |
| `owner_id` | 4 | SSO heap | `4` (`BIT_OWNER_ID_SSO`) |
| `payload` | 5 | EXPLICIT presence | `5` |
| `payload` | 5 | SSO heap | `6` (`BIT_PAYLOAD_SSO`) |
| `priority` | 10 | EXPLICIT presence | `7` |
| `email_address` | 12 | SSO heap | `8` (`BIT_EMAIL_ADDRESS_SSO`) |
| `phone_number` | 13 | SSO heap | `9` (`BIT_PHONE_NUMBER_SSO`) |
| `done` | 16 | IMPLICIT bool value | `10` (`BIT_DONE_VALUE`) |
| `flag` | 17 | EXPLICIT presence | `11` |
| `flag` | 17 | EXPLICIT bool value | `12` (`BIT_FLAG_VALUE`) |
| `urgent` | 18 | oneof bool value | `13` (`BIT_URGENT_VALUE`) |
| `origin` | 22 | inlined `Point` presence | `14` (`BIT_ORIGIN`) |

### `Address` — six bits → `BitArray<[u8; 1], Lsb0>`

| Field | # | Role | `BIT_*` |
|---|---|---|---|
| `street` | 1 | EXPLICIT presence | `0` |
| `street` | 1 | SSO heap | `1` (`BIT_STREET_SSO`) |
| `city` | 2 | EXPLICIT presence | `2` |
| `city` | 2 | SSO heap | `3` (`BIT_CITY_SSO`) |
| `postal_code` | 3 | EXPLICIT presence | `4` |
| `latitude` | 4 | EXPLICIT presence | `5` |

Generated code indexes bits only through `MessageCommonBits` / inherent `MessageCommon` helpers (`is_bit_set` / `set_bit` / `bit_mut`), not by reaching into raw `BitArray` APIs from accessors. `N` is `ceil(bit_count / 8)` for the message's assigned bits.

---

## 11. Constructors & allocator

- **`Task::new_in(alloc)`** — `forward_record!` calls `Record::new_in`, which builds empty common bits and `ConstructRecordFields::new`. Heap fields take `alloc.clone()`, and the last field takes `alloc` by move. (Building an empty `unmanaged` container does not allocate, so the clone is only used to decompose an empty `Vec`.)
- **`Task::new()`** — `A = Global` only, so `Task::new()` infers. Delegates to `Default`.
- **`Default`** — `A: Clone + Default` → `new_in(A::default())`.

Runtime **`str_to_unmanaged_in(s, alloc)`** — copy bytes into an `UnmanagedString` (`puroro_rt::decode`). The `unsafe` (raw-parts / `deallocate`) is confined to the `puroro-rt` runtime and the generated `Drop`, not to generated accessors.

---

## 12. Message-level wire I/O

### Encode

1. Eager encode is `Record`'s `MessageEncode`: `fields.visit_fields` with [`EncodedLenVisitor`](puroro-rt/src/fields/shared/field_inspect.rs) / [`EncodeRawVisitor`](puroro-rt/src/fields/shared/field_inspect.rs) against `self.common`. Each catalog field implements [`FieldEncode`](puroro-rt/src/fields/shared/field_inspect.rs) (`encoded_len` / `encode_raw`; omit rules in [§14](#14-singular-fields)). The sample implements `EagerRecordFields::visit_fields` and lets `Record` run it.
2. Append the unknown-store bytes on `self.common`.
3. Message `encoded_len` must match bytes written.
4. [`EncodeCtx`](puroro-rt/src/message_encode.rs) holds a lazily built `hashbrown::HashMap` for nested body lengths, generic over the caller's allocator (`EncodeCtx::new()` → `Global`; `encode_to_vec_in` / `encode_message_in` pass the same `A` into the map and, for `encode_to_vec_in`, the output `allocator_api2::vec::Vec`).

**Field order is not guaranteed.** Identical logical content may produce different wire bytes. Compare with `PartialEq`, not wire equality.

Runtime (`puroro_rt::encode` + [`encode_type`](puroro-rt/src/fields/wire/encode_type.rs)): `encode_field` / `encoded_len_field`, plus low-level `encode_varint_field`, `encode_tag`, `encoded_len_len_field`, …

`Record` runs these visitors on `self.fields` and `self.common`:

```rust
fn encoded_len(&self, ctx: &mut EncodeCtx) -> usize {
    let mut v = EncodedLenVisitor::new(&self.common, ctx);
    let _ = self.fields.visit_fields(&mut v);
    v.len + UnknownStore::as_bytes(&*self.common.unknown_fields).len()
}

fn encode_raw<B: BufMut>(&self, ctx: &mut EncodeCtx, buf: &mut B) {
    let _ = self
        .fields
        .visit_fields(&mut EncodeRawVisitor::new(&self.common, ctx, buf));
    buf.put_slice(UnknownStore::as_bytes(&*self.common.unknown_fields));
}
```

### Decode

**Eager** (the loop below). **Lazy** ingest is `LazyScan::push` / `finish` (owned) or `LazyScan::open` / `parse_in` (borrowed), then `LazyMessage::ensure_scanned` / `apply_record`. [`RecordScanner`](puroro-rt/src/decode/record.rs) emits [`ScannedRecord`](puroro-rt/src/decode/record.rs) metadata ([`ScannedValue`](puroro-rt/src/decode/record.rs): a small numeric or `Len { payload_len }`). Singular / expanded numericals call catalog `merge_scanned` (`CopyWirePayload::from_scanned` → `from_wire_body`); they do not re-encode the scanned value into a wire body. Packed LEN uses `len_span` + `Numerical::merge_packed_buf` (length prefix already known). String / bytes / map / nested message store a span (`scanned_len_span`). When a merge still needs a wire slice, pass `wire_buf().clone().as_bytes()` (or `as_bytes()` on the handle). See [DESIGN.md §8](DESIGN.md#tasklaya--lazy-parse-timing) and [wire-buf](.cursor/plans/wire-buf.md). A failed scan does not append the chunk (`1d1ae757`). Criterion `generated` (`task|map`, pinned CPU): span-only `task_lazy/decode` was 1.295 µs; after `merge_scanned` it is 1.12 µs (~−14%). `merge_packed_buf` did not move typical `task_lazy/decode` or `map/decode_lazy`. Gaps under ~10% are noise. Typical lazy/eager decode is ~1.1× after rematch (1.08–1.14 across runs).

1. Loop: `puroro_rt::decode::decode_tag` → `(field_number, wire_type)`.
2. `match field_number` — one catalog `merge` per arm (closed-enum unknowns are diverted inside `merge` via `DecodeError::UnknownClosedEnum`).
3. Unknown → `Record` calls `puroro_rt::decode::skip_field_and_save_in` into the common unknown store. Generated `EagerRecordFields::merge_known` returns `false` for those field numbers.
4. Singular: last wins. Repeated: append. Map: insert entry (last-wins on key). Nested: merge sub-buffer.

```rust
FIELD_PRIORITY => {
    <Self as HasField<{ FIELD_PRIORITY }>>::field_mut(self)
        .bind_mut(common)
        .merge(wire_type, buf, depth)?;
    Ok(true)
}
```

Nested LEN payloads use `Buf::take(len)` before child `merge_from`.

### Validation

`Message::validate()` checks each `LegacyRequired` field through `RecordFields::validate` (`HasField::<{FIELD_OWNER_ID}>::field(self).validate_required(common)` when that field exists). Messages with none return `Ok(())`. A lazy message scans (`LazyMessage::ensure_scanned`) only when `RecordFields::CHECKS_REQUIRED` is `true`. `Message::decode` does **not** auto-validate.

---

## 13. Derived traits

**Messages** (`Task<A>`, …): generated as below. **Scalar enums** (`Status`, `Priority`): default `#[repr(transparent)]` newtypes over `i32` with associated constants (proto value aliases may share an integer); `derive(Clone, Copy, Debug, PartialEq, Eq, Hash)`. `(puroro.enum_repr) = ENUM_REPR_RUST_ENUM` emits a native Rust `enum` instead (open: `_Unknown(i32)`; closed: unit variants only) and rejects duplicate wire numbers at codegen. **Oneof types**: the payload-less `NotificationCase` `derive`s `Clone, Copy, Debug, PartialEq, Eq`. The shared shape `Notification<…>` `derive`s `Clone, Copy, PartialEq` (available when all payload params satisfy the bounds — e.g. the concrete shared Ref shape). Group bound views are rt `OneofView` / `OneofViewMut` (no derives). There are no public Ref/Mut aliases; `OneofGroup::{Ref,Mut}` are inline. The internal `NotificationStorage` alias needs no trait derives (comparison/formatting happen on the safe views). Pattern matching uses `Notification::…` on shared projections.

| Trait | Bounds | Notes |
|---|---|---|
| `Default` | `A: Clone + Default` | Clears presence; empty heap fields |
| `Drop` | `A: Clone` | `Record`'s `Drop` walks `RecordFields::visit_mut` ([`FieldDeallocate`](puroro-rt/src/fields/shared/field_deallocate.rs) per child) then frees the unknown store |
| `Clone` / `CloneIn` | `A: Clone` | Field-wise [`FieldCloneIn::clone_field`](puroro-rt/src/fields/shared/field_inspect.rs); `Clone` clones `MessageCommon.alloc` and delegates |
| `PartialEq` | `A: Clone` | Eager: semantic getter comparison (not wire bytes); float uses Rust `PartialEq`. Lazy: eager values when both sides build; ingested body bytes when both builds fail ([DESIGN.md](DESIGN.md#eager-and-lazy-semantic-gaps)) |
| `Debug` | `A: Clone` | Field-name `debug_struct` (oneof shown as `notification` → `case`) |

**Not currently generated:** `Eq`, `Copy`, `Ord`, `Hash`.

**`Global` extras:** `Task::new()` (`Default` for `Task<Global>`). `Message::decode(buf)` when `Self: Default`.

Prefer `Arc<Task<A>>` for shared immutable messages when clone cost matters.

---

## Part IV — Field behaviour

## 14. Singular fields

In this catalog, **singular** means a **non-repeated** field — both `IMPLICIT` (no presence bit; proto3-style / “non-optional”) and `EXPLICIT` / `LEGACY_REQUIRED` (presence-tracked / “optional”). Presence is selected by `P: FieldPresence`; cardinality is selected by using `SingularField` vs a repeated wrapper.

### Unified wrapper (`SingularField<T, P, FIELD>`)

Varint and LEN share [`SingularField`](puroro-rt/src/fields/singular/field.rs), parametrised by type marker `T: SingularType` and layout `L: ValueLayout<T>`. Addressable scalars use `L = Inline` ([`PayloadAccess`](puroro-rt/src/fields/wire/singular_type.rs)); bit-packed [`ProtoBool`](puroro-rt/src/fields/wire/numerical.rs) uses `L = BitPacked<VALUE_BIT>`. There are no wire-family aliases — generated code names `SingularField` directly.

Storage is `ManuallyDrop<P::ValueSlot<L::Slot>>` — `T` / `MaybeUninit<T>` (including ZST `ProtoBool`) depending on presence. Heap LEN payloads need an explicit [`FieldDeallocate::deallocate`](puroro-rt/src/fields/shared/field_deallocate.rs)(`&common`) from message / oneof teardown; copy scalars’ / unit-slot `DeallocateIn` is a no-op.

**Mutation goes through a bound view:** `field.bind_mut(&mut common)` yields [`SingularFieldMut`](puroro-rt/src/fields/singular/field.rs). `value_mut` returns `L::Mut` (e.g. `&mut i32`, `SsoStringMut` / `SsoBytesMut`, heap `StringGuard` / `VecGuard`, or bitvec `BitRef` for `ProtoBool`).
**Read accessors also go through a bound view:** `field.bind(&common)` yields [`SingularFieldRef`](puroro-rt/src/fields/singular/field.rs). Generated eager getters, and lazy getters whose value is already in the slot, call `self.record.field::<{ FIELD }>()`, which binds first — even for `IMPLICIT` `value()` which does not consult `common` — so read and write share one shape. A lazy string or bytes getter calls `profile_str` / `profile_bytes` on the `HasField` projection and passes `common` plus the stored wire. The table below is that catalog call.

| | IMPLICIT | EXPLICIT / LEGACY_REQUIRED |
|---|---|---|
| Encode | Omit when empty / type-zero | Omit when bit unset |
| Merge | `bind_mut(&mut common).merge(wire, buf)` | same (sets bit via `SlotInitMut`) |
| Getter | `bind(&common).value()` | `bind(&common).optional()` |
| Mutator | `bind_mut(&mut common).value_mut()` → `L::Mut` | same (sets bit) |
| Clear | `bind_mut(&mut common).clear()` | same |
| Release (LEN) | `deallocate(&common)` from message `Drop` | same |

Encode / `deallocate` / `validate_required` stay as plain field methods that take `&common` directly. Enum fields use `ProtoEnum<E, Open|Closed>`; closed-enum unknown values surface as `DecodeError::UnknownClosedEnum` and are diverted by singular `merge`. `Optional` is a concrete struct (DESIGN.md §3); no `Option<T>` conversion.

### Bit-packed `bool` (`ProtoBool` + `BitPacked`)

Singular / oneof `bool` is the same type marker [`ProtoBool`](puroro-rt/src/fields/wire/numerical.rs) as repeated / map bool. Generated code uses layout [`BitPacked<VALUE_BIT>`](puroro-rt/src/fields/shared/value_layout.rs) (`ValueLayout::Slot = ()`); the logical `bool` lives at `VALUE_BIT` in `_common.bits`. [`Inline`](puroro-rt/src/fields/shared/value_layout.rs) is also valid (`Slot = bool` via [`PayloadAccess`](puroro-rt/src/fields/wire/singular_type.rs), same as other numerics). EXPLICIT / LEGACY_REQUIRED also use `P`'s presence bit (orthogonal). Bound views are the same `SingularFieldRef` / `SingularFieldMut`; packed `value_mut` returns bitvec's `BitRef<'_, Mut, …>` via [`MessageCommon::bit_mut`](puroro-rt/src/fields/shared.rs), inline `value_mut` returns `&mut bool`. Wire encode goes through `EncodeType` / `encode_field`; storage access goes through `ValueLayout`. Implicit omit treats a clear / type-zero value as absent; Explicit can encode an explicit `false`.

**`repeated bool` is a different shape** — elements are plain `bool` in the repeated buffer and must not use `BitPacked` / a MessageCommon bit index.

### LEGACY_REQUIRED

Wire identical to EXPLICIT. Message `validate()` calls `validate_required` on each `LegacyRequired` field ([§12](#12-message-level-wire-io)).

---

## 15. Repeated fields

**Catalog:** [`RepeatedField<T, E, FIELD>`](puroro-rt/src/fields/repeated/field.rs) where `T: RepeatedElement` and `E: RepeatedEncoding<T>` ([`Packed`](puroro-rt/src/fields/repeated/encoding.rs) / [`Expanded`](puroro-rt/src/fields/repeated/encoding.rs)). Empty vec = absent on encode. Storage is `ManuallyDrop<UnmanagedVec<T::Element, T::Alloc>>`.

| | Packed (`E = Packed`, packable `T` only) | Expanded (`E = Expanded`) |
|---|---|---|
| Encode | One LEN record (varint payload) | One tagged record per element |
| Decode | Both packed + expanded (packable) | Per-element (string / bytes / message / …) |

Mutation uses the bound-view idiom: `field.bind_mut(&mut common)` → [`RepeatedFieldMut`](puroro-rt/src/fields/repeated/field.rs). Markers with [`RepeatedVecMut`](puroro-rt/src/fields/wire/repeated_element.rs) (copy scalars / enums / messages) expose `values_mut()` → `Vec` guard; string / bytes use `container_mut()` → [`RepeatedElementsMut`](puroro-rt/src/fields/repeated/container.rs) (`push` then fill). `clear` / `deallocate` drain and free heap elements first, then free the buffer. Read: `field.bind(&common)` → [`RepeatedFieldRef`](puroro-rt/src/fields/repeated/field.rs) (`as_slice` / `is_empty`). Merge requires `T: RepeatedElementMerge<A>`.

**`repeated message`:** `RepeatedField<ProtoMessage<M>, Expanded, FIELD, A>` with `Element = M` (no per-element `UnmanagedBox`; each element owns its `MessageCommon`). Each wire occurrence constructs a new `M` via `Message::new_in` and appends — it does **not** merge into an existing list index. Sample `Task.watchers` getters are `&[Address]` / `Vec<Address, A>` (`as_slice` / `values_mut`).

**`repeated bool`:** `RepeatedField<ProtoBool, Packed|Expanded, FIELD, A>` with plain `bool` elements — **no** [`BitPacked`](puroro-rt/src/fields/shared/value_layout.rs) / MessageCommon bit index (see [Bit-packed bool](#bit-packed-bool-protobool)). Sample: `Task.votes`.

> Note: the bound-view idiom covers every field family — `SingularField`, `RepeatedField`, `MapField`, and `OneofSlot` — on both read and write paths. Terminal `deallocate` stays a direct field method (called from `Drop`).

### 15.1 Map fields

**Catalog:** [`MapField<K, V, FIELD, A>`](puroro-rt/src/fields/map/field.rs) with `K: MapKey`, `V: RepeatedElement`. Storage is an allocator-owning `hashbrown::HashMap<K::Element<A>, V::Element<A>, …, A>` (unlike `UnmanagedVec` fields). Wire order is unspecified; only the hash map is kept.

**Marker GATs** (same idea as singular `SingularType::{Ref, Mut}`):

| Trait | Assoc / method | Role |
|---|---|---|
| [`MapKey`](puroro-rt/src/fields/map.rs) | `key_from_view` | Materialize stored key from [`RepeatedElement::RefView`](puroro-rt/src/fields/wire/repeated_element.rs) |
| [`RepeatedElement`](puroro-rt/src/fields/wire/repeated_element.rs) | `RefView` / `as_ref_view` | Shared key/value **borrow** (`i32`, `str`, `&M` for `ProtoMessage`) |
| [`MapRef`](src/map.rs) / [`MapMut`](src/map.rs) | user API | Message values use `V = M` (`get` → `Option<&M>`) |
| [`RepeatedElementMut`](puroro-rt/src/fields/wire/repeated_element.rs) | `MutTarget` / `ElementMut` | Mutable handle target |

**Wire:** each map occurrence is one LEN field `FIELD` whose payload is a synthetic entry message (`key = 1`, `value = 2`). Encode/decode helpers live in [`map/entry.rs`](puroro-rt/src/fields/map/entry.rs). Element tags use [`encode_field`](puroro-rt/src/fields/wire/encode_type.rs) after [`RepeatedElement::wire_view`](puroro-rt/src/fields/wire/repeated_element.rs). Decode uses `RepeatedElementMerge::{decode_element, default_element}` (singular wire types only; packed rejected inside the entry). Missing key/value → type default. Unknown tags inside the entry are skipped via [`skip_field`](puroro-rt/src/decode.rs) (not preserved).

| | Behaviour |
|---|---|
| Encode | One LEN record per map entry (order unspecified) |
| Merge | Decode one entry → `insert` (last-wins; frees replaced value + discarded key) |
| Empty | Absent on the wire |

**Bound views:** `bind` / `bind_mut` → [`MapFieldRef`](puroro-rt/src/fields/map/field.rs) / [`MapFieldMut`](puroro-rt/src/fields/map/field.rs).

Catalog helpers on `MapFieldMut`:

| Method | Role |
|---|---|
| `get_element_mut` | Lookup → element mut handle (`MapMut::get_mut`) |
| `entry_element_mut_view` | Ensure via `MapKey::key_from_view` + default (`MapMut::entry_mut`) |
| `insert` | Owned key + value elements (catalog / merge) |
| `remove` / `clear` | Free key + value via `deallocate_element` |
| `merge` | One wire occurrence |

User-facing [`MapRef`](src/map.rs) / [`MapMut`](src/map.rs) are **two blanket impls** over `MapFieldRef` / `MapFieldMut` in [`map/field.rs`](puroro-rt/src/fields/map/field.rs) (no K×V macro matrix). Key methods take `impl Borrow<K>`; mutation is `entry_mut` then assign / fill.

**Key collision safety:** `HashMap::insert` would drop a colliding incoming key; `MapFieldMut::insert` keeps the stored key and explicitly releases `(incoming_key, previous_value)` (required for `UnmanagedString` keys).

Sample: `Task.attributes` — `map<string, int32>` → `MapField<ProtoString, ProtoInt32, { FIELD_ATTRIBUTES }, A>` with accessors `attributes()` → `MapRef<str, i32>`, `attributes_mut()` → `MapMut<str, i32, MutTarget = i32>`, `clear_attributes()` via `MapMut::clear`.

---

## 16. Nested messages, oneof, unknown fields

### Nested (`ProtoMessage<M>`)

Same wrapper as other singular fields. [`ProtoMessage`](puroro-rt/src/fields/wire/proto_message.rs) getters are `&M` / `&mut M`:

- [`Boxed`](puroro-rt/src/fields/shared/value_layout.rs) + [`Message`](puroro-rt/src/fields/shared/field_presence.rs) → `Option<UnmanagedBox<M, A>>` (sample `Task.assignee`)
- [`Inline`](puroro-rt/src/fields/shared/value_layout.rs) + [`Explicit<BIT>`](puroro-rt/src/fields/shared/field_presence.rs) → `MaybeUninit<M>` (sample `Task.origin`)
- [`Inline`](puroro-rt/src/fields/shared/value_layout.rs) + [`Oneof`](puroro-rt/src/fields/shared/field_presence.rs) → always-present `M` (sample `notification.postal`)

An inlined child is a full message with its own `MessageCommon`. Eager merge enforces `RECURSION_LIMIT`. Lazy ingest does not.

### Oneof (`OneofSlot<E>`)

Each wire occurrence replaces the whole slot (last wins). Encode active variant only. Decode: one match arm per variant field number.

**Generated types per group.** The owned storage holds allocator-less `unmanaged` values, so it is kept out of the public API. Shape / Storage / Ref / Mut share one generic enum; Storage is a `pub(crate)` alias that implements [`OneofGroup`](puroro-rt/src/fields/oneof.rs). Group bound views are rt [`OneofView`](puroro-rt/src/fields/oneof.rs) / [`OneofViewMut`](puroro-rt/src/fields/oneof.rs) (no per-oneof generated View structs). Message accessors return RPIT `impl ::puroro::OneofView<Case = …>` / `OneofViewMut` so Storage never appears in signatures.

The sample `oneof notification` is deliberately **heterogeneous** — LEN, VARINT, bool, and message variants — to show the storage kinds:

| Type | Vis | Payloads | Role |
|---|---|---|---|
| `Notification<…>` | `pub` | type params | canonical shape (shared by aliases) |
| `NotificationStorage<A>` | `pub(crate)` | field wrappers | owned storage; `OneofGroup` + `OneofDeallocate` + `after_deallocate`; encode glue |
| `NotificationCase` | `pub` | — | `Copy` discriminant (variants only; unset is `None`) → `notification().case() -> Option<_>` |
| `OneofView` / `OneofViewMut` | rt `pub` | — | group bind (slot + `MessageCommon`) → `notification()` / `notification_mut()` |
| `OneofGroup::Ref` | inline | concrete (`&str`, `i32`, `&Address`, `bool`, …) | projected read → `view.as_ref()` |
| `OneofGroup::Mut` | inline | via [`SingularFieldAccess::Mut`](puroro-rt/src/fields/singular/field.rs) on each variant field alias | opaque on `notification_mut()` RPIT; typed mut via per-variant `_mut` |

**Ref/Mut payloads are not hard-coded in generated aliases.** Ref uses concrete getter types (`&str`, `i32`, …). Mut projects [`SingularFieldAccess::Mut`](puroro-rt/src/fields/singular/field.rs) from each variant's private field type alias (`EmailAddressField<A>`, …), which already carries the marker and [`ValueLayout`](puroro-rt/src/fields/shared/value_layout.rs). Per-variant private field type aliases remain the single source for Storage.

**Variants own field wrappers, not raw storage.** Each variant holds the same field wrapper an ordinary singular field of that kind uses (`SingularField` — including `ProtoBool` + `BitPacked<VALUE_BIT>` for `bool` and `ProtoMessage<M>` for messages), so `value` / `value_mut` / `deallocate` are reused. The wrapper's presence is inert here (`Oneof` / `FieldPresence::Oneof`), so presence-aware omit rules are never consulted; bool still packs its value into `_common.bits`. Markers are allocator-free; unmanaged payloads and field wrappers carry `A` (type only / `PhantomData`); the owned allocator instance stays on the message.

The oneof drives each variant with the **field's own** primitives. Empty construction installs via `StringSlotNew` / `BytesSlotNew` / `DefaultIn` on the variant field wrapper. Merging is `slot.bind_mut(common).variant_mut::<FIELD_…>().bind_mut(common).merge(wire, buf)`. Generated read getters whose payload is already in the slot call `self.record.field::<{FIELD_…}>().optional()` / `.get()`. A lazy string or bytes variant calls `OneofFieldRef::profile_str` / `profile_bytes` with `common` and the stored wire; when another variant is active, that returns `Optional::new(None)`. Inside the `Record::field` bind, the catalog path is `slot.bind(common).variant_of::<FIELD_…>()`. [`OneofVariant`](puroro-rt/src/fields/oneof_variant.rs) is keyed by proto field number (no per-variant marker ZSTs).

**A boxed message variant uses `SingularField<ProtoMessage<…>, Oneof, …, Boxed>` — always-present `UnmanagedBox<M, A>`, not `Option`. An inlined oneof message variant uses `ProtoMessage` + default `Inline` (`Slot = M`), still under `Oneof` (no presence bit).** Switching away deallocates the child (its own `Drop` releases its unknowns) then [`OneofGroup::after_deallocate`](puroro-rt/src/fields/oneof.rs), which clears bits the group owns on the parent (sample: email/phone SSO, `urgent` value). Do not zero a contiguous parent range that includes neighbouring non-oneof bits (`done` / `flag`). `with_mut` does not wipe on oneof install because presence is always-initialized.

Generated per-variant `_mut` accessors are `self.record.field_mut::<{FIELD_…}>().value_mut()` / `.get_mut()`. The catalog path inside that bind is `slot.bind_mut(common).variant_mut::<FIELD_…>().bind_mut(common)`.

The storage alias implements [`OneofDeallocate`](puroro-rt/src/fields/oneof.rs) so the previously-active variant is freed through the message allocator before the slot is overwritten. Group accessors use the bound-view idiom: `slot.bind(&common)` / `slot.bind_mut(&mut common)` yield [`OneofSlotRef`](puroro-rt/src/fields/oneof.rs) / [`OneofSlotMut`](puroro-rt/src/fields/oneof.rs). `OneofView` / `OneofViewMut` hold that pair via `OneofGroup`. `OneofSlotMut` consuming methods:

- `variant_mut::<FIELD>() -> &mut OneofVariant::Value` — keeps the active variant if it is already that field number, else frees the previous variant (`OneofDeallocate` then `after_deallocate`) and installs `from_variant(DefaultIn::default_in(alloc.clone()))`. Consumes the slot view so callers can re-borrow `common` and `field.bind_mut(common)` for `.value_mut()` / `.merge(…)`.
- `set(value)` — replaces the whole group (frees the old variant, then `after_deallocate`).
- `clear()` — frees the active variant then `after_deallocate`; backs `OneofViewMut::clear`, `clear_notification`. Message `Drop` uses [`FieldDeallocate`](puroro-rt/src/fields/shared/field_deallocate.rs) on the slot only (no bit wipe).

The `set_*` per-variant setters are removed, matching the other field families.

### Unknown

**Storage:** [`MessageCommon<B, A, U, L>`](puroro-rt/src/fields/shared.rs) with [`UnknownStore`](puroro-rt/src/unknown_fields.rs). Default `U = UnknownFields<A>` — empty is one word; `skip_field_and_save` / `save_unknown_varint_field` append this message’s blob. [`DiscardUnknowns`](puroro-rt/src/unknown_fields.rs) is a ZST (decode skips, encode / iterator empty). [`RejectUnknowns`](puroro-rt/src/unknown_fields.rs) is a ZST: `skip_field_and_save_in` returns `DecodeError::UnrecognizedField` after a well-formed payload; closed-enum `save_unknown_varint_field` still drops. Generated / sample messages bake `U` into `Foo<A>` (`impl<A>` only). Sample `Point` preserves; sample `Marker` bakes discard. Plugin: `(puroro.unknown_fields) = DISCARD` emits `DiscardUnknowns`; `REJECT` emits `RejectUnknowns`. Encode uses `Deref` to `[u8]`. Inlined children keep a separate store on their own `MessageCommon`. An unknown `SGroup` is preserved through its matching `EGroup` (raw bytes). Known groups are [`ProtoGroup<M>`](puroro-rt/src/fields/wire/proto_group.rs): the same slot as a nested message, framed with a start tag and a matching end tag instead of a length prefix. The child reads the caller's buffer until that end tag; the interior is not copied into a side buffer. Codegen still rejects `TYPE_GROUP` and `message_encoding=DELIMITED`. Lazy `merge_shared` does not record group spans yet.

**Spec.** Preserve is the protobuf rule (accept an unknown field number and write it back). Discard and reject are puroro opt-ins. Reject failing the parse is not a wire-format, proto2, proto3, or Editions behavior; do not treat a conformance miss on that message as a bug, and do not change reject to preserve in order to match the spec. The public statement is [DESIGN.md §4.9](DESIGN.md#49-unknown-fields).

**Public accessor:** `Message::unknown_fields()` returns `impl Iterator<Item = ::puroro::UnknownField<'_>>` by parsing that blob with [`iter_unknown_fields`](puroro-rt/src/decode.rs) (also `MessageCommon::iter_unknown_fields`). Encode paths read the blob directly and do not go through the iterator.

---

## Part V — Future work

## 17. Planned optimisations & runtime gaps

| Area | Current | Target |
|---|---|---|
| UTF-8 validation | Per-field `utf8_validation` (`ProtoString` / `&str` vs `ProtoStringUnchecked` / `&[u8]`). `VERIFY` failure is `InvalidUtf8`, not an unknown-field divert. | Eager / lazy timing and the other alias gaps: [DESIGN.md](DESIGN.md#eager-and-lazy-semantic-gaps) |
| Recursion limit | Eager merge only (`RECURSION_LIMIT = 100`, `merge_from_with_depth`). Lazy ingest does not count nesting. | — |
| Repeated wrappers | `RepeatedField` + `RepeatedElement` (message / bool / scalar / LEN) | — |
| Map wrappers | `MapField` + `MapKey` / `RepeatedElement` (sample `attributes`) | — |
| `protoc-gen-puroro` field emission | Eager and lazy aliases (`Name` / `NameLazy`); singular / repeated / enum / message / oneof / map / defaults / `child_parse`; see [§3](#3-implementation-status) | Typed extensions / services |
| Zero-copy views | — | `TaskView<'buf>` (DESIGN.md §8) |
| `TaskLazy` | Opt-in via `--puroro_opt=lazy=true` (enables `puroro-rt/lazy`). One scan, numericals via `merge_scanned`, `WireOrSso` / span lists; the scan record does not own LEN. Sample always has the same shape. Typical `task_lazy/decode` is ~1.1× eager after rematch; packed prefix skip did not move that bench. Lazy preserve `unknown_fields()` reads `_wire` spans. Discard encode omits this message's unknown records and still copies a child LEN blob. A nested reject child is not failed until that child is scanned; infallible encode of the deferred child omits the tag. `MessageFallible` is eager-only. `PartialEq` uses eager semantics when both sides build, and body bytes when both fail. | Experimental. Gaps vs eager (UTF-8 timing, nested discard encode, nested reject at parent decode, sample `validate`, …): [DESIGN.md](DESIGN.md#eager-and-lazy-semantic-gaps). Lock: [`.cursor/plans/lazy-decoder.md`](.cursor/plans/lazy-decoder.md) |
| `Hash` / `serde` | Deferred | Opt-in features |
| Unknown-field reject-on-decode | `(puroro.unknown_fields) = REJECT` bakes [`RejectUnknowns`](puroro-rt/src/unknown_fields.rs) (ZST; `UnrecognizedField`) | — |
| Submessage inline | Sample singular **and** oneof nested messages use [`ProtoMessage<M>`](puroro-rt/src/fields/wire/proto_message.rs): inline slot = full `M`, boxed slot = `UnmanagedBox<M>`, getters are `&M` / `&mut M`. Repeated / map store `M` | codegen ([§17.1](#171-submessage-inline-optimisation)) |
| String / Bytes inline | Singular `string` / `bytes` use SSO (`SsoString` / `SsoBytes` + `InlineOrHeap`); repeated / map stay heap | Repeated / map SSO deferred ([§17.2](#172-string--bytes-inline-optimisation)) |

### 17.1 Submessage inline optimisation

**Status (runtime + sample).** Singular nested messages use [`Boxed`](puroro-rt/src/fields/shared/value_layout.rs) (`UnmanagedBox<M, A>`) or [`Inline`](puroro-rt/src/fields/shared/value_layout.rs) (`Slot = M`). One catalog marker: [`ProtoMessage<M>`](puroro-rt/src/fields/wire/proto_message.rs). Getters are `Option<&M>` / `&mut M`. **Inline** (`Task.origin`, oneof `postal`, `School.student`): the child is a full message with its own `MessageCommon`. **Boxed** (`Task.assignee`): heap `UnmanagedBox<M>`. `set_*` move-replaces the slot.

**Shared `MessageCommon` — taken down.** Sharing the parent common (child `Body` + parent `Window` / `*Bound` / `*View` / `SharedMessage`, always-view getters) was implemented on the sample and then reverted. Do not revive it unless the product lock below is reopened. Reasons:

1. **Same-type API.** Owned and inlined children must stay one `M`. Getters are `Option<&M>` / `&mut M`; `school.student()` is `&Student`. Sharing makes the inlined slot a Body, so that assignment does not type-check. Unifying boxed and inlined getters then forced always-view types and `foo::Message` traits on every message.
2. **Generated-type split.** Every message grew Body / Bound / View / Mut, bit-base bookkeeping, oneof subtree ranges, and a second catalog marker. That surface was too expensive for the size win.
3. **The size win was the unknown word.** Sharing only bits + alloc barely helps `Global`. A real shrink needed the parent to hold the child’s unknowns (a child map). That store leaked into encode / isolation / `clear_*` / oneof and was removed; each message now has its own flat [`UnknownFields`](puroro-rt/src/unknown_fields.rs) blob (or baked [`DiscardUnknowns`](puroro-rt/src/unknown_fields.rs)).

Each inlined child keeps its own unknown-field store. Unknowns decoded inside a child LEN stay on that child and re-encode inside that LEN (sample `School → Student → Point` and `Task.origin`). Oneof switch deallocates the previous variant (the child's `Drop` releases its bits / SSO / unknowns), then [`OneofGroup::after_deallocate`](puroro-rt/src/fields/oneof.rs) clears bits the **group** owns on the parent (email/phone SSO, `urgent` value) — not a contiguous range that would clobber `done` / `flag`. Repeated / map **storage** stays `Element = M`. Sample `watchers` is `&[Address]` / `Vec<Address, A>`.

**Codegen.** [`(puroro.message_layout)`](proto/puroro/options.proto) (`UNSPECIFIED` / `INLINE` / `BOXED`, field 51402) plus [`plan_message_storage`](protoc-gen-puroro/src/field_kind/storage.rs): graph of singular message edges (including oneof variants) → Tarjan SCCs ineligible for inline → `BOXED` honored, `INLINE` ignored when illegal, unspecified uses the auto-inline heuristic (child has 1..=4 non-repeated Copy scalars / enums). Plugin fixtures already emit `ProtoMessage` + full `M`, including **inlined oneof** message variants ([`puroro-codegen-tests/fixtures/message_layout`](puroro-codegen-tests/fixtures/message_layout/) — `oneof_postal_auto_inlines_and_round_trips`). Not yet from the plugin: the sample-only two-hop `School → Student → Point` chain.

### 17.2 String / Bytes inline optimisation

**Status (string / bytes): done.** Singular `string` and `bytes` (IMPLICIT / EXPLICIT / LEGACY_REQUIRED / oneof) default to the shared 3-word SSO slot ([`SsoBuf`](puroro-rt/src/fields/wire/sso_buf.rs) → [`SsoString`](puroro-rt/src/fields/wire/sso_string.rs) / [`SsoBytes`](puroro-rt/src/fields/wire/sso_bytes.rs)) + [`InlineOrHeap`](puroro-rt/src/fields/shared/value_layout.rs). The puroro field options [`(puroro.string_layout)`](proto/puroro/options.proto) and [`(puroro.bytes_layout)`](proto/puroro/options.proto) (`UNSPECIFIED` / unset) use that generator default; `SSO` pins SSO; `HEAP` selects heap [`UnmanagedString`](unmanaged/src/string.rs) / [`UnmanagedVec`](unmanaged/src/vec.rs) via `ProtoString` / `ProtoBytes` + [`Inline`](puroro-rt/src/fields/shared/value_layout.rs) (`PayloadAccess`). Heap `_mut` is `impl DerefMut<Target = puroro::String<A>>` / `impl DerefMut<Target = Vec<u8, A>>`; SSO `_mut` is `impl StringMut<A>` / `impl BytesMut<A>`. This is independent of C++ `FieldOptions.ctype`. Do not reuse `string_layout` on `bytes` fields.

**Layout.** The slot stays **3 words** (same as [`UnmanagedString`](unmanaged/src/string.rs) / [`UnmanagedVec`](unmanaged/src/vec.rs)):

- **heap arm:** `UnmanagedString` or `UnmanagedVec<u8>` (any length, including short/empty — allowed when packed as heap; not an in-slot tag)
- **inline arm:** `[MaybeUninit<u8>; INLINE_CAP]` + length byte (`INLINE_CAP = 3*usize - 1`, 23 on 64-bit). Length lives in the **last byte** of the slot (`0..=INLINE_CAP`). Only that prefix is initialized; the tail stays uninitialized. Reads go through `InlineBuf::as_bytes` (`assume_init_ref` on the prefix). Do not read the tail as `[u8]`, and do not `assume_init` the whole array
- **MessageCommon heap bit** (`BIT_*_SSO` / `InlineOrHeap<HEAP_BIT>`; [`SSO_HEAP`](puroro-rt/src/fields/shared/value_layout.rs) = `true`, [`SSO_INLINE`](puroro-rt/src/fields/shared/value_layout.rs) = `false`) is the **sole** arm discriminant. The slot is an untagged union and does not inspect the heap type's memory layout
- **Arm choice is layout-internal:** crate-private pack helpers / decode `merge` decide inline vs heap. Hot paths (`StringMut::set(&str)`, `BytesMut::set(&[u8])`, short decode) pack without a heap allocation. Short decode copies the wire bytes **once** into the prefix (`write_copy_of_slice`). An absent slot is installed with `ValueSlot::replace` (`MaybeUninit::write`); a live slot returns the previous arm and `deallocate`s it using the heap bit sampled before the swap. Do not zero the tail to "initialize" it

**Observable value.** Getters, equality, and encode use the logical bytes (`len` prefix, or the heap buffer). The uninitialized tail is not part of the value and is not a stable bit pattern.

**Mutator.** Generated `utf8_validation=VERIFY` string `_mut` returns `impl ::puroro::StringMut<A>` (concrete [`SsoStringMut`](puroro-rt/src/fields/wire/sso_string.rs) stays in `puroro-rt`). Methods: `set(&str)` / `set_string(unmanaged::String)` / `clear` / `push_str` / `push` / `truncate`. Generated bytes `_mut` and `utf8_validation=NONE` string `_mut` return `impl ::puroro::BytesMut<A>` ([`SsoBytesMut`](puroro-rt/src/fields/wire/sso_bytes.rs)): `set(&[u8])` / `set_vec(Vec<u8, A>)` / `clear` / `extend_from_slice` / `push` / `truncate`. Both stay inline while the result fits; overflow promotes to heap.

**Still open / deferred.** Repeated / map string and bytes elements stay `UnmanagedString` / `UnmanagedVec`.
