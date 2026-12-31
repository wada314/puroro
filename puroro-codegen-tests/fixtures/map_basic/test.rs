//! Maps: legal keys × scalar / string / bytes / enum / message values.

use crate::map_basic::{Holder, Kind, Peer};
use ::puroro::{MapMut, MapRef, Message, StringMut};

#[test]
fn defaults_empty() {
    let msg = Holder::new();
    assert!(msg.attributes().is_empty());
    assert!(msg.flags().is_empty());
    assert!(msg.labels().is_empty());
    assert!(msg.peers().is_empty());
    assert!(msg.encode_to_vec().is_empty());
}

#[test]
fn string_key_entry_mut_get_and_round_trip() {
    let mut msg = Holder::new();
    {
        let mut attrs = msg.attributes_mut();
        *attrs.entry_mut("region") = 81;
        *attrs.entry_mut("tier") = 2;
    }
    assert_eq!(msg.attributes().get("region").copied(), Some(81));

    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.attributes().get("region").copied(), Some(81));
    assert_eq!(decoded.attributes().get("tier").copied(), Some(2));
}

#[test]
fn string_key_entry_mut_same_key_last_wins() {
    let mut msg = Holder::new();
    {
        let mut attrs = msg.attributes_mut();
        *attrs.entry_mut("k") = 1;
        *attrs.entry_mut("k") = 2;
        *attrs.get_mut("k").unwrap() = 3;
    }
    assert_eq!(msg.attributes().get("k").copied(), Some(3));

    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.attributes().get("k").copied(), Some(3));
}

#[test]
fn clear_empties_string_map() {
    let mut msg = Holder::new();
    *msg.attributes_mut().entry_mut("a") = 1;
    msg.clear_attributes();
    assert!(msg.attributes().is_empty());
}

#[test]
fn decode_merge_last_wins_for_duplicate_string_keys() {
    let mut first = Holder::new();
    *first.attributes_mut().entry_mut("k") = 1;
    let mut second = Holder::new();
    *second.attributes_mut().entry_mut("k") = 9;

    let mut bytes = first.encode_to_vec();
    bytes.extend_from_slice(&second.encode_to_vec());

    let decoded: Holder = Holder::decode(&bytes[..]).expect("decode");
    assert_eq!(decoded.attributes().get("k").copied(), Some(9));
}

#[test]
fn int32_key_entry_mut_and_round_trip() {
    let mut msg = Holder::new();
    {
        let mut flags = msg.flags_mut();
        *flags.entry_mut(1) = true;
        *flags.entry_mut(2) = false;
        *flags.entry_mut(1) = false;
    }
    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.flags().get(1).copied(), Some(false));
    assert_eq!(decoded.flags().get(2).copied(), Some(false));
}

#[test]
fn bool_key_uint64_value_round_trip() {
    let mut msg = Holder::new();
    *msg.counters_mut().entry_mut(true) = 99;
    *msg.counters_mut().entry_mut(false) = 7;
    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.counters().get(true).copied(), Some(99));
    assert_eq!(decoded.counters().get(false).copied(), Some(7));
}

#[test]
fn clear_sized_key_map() {
    let mut msg = Holder::new();
    *msg.flags_mut().entry_mut(3) = true;
    msg.clear_flags();
    assert!(msg.flags().is_empty());
}

#[test]
fn string_value_entry_mut_round_trip() {
    let mut msg = Holder::new();
    msg.labels_mut().entry_mut(1).push_str("hello");
    msg.labels_mut().entry_mut(2).push_str("world");
    assert_eq!(msg.labels().get(1), Some("hello"));

    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.labels().get(1), Some("hello"));
    assert_eq!(decoded.labels().get(2), Some("world"));
}

#[test]
fn bytes_value_entry_mut_round_trip() {
    let mut msg = Holder::new();
    msg.blobs_mut().entry_mut(7).extend_from_slice(b"abc");
    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.blobs().get(7), Some(b"abc".as_slice()));
}

