//! End-to-end tests for field-level `::puroro::Lazy<M>` and `MAY_HAVE_REQUIRED` validation.

use crate::lazy_field::lazy_field::{
    DiscardInlineLazyOuter, DiscardInlineLazyTop, Envelope, LazyDefaultOnly, LazyNode,
    MessageDefaultLazy, Payload, RejectUnknownChild, ReqLazyNode, RequiredLazyHolder, RequiredLeaf,
    RequiredWrapper, SmallPoint,
};
use ::allocator_api2::alloc::Global;
use ::bumpalo::Bump;
use ::bytes::Buf;
use ::core::mem::size_of;
use ::puroro::{BytesMut, DecodeError, Lazy, Message, RECURSION_LIMIT, StringMut};
use ::std::sync::{Arc, Barrier};
use ::std::thread;

fn push_varint(out: &mut Vec<u8>, mut val: usize) {
    loop {
        let mut b = (val & 0x7f) as u8;
        val >>= 7;
        if val != 0 {
            b |= 0x80;
        }
        out.push(b);
        if val == 0 {
            break;
        }
    }
}

fn encode_len_field_long(field_number: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push((field_number << 3) | 2);
    push_varint(&mut out, payload.len());
    out.extend_from_slice(payload);
    out
}

fn encode_len_field(field_number: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push((field_number << 3) | 2);
    // Test payloads are < 128 bytes.
    assert!(payload.len() < 128);
    out.push(payload.len() as u8);
    out.extend_from_slice(payload);
    out
}

#[test]
fn lazy_default_boxes_tiny_child() {
    // `Lazy<SmallPoint>` holds OnceLock + Mutex + AllocVec + Allocator, whereas a
    // boxed `Option<UnmanagedBox<_>>` slot is pointer-sized.
    assert!(size_of::<LazyDefaultOnly>() < size_of::<Lazy<SmallPoint>>());
}

#[test]
fn unparsed_passthrough_encode_and_deferred_invalid_utf8_error() {
    // Inner invalid UTF-8 in `Payload.text` (field 1, tag = 0x0a, len = 2, bytes = [0xff, 0xfe]).
    let bad_inner = vec![0x0a, 2, 0xff, 0xfe];
    let outer_wire = encode_len_field(1, &bad_inner);

    let env =
        Envelope::<Global>::decode(outer_wire.as_slice()).expect("parent decode must stay lazy");
    let lazy = env.lazy_boxed().expect("lazy_boxed present");
    assert!(!lazy.is_parsed());
    assert_eq!(lazy.raw_bytes(), Some(bad_inner.as_slice()));

    // Pass-through encode emits exact original bytes without decoding/failing UTF-8.
    let reencoded = env.encode_to_vec();
    assert_eq!(reencoded, outer_wire);
    assert!(!lazy.is_parsed());

    // Calling get() decodes and returns the deferred UTF-8 error; raw bytes stay intact.
    assert_eq!(lazy.get(), Err(DecodeError::InvalidUtf8));
    assert!(!lazy.is_parsed());
    assert_eq!(lazy.raw_bytes(), Some(bad_inner.as_slice()));
}

