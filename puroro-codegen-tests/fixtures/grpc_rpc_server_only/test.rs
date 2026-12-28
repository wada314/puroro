//! Server-only `puroro-rpc` fixture (`--puroro_opt=tonic=false,rpc=true,rpc_client=false`).
//!
//! Compiles and exercises generated server traits and `{Service}Server` without
//! `puroro-rpc/h2` or `tokio`, and verifies manifest + `.proto` doc forwarding.

use crate::grpc_rpc_server_only::rpcserveronly::CalcRequest;
use ::allocator_api2::alloc::Global;
use ::puroro::Message;

#[test]
fn messages_round_trip_without_rpc_feature() {
    let mut req = CalcRequest::new();
    *req.value_mut() = 21;
    let bytes = Message::encode_to_vec(&req);
    let decoded = CalcRequest::<Global>::decode(bytes.as_slice()).expect("decode");
    assert_eq!(decoded.value(), 21);
}

#[cfg(feature = "rpc")]
mod rpc_server_only {
    use super::*;
    use crate::grpc_rpc_server_only::rpcserveronly::rpc::calculator_server::{
        Calculator as NestedCalculator, CalculatorServer as NestedCalculatorServer,
    };
    use crate::grpc_rpc_server_only::rpcserveronly::{CalcReply, Calculator, CalculatorServer};
    use ::futures::stream;
    use ::puroro_rpc::transport::{decode_frame, decode_frames, encode_frame};
    use ::puroro_rpc::{Code, Metadata, Request, Response, Server, Status, Stream, Streaming};
    use ::std::fs;
    use ::std::path::PathBuf;
    use ::std::vec::Vec;

    struct TestCalculator;

    impl Calculator<Global> for TestCalculator {
        async fn double(
            &self,
            request: Request<CalcRequest<Global>>,
        ) -> Result<Response<CalcReply<Global>>, Status> {
            let mut reply = CalcReply::new();
            *reply.value_mut() = request.into_body().value() * 2;
            Ok(Response::new(reply))
        }

        async fn count(
            &self,
            request: Request<CalcRequest<Global>>,
        ) -> Result<Response<impl Stream<Item = Result<CalcReply<Global>, Status>>>, Status>
        {
            let max = request.into_body().value();
            let items: Vec<_> = (1..=max)
                .map(|n| {
                    let mut reply = CalcReply::new();
                    *reply.value_mut() = n;
                    Ok(reply)
                })
                .collect();
            Ok(Response::new(stream::iter(items)))
        }

        async fn sum(
            &self,
            request: Request<Streaming<CalcRequest<Global>>>,
        ) -> Result<Response<CalcReply<Global>>, Status> {
            let mut inbound = request.into_body();
            let mut total = 0;
            while let Some(msg) = inbound.message().await? {
                total += msg.value();
            }
            let mut reply = CalcReply::new();
            *reply.value_mut() = total;
            Ok(Response::new(reply))
        }

        async fn echo(
            &self,
            request: Request<Streaming<CalcRequest<Global>>>,
        ) -> Result<Response<impl Stream<Item = Result<CalcReply<Global>, Status>>>, Status>
        {
            let mut inbound = request.into_body();
            let mut items = Vec::new();
            while let Some(msg) = inbound.message().await? {
                let mut reply = CalcReply::new();
                *reply.value_mut() = msg.value();
                items.push(Ok(reply));
            }
            Ok(Response::new(stream::iter(items)))
        }
    }

