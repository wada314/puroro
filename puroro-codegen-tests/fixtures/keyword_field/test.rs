//! Proto field names that are Rust keywords → raw idents.
//!
//! Keywords that cannot be raw identifiers (`self` / `Self` / `crate` / `super`)
//! are out of scope for this fixture.

use crate::keyword_field::KeywordFields;
use ::puroro::{BytesMut, Message, StringMut};

#[test]
fn keyword_accessors_round_trip() {
    let mut msg = KeywordFields::new();
    *msg.r#type_mut() = 7;
    msg.r#match_mut().push_str("x");
    *msg.r#async_mut() = true;
    *msg.r#for_mut() = -9;
    msg.r#mod_mut().extend_from_slice(b"yz");

    assert!(msg.r#type().is_some());
    assert_eq!(msg.r#type(), Some(7));
    assert_eq!(msg.r#match(), Some("x"));
    assert!(msg.r#async().is_some());
    assert_eq!(msg.r#async(), Some(true));
    assert_eq!(msg.r#for(), Some(-9));
    assert_eq!(msg.r#mod(), Some(b"yz".as_slice()));

    let decoded: KeywordFields = KeywordFields::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.r#type(), Some(7));
    assert_eq!(decoded.r#match(), Some("x"));
    assert_eq!(decoded.r#async(), Some(true));
    assert_eq!(decoded.r#for(), Some(-9));
    assert_eq!(decoded.r#mod(), Some(b"yz".as_slice()));

    msg.clear_type();
    msg.clear_match();
    msg.clear_async();
    msg.clear_for();
    msg.clear_mod();
    assert!(!msg.r#type().is_some());
    assert!(!msg.r#match().is_some());
    assert!(!msg.r#async().is_some());
    assert!(!msg.r#for().is_some());
    assert!(!msg.r#mod().is_some());
}