#[test]
fn accessors_setters_materialize_and_into_inner() {
    let mut env = Envelope::new();
    assert!(env.lazy_boxed().is_none());

    // Set from concrete message (same signature as eager message fields); `Default::default()` infers `Payload`.
    env.set_lazy_boxed(Default::default());
    assert!(env.lazy_boxed().unwrap().is_parsed());
    assert_eq!(env.lazy_boxed().unwrap().get().unwrap().count(), None);

    let mut p = Payload::new();
    p.text_mut().set("hello");
    *p.count_mut() = 7;
    env.set_lazy_boxed(p);

    let got = env.lazy_boxed().unwrap();
    assert!(got.is_parsed());
    assert!(got.as_parsed().is_some());
    assert!(got.raw_bytes().is_none());
    assert_eq!(got.get().unwrap().text(), Some("hello"));
    assert_eq!(got.get().unwrap().count(), Some(7));

    // Mutate via lazy_boxed_mut() -> get_mut().
    env.lazy_boxed_mut()
        .get_mut()
        .unwrap()
        .text_mut()
        .push_str(" world");
    assert_eq!(
        env.lazy_boxed().unwrap().get().unwrap().text(),
        Some("hello world")
    );

    // Install a raw `Lazy<Payload>` directly via `lazy_boxed_mut()`.
    let mut p2 = Payload::new();
    p2.text_mut().set("raw-init");
    let p2_bytes = p2.encode_to_vec();
    *env.lazy_boxed_mut() = Lazy::from_raw(&p2_bytes);
    assert!(!env.lazy_boxed().unwrap().is_parsed());
    assert_eq!(
        env.lazy_boxed().unwrap().raw_bytes(),
        Some(p2_bytes.as_slice())
    );

    // materialize() decodes and releases raw bytes; into_inner() returns owned Payload.
    assert_eq!(
        env.lazy_boxed_mut().materialize().unwrap().text(),
        Some("raw-init")
    );
    assert!(env.lazy_boxed().unwrap().raw_bytes().is_none());

    let cloned_lazy = env.lazy_boxed().unwrap().clone();
    let owned_payload = cloned_lazy.into_inner().unwrap();
    assert_eq!(owned_payload.text(), Some("raw-init"));

    env.clear_lazy_boxed();
    assert!(env.lazy_boxed().is_none());
}

#[test]
fn inline_lazy_field_lifecycle_and_clear() {
    let env = Envelope::new();
    assert!(env.lazy_inline().is_none());

    let mut sp = SmallPoint::new();
    *sp.x_mut() = 10;
    *sp.y_mut() = 20;
    let raw = sp.encode_to_vec();

    let wire = encode_len_field(3, &raw);
    let mut env = Envelope::<Global>::decode(wire.as_slice()).unwrap();
    let lazy_sp = env.lazy_inline().expect("inline lazy present");
    assert!(!lazy_sp.is_parsed());
    assert_eq!(lazy_sp.get().unwrap().x(), Some(10));
    assert_eq!(lazy_sp.get().unwrap().y(), Some(20));
    assert!(lazy_sp.is_parsed());

    // Round-trip re-encode.
    assert_eq!(env.encode_to_vec(), wire);

    // Clone preserves inline presence and value.
    let cloned = env.clone();
    assert_eq!(cloned.lazy_inline().unwrap().get().unwrap().y(), Some(20));

    env.clear_lazy_inline();
    assert!(env.lazy_inline().is_none());
    assert!(env.encode_to_vec().is_empty());
}

#[test]
fn multiple_wire_occurrences_merge_before_and_after_get() {
    let mut part1 = Payload::new();
    part1.text_mut().set("first");
    part1.nums_mut().push(1);

    let mut part2 = Payload::new();
    part2.text_mut().set("second");
    part2.nums_mut().push(2);

    let w1 = encode_len_field(1, &part1.encode_to_vec());
    let w2 = encode_len_field(1, &part2.encode_to_vec());

    // 1. Both chunks arrive before get(): raw bytes concatenate.
    let mut both = w1.clone();
    both.extend_from_slice(&w2);
    let env = Envelope::<Global>::decode(both.as_slice()).unwrap();
    let inner = env.lazy_boxed().unwrap().get().unwrap();
    assert_eq!(inner.text(), Some("second"));
    assert_eq!(inner.nums(), &[1, 2]);

    // 2. First chunk decoded -> get() cached -> second chunk merges -> invalidates cache cleanly.
    let mut env2 = Envelope::<Global>::decode(w1.as_slice()).unwrap();
    assert_eq!(env2.lazy_boxed().unwrap().get().unwrap().nums(), &[1]);
    assert!(env2.lazy_boxed().unwrap().is_parsed());
    env2.merge_from(&mut w2.as_slice()).unwrap();
    assert!(!env2.lazy_boxed().unwrap().is_parsed());
    let inner2 = env2.lazy_boxed().unwrap().get().unwrap();
    assert_eq!(inner2.text(), Some("second"));
    assert_eq!(inner2.nums(), &[1, 2]);

    // 3. Merging wire bytes into an already-materialized `Lazy::from_message` merges directly into M.
    let mut env3 = Envelope::new();
    env3.set_lazy_boxed(part1);
    assert!(env3.lazy_boxed().unwrap().raw_bytes().is_none());
    env3.merge_from(&mut w2.as_slice()).unwrap();
    assert!(env3.lazy_boxed().unwrap().is_parsed());
    let inner3 = env3.lazy_boxed().unwrap().get().unwrap();
    assert_eq!(inner3.text(), Some("second"));
    assert_eq!(inner3.nums(), &[1, 2]);
}

