//! Generated `google.protobuf` types for puroro (descriptors + WKTs).
//!
//! Enable Cargo features `descriptors` and/or `wkt` (both are on by default).
//! See the crate README for the feature table and dependency notes.
//!
//! With `wkt`, hand-written helpers live on
//! [`Timestamp`](crate::google::protobuf::Timestamp) /
//! [`Duration`](crate::google::protobuf::Duration) (see the `timestamp` /
//! `duration` modules). They are not emitted by the plugin.
//!
//! **Not an official Google product.** Prefer
//! [`google-protobuf`](https://crates.io/crates/google-protobuf) for production.

#![allow(clippy::absolute_paths)]
#![allow(clippy::match_single_binding)]

include!(concat!(env!("OUT_DIR"), "/generated_lib.rs"));

#[cfg(feature = "wkt")]
mod duration;
#[cfg(feature = "wkt")]
mod timestamp;

#[cfg(feature = "wkt")]
pub use duration::DurationError;
#[cfg(feature = "wkt")]
pub use timestamp::TimestampError;

#[cfg(test)]
mod tests {
    #[cfg(feature = "descriptors")]
    mod descriptors {
        use crate::google::protobuf::{
            DescriptorProto, FileDescriptorProto, FileDescriptorSet, FileOptions,
            MethodDescriptorProto,
        };
        use ::puroro::{BytesMut, Message};

        #[test]
        fn file_descriptor_set_round_trip() {
            let mut file = FileDescriptorProto::new();
            file.name_mut().set(b"demo.proto");
            file.package_mut().set(b"demo");
            let mut msg = DescriptorProto::new();
            msg.name_mut().set(b"Task");
            file.message_type_mut().push(msg);

            let mut set = FileDescriptorSet::new();
            set.file_mut().push(file);

            let decoded: FileDescriptorSet =
                FileDescriptorSet::decode(&set.encode_to_vec()[..]).expect("decode");
            assert_eq!(decoded.file().len(), 1);
            assert_eq!(decoded.file()[0].name(), Some(b"demo.proto".as_slice()));
            assert_eq!(decoded.file()[0].package(), Some(b"demo".as_slice()));
            assert_eq!(
                decoded.file()[0].message_type()[0].name(),
                Some(b"Task".as_slice())
            );
            assert_eq!(
                FileDescriptorSet::<::allocator_api2::alloc::Global>::FULL_NAME,
                "google.protobuf.FileDescriptorSet"
            );
        }

        #[test]
        fn descriptor_default_zero_is_option_and_custom_default_is_optional() {
            // `[default = false]` matches `bool::default()`, so Model 2 emits `Option<bool>`.
            let method = MethodDescriptorProto::new();
            let cs: Option<bool> = method.client_streaming();
            assert_eq!(cs, None);
            assert!(!cs.unwrap_or_default());

            // `[default = true]` differs from `bool::default()`, so Model 2 emits `Optional<bool, _>`.
            let opts = FileOptions::new();
            assert!(opts.cc_enable_arenas().is_none());
            assert!(!opts.cc_enable_arenas().is_some());
            assert!(opts.cc_enable_arenas().get());
            assert!(opts.cc_enable_arenas().unwrap_or_default());
        }

        #[test]
        fn embedded_file_descriptor_set_is_non_empty() {
            assert!(
                !crate::descriptors::FILE_DESCRIPTOR_SET.is_empty(),
                "plugin should embed proto_file bodies when descriptors feature is on"
            );
        }
    }

    #[cfg(feature = "wkt")]
    mod wkt {
        use crate::google::protobuf::{Duration, Empty, Timestamp};
        use ::puroro::Message;

        #[test]
        fn timestamp_round_trip() {
            let mut ts = Timestamp::new();
            *ts.seconds_mut() = 1_700_000_000;
            *ts.nanos_mut() = 123;
            let decoded: Timestamp = Timestamp::decode(&ts.encode_to_vec()[..]).expect("decode");
            assert_eq!(decoded.seconds(), 1_700_000_000);
            assert_eq!(decoded.nanos(), 123);
            assert_eq!(
                Timestamp::<::allocator_api2::alloc::Global>::FULL_NAME,
                "google.protobuf.Timestamp"
            );
        }

        #[test]
        fn duration_and_empty_construct() {
            let mut d = Duration::new();
            *d.seconds_mut() = -1;
            *d.nanos_mut() = 500_000_000;
            let _ = Empty::new();
            let decoded: Duration = Duration::decode(&d.encode_to_vec()[..]).expect("decode");
            assert_eq!(decoded.seconds(), -1);
            assert_eq!(decoded.nanos(), 500_000_000);
        }
    }
}
