//! The [`Message`] trait shared by every generated protobuf message.

use ::allocator_api2::alloc::Allocator;
use ::allocator_api2::vec::Vec as AllocVec;
use ::bytes::{Buf, BufMut};

use crate::error::DecodeError;
use crate::unknown::UnknownField;

/// Stack cap for nested-message merge.
///
/// This is not a limit in the Protocol Buffers encoding. Nested-message merge is
/// recursive, so this bounds that call stack, matching the common protobuf
/// C++ default of 100. Root messages start at depth `0`. Entering a child
/// increments depth; when `depth >= RECURSION_LIMIT`, merge returns
/// [`DecodeError::RecursionLimitExceeded`].
pub const RECURSION_LIMIT: usize = 100;

/// Implemented by every generated message type (C++ `MessageLite`-like surface).
///
/// Field accessors stay as inherent methods on the generated struct so that
/// proto field names do not collide with these helpers. If a proto field is
/// named `validate`, `unknown_fields`, `encode_to_vec`, etc., the inherent
/// getter wins method resolution; call the trait method via UFCS
/// (e.g. [`Message::validate`]).
///
/// [`FULL_NAME`](Self::FULL_NAME) is always present. Encoded `FileDescriptorSet`
/// bytes are an opt-in feature on generated crates (see `DESIGN.md` §3.1).
///
/// Wire body sizing / writing (`encoded_len` / `encode_raw` with an encode
/// context) lives on `puroro_rt::MessageEncode` — not on this trait. Depth-aware
/// merge lives on `puroro_rt::MessageMerge`. Generated code implements
/// [`encode`](Self::encode) / [`encode_to_vec`](Self::encode_to_vec) /
/// [`merge_from`](Self::merge_from) as thin wrappers;
/// [`encode_to_bytes`](Self::encode_to_bytes) / [`decode`](Self::decode) /
/// [`validate`](Self::validate) are convenience defaults on top of that.
/// [`validate`](Self::validate) stays [`Ok`] unless the message or a nested
/// message reachable from it has `LEGACY_REQUIRED` fields.
///
/// The associated [`Alloc`](Self::Alloc) is the message's single allocator type
/// parameter. Construction / merge clone it ([`new_in`](Self::new_in) /
/// [`merge_from`](Self::merge_from)); encode / validate do not.
/// Nested fields construct children with [`new_in`](Self::new_in) /
/// [`DefaultIn`](::unmanaged::DefaultIn) using the parent allocator
/// (`M: Message<Alloc = A> + unmanaged::DeallocateIn<A>` at catalog use sites).
/// Each concrete message must implement [`unmanaged::DeallocateIn`] and, when
/// `Alloc: Clone`, [`DefaultIn`](::unmanaged::DefaultIn)`<Self::Alloc>` (orphan rules forbid blanket
/// impls on this trait). An inherent `new()` for `Global` may still be provided
/// on the concrete type.
pub trait Message: Sized {
    /// Allocator that owns this message's heap allocations.
    type Alloc: Allocator;

    /// Absolute protobuf type name without a leading `.`.
    ///
    /// Examples: `example.Task`, `example.Task.Inner`, or `Empty` when the file
    /// has no `package`. Matches the name used in `type.googleapis.com/…` URLs
    /// (not the descriptor FQN's leading-dot form).
    const FULL_NAME: &'static str;

    /// Whether this message or any transitively nested message reachable from it
    /// declares a `LEGACY_REQUIRED` (`required`) field.
    ///
    /// Statically computed by `protoc-gen-puroro`. [`Lazy::validate`](crate::Lazy::validate)
    /// uses this flag to skip parsing lazy submessages that cannot contain
    /// required fields.
    const MAY_HAVE_REQUIRED: bool = false;

    /// Creates an empty message with the given allocator.
    ///
    /// Typically forwards to the inherent `new_in`; [`DefaultIn::default_in`](::unmanaged::DefaultIn::default_in)
    /// should do the same so nested `UnmanagedBox` construction stays consistent.
    fn new_in(alloc: Self::Alloc) -> Self
    where
        Self::Alloc: Clone;

