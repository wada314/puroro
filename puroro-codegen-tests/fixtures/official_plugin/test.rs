//! Compile + smoke tests for official `descriptor.proto` / `plugin.proto`.
//!
//! The vendored schemas under this fixture intentionally contain **no real
//! `oneof` declarations** (real oneofs are covered by `oneof_basic`). This
//! case proves the generator can handle the subset of official protos checked
//! in here (including proto2 required fields, nested types, and closed enums).

use crate::official_plugin::google::protobuf::compiler::code_generator_response::File as ResponseFile;
use crate::official_plugin::google::protobuf::compiler::{
    CodeGeneratorRequest, CodeGeneratorResponse,
};
use crate::official_plugin::google::protobuf::field_descriptor_proto::{Label, Type};
use crate::official_plugin::google::protobuf::{
    DescriptorProto, FieldDescriptorProto, FileDescriptorProto,
};
use ::puroro::{BytesMut, Message};

#[test]
fn constructs_core_types() {
    let _ = FileDescriptorProto::new();
    let _ = DescriptorProto::new();
    let _ = FieldDescriptorProto::new();
    let _ = CodeGeneratorRequest::new();
    let _ = CodeGeneratorResponse::new();
    assert_eq!(Type::DOUBLE, Type::try_from(1).unwrap());
    assert_eq!(Label::OPTIONAL, Label::try_from(1).unwrap());
    // proto2: default is the first defined enumerator (not wire 0).
    assert_eq!(Type::default(), Type::DOUBLE);
    assert_eq!(Label::default(), Label::OPTIONAL);
    assert!(Type::try_from(0).is_err());
}

#[test]
fn code_generator_response_round_trip() {
    let mut resp = CodeGeneratorResponse::new();
    resp.error_mut().set(b"boom");
    *resp.supported_features_mut() = 3;
    let mut file = ResponseFile::new();
    file.name_mut().set(b"out.rs");
    file.content_mut().set(b"fn main() {}");
    resp.file_mut().push(file);

    let decoded: CodeGeneratorResponse =
        CodeGeneratorResponse::decode(&resp.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.error(), Some(b"boom".as_slice()));
    assert_eq!(decoded.supported_features(), Some(3));
    assert_eq!(decoded.file().len(), 1);
    assert_eq!(decoded.file()[0].name(), Some(b"out.rs".as_slice()));
    assert_eq!(decoded.file()[0].content(), Some(b"fn main() {}".as_slice()));
}

#[test]
fn file_descriptor_proto_name_round_trip() {
    let mut file = FileDescriptorProto::new();
    file.name_mut().set(b"demo.proto");
    file.package_mut().set(b"demo");
    let mut msg = DescriptorProto::new();
    msg.name_mut().set(b"Task");
    file.message_type_mut().push(msg);

    let decoded: FileDescriptorProto =
        FileDescriptorProto::decode(&file.encode_to_vec()[..]).expect("decode");
    assert_eq!(decoded.name(), Some(b"demo.proto".as_slice()));
    assert_eq!(decoded.package(), Some(b"demo".as_slice()));
    assert_eq!(decoded.message_type().len(), 1);
    assert_eq!(decoded.message_type()[0].name(), Some(b"Task".as_slice()));
}
