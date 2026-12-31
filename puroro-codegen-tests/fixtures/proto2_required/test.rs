//! proto2 `required` → `LegacyRequired` / boxed message `validate()` + transitive `MAY_HAVE_REQUIRED`.

use crate::proto2_required::{Address, Point, RequiredOwner, TransitiveOuter};
use ::allocator_api2::alloc::Global;
use ::puroro::{BytesMut, DecodeError, MapMut, Message};

fn set_all_required(msg: &mut RequiredOwner) {
    msg.owner_mut().set(b"alice");
    let _ = msg.addr_mut();
    let _ = msg.pos_mut();
}

#[test]
fn may_have_required_constants_reflect_reachability() {
    assert!(!Point::<Global>::MAY_HAVE_REQUIRED);
    assert!(!Address::<Global>::MAY_HAVE_REQUIRED);
    assert!(RequiredOwner::<Global>::MAY_HAVE_REQUIRED);
    assert!(TransitiveOuter::<Global>::MAY_HAVE_REQUIRED);
}

#[test]
fn unset_fails_validate() {
    let msg = RequiredOwner::new();
    assert!(!msg.owner().is_some());
    match msg.validate() {
        Err(DecodeError::MissingRequiredField { field_number }) => {
            assert_eq!(field_number, 1);
        }
        other => panic!("expected MissingRequiredField, got {other:?}"),
    }
}

#[test]
fn set_passes_validate_and_round_trips() {
    let mut msg = RequiredOwner::new();
    set_all_required(&mut msg);
    *msg.score_mut() = 7;
    msg.validate().expect("required set");

    let decoded: RequiredOwner = RequiredOwner::decode(&msg.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.owner(), Some(b"alice".as_slice()));
    assert_eq!(decoded.score(), Some(7));
    assert!(decoded.addr().is_some());
    assert!(decoded.pos().is_some());
    decoded.validate().expect("decoded still valid");
}

#[test]
fn clear_fails_validate_again() {
    let mut msg = RequiredOwner::new();
    set_all_required(&mut msg);
    msg.validate().expect("set");
    msg.clear_owner();
    assert!(!msg.owner().is_some());
    assert!(matches!(
        msg.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 1 })
    ));
}

#[test]
fn boxed_required_message_unset_fails_validate() {
    let mut msg = RequiredOwner::new();
    msg.owner_mut().set(b"alice");
    let _ = msg.pos_mut();
    assert!(msg.addr().is_none());
    assert!(matches!(
        msg.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 3 })
    ));

    let _ = msg.addr_mut();
    msg.validate().expect("empty present Address is set");
    msg.clear_addr();
    assert!(matches!(
        msg.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 3 })
    ));
}

#[test]
fn inlined_required_message_unset_fails_validate() {
    let mut msg = RequiredOwner::new();
    msg.owner_mut().set(b"alice");
    let _ = msg.addr_mut();
    assert!(msg.pos().is_none());
    assert!(matches!(
        msg.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 4 })
    ));

    let _ = msg.pos_mut();
    msg.validate().expect("empty present Point is set");
    msg.clear_pos();
    assert!(matches!(
        msg.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 4 })
    ));
}

#[test]
fn transitive_validate_checks_singular_repeated_map_and_oneof_when_present() {
    // Empty outer passes: unset optional/repeated/map/oneof children do not fail validate().
    let mut outer = TransitiveOuter::new();
    outer.validate().expect("unset transitive children pass");

    // 1. Optional child missing required `addr` (field 3).
    {
        let child = outer.opt_child_mut();
        child.owner_mut().set(b"alice");
        let _ = child.pos_mut();
    }
    assert_eq!(
        outer.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 3 })
    );
    let _ = outer.opt_child_mut().addr_mut();
    outer.validate().expect("valid opt_child");

    // 2. Repeated element missing `pos` (field 4).
    let mut bad_elem = RequiredOwner::new();
    bad_elem.owner_mut().set(b"bob");
    let _ = bad_elem.addr_mut();
    outer.list_mut().push(bad_elem);
    assert_eq!(
        outer.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 4 })
    );
    let _ = outer.list_mut().last_mut().unwrap().pos_mut();
    outer.validate().expect("valid repeated list");

    // 3. Map value missing `owner` (field 1). (proto2 map<string, ...> key view is &[u8])
    let bad_val = RequiredOwner::new();
    *outer.by_key_mut().entry_mut(b"k".as_slice()) = bad_val;
    assert_eq!(
        outer.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 1 })
    );
    {
        let mut guard = outer.by_key_mut();
        let mut val = guard.get_mut(b"k".as_slice()).unwrap();
        set_all_required(&mut val);
    }
    outer.validate().expect("valid map entry");

    // 4. Oneof non-message variant passes; message variant missing `addr` fails.
    *outer.tag_mut() = 99;
    outer.validate().expect("scalar oneof variant passes");

    {
        let oneof_child = outer.oneof_child_mut();
        oneof_child.owner_mut().set(b"carol");
        let _ = oneof_child.pos_mut();
    }
    assert_eq!(
        outer.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 3 })
    );
    let _ = outer.oneof_child_mut().addr_mut();
    outer.validate().expect("all transitive fields valid");
}
