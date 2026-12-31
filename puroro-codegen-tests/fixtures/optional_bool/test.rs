//! EXPLICIT `optional bool` (presence bit + BitPacked value bit).

use crate::optional_bool::FlagHolder;
use ::puroro::Message;

#[test]
fn unset_encodes_empty() {
    let msg = FlagHolder::new();
    assert!(!msg.flag().is_some());
    assert_eq!(msg.flag(), None);
    assert!(msg.encode_to_vec().is_empty());
}

#[test]
fn set_true_round_trip() {
    let mut msg = FlagHolder::new();
    *msg.flag_mut() = true;
    assert!(msg.flag().is_some());
    assert_eq!(msg.flag(), Some(true));

    let decoded: FlagHolder = FlagHolder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert!(decoded.flag().is_some());
    assert_eq!(decoded.flag(), Some(true));
}

#[test]
fn set_false_is_distinct_from_unset() {
    let mut msg = FlagHolder::new();
    *msg.flag_mut() = false;
    assert!(msg.flag().is_some());
    assert_eq!(msg.flag(), Some(false));

    let bytes = msg.encode_to_vec();
    assert!(!bytes.is_empty());
    let decoded: FlagHolder = FlagHolder::decode(&bytes[..]).expect("decode");
    assert!(decoded.flag().is_some());
    assert_eq!(decoded.flag(), Some(false));
}

#[test]
fn clear_returns_to_unset() {
    let mut msg = FlagHolder::new();
    *msg.flag_mut() = true;
    msg.clear_flag();
    assert!(!msg.flag().is_some());
    assert!(msg.encode_to_vec().is_empty());
}

#[test]
fn repeated_bool_round_trip() {
    let mut msg = FlagHolder::new();
    msg.votes_mut().push(true);
    msg.votes_mut().push(false);
    msg.votes_mut().push(true);
    assert_eq!(msg.votes(), &[true, false, true]);

    let decoded: FlagHolder = FlagHolder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.votes(), &[true, false, true]);

    msg.clear_votes();
    assert!(msg.votes().is_empty());
    assert!(msg.encode_to_vec().is_empty());
}
