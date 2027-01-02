//! Optional [`tonic::codec::Codec`] adapter for [`Message`] types.
//!
//! Enabled with the `tonic` Cargo feature. This module does not implement
//! HTTP/2, gRPC framing, or service/stub codegen — only the byte codec used by
//! those layers.
//!
//! # Using gRPC with generated stubs
//!
//! `protoc-gen-puroro`, when built with `--features tonic`, emits tonic client
//! and server modules for `.proto` files that declare `service` or `rpc`.
//! Enable the generated crate's `tonic` feature, implement the service trait,
//! then serve or connect with `tonic`.
//!
//! Custom allocators are not supported on that path: tonic constructs the codec
//! via [`Default`], so decode uses [`allocator_api2::alloc::Global`], and
//! [`Codec`] requires `Encode` and `Decode` to be `Send + 'static`. Use the
//! experimental `puroro-rpc` crate for allocator-aware gRPC including `&Bump`
//! — see
//! [puroro README — Allocator-aware gRPC with `puroro-rpc`](https://github.com/wada314/puroro/blob/master/README.md#allocator-aware-grpc-with-puroro-rpc-experimental)
//! — or message APIs such as [`Message::new_in`] outside gRPC.
//!
//! For the full walkthrough covering generation, dependencies, implementation,
//! and calls, see
//! [puroro README — gRPC stubs (tonic)](https://github.com/wada314/puroro/blob/master/README.md#grpc-stubs-tonic).
//!
//! # Custom allocators in hand-rolled codecs
//!
//! [`PuroroCodec::with_alloc`] and [`PuroroDecoder::with_alloc`] exist for
//! hand-rolled tonic wiring. They still require `U::Alloc: Clone + Send +
//! 'static` because of tonic's [`Codec`] bounds, and generated stubs do not
//! call them.
//!
//! [`tonic::codec::Codec`]: https://docs.rs/tonic/latest/tonic/codec/trait.Codec.html
//! [`allocator_api2::alloc::Global`]: https://docs.rs/allocator-api2/latest/allocator_api2/alloc/struct.Global.html

use ::core::clone::Clone;
use ::core::default::Default;
use ::core::fmt;
use ::core::marker::PhantomData;
use ::tonic::Status;
use ::tonic::codec::{BufferSettings, Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};

use crate::error::DecodeError;
use crate::message::Message;

/// A [`tonic::codec::Codec`] that implements `application/grpc+proto` via this crate.
///
/// `T` is the outbound message type and `U` is the inbound message type. On a
/// server for a unary RPC, `T` is typically the response type and `U` is the
/// request type; on a client, the roles are reversed.
///
/// Generated `tonic` stubs construct this codec with [`Default`], and
/// [`tonic::codec::Codec`] requires `Send + 'static` message types, so inbound
/// decode on that path always uses [`allocator_api2::alloc::Global`]. For
/// custom-allocator gRPC, see `puroro-rpc` in the repository README.
/// Walkthrough:
/// [gRPC stubs (tonic)](https://github.com/wada314/puroro/blob/master/README.md#grpc-stubs-tonic).
///
/// The decode allocator is cloned for each inbound message.
///
/// [`tonic::codec::Codec`]: https://docs.rs/tonic/latest/tonic/codec/trait.Codec.html
/// [`allocator_api2::alloc::Global`]: https://docs.rs/allocator-api2/latest/allocator_api2/alloc/struct.Global.html
pub struct PuroroCodec<T, U: Message> {
    decode_alloc: U::Alloc,
    _pd: PhantomData<fn() -> T>,
}

impl<T, U> Clone for PuroroCodec<T, U>
where
    U: Message,
    U::Alloc: Clone,
{
    fn clone(&self) -> Self {
        Self {
            decode_alloc: self.decode_alloc.clone(),
            _pd: PhantomData,
        }
    }
}

impl<T, U> fmt::Debug for PuroroCodec<T, U>
where
    U: Message,
    U::Alloc: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PuroroCodec")
            .field("decode_alloc", &self.decode_alloc)
            .finish()
    }
}

impl<T, U> PuroroCodec<T, U>
where
    U: Message,
    U::Alloc: Default,
{
    /// Creates a codec that decodes with `U::Alloc::default()`.
    pub fn new() -> Self {
        Self::with_alloc(U::Alloc::default())
    }
}

impl<T, U: Message> PuroroCodec<T, U> {
    /// Creates a codec that decodes inbound messages with `decode_alloc`.
    pub fn with_alloc(decode_alloc: U::Alloc) -> Self {
        Self {
            decode_alloc,
            _pd: PhantomData,
        }
    }
}