#[test]
fn split_chunk_decode_into_lazy_field() {
    let mut p = Payload::new();
    p.text_mut().set("split-across-chunks");
    *p.count_mut() = 123;
    let wire = encode_len_field(1, &p.encode_to_vec());

    let mid = wire.len() / 2;
    let mut chained = wire[..mid].chain(&wire[mid..]);
    let env = Envelope::<Global>::decode(&mut chained).unwrap();
    let lazy = env.lazy_boxed().unwrap();
    assert!(!lazy.is_parsed());
    assert_eq!(lazy.get().unwrap().text(), Some("split-across-chunks"));
    assert_eq!(lazy.get().unwrap().count(), Some(123));
}

#[test]
fn partial_eq_always_parses_nan_and_corrupt_and_debug_stays_lazy() {
    // Non-canonical duplicate wire vs clean message compare equal once parsed.
    let mut p_dup1 = Payload::new();
    *p_dup1.count_mut() = 1;
    let mut p_dup2 = Payload::new();
    *p_dup2.count_mut() = 5;
    let mut raw_dup = p_dup1.encode_to_vec();
    raw_dup.extend_from_slice(&p_dup2.encode_to_vec());
    let env_unparsed =
        Envelope::<Global>::decode(encode_len_field(1, &raw_dup).as_slice()).unwrap();

    let mut env_parsed = Envelope::new();
    env_parsed.set_lazy_boxed(p_dup2);
    assert_eq!(env_unparsed, env_parsed);
    assert!(env_unparsed.lazy_boxed().unwrap().is_parsed());

    // NaN field inside identical raw bytes: PartialEq must decode and return false.
    let mut p_nan = Payload::new();
    *p_nan.score_mut() = f64::NAN;
    let nan_wire = encode_len_field(1, &p_nan.encode_to_vec());
    let nan_a = Envelope::<Global>::decode(nan_wire.as_slice()).unwrap();
    let nan_b = Envelope::<Global>::decode(nan_wire.as_slice()).unwrap();
    assert_ne!(nan_a, nan_b);

    // Identical corrupt bytes compare unequal because decode fails.
    let bad_wire = encode_len_field(1, &[0x0a, 1, 0xff]);
    let bad_a = Envelope::<Global>::decode(bad_wire.as_slice()).unwrap();
    let bad_b = Envelope::<Global>::decode(bad_wire.as_slice()).unwrap();
    assert_ne!(bad_a, bad_b);

    // Debug must NOT trigger parsing.
    let dbg = format!("{bad_a:?}");
    assert!(dbg.contains("Lazy::Unparsed"), "got {dbg}");
    assert!(!bad_a.lazy_boxed().unwrap().is_parsed());
}

#[test]
fn bump_clone_in_and_non_send_allocator_do_not_parse() {
    let bump_src = Bump::new();
    let bump_dst = Bump::new();

    let mut src_env = Envelope::new_in(&bump_src);
    let mut p = Payload::new_in(&bump_src);
    p.text_mut().set("arena");
    let raw = p.encode_to_vec_in(&bump_src);

    *src_env.lazy_boxed_mut() = Lazy::from_raw_in(raw.as_slice(), &bump_src);
    assert!(!src_env.lazy_boxed().unwrap().is_parsed());

    let dst_env = ::puroro_rt::CloneIn::clone_in(&src_env, &bump_dst);
    // Neither source nor destination parsed during clone_in!
    assert!(!src_env.lazy_boxed().unwrap().is_parsed());
    assert!(!dst_env.lazy_boxed().unwrap().is_parsed());
    assert_eq!(
        dst_env.lazy_boxed().unwrap().get().unwrap().text(),
        Some("arena")
    );
}