#[test]
fn enum_value_entry_mut_round_trip() {
    let mut msg = Holder::new();
    *msg.kinds_mut().entry_mut(1) = Kind::A;
    *msg.kinds_mut().entry_mut(2) = Kind::B;
    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.kinds().get(1).copied(), Some(Kind::A));
    assert_eq!(decoded.kinds().get(2).copied(), Some(Kind::B));
}

#[test]
fn message_value_entry_mut_round_trip() {
    let mut msg = Holder::new();
    {
        let mut peers = msg.peers_mut();
        let mut peer = peers.entry_mut(9);
        peer.name_mut().push_str("alice");
        *peer.age_mut() = 10;
    }
    assert_eq!(msg.peers().get(9).unwrap().name(), Some("alice"));
    assert_eq!(msg.peers().get(9).unwrap().age(), Some(10));

    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.peers().get(9).unwrap().name(), Some("alice"));
    assert_eq!(decoded.peers().get(9).unwrap().age(), Some(10));
    let _: Peer = Peer::new();
}

/// Duplicate map keys replace the whole value message (last-wins).
///
/// This must not field-merge like a singular message field: the second entry
/// omits `name`, so `name` from the first entry must not survive.
#[test]
fn decode_merge_duplicate_message_value_replaces_entire_entry() {
    let mut first = Holder::new();
    {
        let mut peers = first.peers_mut();
        let mut peer = peers.entry_mut(9);
        peer.name_mut().push_str("alice");
        *peer.age_mut() = 10;
    }
    let mut second = Holder::new();
    {
        let mut peers = second.peers_mut();
        *peers.entry_mut(9).age_mut() = 20;
        // `name` intentionally left unset.
    }

    let mut bytes = first.encode_to_vec();
    bytes.extend_from_slice(&second.encode_to_vec());

    let decoded: Holder = Holder::decode(&bytes[..]).expect("decode");
    let peers = decoded.peers();
    let peer = peers.get(9).expect("peer present");
    assert!(
        !peer.name().is_some(),
        "map last-wins replaces the value; field-merge would keep name=alice"
    );
    assert_eq!(peer.age(), Some(20));
}

#[test]
fn string_to_string_entry_mut_round_trip() {
    let mut msg = Holder::new();
    msg.aliases_mut().entry_mut("k").push_str("v");
    assert_eq!(msg.aliases().get("k"), Some("v"));

    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.aliases().get("k"), Some("v"));
}

#[test]
fn remaining_integral_and_fixed_key_types_round_trip() {
    let mut msg = Holder::new();
    *msg.u32_keys_mut().entry_mut(1) = 11;
    *msg.u64_keys_mut().entry_mut(2) = 22;
    *msg.s32_keys_mut().entry_mut(-3) = 33;
    *msg.s64_keys_mut().entry_mut(-4) = 44;
    *msg.f32_keys_mut().entry_mut(5) = 55;
    *msg.f64_keys_mut().entry_mut(6) = 66;
    *msg.sf32_keys_mut().entry_mut(-7) = 77;
    *msg.sf64_keys_mut().entry_mut(-8) = 88;

    let decoded: Holder = Holder::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.u32_keys().get(1).copied(), Some(11));
    assert_eq!(decoded.u64_keys().get(2).copied(), Some(22));
    assert_eq!(decoded.s32_keys().get(-3).copied(), Some(33));
    assert_eq!(decoded.s64_keys().get(-4).copied(), Some(44));
    assert_eq!(decoded.f32_keys().get(5).copied(), Some(55));
    assert_eq!(decoded.f64_keys().get(6).copied(), Some(66));
    assert_eq!(decoded.sf32_keys().get(-7).copied(), Some(77));
    assert_eq!(decoded.sf64_keys().get(-8).copied(), Some(88));
}