    #[test]
    fn server_only_manifest_and_source_omit_client_and_keep_proto_docs() {
        let dir = PathBuf::from(env!("OUT_DIR")).join("generated/grpc_rpc_server_only");
        let manifest = fs::read_to_string(dir.join("Cargo.toml")).expect("read Cargo.toml");
        assert!(
            manifest.contains("rpc = [\"dep:puroro-rpc\"]"),
            "missing rpc feature:\n{manifest}"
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
            !manifest.contains("rpc-h2"),
            "server-only manifest must omit rpc-h2:\n{manifest}"
        );
        assert!(
            !manifest.contains("features = [\"h2\"]"),
            "server-only manifest must not force h2:\n{manifest}"
        );
        assert!(
            !manifest.contains("tonic ="),
            "server-only manifest must omit tonic:\n{manifest}"
        );

        let lib = fs::read_to_string(dir.join("lib.rs")).expect("read lib.rs");
        assert!(lib.contains("pub mod calculator_server"), "{lib}");
        assert!(!lib.contains("calculator_client"), "{lib}");
        assert!(!lib.contains("CalculatorClient"), "{lib}");
        assert!(!lib.contains("rpc-h2"), "{lib}");
        assert!(!lib.contains("h2::Channel"), "{lib}");

        // Match rendered `/// ` doc lines so the check cannot be satisfied by raw
        // descriptor bytes inside `descriptors::FILE_DESCRIPTOR_SET`. Exact AST-level
        // attachment is verified in `protoc-gen-puroro::emit::service_rpc::tests`.
        let svc_doc = "/// Calculator service exposed without h2/tokio.";
        assert_eq!(
            lib.matches(svc_doc).count(),
            2,
            "expected service doc on trait and server struct:\n{lib}"
        );
        for comment in [
            "Double the input value.",
            "Stream values up to input.",
            "Sum all streamed inputs.",
            "Echo streamed inputs back.",
        ] {
            let doc_line = format!("/// {comment}");
            assert!(
                lib.contains(&doc_line),
                "missing proto doc comment `{doc_line}`:\n{lib}"
            );
        }
    }

    #[test]
    fn server_only_stubs_handle_rpc_without_h2_or_tokio() {
        fn _assert_nested<T: NestedCalculator<Global>>() {}
        _assert_nested::<TestCalculator>();
        let _ = ::std::any::type_name::<NestedCalculatorServer<TestCalculator>>();

        let server = Server::builder()
            .request_allocator(Global)
            .add_service(CalculatorServer::new(TestCalculator))
            .build();

        // Unary
        let mut req = CalcRequest::new();
        *req.value_mut() = 21;
        let mut framed = Vec::new();
        encode_frame(&Message::encode_to_vec(&req), &mut framed);
        let out = server.handle("/rpcserveronly.Calculator/Double", Metadata::new(), &framed);
        assert_eq!(out.grpc_status_code(), Code::Ok);
        let reply = CalcReply::<Global>::decode(decode_frame(&out.body).expect("frame"))
            .expect("decode");
        assert_eq!(reply.value(), 42);

        // Server-streaming
        let mut count_req = CalcRequest::new();
        *count_req.value_mut() = 3;
        let mut count_framed = Vec::new();
        encode_frame(&Message::encode_to_vec(&count_req), &mut count_framed);
        let count_out = server.handle(
            "/rpcserveronly.Calculator/Count",
            Metadata::new(),
            &count_framed,
        );
        assert_eq!(count_out.grpc_status_code(), Code::Ok);
        let values: Vec<i32> = decode_frames(&count_out.body)
            .expect("frames")
            .into_iter()
            .map(|p| CalcReply::<Global>::decode(p).expect("decode").value())
            .collect();
        assert_eq!(values, [1, 2, 3]);

        // Client-streaming
        let mut sum_framed = Vec::new();
        for v in [10, 20, 12] {
            let mut m = CalcRequest::new();
            *m.value_mut() = v;
            encode_frame(&Message::encode_to_vec(&m), &mut sum_framed);
        }
        let sum_out = server.handle("/rpcserveronly.Calculator/Sum", Metadata::new(), &sum_framed);
        assert_eq!(sum_out.grpc_status_code(), Code::Ok);
        let sum_reply = CalcReply::<Global>::decode(decode_frame(&sum_out.body).expect("frame"))
            .expect("decode");
        assert_eq!(sum_reply.value(), 42);

        // Bidi
        let echo_out =
            server.handle("/rpcserveronly.Calculator/Echo", Metadata::new(), &sum_framed);
        assert_eq!(echo_out.grpc_status_code(), Code::Ok);
        let echoed: Vec<i32> = decode_frames(&echo_out.body)
            .expect("frames")
            .into_iter()
            .map(|p| CalcReply::<Global>::decode(p).expect("decode").value())
            .collect();
        assert_eq!(echoed, [10, 20, 12]);
    }
}
