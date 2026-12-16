//! Keyword package segments (`package type.match`), lowercase keyword enum
//! names (`enum match` → `Match`), and keyword-suffixed enum values
//! (`KIND_type` → `TYPE`, `KIND_self` → `SELF`) must compile with zero warnings
//! and round-trip.

use crate::keyword_package_enum::r#type::r#match::{Item, Kind, Match};
use ::puroro::Message;

#[test]
fn keyword_package_and_enum_round_trip() {
    let mut item = Item::new();
    *item.kind_mut() = Kind::TYPE;
    *item.mode_mut() = Match::UNSPECIFIED;
    assert_eq!(item.kind().get(), Kind::TYPE);
    assert_eq!(item.mode().get(), Match::UNSPECIFIED);

    let decoded: Item = Item::decode(&item.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.kind().get(), Kind::TYPE);
    assert_eq!(decoded.mode().get(), Match::UNSPECIFIED);

    let mut fallback = Item::new();
    *fallback.kind_mut() = Kind::SELF;
    let decoded_fallback: Item =
        Item::decode(&fallback.encode_to_vec()[..]).expect("decode KIND_self");
    assert_eq!(decoded_fallback.kind().get(), Kind::SELF);
}
