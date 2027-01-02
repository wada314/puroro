//! Field-level deferred-parsing wrapper [`Lazy<M>`].
//!
//! See [`Lazy`] for `.proto` configuration (`puroro/options.proto`), supported
//! field kinds, generated accessors, and wire / lifecycle semantics.

use ::allocator_api2::alloc::Allocator;
use ::allocator_api2::vec::Vec as AllocVec;
use ::cached_pair::sync::Pair;
use ::cached_pair::{Converter, EitherOrBoth};
use ::core::convert::Infallible;
use ::core::fmt::{self, Debug, Formatter};
use ::core::mem::ManuallyDrop;
use ::unmanaged::{CloneIn, DeallocateIn, DefaultIn, UnmanagedBox, UnmanagedVec};

use crate::error::DecodeError;
use crate::message::{Message, RECURSION_LIMIT};

/// Concatenated inner message wire payloads plus optional frame boundaries
/// across multiple wire occurrences of the lazy field.
///
/// Each wire occurrence strips the outer field tag and length-delimited prefix
/// and appends the inner message's raw body bytes to `self.bytes`. When at most
/// one non-empty occurrence has arrived, `self.frame_ends` stays `None` without
/// an extra allocation, and decoding feeds all of `self.bytes` to
/// `__merge_from_slice_with_depth` in one slice.
///
/// When two or more non-empty occurrences arrive before parsing,
/// `self.frame_ends` records where each appended payload ends within
/// `self.bytes`. Decoding then slices `self.bytes` along those boundaries and
/// merges each frame separately so a malformed or truncated frame cannot splice
/// into the next occurrence's bytes.
///
/// Uses unmanaged containers so the allocator instance is stored only once on
/// `LazyConverter`. Callers must release instances explicitly via
/// [`RawWire::deallocate`] instead of dropping them.
struct RawWire<A: Allocator> {
    /// Concatenated inner message body bytes of all wire occurrences buffered
    /// so far, excluding outer field tags and length prefixes.
    bytes: UnmanagedVec<u8, A>,
    /// Strictly increasing exclusive end byte offsets into `self.bytes` —
    /// measured from index `0` of `self.bytes`, not from the outer input
    /// stream — for each non-empty wire occurrence when two or more non-empty
    /// occurrences have been buffered.
    ///
    /// For example, `[end_0, end_1]` partitions `self.bytes` into frames
    /// `self.bytes[0..end_0]` and `self.bytes[end_0..end_1]`, with the last
    /// offset always equal to `self.bytes.len()`. `None` when `self.bytes`
    /// contains zero or one non-empty frame.
    frame_ends: Option<UnmanagedBox<UnmanagedVec<usize, A>, A>>,
}

impl<A: Allocator> RawWire<A> {
    #[inline]
    fn new_in(alloc: A) -> Self {
        Self {
            bytes: UnmanagedVec::new(alloc),
            frame_ends: None,
        }
    }

    #[inline]
    fn from_vec(bytes: AllocVec<u8, A>) -> Self {
        Self {
            bytes: UnmanagedVec::from_vec(bytes),
            frame_ends: None,
        }
    }

    /// Releases `bytes` and any `frame_ends` allocation using `alloc`.
    ///
    /// # Safety
    ///
    /// `alloc` must own both `bytes` and `frame_ends` (and its inner vec).
    #[inline]
    unsafe fn deallocate(self, alloc: &A) {
        let Self { bytes, frame_ends } = self;
        // SAFETY: caller guarantees `alloc` owns `bytes`.
        unsafe { bytes.deallocate(alloc) };
        if let Some(ends) = frame_ends {
            // SAFETY: caller guarantees `alloc` owns `frame_ends` and its inner `UnmanagedVec`.
            unsafe { ends.deallocate(alloc) };
        }
    }

    /// Records the boundary between the previous payload data ending at
    /// `prev_len` and a newly appended non-empty frame ending at `new_len`,
    /// where both values are byte offsets from the start of `self.bytes`.
    fn record_frame_boundary(&mut self, prev_len: usize, new_len: usize, alloc: A)
    where
        A: Clone,
    {
        if let Some(ends) = &mut self.frame_ends {
            // SAFETY: caller supplies the allocator that owns `frame_ends`.
            unsafe { ends.with_alloc(alloc) }.push(new_len);
        } else {
            let mut ends = AllocVec::with_capacity_in(2, alloc.clone());
            ends.push(prev_len);
            ends.push(new_len);
            self.frame_ends = Some(UnmanagedBox::new_in(UnmanagedVec::from_vec(ends), alloc));
        }
    }

    fn clone_in(&self, alloc: A) -> Self
    where
        A: Clone,
    {
        let mut bytes = AllocVec::with_capacity_in(self.bytes.len(), alloc.clone());
        bytes.extend_from_slice(&self.bytes);
        // Clone `frame_ends` before converting `bytes` so a panic drops `bytes`
        // as an `AllocVec` instead of triggering `UnmanagedVec`'s drop panic.
        let frame_ends = self
            .frame_ends
            .as_ref()
            .map(|ends| UnmanagedBox::clone_in(ends, alloc.clone()));
        Self {
            bytes: UnmanagedVec::from_vec(bytes),
            frame_ends,
        }
    }
}

/// Bi-directional converter between a decoded message `M` and its wire-encoded
/// byte buffer [`RawWire`].
#[derive(Clone)]
struct LazyConverter<A> {
    alloc: A,
    depth: usize,
}

