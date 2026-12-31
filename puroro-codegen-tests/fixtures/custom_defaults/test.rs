//! Custom `[default = …]` on singular fields and oneof members (proto2).

use crate::custom_defaults::{Holder, Kind};
use ::puroro::{BytesMut, Message, OneofView};

#[test]
fn singular_custom_defaults_when_unset() {
    let msg = Holder::new();
    assert!(msg.max_retries().is_none());
    assert!(!msg.max_retries().is_some());
    assert_eq!(msg.max_retries().get(), 3);
    assert_eq!(msg.max_retries().unwrap_or_default(), 3);

    // `[default = 0]` equals `i32::default()`, so Model 2 emits `Option<i32>`.
    let zero_int: Option<i32> = msg.zero_int();
    assert_eq!(zero_int, None);
    assert_eq!(zero_int.unwrap_or_default(), 0);

    assert!(msg.flag().is_none());
    assert!(msg.flag().get());
    assert!(msg.flag().unwrap_or_default());

    assert!(msg.title().is_none());
    assert_eq!(msg.title().get(), b"hi");
    assert_eq!(msg.title().unwrap_or_default(), b"hi");

    assert!(msg.payload().is_none());
    assert_eq!(msg.payload().get(), b"a\0b");
    assert_eq!(msg.payload().unwrap_or_default(), b"a\0b");

    assert!(msg.kind().is_none());
    assert_eq!(msg.kind().get(), Kind::B);
    assert_eq!(msg.kind().unwrap_or_default(), Kind::B);
}

#[test]
fn singular_set_and_clear_round_trip() {
    let mut msg = Holder::new();
    let unset = msg.max_retries();
    *msg.max_retries_mut() = 9;
    assert!(msg.max_retries().is_some());
    assert_eq!(msg.max_retries().get(), 9);
    assert_ne!(unset, msg.max_retries());

    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert!(decoded.max_retries().is_some());
    assert_eq!(decoded.max_retries().get(), 9);
    assert_eq!(msg.max_retries(), decoded.max_retries());

    // Setting the custom default explicitly still compares unequal to unset.
    let mut set_default = Holder::new();
    *set_default.max_retries_mut() = 3;
    assert_ne!(unset, set_default.max_retries());
    assert_eq!(format!("{unset:?}"), "Unset(3)");
    assert_eq!(format!("{:?}", set_default.max_retries()), "Set(3)");

    msg.clear_max_retries();
    assert!(msg.max_retries().is_none());
    assert_eq!(msg.max_retries().get(), 3);
    assert_eq!(msg.max_retries(), unset);

    // Returned `Optional` is `Copy` even behind `impl HasDefault<i32>`.
    let copied = msg.max_retries();
    let copied2 = copied;
    assert_eq!(copied.get(), 3);
    assert_eq!(copied2.unwrap_or_default(), 3);
}

#[test]
fn oneof_custom_default_when_unset_or_other_variant() {
    let mut msg = Holder::new();
    assert!(msg.choice().case().is_none());
    assert!(msg.webhook_id().is_none());
    assert_eq!(msg.webhook_id().get(), -1);
    assert_eq!(msg.webhook_id().unwrap_or_default(), -1);

    msg.note_mut().set(b"hello");
    assert!(msg.webhook_id().is_none());
    assert_eq!(msg.webhook_id().get(), -1);
    assert_eq!(msg.note(), Some(b"hello".as_slice()));

    let unset_w = msg.webhook_id();
    // `_mut` installs the type default (0), not the custom default (-1).
    assert_eq!(*msg.webhook_id_mut(), 0);
    assert!(msg.webhook_id().is_some());
    assert_eq!(msg.webhook_id().get(), 0);
    assert_eq!(msg.webhook_id().unwrap_or_default(), 0);
    assert_ne!(unset_w, msg.webhook_id());
    assert_eq!(format!("{unset_w:?}"), "Unset(-1)");
    assert_eq!(format!("{:?}", msg.webhook_id()), "Set(0)");
    let copied_w = unset_w;
    assert_eq!(copied_w.get(), -1);
}
