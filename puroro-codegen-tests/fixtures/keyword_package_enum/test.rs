//! Keyword package segments (`package type.match`), keyword enum names, and
//! keyword enum value constants must compile with zero warnings and round-trip.

use crate::keyword_package_enum::r#type::r#match::{Item, Kind, r#match};
use ::puroro::Message;

#[test]
fn keyword_package_and_enum_round_trip() {
    let mut item = Item::new();
    *item.kind_mut() = Kind::r#type;
    *item.mode_mut() = r#match::UNSPECIFIED;
    assert_eq!(item.kind().get(), Kind::r#type);
    assert_eq!(item.mode().get(), r#match::UNSPECIFIED);

    let decoded: Item = Item::decode(&item.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.kind().get(), Kind::r#type);
    assert_eq!(decoded.mode().get(), r#match::UNSPECIFIED);

    let mut fallback = Item::new();
    *fallback.kind_mut() = Kind::KIND_self;
    let decoded_fallback: Item =
        Item::decode(&fallback.encode_to_vec()[..]).expect("decode KIND_self");
    assert_eq!(decoded_fallback.kind().get(), Kind::KIND_self);
}