impl<M> Converter<M, RawWire<M::Alloc>> for LazyConverter<M::Alloc>
where
    M: Message,
    M::Alloc: Clone,
{
    type ToLeftError = DecodeError;
    type ToRightError = Infallible;

    fn convert_to_left(&self, raw: &RawWire<M::Alloc>) -> Result<M, DecodeError> {
        let depth = self.depth;
        if depth >= RECURSION_LIMIT {
            return Err(DecodeError::RecursionLimitExceeded);
        }
        let mut msg = M::new_in(self.alloc.clone());
        if let Some(ends) = &raw.frame_ends {
            let mut start = 0usize;
            for &end in ends.iter() {
                msg.__merge_from_slice_with_depth(&raw.bytes[start..end], depth)?;
                start = end;
            }
        } else {
            msg.__merge_from_slice_with_depth(&raw.bytes, depth)?;
        }
        Ok(msg)
    }

    fn convert_to_right(&self, msg: &M) -> Result<RawWire<M::Alloc>, Infallible> {
        Ok(RawWire::from_vec(msg.encode_to_vec_in(self.alloc.clone())))
    }
}

type LazyPair<M, A> = Pair<M, RawWire<A>, LazyConverter<A>>;

/// Deferred-parse wrapper around a nested protobuf message `M`.
///
/// # Wire decode, encode, and lifecycle
///
/// During wire decode, bytes for a `Lazy<M>` field are buffered in `M::Alloc`
/// without parsing the inner fields, deferring inner decode errors (such as
/// invalid UTF-8) until [`get`](Self::get), [`get_mut`](Self::get_mut),
/// [`materialize`](Self::materialize), or [`into_inner`](Self::into_inner).
/// Multiple wire occurrences preserve length-delimited frame boundaries and
/// merge in wire order when decoded while enforcing [`RECURSION_LIMIT`].
///
/// Calling [`get`](Self::get) decodes and caches `&M` on first access. When
/// `M` and `M::Alloc` are `Send + Sync`, concurrent calls to [`get`](Self::get)
/// synchronize safely across threads so decoding succeeds at most once;
/// single-threaded `!Send` / `!Sync` allocators are also supported.
///
/// Re-encoding an untouched [`Lazy<M>`], or one only inspected via
/// [`get`](Self::get), writes back the buffered wire bytes directly without
/// re-encoding `M`. Mutating via [`get_mut`](Self::get_mut) or calling
/// [`materialize`](Self::materialize) decodes `M` if necessary and releases the
/// buffered wire bytes.
///
/// [`Message::validate`] checks proto2 `required` (`LEGACY_REQUIRED`) fields
/// transitively via [`validate`](Self::validate), skipping decode altogether
/// when `!M::MAY_HAVE_REQUIRED`. [`PartialEq`] parses both sides via
/// [`get`](Self::get) rather than comparing raw bytes so protobuf equality
/// rules (such as `NaN != NaN` and non-canonical wire encodings) hold; decode
/// errors compare unequal (`false`).
///
/// # Configuring in `.proto`
///
/// Nested message fields parse eagerly by default. To wrap a field in
/// [`Lazy<M>`], add the directory containing
/// [`proto/puroro/options.proto`](https://github.com/wada314/puroro/blob/master/proto/puroro/options.proto)
/// from the puroro repository (or a vendored copy preserving the
/// `puroro/options.proto` path) to `protoc`'s `-I` include path, import
/// `puroro/options.proto`, and set `[(puroro.child_parse) = CHILD_PARSE_LAZY]`
/// on a singular length-delimited message field.
///
/// An enclosing message may also set a default for its own singular message
/// fields with `option (puroro.message_child_parse) = CHILD_PARSE_LAZY;`.
/// Individual fields can opt back into eager parsing with
/// `[(puroro.child_parse) = CHILD_PARSE_EAGER]`. `message_child_parse` applies
/// only to fields declared directly inside that message; it does not force
/// other messages embedding that type to parse it lazily.
///
/// ```text
/// edition = "2023";
///
/// import "puroro/options.proto";
///
/// message Envelope {
///   Payload payload = 1 [(puroro.child_parse) = CHILD_PARSE_LAZY];
///   SmallPoint inline_point = 2 [
///     (puroro.child_parse) = CHILD_PARSE_LAZY,
///     (puroro.message_layout) = MESSAGE_LAYOUT_INLINE
///   ];
///   Payload eager = 3;
/// }
///
/// message MessageDefaultLazy {
///   option (puroro.message_child_parse) = CHILD_PARSE_LAZY;
///
///   string id = 1;
///   Payload lazy_by_default = 2;
///   Payload eager_override = 3 [(puroro.child_parse) = CHILD_PARSE_EAGER];
///   repeated Payload list = 4 [(puroro.child_parse) = CHILD_PARSE_EAGER];
/// }
/// ```
///
/// ## Supported positions and layout
///
/// - Supported on non-`oneof` singular length-delimited message fields. Both
///   `(puroro.message_layout) = MESSAGE_LAYOUT_BOXED` and
///   `(puroro.message_layout) = MESSAGE_LAYOUT_INLINE` layouts work;
///   when `message_layout` is unspecified, lazy fields default to boxed so
///   unset slots remain pointer-sized.
/// - `oneof` variants, `repeated` message fields, `map` message values, and
///   `DELIMITED` / group-encoded fields reject `CHILD_PARSE_LAZY` at codegen
///   time. When the enclosing message sets
///   `option (puroro.message_child_parse) = CHILD_PARSE_LAZY;`, override those
///   fields with `[(puroro.child_parse) = CHILD_PARSE_EAGER]`.
/// - Non-message fields reject an explicit `CHILD_PARSE_LAZY` option and
///   ignore an enclosing `message_child_parse`.
///
/// # Generated accessors
///
/// For a lazy field `payload` of message type `Payload` on a generated message
/// parameterized by allocator `A`:
///
/// - `payload(&self) -> Option<&Lazy<Payload<A>>>`
/// - `payload_mut(&mut self) -> &mut Lazy<Payload<A>>` (initializes the field
///   to an empty [`Lazy`] if unset)
/// - `set_payload(&mut self, src: Payload<A>)`
/// - `clear_payload(&mut self)`
///
/// ```ignore
/// if let Some(lazy) = msg.payload() {
///     let payload = lazy.get()?;
///     let _ = payload;
/// }
/// msg.payload_mut().get_mut()?;
/// msg.set_payload(new_payload);
/// ```
pub struct Lazy<M: Message>
where
    M::Alloc: Clone,
{
    // `RawWire` holds unmanaged buffers whose implicit `Drop` panics.
    // Every transition that discards `RawWire` must extract it via
    // `try_extract_right` (or `EitherOrBoth::from` in `Drop`) and release
    // it with `RawWire::deallocate`; never call `Pair` methods that
    // silently drop `R` (`try_left_mut`, `try_into_left`, or `left_opt_mut`
    // while `right` may be present).
    pair: ManuallyDrop<LazyPair<M, M::Alloc>>,
}

