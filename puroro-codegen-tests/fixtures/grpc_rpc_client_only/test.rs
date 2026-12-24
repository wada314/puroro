//! Client-only `puroro-rpc` fixture (`--puroro_opt=tonic=false,rpc_client=true`).
//!
//! Verifies that client-only output gates `pub mod rpc` and glob re-export on
//! `rpc-h2`, omits server items, forwards `.proto` doc comments, and compiles
//! cleanly under `--features rpc-h2`.

use crate::grpc_rpc_client_only::rpcclientonly::{NotifyReply, NotifyRequest};
use ::allocator_api2::alloc::Global;
use ::puroro::{Message, StringMut};

#[test]
fn messages_round_trip_without_rpc_feature() {
    let mut req = NotifyRequest::new();
    req.topic_mut().push_str("alerts");
    let bytes = Message::encode_to_vec(&req);
    let decoded = NotifyRequest::<Global>::decode(bytes.as_slice()).expect("decode");
    assert_eq!(decoded.topic(), "alerts");
    let _ = NotifyReply::new();
}

#[cfg(feature = "rpc")]
mod rpc_client_only_inspect {
    use ::std::fs;
    use ::std::path::PathBuf;

    #[test]
    fn client_only_manifest_and_source_gate_on_rpc_h2_and_keep_proto_docs() {
        let dir = PathBuf::from(env!("OUT_DIR")).join("generated/grpc_rpc_client_only");
        let manifest = fs::read_to_string(dir.join("Cargo.toml")).expect("read Cargo.toml");
        assert!(
            manifest.contains("rpc-h2 = [\"dep:puroro-rpc\", \"puroro-rpc/h2\"]"),
            "missing rpc-h2 feature:\n{manifest}"
        );
        assert!(
            manifest.contains(
                "puroro-rpc = { git = \"https://github.com/wada314/puroro\", optional = true }"
            ),
            "unexpected puroro-rpc dependency:\n{manifest}"
        );
        assert!(
            manifest.contains("[patch.crates-io]")
                && manifest.contains("[patch.\"https://github.com/wada314/puroro\"]"),
            "missing patch guidance:\n{manifest}"
        );
        assert!(
            !manifest.contains("\nrpc ="),
            "client-only manifest must omit empty rpc feature:\n{manifest}"
        );
        assert!(
            !manifest.contains("tonic ="),
            "client-only manifest must omit tonic:\n{manifest}"
        );

        let lib = fs::read_to_string(dir.join("lib.rs")).expect("read lib.rs");
        assert!(lib.contains("cfg(feature = \"rpc-h2\")"), "{lib}");
        assert!(!lib.contains("cfg(feature = \"rpc\")"), "{lib}");
        assert!(lib.contains("pub mod notifier_client"), "{lib}");
        assert!(lib.contains("pub struct NotifierClient"), "{lib}");
        assert!(!lib.contains("notifier_server"), "{lib}");
        assert!(!lib.contains("NotifierServer"), "{lib}");
        assert!(
            lib.contains("pub use self::rpc::notifier_client::*;"),
            "{lib}"
        );

        // Match rendered `/// ` doc lines so the check cannot be satisfied by raw
        // descriptor bytes inside `descriptors::FILE_DESCRIPTOR_SET`. Exact AST-level
        // attachment is verified in `protoc-gen-puroro::emit::service_rpc::tests`.
        for comment in [
            "Notifier client-only service.",
            "Send a single notification.",
            "Subscribe to notifications.",
            "Push a batch of notifications.",
            "Bidirectional notification stream.",
        ] {
            let doc_line = format!("/// {comment}");
            assert!(
                lib.contains(&doc_line),
                "missing proto doc comment `{doc_line}`:\n{lib}"
            );
        }
    }
}

#[cfg(feature = "rpc-h2")]
mod rpc_client_only_typecheck {
    use super::*;
    use crate::grpc_rpc_client_only::rpcclientonly::NotifierClient;
    use crate::grpc_rpc_client_only::rpcclientonly::rpc::notifier_client::NotifierClient as NestedNotifierClient;
    use ::futures::stream;
    use ::puroro_rpc::{Request, Response, Status, Streaming};

    #[allow(dead_code)]
    async fn _typecheck_client_methods(
        client: &NotifierClient,
        nested: &NestedNotifierClient,
    ) -> Result<(), Status> {
        let _: Response<NotifyReply<Global>> =
            client.send(Request::new(NotifyRequest::new()), Global).await?;
        let _: Response<Streaming<NotifyReply<Global>>> = nested
            .subscribe(Request::new(NotifyRequest::new()), Global)
            .await?;
        let batch = stream::iter([Ok(NotifyRequest::<Global>::new())]);
        let _: Response<NotifyReply<Global>> =
            client.push_batch(Request::new(batch), Global).await?;
        let bidi = stream::iter([Ok(NotifyRequest::<Global>::new())]);
        let _: Response<Streaming<NotifyReply<Global>>> =
            client.channel(Request::new(bidi), Global).await?;
        Ok(())
    }

    #[test]
    fn client_types_are_public() {
        let _ = ::std::any::type_name::<NotifierClient>();
        let _ = ::std::any::type_name::<NestedNotifierClient>();
    }
}