impl<T, U> Default for PuroroCodec<T, U>
where
    U: Message,
    U::Alloc: Default,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<T, U> PuroroCodec<T, U>
where
    T: Message + Send + 'static,
    T::Alloc: Clone,
    U: Message + Send + 'static,
    U::Alloc: Clone + Send,
{
    /// Builds an encoder with explicit buffer settings.
    pub fn raw_encoder(buffer_settings: BufferSettings) -> <Self as Codec>::Encoder {
        PuroroEncoder {
            _pd: PhantomData,
            buffer_settings,
        }
    }

    /// Builds a decoder with explicit buffer settings and a clone of this
    /// codec's decode allocator.
    pub fn raw_decoder(&self, buffer_settings: BufferSettings) -> <Self as Codec>::Decoder {
        PuroroDecoder {
            alloc: self.decode_alloc.clone(),
            buffer_settings,
        }
    }
}

impl<T, U> Codec for PuroroCodec<T, U>
where
    T: Message + Send + 'static,
    T::Alloc: Clone,
    U: Message + Send + 'static,
    U::Alloc: Clone + Send + 'static,
{
    type Encode = T;
    type Decode = U;

    type Encoder = PuroroEncoder<T>;
    type Decoder = PuroroDecoder<U>;

    fn encoder(&mut self) -> Self::Encoder {
        PuroroEncoder {
            _pd: PhantomData,
            buffer_settings: BufferSettings::default(),
        }
    }

    fn decoder(&mut self) -> Self::Decoder {
        PuroroDecoder {
            alloc: self.decode_alloc.clone(),
            buffer_settings: BufferSettings::default(),
        }
    }
}

/// A [`tonic::codec::Encoder`] that knows how to encode `T`.
///
/// [`Encoder::encode`] delegates to [`Message::encode_in`] using
/// `item.allocator().clone()`.
///
/// [`tonic::codec::Encoder`]: https://docs.rs/tonic/latest/tonic/codec/trait.Encoder.html
pub struct PuroroEncoder<T> {
    _pd: PhantomData<fn() -> T>,
    buffer_settings: BufferSettings,
}

impl<T> Clone for PuroroEncoder<T> {
    fn clone(&self) -> Self {
        Self {
            _pd: PhantomData,
            buffer_settings: self.buffer_settings,
        }
    }
}

impl<T> fmt::Debug for PuroroEncoder<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PuroroEncoder")
            .field("buffer_settings", &self.buffer_settings)
            .finish()
    }
}

impl<T> PuroroEncoder<T> {
    /// Creates an encoder with explicit buffer settings.
    pub fn new(buffer_settings: BufferSettings) -> Self {
        Self {
            _pd: PhantomData,
            buffer_settings,
        }
    }
}

impl<T> Default for PuroroEncoder<T> {
    fn default() -> Self {
        Self::new(BufferSettings::default())
    }
}

impl<T> Encoder for PuroroEncoder<T>
where
    T: Message,
    T::Alloc: Clone,
{
    type Item = T;
    type Error = Status;

    fn encode(&mut self, item: Self::Item, buf: &mut EncodeBuf<'_>) -> Result<(), Self::Error> {
        // puroro encode into a growing buffer is infallible.
        Message::encode_in(&item, item.allocator().clone(), buf);
        Ok(())
    }

    fn buffer_settings(&self) -> BufferSettings {
        self.buffer_settings
    }
}

/// A [`tonic::codec::Decoder`] that knows how to decode `U`.
///
/// [`tonic::codec::Decoder`]: https://docs.rs/tonic/latest/tonic/codec/trait.Decoder.html
pub struct PuroroDecoder<U: Message> {
    alloc: U::Alloc,
    buffer_settings: BufferSettings,
}

impl<U> Clone for PuroroDecoder<U>
where
    U: Message,
    U::Alloc: Clone,
{
    fn clone(&self) -> Self {
        Self {
            alloc: self.alloc.clone(),
            buffer_settings: self.buffer_settings,
        }
    }
}

impl<U> fmt::Debug for PuroroDecoder<U>
where
    U: Message,
    U::Alloc: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PuroroDecoder")
            .field("alloc", &self.alloc)
            .field("buffer_settings", &self.buffer_settings)
            .finish()
    }
}

impl<U> PuroroDecoder<U>
where
    U: Message,
    U::Alloc: Default,
{
    /// Creates a decoder with `U::Alloc::default()` and the given buffer settings.
    pub fn new(buffer_settings: BufferSettings) -> Self {
        Self::with_alloc(U::Alloc::default(), buffer_settings)
    }
}