impl<M: Message> Drop for Lazy<M>
where
    M::Alloc: Clone,
{
    fn drop(&mut self) {
        let alloc = self.pair.converter().alloc.clone();
        // SAFETY: `Drop::drop` runs once and `self.pair` is never read again.
        let pair = unsafe { ManuallyDrop::take(&mut self.pair) };
        match EitherOrBoth::from(pair) {
            EitherOrBoth::Both(_, raw) | EitherOrBoth::Right(raw) => {
                // SAFETY: `alloc` was cloned from this `Lazy`'s own converter.
                unsafe { raw.deallocate(&alloc) };
            }
            EitherOrBoth::Left(_msg) => {}
        }
    }
}

impl<M: Message> Lazy<M>
where
    M::Alloc: Clone,
{
    /// Creates an unparsed empty [`Lazy`] with allocator `alloc` (empty wire
    /// buffer; zero heap allocation).
    #[inline]
    pub fn new_in(alloc: M::Alloc) -> Self {
        Self {
            pair: ManuallyDrop::new(Pair::from_right_conv(
                RawWire::new_in(alloc.clone()),
                LazyConverter { alloc, depth: 0 },
            )),
        }
    }

    /// Creates an unparsed empty [`Lazy`] using `M::Alloc::default()`.
    #[inline]
    pub fn new() -> Self
    where
        M::Alloc: Default,
    {
        Self::new_in(M::Alloc::default())
    }

    /// Wraps an already-constructed message `M` with no buffered wire bytes.
    #[inline]
    pub fn from_message(message: M) -> Self {
        let alloc = message.allocator().clone();
        Self {
            pair: ManuallyDrop::new(Pair::from_left_conv(
                message,
                LazyConverter { alloc, depth: 0 },
            )),
        }
    }

    /// Creates an unparsed [`Lazy`] copying `bytes` into `alloc`.
    #[inline]
    pub fn from_raw_in(bytes: &[u8], alloc: M::Alloc) -> Self {
        let mut raw = AllocVec::with_capacity_in(bytes.len(), alloc.clone());
        raw.extend_from_slice(bytes);
        Self {
            pair: ManuallyDrop::new(Pair::from_right_conv(
                RawWire::from_vec(raw),
                LazyConverter { alloc, depth: 0 },
            )),
        }
    }

    /// Creates an unparsed [`Lazy`] copying `bytes` into `M::Alloc::default()`.
    #[inline]
    pub fn from_raw(bytes: &[u8]) -> Self
    where
        M::Alloc: Default,
    {
        Self::from_raw_in(bytes, M::Alloc::default())
    }

    /// Creates an unparsed [`Lazy`] taking ownership of an existing byte buffer.
    #[inline]
    pub fn from_raw_vec(bytes: AllocVec<u8, M::Alloc>) -> Self {
        let alloc = bytes.allocator().clone();
        Self {
            pair: ManuallyDrop::new(Pair::from_right_conv(
                RawWire::from_vec(bytes),
                LazyConverter { alloc, depth: 0 },
            )),
        }
    }

    /// Borrows the allocator used by this [`Lazy`] wrapper.
    #[inline]
    pub fn allocator(&self) -> &M::Alloc {
        &self.pair.converter().alloc
    }

    /// Returns `&M`, decoding the buffered wire bytes on first access.
    ///
    /// Concurrent callers synchronize so decoding succeeds at most once. If
    /// decoding returns `Err` or panics, no broken state is cached and the raw
    /// bytes remain intact.
    #[inline]
    pub fn get(&self) -> Result<&M, DecodeError> {
        self.pair.try_left()
    }

    /// Returns `&mut M`, decoding first if necessary, and drops any buffered
    /// wire bytes.
    #[inline]
    pub fn get_mut(&mut self) -> Result<&mut M, DecodeError> {
        let alloc = self.pair.converter().alloc.clone();
        if let Some(raw) = self.pair.try_extract_right()? {
            // SAFETY: `alloc` was cloned from this `Lazy`'s own converter.
            unsafe { raw.deallocate(&alloc) };
        }
        Ok(self
            .pair
            .left_opt_mut()
            .expect("try_extract_right leaves left populated"))
    }

    /// Ensures `M` is decoded and discards the buffered wire bytes.
    #[inline]
    pub fn materialize(&mut self) -> Result<&M, DecodeError> {
        self.get_mut().map(|msg| &*msg)
    }

    /// Consumes this wrapper and returns the decoded `M`, decoding first if
    /// necessary.
    #[inline]
    pub fn into_inner(mut self) -> Result<M, DecodeError> {
        let alloc = self.pair.converter().alloc.clone();
        if let Some(raw) = self.pair.try_extract_right()? {
            // SAFETY: `alloc` was cloned from this `Lazy`'s own converter.
            unsafe { raw.deallocate(&alloc) };
        }
        // Inhibit `Lazy::drop` now that `raw` has been extracted and freed.
        let mut this = ManuallyDrop::new(self);
        // SAFETY: `this` is in `ManuallyDrop`, so `this.pair` is taken once
        // and never accessed or dropped again.
        let pair = unsafe { ManuallyDrop::take(&mut this.pair) };
        match EitherOrBoth::from(pair) {
            EitherOrBoth::Left(msg) => Ok(msg),
            EitherOrBoth::Both(_, _) | EitherOrBoth::Right(_) => {
                unreachable!("try_extract_right already removed right")
            }
        }
    }

    /// Returns `&M` only if it has already been parsed or was constructed from
    /// a message; never triggers decoding.
    #[inline]
    pub fn as_parsed(&self) -> Option<&M> {
        self.pair.left_opt()
    }

    /// Borrows the buffered wire bytes if still retained; never triggers
    /// decoding or encoding.
    #[inline]
    pub fn raw_bytes(&self) -> Option<&[u8]> {
        self.pair.right_opt().map(|raw| raw.bytes.as_ref())
    }

    /// Returns `true` if a parsed `M` is currently available without decoding.
    #[inline]
    pub fn is_parsed(&self) -> bool {
        self.pair.left_opt().is_some()
    }

    /// Validates proto2 `required` (`LEGACY_REQUIRED`) fields inside `M`.
    ///
    /// When `M::MAY_HAVE_REQUIRED` is `false`, returns `Ok(())` immediately
    /// without parsing the buffered bytes. When `M::MAY_HAVE_REQUIRED` is
    /// `true`, parses `M` via [`get`](Self::get) and calls [`Message::validate`].
    #[inline]
    pub fn validate(&self) -> Result<(), DecodeError> {
        if !M::MAY_HAVE_REQUIRED {
            return Ok(());
        }
        self.get()?.validate()
    }

    /// Internal merge helper for `puroro-rt` so `cached-pair` stays private to
    /// `puroro`.
    #[doc(hidden)]
    #[inline]
    pub fn __merge_with<C>(
        &mut self,
        depth: usize,
        ctx: C,
        on_raw: impl FnOnce(C, &mut AllocVec<u8, M::Alloc>) -> Result<(), DecodeError>,
        on_parsed: impl FnOnce(C, &mut M) -> Result<(), DecodeError>,
    ) -> Result<(), DecodeError> {
        if self.pair.right_opt().is_some() {
            let alloc = self.pair.converter().alloc.clone();
            let conv = self.pair.converter_mut();
            if depth > conv.depth {
                conv.depth = depth;
            }
            let raw = self
                .pair
                .right_opt_mut()
                .expect("checked right_opt().is_some()");
            let prev_len = raw.bytes.len();
            {
                // SAFETY: `alloc` is cloned from this `Lazy`'s own converter.
                let mut guard = unsafe { raw.bytes.with_alloc(alloc.clone()) };
                if let Err(err) = on_raw(ctx, &mut guard) {
                    guard.truncate(prev_len);
                    return Err(err);
                }
            }
            let new_len = raw.bytes.len();
            if prev_len > 0 && new_len > prev_len {
                raw.record_frame_boundary(prev_len, new_len, alloc);
            }
            Ok(())
        } else {
            let msg = self
                .pair
                .left_opt_mut()
                .expect("Lazy always holds raw bytes or a parsed message");
            on_parsed(ctx, msg)
        }
    }
}