#[test]
fn send_sync_concurrent_arc_envelope_get() {
    let mut p = Payload::new();
    p.text_mut().set("concurrent");
    *p.count_mut() = 77;
    let wire = encode_len_field(1, &p.encode_to_vec());
    let env = Arc::new(Envelope::<Global>::decode(wire.as_slice()).unwrap());

    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let env = Arc::clone(&env);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            let got = env.lazy_boxed().unwrap().get().unwrap();
            assert_eq!(got.text(), Some("concurrent"));
            assert_eq!(got.count(), Some(77));
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
}

#[test]
fn message_default_lazy_and_recursive_lazy_node() {
    let mut p = Payload::new();
    p.text_mut().set("lazy-default");
    let mut p_eager = Payload::new();
    p_eager.text_mut().set("eager-override");

    let mut msg = MessageDefaultLazy::new();
    msg.id_mut().set("root");
    msg.set_a(p);
    msg.set_b(p_eager);

    let wire = msg.encode_to_vec();
    let decoded = MessageDefaultLazy::<Global>::decode(wire.as_slice()).unwrap();
    let a: &Lazy<Payload> = decoded.a().unwrap();
    assert!(!a.is_parsed());
    assert_eq!(a.get().unwrap().text(), Some("lazy-default"));
    let b: &Payload = decoded.b().unwrap();
    assert_eq!(b.text(), Some("eager-override"));
    assert!(decoded.list().is_empty());

    // Recursive LazyNode decodes level-by-level.
    let mut n2 = LazyNode::new();
    *n2.value_mut() = 2;
    let mut n1 = LazyNode::new();
    *n1.value_mut() = 1;
    n1.set_next(n2);
    let mut n0 = LazyNode::new();
    *n0.value_mut() = 0;
    n0.set_next(n1);

    let dec0 = LazyNode::<Global>::decode(n0.encode_to_vec().as_slice()).unwrap();
    assert_eq!(dec0.value(), Some(0));
    let dec1_lazy = dec0.next().unwrap();
    assert!(!dec1_lazy.is_parsed());
    let dec1 = dec1_lazy.get().unwrap();
    assert_eq!(dec1.value(), Some(1));
    let dec2_lazy = dec1.next().unwrap();
    assert!(!dec2_lazy.is_parsed());
    assert_eq!(dec2_lazy.get().unwrap().value(), Some(2));
}

#[test]
fn may_have_required_validate_skips_non_required_and_enforces_required() {
    assert!(!Payload::<Global>::MAY_HAVE_REQUIRED);
    assert!(!SmallPoint::<Global>::MAY_HAVE_REQUIRED);
    assert!(!LazyNode::<Global>::MAY_HAVE_REQUIRED);
    assert!(RequiredLeaf::<Global>::MAY_HAVE_REQUIRED);
    assert!(RequiredWrapper::<Global>::MAY_HAVE_REQUIRED);
    assert!(RequiredLazyHolder::<Global>::MAY_HAVE_REQUIRED);
    assert!(Envelope::<Global>::MAY_HAVE_REQUIRED);

    // 1. Corrupt bytes inside non-required `lazy_boxed` MUST NOT be parsed by `validate()`.
    let mut env =
        Envelope::<Global>::decode(encode_len_field(1, &[0x0a, 1, 0xff]).as_slice()).unwrap();
    env.validate()
        .expect("validate skips non-required lazy child without parsing");
    assert!(!env.lazy_boxed().unwrap().is_parsed());

    // 2. Present `lazy_req_child` missing required `key` (field 1) fails validate() on decode.
    *env.lazy_req_child_mut() = Lazy::from_raw(&[]);
    assert_eq!(
        env.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 1 })
    );
    assert!(env.lazy_req_child().unwrap().is_parsed());

    let mut leaf_ok = RequiredLeaf::new();
    leaf_ok.key_mut().set(b"ok");
    env.set_lazy_req_child(leaf_ok);
    env.validate().expect("lazy_req_child now valid");

    // 3. Transitive `lazy_transitive_req` (`RequiredWrapper` -> lazy `RequiredLeaf`) is validated recursively.
    let mut bad_wrapper = RequiredWrapper::new();
    *bad_wrapper.inner_mut() = Lazy::from_raw(&[]);
    let bad_wrapper_wire = encode_len_field(6, &bad_wrapper.encode_to_vec());
    env.merge_from(&mut bad_wrapper_wire.as_slice()).unwrap();
    assert!(!env.lazy_transitive_req().unwrap().is_parsed());
    assert_eq!(
        env.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 1 })
    );

    // Clear bad wrapper and set valid transitive child.
    let mut good_leaf = RequiredLeaf::new();
    good_leaf.key_mut().set(b"nested-ok");
    let mut good_wrapper = RequiredWrapper::new();
    good_wrapper.set_inner(good_leaf);
    env.set_lazy_transitive_req(good_wrapper);
    env.validate().expect("transitive lazy required valid");

    // 4. `RequiredLazyHolder`: direct required lazy fields (both Boxed and Inline).
    let mut holder = RequiredLazyHolder::new();
    assert_eq!(
        holder.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 1 })
    );
    *holder.boxed_req_mut() = Lazy::from_raw(&[]);
    assert_eq!(
        holder.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 1 })
    );
    let mut ok = RequiredLeaf::new();
    ok.key_mut().set(b"k1");
    holder.set_boxed_req(ok);
    assert_eq!(
        holder.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 2 })
    );
    *holder.inline_req_mut() = Lazy::from_raw(&[]);
    assert_eq!(
        holder.validate(),
        Err(DecodeError::MissingRequiredField { field_number: 1 })
    );
    let mut ok2 = RequiredLeaf::new();
    ok2.key_mut().set(b"k2");
    holder.set_inline_req(ok2);
    holder.validate().expect("all required lazy fields valid");
}