    /// Borrows the canonical allocator stored in this message.
    fn allocator(&self) -> &Self::Alloc;

    // -- codec --------------------------------------------------------------

    /// Appends the encoded message body to `buf`.
    ///
    /// The caller owns the destination buffer (and thus its allocator /
    /// capacity strategy). Nested LEN length caching uses the [`Global`]
    /// allocator. Generated impls forward to `puroro_rt::encode_message`.
    /// Prefer [`encode_in`](Self::encode_in) when the encode scratch should use
    /// the same allocator as the message.
    ///
    /// [`Global`]: allocator_api2::alloc::Global
    fn encode<B: BufMut>(&self, buf: &mut B);

    /// Like [`encode`](Self::encode), but builds the nested LEN length cache
    /// with `alloc`. Generated impls forward to `puroro_rt::encode_message_in`.
    fn encode_in<B: BufMut>(&self, alloc: Self::Alloc, buf: &mut B)
    where
        Self::Alloc: Clone;

    /// Encodes into a new `Vec<u8>` on the global allocator.
    ///
    /// Generated impls forward to `puroro_rt::encode_message_to_vec` (pre-sizes
    /// via `encoded_len`). Prefer this over [`encode`](Self::encode) into an
    /// empty `Vec` when allocating a fresh buffer. For a custom allocator, use
    /// [`encode_to_vec_in`](Self::encode_to_vec_in).
    fn encode_to_vec(&self) -> Vec<u8>;

    /// Encodes into a new allocator-aware `Vec<u8, Self::Alloc>`.
    ///
    /// `alloc` is used for the output buffer and for the nested LEN length
    /// cache. Generated impls forward to `puroro_rt::encode_message_to_vec_in`.
    fn encode_to_vec_in(&self, alloc: Self::Alloc) -> AllocVec<u8, Self::Alloc>
    where
        Self::Alloc: Clone;

    /// Convenience: encodes into [`bytes::Bytes`] via [`encode_to_vec`](Self::encode_to_vec).
    fn encode_to_bytes(&self) -> ::bytes::Bytes {
        ::bytes::Bytes::from(self.encode_to_vec())
    }

    /// Reads fields from `buf` and merges them into `self`.
    ///
    /// Generated impls forward to `puroro_rt::merge_message` (depth `0`).
    ///
    /// Merge semantics (identical across proto2, proto3, editions):
    /// - Singular scalar: last value seen wins.
    /// - Singular message: recursively merged.
    /// - Repeated: each occurrence appends to the list.
    /// - Unknown fields: accumulated for round-trip preservation.
    fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError>
    where
        Self::Alloc: Clone;

    /// Internal depth-aware slice merge used by [`Lazy`](crate::Lazy) so
    /// deferred decoding enforces [`RECURSION_LIMIT`] across lazy boundaries.
    #[doc(hidden)]
    fn __merge_from_slice_with_depth(
        &mut self,
        mut slice: &[u8],
        depth: usize,
    ) -> Result<(), DecodeError>
    where
        Self::Alloc: Clone,
    {
        if depth >= RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        self.merge_from(&mut slice)
    }

    /// Decodes a complete message. Provided; requires `Self: Default`.
    fn decode<B: Buf>(mut buf: B) -> Result<Self, DecodeError>
    where
        Self: Default,
        Self::Alloc: Clone,
    {
        let mut msg = Self::default();
        msg.merge_from(&mut buf)?;
        Ok(msg)
    }

    // -- infrastructure -----------------------------------------------------

    /// Iterates preserved unknown fields (and closed-enum unknowns diverted
    /// into the unknown set).
    fn unknown_fields(&self) -> impl Iterator<Item = UnknownField<'_>> + '_;

    /// Checks `LEGACY_REQUIRED` fields across this message and present nested messages.
    ///
    /// The default is [`Ok`]. A message whose [`MAY_HAVE_REQUIRED`](Self::MAY_HAVE_REQUIRED)
    /// is `true` checks its own required fields and recursively validates present
    /// child messages (skipping lazy children whose own `MAY_HAVE_REQUIRED` is `false`).
    fn validate(&self) -> Result<(), DecodeError> {
        Ok(())
    }
}