impl<M: Message> From<M> for Lazy<M>
where
    M::Alloc: Clone,
{
    #[inline]
    fn from(message: M) -> Self {
        Self::from_message(message)
    }
}

impl<M: Message> Default for Lazy<M>
where
    M::Alloc: Default + Clone,
{
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<M: Message> DefaultIn<M::Alloc> for Lazy<M>
where
    M::Alloc: Clone,
{
    #[inline]
    fn default_in(alloc: M::Alloc) -> Self {
        Self::new_in(alloc)
    }
}

impl<M: Message> DeallocateIn<M::Alloc> for Lazy<M>
where
    M::Alloc: Clone,
{
    #[inline]
    unsafe fn deallocate_in(self, _alloc: &M::Alloc) {
        drop(self);
    }
}

impl<M> CloneIn<M::Alloc> for Lazy<M>
where
    M: Message + CloneIn<M::Alloc>,
    M::Alloc: Clone,
{
    /// Clones this [`Lazy`] wrapper into `alloc`.
    ///
    /// When raw wire bytes are still retained (including after [`Lazy::get`] has
    /// populated the cached parse), the clone copies the raw bytes, frame
    /// boundaries, and recorded recursion depth without decoding or cloning `M`.
    fn clone_in(&self, alloc: M::Alloc) -> Self {
        if let Some(raw) = self.pair.right_opt() {
            Self {
                pair: ManuallyDrop::new(Pair::from_right_conv(
                    raw.clone_in(alloc.clone()),
                    LazyConverter {
                        alloc,
                        depth: self.pair.converter().depth,
                    },
                )),
            }
        } else {
            let msg = self
                .pair
                .left_opt()
                .expect("Lazy always holds raw bytes or a parsed message");
            Self {
                pair: ManuallyDrop::new(Pair::from_left_conv(
                    CloneIn::clone_in(msg, alloc.clone()),
                    LazyConverter { alloc, depth: 0 },
                )),
            }
        }
    }
}

impl<M> Clone for Lazy<M>
where
    M: Message + CloneIn<M::Alloc>,
    M::Alloc: Clone,
{
    /// Clones this [`Lazy`] wrapper.
    ///
    /// Like [`CloneIn::clone_in`], prefers cloning retained raw bytes (keeping
    /// the clone unparsed) when raw bytes are still available.
    #[inline]
    fn clone(&self) -> Self {
        CloneIn::clone_in(self, self.allocator().clone())
    }
}

impl<M> PartialEq for Lazy<M>
where
    M: Message + PartialEq,
    M::Alloc: Clone,
{
    /// Decodes both sides via [`get`](Self::get) and compares the decoded
    /// messages. Returns `false` if either side fails to decode.
    fn eq(&self, other: &Self) -> bool {
        let Ok(lhs) = self.get() else {
            return false;
        };
        let Ok(rhs) = other.get() else {
            return false;
        };
        lhs == rhs
    }
}

impl<M> Debug for Lazy<M>
where
    M: Message + Debug,
    M::Alloc: Clone,
{
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if let Some(msg) = self.as_parsed() {
            f.debug_tuple("Lazy::Parsed").field(msg).finish()
        } else {
            let len = self.raw_bytes().map_or(0, <[u8]>::len);
            f.debug_struct("Lazy::Unparsed")
                .field("raw_len", &len)
                .finish()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::allocator_api2::alloc::{AllocError, Allocator, Global};
    use ::bytes::{Buf, BufMut};
    use ::core::cell::Cell;
    use ::core::iter;
    use ::core::ptr::NonNull;
    use ::core::sync::atomic::{AtomicUsize, Ordering};
    use ::std::alloc::Layout;
    use ::std::rc::Rc;
    use ::std::sync::{Arc, Barrier};
    use ::std::thread;

    use crate::UnknownField;

    /// Hand-written mock `Message` parameterized by `MAY_REQ`:
    /// Wire layout: 2-byte chunks of `[tag_or_err, val]`:
    /// - `tag == 1`: sets `val` (last-wins; nonzero also marks `required_ok`)
    /// - `tag == 2`: sets `has_nan` sentinel (`PartialEq` returns `false`)
    /// - `tag == 3`: sets `required_ok` explicitly (`val != 0`)
    /// - `tag == 0xff`: returns `DecodeError::InvalidUtf8`
    #[derive(Debug)]
    struct MockMsg<A: Allocator + Clone = Global, const MAY_REQ: bool = false> {
        alloc: A,
        val: i32,
        has_nan: bool,
        required_ok: bool,
    }

    impl<A: Allocator + Clone, const MAY_REQ: bool> MockMsg<A, MAY_REQ> {
        fn with_value(alloc: A, val: i32) -> Self {
            Self {
                alloc,
                val,
                has_nan: false,
                required_ok: val > 0,
            }
        }
    }

    impl<A: Allocator + Clone, const MAY_REQ: bool> PartialEq for MockMsg<A, MAY_REQ> {
        fn eq(&self, other: &Self) -> bool {
            if self.has_nan || other.has_nan {
                // Simulate IEEE NaN non-equality.
                return false;
            }
            self.val == other.val && self.required_ok == other.required_ok
        }
    }

    impl<A: Allocator + Clone, const MAY_REQ: bool> CloneIn<A> for MockMsg<A, MAY_REQ> {
        fn clone_in(&self, alloc: A) -> Self {
            Self {
                alloc,
                val: self.val,
                has_nan: self.has_nan,
                required_ok: self.required_ok,
            }
        }
    }

    impl<A: Allocator + Clone, const MAY_REQ: bool> DeallocateIn<A> for MockMsg<A, MAY_REQ> {
        unsafe fn deallocate_in(self, _alloc: &A) {
            drop(self);
        }
    }

    impl<A: Allocator + Clone, const MAY_REQ: bool> Message for MockMsg<A, MAY_REQ> {
        type Alloc = A;
        const FULL_NAME: &'static str = "test.MockMsg";
        const MAY_HAVE_REQUIRED: bool = MAY_REQ;

        fn new_in(alloc: A) -> Self {
            Self {
                alloc,
                val: 0,
                has_nan: false,
                required_ok: false,
            }
        }

        fn allocator(&self) -> &A {
            &self.alloc
        }

        fn encode<B: BufMut>(&self, buf: &mut B) {
            if self.has_nan {
                buf.put_slice(&[2, 0]);
            }
            if self.val != 0 {
                buf.put_slice(&[1, self.val as u8]);
            }
            if self.required_ok && self.val == 0 {
                buf.put_slice(&[3, 1]);
            }
        }

        fn encode_in<B: BufMut>(&self, _alloc: A, buf: &mut B) {
            self.encode(buf);
        }

        fn encode_to_vec(&self) -> Vec<u8> {
            let mut out = Vec::new();
            self.encode(&mut out);
            out
        }

        fn encode_to_vec_in(&self, alloc: A) -> AllocVec<u8, A> {
            let mut out = AllocVec::new_in(alloc);
            let mut tmp = Vec::new();
            self.encode(&mut tmp);
            out.extend_from_slice(&tmp);
            out
        }

        fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
            while buf.has_remaining() {
                if buf.remaining() < 2 {
                    return Err(DecodeError::UnexpectedEof);
                }
                let tag = buf.get_u8();
                let v = buf.get_u8();
                match tag {
                    1 => {
                        self.val = i32::from(v);
                        if v > 0 {
                            self.required_ok = true;
                        }
                    }
                    2 => {
                        self.has_nan = true;
                    }
                    3 => {
                        self.required_ok = v != 0;
                    }
                    0xff => return Err(DecodeError::InvalidUtf8),
                    _ => return Err(DecodeError::InvalidTag),
                }
            }
            Ok(())
        }

        fn unknown_fields(&self) -> impl Iterator<Item = UnknownField<'_>> + '_ {
            iter::empty()
        }

        fn validate(&self) -> Result<(), DecodeError> {
            if MAY_REQ && !self.required_ok {
                return Err(DecodeError::MissingRequiredField { field_number: 3 });
            }
            Ok(())
        }
    }

    #[derive(Clone)]
    struct LocalAlloc(Rc<Cell<usize>>);

    unsafe impl Allocator for LocalAlloc {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            self.0.set(self.0.get() + 1);
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            unsafe { Global.deallocate(ptr, layout) }
        }
    }

    #[test]
    fn send_sync_for_global_lazy() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Lazy<MockMsg<Global, false>>>();
        assert_send_sync::<Lazy<MockMsg<Global, true>>>();
    }

    #[test]
    fn non_send_allocator_works_single_threaded() {
        let count = Rc::new(Cell::new(0usize));
        let alloc = LocalAlloc(Rc::clone(&count));
        let lazy = Lazy::<MockMsg<LocalAlloc, false>>::from_raw_in(&[1, 42], alloc);
        assert!(!lazy.is_parsed());
        assert_eq!(lazy.raw_bytes(), Some(&[1u8, 42][..]));
        assert_eq!(lazy.get().unwrap().val, 42);
        assert!(lazy.is_parsed());
        assert!(count.get() >= 1);
    }

    #[test]
    fn concurrent_get_parses_at_most_once() {
        #[derive(Clone)]
        struct CountingAlloc(Arc<AtomicUsize>);

        unsafe impl Allocator for CountingAlloc {
            fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
                Global.allocate(layout)
            }

            unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
                unsafe { Global.deallocate(ptr, layout) }
            }
        }

        #[derive(Debug, Clone, PartialEq, CloneIn, DeallocateIn)]
        struct CountedMsg {
            val: i32,
        }

        impl Message for CountedMsg {
            type Alloc = CountingAlloc;
            const FULL_NAME: &'static str = "test.CountedMsg";

            fn new_in(alloc: CountingAlloc) -> Self {
                alloc.0.fetch_add(1, Ordering::SeqCst);
                Self { val: 0 }
            }

            fn allocator(&self) -> &CountingAlloc {
                panic!("unused in test")
            }

            fn encode<B: BufMut>(&self, _buf: &mut B) {}
            fn encode_in<B: BufMut>(&self, _alloc: CountingAlloc, _buf: &mut B) {}
            fn encode_to_vec(&self) -> Vec<u8> {
                Vec::new()
            }
            fn encode_to_vec_in(&self, alloc: CountingAlloc) -> AllocVec<u8, CountingAlloc> {
                AllocVec::new_in(alloc)
            }
            fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
                while buf.has_remaining() {
                    self.val = i32::from(buf.get_u8());
                }
                Ok(())
            }
            fn unknown_fields(&self) -> impl Iterator<Item = UnknownField<'_>> + '_ {
                iter::empty()
            }
        }

        let parses = Arc::new(AtomicUsize::new(0));
        let lazy = Arc::new(Lazy::<CountedMsg>::from_raw_in(
            &[99],
            CountingAlloc(Arc::clone(&parses)),
        ));
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let lazy = Arc::clone(&lazy);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                assert_eq!(lazy.get().unwrap().val, 99);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(lazy.is_parsed());
        assert_eq!(parses.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn get_mut_materialize_and_into_inner_release_raw_bytes() {
        let mut lazy = Lazy::<MockMsg>::from_raw(&[1, 7]);
        assert!(!lazy.is_parsed());
        assert_eq!(lazy.raw_bytes(), Some(&[1u8, 7][..]));
        assert!(lazy.as_parsed().is_none());

        assert_eq!(lazy.get().unwrap().val, 7);
        assert!(lazy.is_parsed());
        assert!(lazy.as_parsed().is_some());
        // Still retains raw bytes until mutated / materialized.
        assert_eq!(lazy.raw_bytes(), Some(&[1u8, 7][..]));

        lazy.get_mut().unwrap().val = 12;
        assert!(lazy.raw_bytes().is_none());
        assert_eq!(lazy.get().unwrap().val, 12);

        let mut lazy2 = Lazy::<MockMsg>::from_raw(&[1, 9]);
        assert_eq!(lazy2.materialize().unwrap().val, 9);
        assert!(lazy2.raw_bytes().is_none());
        assert_eq!(lazy2.into_inner().unwrap().val, 9);
    }

    #[test]
    fn error_is_not_poisoned_and_raw_bytes_remain_intact() {
        let mut lazy = Lazy::<MockMsg>::from_raw(&[0xff, 0]);
        assert_eq!(lazy.get(), Err(DecodeError::InvalidUtf8));
        assert!(!lazy.is_parsed());
        assert_eq!(lazy.raw_bytes(), Some(&[0xffu8, 0][..]));
        assert_eq!(lazy.get(), Err(DecodeError::InvalidUtf8));
        assert_eq!(lazy.get_mut(), Err(DecodeError::InvalidUtf8));
        assert_eq!(lazy.raw_bytes(), Some(&[0xffu8, 0][..]));
    }

    #[test]
    fn partial_eq_always_parses_no_raw_shortcut() {
        // Equal semantically even with different wire bytes (extra redundant tag 1=5 before tag 1=7).
        let unparsed = Lazy::<MockMsg>::from_raw(&[1, 5, 1, 7]);
        let parsed = Lazy::<MockMsg>::from_message(MockMsg::with_value(Global, 7));
        assert_eq!(unparsed, parsed);
        assert!(unparsed.is_parsed());

        // Identical raw bytes containing NaN must still evaluate to false!
        let nan_a = Lazy::<MockMsg>::from_raw(&[2, 0]);
        let nan_b = Lazy::<MockMsg>::from_raw(&[2, 0]);
        assert_ne!(nan_a, nan_b);

        // Identical corrupt bytes also evaluate to false.
        let bad_a = Lazy::<MockMsg>::from_raw(&[0xff, 0]);
        let bad_b = Lazy::<MockMsg>::from_raw(&[0xff, 0]);
        assert_ne!(bad_a, bad_b);
    }

    #[test]
    fn debug_and_clone_do_not_parse_unparsed_lazy() {
        let lazy = Lazy::<MockMsg>::from_raw(&[0xff, 0]);
        let dbg = format!("{lazy:?}");
        assert!(dbg.contains("Lazy::Unparsed"), "got {dbg}");
        assert!(dbg.contains("raw_len: 2"), "got {dbg}");
        assert!(!lazy.is_parsed());

        let cloned = lazy.clone();
        assert!(!lazy.is_parsed());
        assert!(!cloned.is_parsed());
        assert_eq!(cloned.raw_bytes(), Some(&[0xffu8, 0][..]));

        let count = Rc::new(Cell::new(0usize));
        let alloc = LocalAlloc(Rc::clone(&count));
        let raw_global = Lazy::<MockMsg<LocalAlloc, false>>::from_raw_in(
            &[1, 5],
            LocalAlloc(Rc::new(Cell::new(0))),
        );
        let cloned_local = raw_global.clone_in(alloc);
        assert!(!cloned_local.is_parsed());
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn validate_respects_may_have_required_flag() {
        // Without required fields: invalid raw bytes do not get parsed by validate().
        let no_req = Lazy::<MockMsg<Global, false>>::from_raw(&[0xff, 0]);
        no_req
            .validate()
            .expect("skips parse when !MAY_HAVE_REQUIRED");
        assert!(!no_req.is_parsed());

        // With MAY_HAVE_REQUIRED = true: validate() parses and checks required field.
        let missing = Lazy::<MockMsg<Global, true>>::from_raw(&[1, 0]);
        assert_eq!(
            missing.validate(),
            Err(DecodeError::MissingRequiredField { field_number: 3 })
        );
        assert!(missing.is_parsed());

        let corrupt = Lazy::<MockMsg<Global, true>>::from_raw(&[0xff, 0]);
        assert_eq!(corrupt.validate(), Err(DecodeError::InvalidUtf8));

        let valid = Lazy::<MockMsg<Global, true>>::from_raw(&[1, 5]);
        valid.validate().expect("required field satisfied");
    }

    #[test]
    fn merge_with_invalidates_cached_parse_or_updates_parsed() {
        let mut lazy = Lazy::<MockMsg>::from_raw(&[1, 5]);
        assert_eq!(lazy.get().unwrap().val, 5);
        assert!(lazy.is_parsed());

        lazy.__merge_with(
            0,
            (),
            |(), raw| {
                raw.extend_from_slice(&[1, 9]);
                Ok(())
            },
            |(), _| panic!("expected raw path for GivenRight"),
        )
        .unwrap();
        assert!(!lazy.is_parsed());
        assert_eq!(lazy.get().unwrap().val, 9);

        let mut from_msg = Lazy::<MockMsg>::from_message(MockMsg::with_value(Global, 5));
        from_msg
            .__merge_with(
                0,
                (),
                |(), _| panic!("expected parsed path for GivenLeft"),
                |(), msg| msg.merge_from(&mut &[1u8, 11][..]),
            )
            .unwrap();
        assert!(from_msg.is_parsed());
        assert_eq!(from_msg.get().unwrap().val, 11);
    }

    #[test]
    fn constructors_and_unparsed_into_inner() {
        let a = Lazy::<MockMsg>::new();
        let b = Lazy::<MockMsg>::default();
        let c = Lazy::<MockMsg>::default_in(Global);
        assert!(!a.is_parsed());
        assert!(!b.is_parsed());
        assert!(!c.is_parsed());
        assert_eq!(a.raw_bytes(), Some(&[][..]));

        let mut vec_in = AllocVec::new_in(Global);
        vec_in.extend_from_slice(&[1, 33]);
        let from_vec = Lazy::<MockMsg>::from_raw_vec(vec_in);
        assert!(!from_vec.is_parsed());
        assert_eq!(from_vec.raw_bytes(), Some(&[1u8, 33][..]));
        let owned = from_vec.into_inner().expect("unparsed into_inner ok");
        assert_eq!(owned.val, 33);

        let bad = Lazy::<MockMsg>::from_raw(&[0xff, 0]);
        assert_eq!(bad.into_inner().unwrap_err(), DecodeError::InvalidUtf8);
    }

    #[test]
    fn parsed_clone_and_debug_cover_both_variants() {
        // Post-get() (both left and right exist): clone copies raw bytes so clone stays unparsed.
        let lazy_both = Lazy::<MockMsg>::from_raw(&[1, 21]);
        assert_eq!(lazy_both.get().unwrap().val, 21);
        assert!(lazy_both.is_parsed());
        let cloned_both = lazy_both.clone();
        assert!(!cloned_both.is_parsed());
        assert_eq!(cloned_both.raw_bytes(), Some(&[1u8, 21][..]));
        assert_eq!(cloned_both.get().unwrap().val, 21);

        // From message / post-materialize (left-only): Debug shows Lazy::Parsed and Clone clones M.
        let mut lazy_left = Lazy::<MockMsg>::from_raw(&[1, 22]);
        lazy_left.materialize().unwrap();
        let dbg = format!("{lazy_left:?}");
        assert!(dbg.contains("Lazy::Parsed"), "got {dbg}");
        let cloned_left = lazy_left.clone_in(Global);
        assert!(cloned_left.is_parsed());
        assert!(cloned_left.raw_bytes().is_none());
        assert_eq!(cloned_left.get().unwrap().val, 22);
    }

    #[test]
    fn partial_eq_short_circuits_on_left_error() {
        let lhs_bad = Lazy::<MockMsg>::from_raw(&[0xff, 0]);
        let rhs_unparsed = Lazy::<MockMsg>::from_raw(&[1, 5]);
        assert_ne!(lhs_bad, rhs_unparsed);
        assert!(!lhs_bad.is_parsed());
        // Short-circuit: rhs_unparsed must not be decoded or mutated when lhs fails.
        assert!(!rhs_unparsed.is_parsed());
    }

    #[test]
    fn merge_with_preserves_recursion_limit_and_frame_boundaries() {
        // Depth >= RECURSION_LIMIT is enforced on deferred get().
        let mut over = Lazy::<MockMsg>::new();
        over.__merge_with(
            RECURSION_LIMIT,
            (),
            |(), raw| {
                raw.extend_from_slice(&[1, 5]);
                Ok(())
            },
            |(), _| panic!("expected raw path"),
        )
        .unwrap();
        assert_eq!(over.get().unwrap_err(), DecodeError::RecursionLimitExceeded);
        assert_eq!(
            over.clone().get().unwrap_err(),
            DecodeError::RecursionLimitExceeded
        );

        // Multiple non-empty frames do not splice truncated frame 1 ([1]) into frame 2 ([9]).
        let mut multi = Lazy::<MockMsg>::new();
        multi
            .__merge_with(
                0,
                (),
                |(), raw| {
                    raw.extend_from_slice(&[1]);
                    Ok(())
                },
                |(), _| panic!("expected raw path"),
            )
            .unwrap();
        multi
            .__merge_with(
                0,
                (),
                |(), raw| {
                    raw.extend_from_slice(&[9]);
                    Ok(())
                },
                |(), _| panic!("expected raw path"),
            )
            .unwrap();
        assert_eq!(multi.get().unwrap_err(), DecodeError::UnexpectedEof);
        // Frame boundaries survive CloneIn too.
        assert_eq!(
            multi.clone_in(Global).get().unwrap_err(),
            DecodeError::UnexpectedEof
        );
    }

    #[test]
    fn raw_wire_omits_inline_alloc_and_deallocates_cleanly() {
        use ::core::mem;

        // 3 words (`UnmanagedVec`) + 1 word (`Option<UnmanagedBox>`), no inline allocator copies.
        assert_eq!(
            mem::size_of::<RawWire<&'static Global>>(),
            4 * mem::size_of::<usize>()
        );

        #[derive(Clone, Debug, Default)]
        struct TrackingAlloc {
            live: Rc<Cell<usize>>,
            freed: Rc<Cell<usize>>,
        }

        impl TrackingAlloc {
            fn live(&self) -> usize {
                self.live.get()
            }

            fn freed(&self) -> usize {
                self.freed.get()
            }
        }

        unsafe impl Allocator for TrackingAlloc {
            fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
                let ptr = Global.allocate(layout)?;
                self.live.set(self.live.get() + 1);
                Ok(ptr)
            }

            unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
                let live = self.live.get();
                assert!(live > 0, "deallocate without matching live allocation");
                self.live.set(live - 1);
                self.freed.set(self.freed.get() + 1);
                unsafe { Global.deallocate(ptr, layout) }
            }
        }

        // 1. Unparsed drop.
        let a1 = TrackingAlloc::default();
        let unparsed = Lazy::<MockMsg<TrackingAlloc, false>>::from_raw_in(&[1, 10], a1.clone());
        assert_eq!(a1.live(), 1);
        drop(unparsed);
        assert_eq!(a1.live(), 0);
        assert_eq!(a1.freed(), 1);

        // 2. Parsed-both drop (`GivenRight` with populated `left_cell`).
        let a2 = TrackingAlloc::default();
        let both = Lazy::<MockMsg<TrackingAlloc, false>>::from_raw_in(&[1, 20], a2.clone());
        assert_eq!(both.get().unwrap().val, 20);
        assert_eq!(a2.live(), 1);
        drop(both);
        assert_eq!(a2.live(), 0);
        assert_eq!(a2.freed(), 1);

        // 3. `get_mut()` and `materialize()` eagerly free `RawWire` before `Lazy` drops.
        let a3 = TrackingAlloc::default();
        let mut via_mut = Lazy::<MockMsg<TrackingAlloc, false>>::from_raw_in(&[1, 30], a3.clone());
        assert_eq!(a3.live(), 1);
        via_mut.get_mut().unwrap().val = 31;
        assert_eq!(a3.live(), 0);
        assert!(via_mut.raw_bytes().is_none());
        drop(via_mut);
        assert_eq!(a3.live(), 0);

        let a4 = TrackingAlloc::default();
        let mut via_mat = Lazy::<MockMsg<TrackingAlloc, false>>::from_raw_in(&[1, 40], a4.clone());
        assert_eq!(a4.live(), 1);
        assert_eq!(via_mat.materialize().unwrap().val, 40);
        assert_eq!(a4.live(), 0);
        drop(via_mat);
        assert_eq!(a4.live(), 0);

        // 4. `into_inner()` frees `RawWire` on both `Ok` and `Err`.
        let a5 = TrackingAlloc::default();
        let ok_lazy = Lazy::<MockMsg<TrackingAlloc, false>>::from_raw_in(&[1, 50], a5.clone());
        assert_eq!(ok_lazy.into_inner().unwrap().val, 50);
        assert_eq!(a5.live(), 0);

        let a6 = TrackingAlloc::default();
        let err_lazy = Lazy::<MockMsg<TrackingAlloc, false>>::from_raw_in(&[0xff, 0], a6.clone());
        assert_eq!(err_lazy.into_inner().unwrap_err(), DecodeError::InvalidUtf8);
        assert_eq!(a6.live(), 0);

        // 5. Multi-frame `__merge_with` (including appending to existing `frame_ends`) + `clone_in`.
        let a7 = TrackingAlloc::default();
        let mut multi = Lazy::<MockMsg<TrackingAlloc, false>>::new_in(a7.clone());
        for frame in [&[1u8, 1][..], &[1u8, 2][..], &[1u8, 3][..]] {
            multi
                .__merge_with(
                    0,
                    (),
                    |(), raw| {
                        raw.extend_from_slice(frame);
                        Ok(())
                    },
                    |(), _| panic!("expected raw path"),
                )
                .unwrap();
        }
        // bytes vec + frame_ends box + frame_ends inner vec = 3 live allocations.
        assert_eq!(a7.live(), 3);

        let a8 = TrackingAlloc::default();
        let cloned = multi.clone_in(a8.clone());
        assert_eq!(a8.live(), 3);
        assert_eq!(cloned.get().unwrap().val, 3);

        multi.get_mut().unwrap().val = 9;
        assert_eq!(a7.live(), 0);
        assert_eq!(a8.live(), 3);

        drop(multi);
        drop(cloned);
        assert_eq!(a7.live(), 0);
        assert_eq!(a8.live(), 0);
    }
}