fn encode_lazy_chain(levels: usize) -> Vec<u8> {
    let mut payload = vec![0x08, 0x01];
    for _ in 0..levels {
        let mut outer = vec![0x08, 0x01];
        outer.extend_from_slice(&encode_len_field_long(2, &payload));
        payload = outer;
    }
    payload
}

#[test]
fn recursion_limit_enforced_across_lazy_nodes_validate_and_partial_eq() {
    // At RECURSION_LIMIT - 1 nested edges (leaf at depth = RECURSION_LIMIT - 1), all levels decode.
    let wire_ok = encode_lazy_chain(RECURSION_LIMIT - 1);
    let root_ok = LazyNode::<Global>::decode(wire_ok.as_slice()).unwrap();
    let mut cur = &root_ok;
    for _ in 0..(RECURSION_LIMIT - 1) {
        cur = cur.next().unwrap().get().expect("within recursion limit");
    }
    assert!(cur.next().is_none());
    assert_eq!(
        root_ok,
        LazyNode::<Global>::decode(wire_ok.as_slice()).unwrap()
    );

    // At RECURSION_LIMIT nested edges, root decode stays lazy, but deep get() hits RecursionLimitExceeded.
    let wire_over = encode_lazy_chain(RECURSION_LIMIT);
    let root_over = LazyNode::<Global>::decode(wire_over.as_slice()).unwrap();
    let mut cur = &root_over;
    for _ in 0..(RECURSION_LIMIT - 2) {
        cur = cur.next().unwrap().get().unwrap();
    }
    assert_eq!(
        cur.next().unwrap().get(),
        Err(DecodeError::RecursionLimitExceeded)
    );

    // Very deep chain (500 levels) must terminate at RECURSION_LIMIT without stack overflow in PartialEq / validate().
    let deep_wire = encode_lazy_chain(500);
    let deep_a = LazyNode::<Global>::decode(deep_wire.as_slice()).unwrap();
    let deep_b = LazyNode::<Global>::decode(deep_wire.as_slice()).unwrap();
    assert_ne!(deep_a, deep_b);

    let req_ok = ReqLazyNode::<Global>::decode(wire_ok.as_slice()).unwrap();
    req_ok
        .validate()
        .expect("required lazy chain within recursion limit");

    let req_deep = ReqLazyNode::<Global>::decode(deep_wire.as_slice()).unwrap();
    assert_eq!(
        req_deep.validate(),
        Err(DecodeError::RecursionLimitExceeded)
    );
}