impl<U: Message> PuroroDecoder<U> {
    /// Creates a decoder that builds each message with `alloc`.
    pub fn with_alloc(alloc: U::Alloc, buffer_settings: BufferSettings) -> Self {
        Self {
            alloc,
            buffer_settings,
        }
    }
}

impl<U> Default for PuroroDecoder<U>
where
    U: Message,
    U::Alloc: Default,
{
    fn default() -> Self {
        Self::new(BufferSettings::default())
    }
}

impl<U> Decoder for PuroroDecoder<U>
where
    U: Message,
    U::Alloc: Clone,
{
    type Item = U;
    type Error = Status;

    fn decode(&mut self, buf: &mut DecodeBuf<'_>) -> Result<Option<Self::Item>, Self::Error> {
        let mut msg = U::new_in(self.alloc.clone());
        msg.merge_from(buf).map_err(from_decode_error)?;
        if U::MAY_HAVE_REQUIRED {
            msg.validate().map_err(from_decode_error)?;
        }
        Ok(Some(msg))
    }

    fn buffer_settings(&self) -> BufferSettings {
        self.buffer_settings
    }
}

fn from_decode_error(error: DecodeError) -> Status {
    // Protobuf parse failures map to INTERNAL, matching tonic-prost and
    // https://github.com/grpc/grpc/blob/master/doc/statuscodes.md
    Status::internal(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::allocator_api2::alloc::{AllocError, Allocator, Global, Layout};
    use ::allocator_api2::vec::Vec as AllocVec;
    use ::bytes::{Buf, BufMut};
    use ::core::iter;
    use ::core::pin::{Pin, pin};
    use ::core::ptr::NonNull;
    use ::core::sync::atomic::{AtomicUsize, Ordering};
    use ::core::task::{Context, Poll, Waker};
    use ::futures_core::Stream;
    use ::std::sync::Arc;
    use ::tonic::Streaming;
    use ::tonic::codec::EncodeBody;

    use crate::unknown::UnknownField;

    struct SingleItem<T>(Option<Result<T, Status>>);

    impl<T> Unpin for SingleItem<T> {}

    impl<T> Stream for SingleItem<T> {
        type Item = Result<T, Status>;

        fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Ready(self.get_mut().0.take())
        }
    }

    #[derive(Clone, Debug)]
    struct CountingAlloc(Arc<AtomicUsize>);

    impl CountingAlloc {
        fn new() -> Self {
            Self(Arc::new(AtomicUsize::new(0)))
        }

        fn count(&self) -> usize {
            self.0.load(Ordering::SeqCst)
        }
    }

    unsafe impl Allocator for CountingAlloc {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            unsafe { Global.deallocate(ptr, layout) }
        }
    }

    /// Test message with a nested length-delimited (`LEN`) message field (tag 1)
    /// containing a `bytes` field (tag 1). `encode_in` builds the LEN scratch
    /// buffer with the supplied allocator, whereas `encode` uses `Global`.
    struct NestedLenMsg {
        alloc: CountingAlloc,
        nested_payload: AllocVec<u8, CountingAlloc>,
    }

    impl NestedLenMsg {
        fn with_payload(alloc: CountingAlloc, payload: &[u8]) -> Self {
            let mut nested_payload = AllocVec::new_in(alloc.clone());
            nested_payload.extend_from_slice(payload);
            Self {
                alloc,
                nested_payload,
            }
        }

        fn write_len_frame<A: Allocator, B: BufMut>(&self, scratch_alloc: A, buf: &mut B) {
            let mut scratch = AllocVec::new_in(scratch_alloc);
            let payload_len =
                u8::try_from(self.nested_payload.len()).expect("test payload fits in 1-byte len");
            assert!(payload_len < 0x80);
            scratch.push(0x0a);
            scratch.push(payload_len);
            scratch.extend_from_slice(&self.nested_payload);

            let nested_len = u8::try_from(scratch.len()).expect("nested frame fits in 1-byte len");
            assert!(nested_len < 0x80);
            buf.put_u8(0x0a);
            buf.put_u8(nested_len);
            buf.put_slice(&scratch);
        }
    }

    impl Message for NestedLenMsg {
        type Alloc = CountingAlloc;
        const FULL_NAME: &'static str = "test.NestedLenMsg";

        fn new_in(alloc: CountingAlloc) -> Self {
            Self {
                nested_payload: AllocVec::new_in(alloc.clone()),
                alloc,
            }
        }

        fn allocator(&self) -> &CountingAlloc {
            &self.alloc
        }

        fn encode<B: BufMut>(&self, buf: &mut B) {
            self.write_len_frame(Global, buf);
        }

        fn encode_in<B: BufMut>(&self, alloc: CountingAlloc, buf: &mut B) {
            self.write_len_frame(alloc, buf);
        }

        fn encode_to_vec(&self) -> Vec<u8> {
            let mut out = Vec::new();
            self.encode(&mut out);
            out
        }

        fn encode_to_vec_in(&self, alloc: CountingAlloc) -> AllocVec<u8, CountingAlloc> {
            let mut tmp = Vec::new();
            self.write_len_frame(alloc.clone(), &mut tmp);
            let mut out = AllocVec::new_in(alloc);
            out.extend_from_slice(&tmp);
            out
        }

        fn merge_from<B: Buf>(&mut self, buf: &mut B) -> Result<(), DecodeError> {
            while buf.has_remaining() {
                if buf.get_u8() != 0x0a || !buf.has_remaining() {
                    return Err(DecodeError::InvalidTag);
                }
                let outer_len = usize::from(buf.get_u8());
                if buf.remaining() < outer_len {
                    return Err(DecodeError::UnexpectedEof);
                }
                let mut outer = buf.take(outer_len);
                if outer.remaining() < 2 || outer.get_u8() != 0x0a {
                    return Err(DecodeError::InvalidTag);
                }
                let inner_len = usize::from(outer.get_u8());
                if outer.remaining() != inner_len {
                    return Err(DecodeError::UnexpectedEof);
                }
                self.nested_payload.clear();
                self.nested_payload.reserve(inner_len);
                while outer.has_remaining() {
                    self.nested_payload.push(outer.get_u8());
                }
            }
            Ok(())
        }

        fn unknown_fields(&self) -> impl Iterator<Item = UnknownField<'_>> + '_ {
            iter::empty()
        }
    }

    #[test]
    fn decode_error_maps_to_internal() {
        let status = from_decode_error(DecodeError::InvalidVarint);
        assert_eq!(status.code(), ::tonic::Code::Internal);
        assert!(status.message().contains("varint"));
    }

    #[test]
    fn encoder_uses_encode_in_with_item_allocator() {
        let payload = b"hello-len";
        let encode_alloc = CountingAlloc::new();
        let decode_alloc = CountingAlloc::new();
        let msg = NestedLenMsg::with_payload(encode_alloc.clone(), payload);

        // Sanity check: `Message::encode` uses `Global` and does not allocate from `encode_alloc`.
        let before_global_encode = encode_alloc.count();
        let mut global_wire = Vec::new();
        Message::encode(&msg, &mut global_wire);
        assert_eq!(encode_alloc.count(), before_global_encode);

        let before_encoder = encode_alloc.count();
        let encode_body = EncodeBody::new_client(
            PuroroCodec::<NestedLenMsg, NestedLenMsg>::raw_encoder(BufferSettings::default()),
            SingleItem(Some(Ok(msg))),
            None,
            None,
        );
        let mut streaming = Streaming::new_request(
            PuroroDecoder::<NestedLenMsg>::with_alloc(
                decode_alloc.clone(),
                BufferSettings::default(),
            ),
            encode_body,
            None,
            None,
        );

        let mut cx = Context::from_waker(Waker::noop());
        let decoded = match pin!(streaming.message()).poll(&mut cx) {
            Poll::Ready(Ok(Some(msg))) => msg,
            Poll::Ready(Ok(None)) => panic!("expected one encoded message"),
            Poll::Ready(Err(status)) => panic!("unexpected status: {status}"),
            Poll::Pending => panic!("expected EncodeBody + Streaming to resolve synchronously"),
        };

        assert!(
            encode_alloc.count() > before_encoder,
            "expected PuroroEncoder::encode to allocate nested LEN scratch via item.allocator()"
        );
        assert!(decode_alloc.count() > 0);
        assert_eq!(decoded.nested_payload.as_slice(), payload);
    }

    #[test]
    fn codec_encoder_decoder_clone_and_debug_without_message_bounds() {
        let alloc = CountingAlloc::new();
        let codec = PuroroCodec::<NestedLenMsg, NestedLenMsg>::with_alloc(alloc.clone());
        let cloned_codec = codec.clone();
        assert!(format!("{cloned_codec:?}").contains("PuroroCodec"));

        let encoder = PuroroEncoder::<NestedLenMsg>::new(BufferSettings::default());
        let cloned_encoder = encoder.clone();
        assert!(format!("{cloned_encoder:?}").contains("PuroroEncoder"));

        let decoder = PuroroDecoder::<NestedLenMsg>::with_alloc(alloc, BufferSettings::default());
        let cloned_decoder = decoder.clone();
        assert!(format!("{cloned_decoder:?}").contains("PuroroDecoder"));
    }
}