#[test]
fn inline_lazy_with_discard_unknowns_encodes_without_pointer_collision() {
    // Unparsed inline lazy field inside DISCARD parent + Top wrapper.
    let mut p_wire = SmallPoint::new();
    *p_wire.x_mut() = 1;
    let p_bytes = p_wire.encode_to_vec();

    let mut outer_wire = encode_len_field(1, &p_bytes);
    outer_wire.extend_from_slice(&[0x10, 2]); // y = 2

    let outer_decoded = DiscardInlineLazyOuter::<Global>::decode(outer_wire.as_slice()).unwrap();
    assert_eq!(outer_decoded.encode_to_vec(), outer_wire);

    let top_wire = encode_len_field(1, &outer_wire);
    let top_decoded = DiscardInlineLazyTop::<Global>::decode(top_wire.as_slice()).unwrap();
    assert_eq!(top_decoded.encode_to_vec(), top_wire);

    let mut buf = Vec::new();
    top_decoded.encode(&mut buf);
    assert_eq!(buf, top_wire);

    // Materialized / constructed inline lazy field encodes identically without corruption.
    let mut top = DiscardInlineLazyTop::new();
    let mut p = SmallPoint::new();
    *p.x_mut() = 1;
    top.outer_mut().set_p(p);
    *top.outer_mut().y_mut() = 2;

    let mut direct_buf = Vec::new();
    top.encode(&mut direct_buf);
    assert_eq!(top.encode_to_vec(), top_wire);
    assert_eq!(direct_buf, top_wire);

    let rt = DiscardInlineLazyTop::<Global>::decode(direct_buf.as_slice()).unwrap();
    assert_eq!(rt.outer().unwrap().p().unwrap().get().unwrap().x(), Some(1));
    assert_eq!(rt.outer().unwrap().y(), Some(2));
}

#[test]
fn duplicate_malformed_frames_do_not_splice_and_get_mut_reencodes() {
    // Frame 1: truncated varint `[0x18, 0x80]` (field 3/count). Frame 2: `[0x01]` (InvalidTag alone).
    // Naive concatenation `[0x18, 0x80, 0x01]` would wrongly parse count=128; frame tracking must fail.
    let f1 = encode_len_field(1, &[0x18, 0x80]);
    let f2 = encode_len_field(1, &[0x01]);
    let mut combined = f1.clone();
    combined.extend_from_slice(&f2);

    let env = Envelope::<Global>::decode(combined.as_slice()).unwrap();
    assert_eq!(
        env.lazy_boxed().unwrap().get(),
        Err(DecodeError::UnexpectedEof)
    );

    // Consistent with materializing frame 1 first.
    let mut env_mat = Envelope::<Global>::decode(f1.as_slice()).unwrap();
    assert_eq!(
        env_mat.lazy_boxed_mut().materialize(),
        Err(DecodeError::UnexpectedEof)
    );

    // Mutating via get_mut() updates re-encoded wire output.
    let mut p = Payload::new();
    p.text_mut().set("before");
    let wire = encode_len_field(1, &p.encode_to_vec());
    let mut env_edit = Envelope::<Global>::decode(wire.as_slice()).unwrap();
    env_edit
        .lazy_boxed_mut()
        .get_mut()
        .unwrap()
        .text_mut()
        .set("after");
    assert!(env_edit.lazy_boxed().unwrap().raw_bytes().is_none());
    let reencoded = env_edit.encode_to_vec();
    let rt = Envelope::<Global>::decode(reencoded.as_slice()).unwrap();
    assert_eq!(
        rt.lazy_boxed().unwrap().get().unwrap().text(),
        Some("after")
    );
}

#[test]
fn reject_unknown_child_defers_unrecognized_field_until_get() {
    // Field 9 varint=1 is unrecognized on RejectUnknownChild.
    let inner_bad = [0x48u8, 0x01];
    let outer_wire = encode_len_field(7, &inner_bad);

    let env = Envelope::<Global>::decode(outer_wire.as_slice()).unwrap();
    assert_eq!(env.encode_to_vec(), outer_wire);
    let lazy_rej: &Lazy<RejectUnknownChild> = env.lazy_reject().unwrap();
    assert!(!lazy_rej.is_parsed());
    assert_eq!(
        lazy_rej.get(),
        Err(DecodeError::UnrecognizedField { field_number: 9 })
    );
}
