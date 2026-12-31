//! Plugin orchestration: resolve → prepare → forest → layout.
//!
//! Quote and `Prepared*` types live in [`crate::emit`]. This module selects
//! `file_to_generate`, installs into one [`crate::module_tree::ModuleForest`],
//! and renders plugin files.

use crate::descriptor::CodegenRequest;
use crate::descriptor::features::Utf8Validation;
use crate::emit::{
    EmitContext, RpcEmitOptions, TonicEmitOptions, generated_file_attrs, prepare_file,
};
use crate::error::{Error, Result};
use crate::field_kind::{plan_may_have_required, plan_message_storage};
use crate::module_tree::ModuleForest;
use crate::module_tree::layout::{ModuleLayout, render};
use crate::plugin_io::{CodeGeneratorResponse, ResponseFile, encode_file_descriptor_set};
use crate::resolved::{Arena, File, resolve_with};

/// Package name written into the generated `Cargo.toml` when `crate_name` is unset.
const DEFAULT_CRATE_NAME: &str = "generated";

/// One crate listed under `[dependencies]` in the generated `Cargo.toml`.
struct GeneratedDependency {
    name: &'static str,
    version: &'static str,
    features: &'static [&'static str],
}

impl GeneratedDependency {
    /// One `[dependencies]` line, including the trailing newline.
    fn toml_line(&self) -> String {
        if self.features.is_empty() {
            format!("{} = \"{}\"\n", self.name, self.version)
        } else {
            let features = self
                .features
                .iter()
                .map(|f| format!("\"{f}\""))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{} = {{ version = \"{}\", features = [{features}] }}\n",
                self.name, self.version
            )
        }
    }
}

/// Crates that generated `lib.rs` names directly, with the package version from
/// the `Cargo.lock` that compiled this plugin (`build.rs`).
const GENERATED_DEPENDENCIES: &[GeneratedDependency] = &[
    GeneratedDependency {
        name: "allocator-api2",
        version: env!("PURORO_GEN_DEP_ALLOCATOR_API2"),
        features: &[],
    },
    GeneratedDependency {
        name: "bitvec",
        version: env!("PURORO_GEN_DEP_BITVEC"),
        features: &[],
    },
    GeneratedDependency {
        name: "bytes",
        version: env!("PURORO_GEN_DEP_BYTES"),
        features: &[],
    },
    GeneratedDependency {
        name: "puroro",
        version: env!("PURORO_GEN_DEP_PURORO"),
        features: &[],
    },
    GeneratedDependency {
        name: "puroro-rt",
        version: env!("PURORO_GEN_DEP_PURORO_RT"),
        features: &[],
    },
    GeneratedDependency {
        name: "unmanaged",
        version: env!("PURORO_GEN_DEP_UNMANAGED"),
        features: &["derive"],
    },
];

#[cfg(feature = "tonic")]
const GENERATED_TONIC_VERSION: &str = env!("PURORO_GEN_DEP_TONIC");

/// Generate-time knobs parsed from [`CodegenRequest`] `parameter`.
struct GenerateOptions {
    /// proto2 syntax default for `utf8_validation` (spec default is `NONE`).
    proto2_utf8: Utf8Validation,
    /// Cargo package name for the generated crate (`[lib] path = "lib.rs"`).
    crate_name: String,
    /// Emit tonic stubs when the file has services (`None` defaults to `true`,
    /// `Some(false)` suppresses, `Some(true)` errors without Cargo feature
    /// `tonic` unless tonic emission is suppressed).
    tonic: Option<bool>,
    /// Emit `{service}_client` modules when [`Self::tonic`] is on (`None`
    /// defaults to `true`, `Some(false)` suppresses, `Some(true)` errors
    /// without Cargo feature `tonic` unless tonic emission is suppressed).
    tonic_client: Option<bool>,
    /// Emit `{service}_server` modules when [`Self::tonic`] is on (`None`
    /// defaults to `true`, `Some(false)` suppresses, `Some(true)` errors
    /// without Cargo feature `tonic` unless tonic emission is suppressed).
    tonic_server: Option<bool>,
    /// Emit allocator-aware stubs under `pub mod rpc` (`{service}_client` /
    /// `{service}_server`, same leaf names as tonic).
    ///
    /// Off by default (`puroro-rpc` is experimental / `publish = false`):
    /// - `None` (flag omitted): each side defaults to `false`, allowing
    ///   per-side opt-in via [`Self::rpc_client`] / [`Self::rpc_server`].
    /// - `Some(true)` (`rpc=true` or bare `rpc`): each side defaults to `true`
    ///   (errors without Cargo feature `puroro-rpc` unless both sides are
    ///   explicitly `Some(false)`).
    /// - `Some(false)` (`rpc=false`): unconditionally suppresses all `rpc`
    ///   emission, overriding [`Self::rpc_client`] / [`Self::rpc_server`].
    rpc: Option<bool>,
    /// Emit `{service}_client` under `pub mod rpc` when [`Self::rpc`] is not
    /// `Some(false)` (`None` follows [`Self::rpc`] — `true` if `Some(true)`,
    /// `false` if `None`; `Some(false)` suppresses the client side;
    /// `Some(true)` enables it and errors without Cargo feature `puroro-rpc`
    /// unless [`Self::rpc`] is `Some(false)`).
    rpc_client: Option<bool>,
    /// Emit `{service}_server` under `pub mod rpc` when [`Self::rpc`] is not
    /// `Some(false)` (`None` follows [`Self::rpc`] — `true` if `Some(true)`,
    /// `false` if `None`; `Some(false)` suppresses the server side;
    /// `Some(true)` enables it and errors without Cargo feature `puroro-rpc`
    /// unless [`Self::rpc`] is `Some(false)`).
    rpc_server: Option<bool>,
}

fn parse_generate_options(parameter: Option<&str>) -> Result<GenerateOptions> {
    let mut options = GenerateOptions {
        proto2_utf8: Utf8Validation::None,
        crate_name: DEFAULT_CRATE_NAME.to_owned(),
        tonic: None,
        tonic_client: None,
        tonic_server: None,
        rpc: None,
        rpc_client: None,
        rpc_server: None,
    };
    let Some(raw) = parameter else {
        return Ok(options);
    };
    #[cfg(not(feature = "puroro-rpc"))]
    let mut rpc_flag = "rpc=true";
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((key, value)) = part.split_once('=') else {
            // Bare `rpc` opts in without a value.
            if part == "rpc" {
                options.rpc = Some(true);
                #[cfg(not(feature = "puroro-rpc"))]
                {
                    rpc_flag = "rpc";
                }
            }
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key == "proto2_utf8" {
            options.proto2_utf8 = parse_proto2_utf8(value)?;
        } else if key == "crate_name" {
            options.crate_name = parse_crate_name(value)?;
        } else if key == "tonic" {
            options.tonic = Some(parse_bool_flag(key, value)?);
        } else if key == "tonic_client" {
            options.tonic_client = Some(parse_bool_flag(key, value)?);
        } else if key == "tonic_server" {
            options.tonic_server = Some(parse_bool_flag(key, value)?);
        } else if key == "rpc" {
            let enabled = parse_bool_flag(key, value)?;
            options.rpc = Some(enabled);
            #[cfg(not(feature = "puroro-rpc"))]
            if enabled {
                rpc_flag = "rpc=true";
            }
        } else if key == "rpc_client" {
            options.rpc_client = Some(parse_bool_flag(key, value)?);
        } else if key == "rpc_server" {
            options.rpc_server = Some(parse_bool_flag(key, value)?);
        }
    }
    #[cfg(not(feature = "tonic"))]
    if options.tonic_emit().is_some()
        && let Some(flag) = if options.tonic == Some(true) {
            Some("tonic=true")
        } else if options.tonic_client == Some(true) {
            Some("tonic_client=true")
        } else if options.tonic_server == Some(true) {
            Some("tonic_server=true")
        } else {
            None
        }
    {
        return Err(Error::Codegen(format!(
            "`--puroro_opt={flag}` requires `protoc-gen-puroro` built with the `tonic` Cargo \
             feature (e.g. `cargo install protoc-gen-puroro --features tonic`)"
        )));
    }
    #[cfg(not(feature = "puroro-rpc"))]
    if options.rpc_emit().is_some()
        && let Some(flag) = if options.rpc == Some(true) {
            Some(rpc_flag)
        } else if options.rpc_client == Some(true) {
            Some("rpc_client=true")
        } else if options.rpc_server == Some(true) {
            Some("rpc_server=true")
        } else {
            None
        }
    {
        return Err(Error::Codegen(format!(
            "`--puroro_opt={flag}` requires `protoc-gen-puroro` built with the `puroro-rpc` \
             Cargo feature (e.g. `cargo install protoc-gen-puroro --features puroro-rpc`)"
        )));
    }
    Ok(options)
}

impl GenerateOptions {
    fn tonic_emit(&self) -> Option<TonicEmitOptions> {
        let tonic = self.tonic.unwrap_or(true);
        let build_client = self.tonic_client.unwrap_or(true);
        let build_server = self.tonic_server.unwrap_or(true);
        // Both sides off means no stub modules — do not inject a tonic dep either.
        if !tonic || (!build_client && !build_server) {
            return None;
        }
        Some(TonicEmitOptions {
            #[cfg(feature = "tonic")]
            build_client,
            #[cfg(feature = "tonic")]
            build_server,
        })
    }

    /// Resolve `rpc` / `rpc_client` / `rpc_server` into the sides to emit:
    /// - `self.rpc == Some(false)` unconditionally suppresses all `rpc` output
    ///   (even if `rpc_client=true` or `rpc_server=true`).
    /// - `self.rpc == Some(true)` defaults both sides to `true`.
    /// - `self.rpc == None` defaults both sides to `false`, so individual
    ///   `rpc_client=true` / `rpc_server=true` flags can opt in per side.
    ///
    /// Returns `None` when neither side is enabled.
    fn rpc_emit(&self) -> Option<RpcEmitOptions> {
        let default = match self.rpc {
            Some(false) => return None,
            Some(true) => true,
            None => false,
        };
        let build_client = self.rpc_client.unwrap_or(default);
        let build_server = self.rpc_server.unwrap_or(default);
        if !build_client && !build_server {
            return None;
        }
        Some(RpcEmitOptions {
            #[cfg(feature = "puroro-rpc")]
            build_client,
            #[cfg(feature = "puroro-rpc")]
            build_server,
        })
    }
}

/// Parse a `--puroro_opt` boolean value (`true`/`false`, plus common aliases).
fn parse_bool_flag(key: &str, value: &str) -> Result<bool> {
    match value {
        "true" | "TRUE" | "1" | "yes" | "YES" => Ok(true),
        "false" | "FALSE" | "0" | "no" | "NO" => Ok(false),
        other => Err(Error::Codegen(format!(
            "unknown `{key}` value `{other}` (expected `true` or `false`)"
        ))),
    }
}

fn parse_crate_name(value: &str) -> Result<String> {
    let mut chars = value.chars();
    let ok = match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {
            chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        }
        _ => false,
    };
    if !ok {
        return Err(Error::Codegen(format!(
            "invalid `crate_name` `{value}` (expected a lowercase Cargo package name)"
        )));
    }
    Ok(value.to_owned())
}

/// Manifest for the output directory. `lib.rs` is the crate root (`[lib] path`).
///
/// `protoc` overwrites this file on every run. Dependency requirements come
/// from [`GENERATED_DEPENDENCIES`]. When the `tonic` Cargo feature is enabled
/// and `emitted_tonic` is `Some`, an optional trimmed `tonic` dependency
/// (`codegen`, plus `transport` when client stubs are emitted) and `tonic`
/// feature gate `pub mod tonic { … }` (plus package glob re-exports). When the
/// `puroro-rpc` Cargo feature is enabled and `emitted_rpc` is `Some`, an
/// optional git `puroro-rpc` dependency without unconditional `h2` is injected
/// alongside `rpc` (server/core) and/or `rpc-h2` (client / `puroro-rpc/h2`)
/// features — the companion is not on crates.io yet (`publish = false`).
fn cargo_manifest(
    crate_name: &str,
    #[cfg(feature = "tonic")] emitted_tonic: Option<TonicEmitOptions>,
    #[cfg(feature = "puroro-rpc")] emitted_rpc: Option<RpcEmitOptions>,
) -> ResponseFile {
    let mut dependencies = String::new();
    for dep in GENERATED_DEPENDENCIES {
        dependencies.push_str(&dep.toml_line());
    }
    #[cfg(feature = "tonic")]
    if let Some(tonic_opts) = emitted_tonic {
        let tonic_features = if tonic_opts.build_client {
            "[\"codegen\", \"transport\"]"
        } else {
            "[\"codegen\"]"
        };
        dependencies.push_str(&format!(
            "tonic = {{ version = \"{GENERATED_TONIC_VERSION}\", default-features = false, features = {tonic_features}, optional = true }}\n"
        ));
    }
    #[cfg(feature = "tonic")]
    let tonic_feature = if emitted_tonic.is_some() {
        "\
# Enable `pub mod tonic` stubs + package glob re-exports (needs tonic).
tonic = [\"dep:tonic\", \"puroro/tonic\"]
"
    } else {
        ""
    };
    #[cfg(not(feature = "tonic"))]
    let tonic_feature = "";
    #[cfg(feature = "puroro-rpc")]
    let rpc_feature = match emitted_rpc {
        Some(opts) => {
            const RPC_PATCH_COMMENT: &str = "\
# `puroro-rpc` is pulled from the puroro git repo (not yet on crates.io).
# Because git `puroro-rpc` depends on the workspace `puroro` while this manifest
# lists registry `puroro` / `puroro-rt`, add a workspace patch until `puroro-rpc`
# is published (pin `rev`/`tag` matching your `protoc-gen-puroro` version):
#
#   [patch.crates-io]
#   puroro = { git = \"https://github.com/wada314/puroro\", rev = \"<commit>\" }
#   puroro-rt = { git = \"https://github.com/wada314/puroro\", rev = \"<commit>\" }
#
# For a local checkout, patch both crates-io and the git source so `puroro-rpc`
# does not pull a second copy of `puroro`:
#
#   [patch.crates-io]
#   puroro = { path = \"/path/to/puroro\" }
#   puroro-rt = { path = \"/path/to/puroro/puroro-rt\" }
#   [patch.\"https://github.com/wada314/puroro\"]
#   puroro-rpc = { path = \"/path/to/puroro/puroro-rpc\" }
";
            let mut section = String::new();
            if opts.build_server {
                section.push_str(
                    "# Enable `pub mod rpc` server traits and `{Service}Server` stubs without `h2` / `tokio`.\n#\n",
                );
                section.push_str(RPC_PATCH_COMMENT);
                section.push_str(
                    "#\n# Streaming handlers typically also need `futures` (or another Stream provider).\n",
                );
                section.push_str("rpc = [\"dep:puroro-rpc\"]\n");
                if opts.build_client {
                    section.push_str(
                        "# Enable `{service}_client` stubs over `::puroro_rpc::h2::Channel` (pulls in `h2` + `tokio`).\n",
                    );
                    section.push_str("rpc-h2 = [\"rpc\", \"puroro-rpc/h2\"]\n");
                }
            } else {
                section.push_str(
                    "# Enable `pub mod rpc` client stubs over `::puroro_rpc::h2::Channel` (pulls in `h2` + `tokio`).\n#\n",
                );
                section.push_str(RPC_PATCH_COMMENT);
                section.push_str("rpc-h2 = [\"dep:puroro-rpc\", \"puroro-rpc/h2\"]\n");
            }
            section
        }
        None => String::new(),
    };
    #[cfg(not(feature = "puroro-rpc"))]
    let rpc_feature = "";
    #[cfg(feature = "puroro-rpc")]
    let rpc_dep = if emitted_rpc.is_some() {
        "puroro-rpc = { git = \"https://github.com/wada314/puroro\", optional = true }\n"
    } else {
        ""
    };
    #[cfg(not(feature = "puroro-rpc"))]
    let rpc_dep = "";
    ResponseFile {
        name: "Cargo.toml".to_owned(),
        content: format!(
            "\
# @generated by protoc-gen-puroro. Regenerating overwrites this file.
# `name` under [package] is this crate's name.
# This crate re-exports the runtime as `puroro`. Application crates depend on this crate. They do not import `puroro-rt`.

[package]
name = \"{crate_name}\"
version = \"0.0.0\"
edition = \"2024\"
publish = false

[lib]
path = \"lib.rs\"
# Proto comments often contain non-Rust examples; do not compile them as doctests.
doctest = false

[features]
default = []
# Embed encoded `FileDescriptorSet` (raw CodeGeneratorRequest.proto_file bodies)
# as `descriptors::FILE_DESCRIPTOR_SET`. `Message::FULL_NAME` needs no feature.
descriptors = []
{tonic_feature}{rpc_feature}
[dependencies]
{dependencies}{rpc_dep}"
        ),
    }
}

fn parse_proto2_utf8(value: &str) -> Result<Utf8Validation> {
    match value {
        "none" | "NONE" => Ok(Utf8Validation::None),
        "verify" | "VERIFY" | "str" => Ok(Utf8Validation::Verify),
        other => Err(Error::Codegen(format!(
            "unknown `proto2_utf8` value `{other}` (expected `none` or `verify`)"
        ))),
    }
}

/// Generate plugin response files from a decoded request.
pub fn generate(request: &CodegenRequest) -> Result<CodeGeneratorResponse> {
    let options = parse_generate_options(request.meta.parameter.as_deref())?;
    let arena = Arena::new();
    let file_set = resolve_with(&arena, &request.proto_files, options.proto2_utf8)?;

    if request.meta.file_to_generate.is_empty() {
        return Ok(CodeGeneratorResponse::from_files(vec![]));
    }

    let mut targets = Vec::with_capacity(request.meta.file_to_generate.len());
    for target in &request.meta.file_to_generate {
        let file = file_set.file(target).ok_or_else(|| {
            Error::Codegen(format!(
                "file_to_generate `{target}` was not present in proto_file"
            ))
        })?;
        targets.push(file);
    }

    for file in &targets {
        validate_lazy_child_parse(file)?;
    }

    let mut forest = ModuleForest::new();
    forest
        .root_mut()
        .append_inner_attrs(generated_file_attrs(&targets)?);

    let tonic_emit = options.tonic_emit();
    let rpc_emit = options.rpc_emit();
    let emit_ctx = EmitContext {
        storage: plan_message_storage(&file_set),
        required: plan_may_have_required(&file_set),
        tonic: tonic_emit,
        rpc: rpc_emit,
    };
    #[cfg(feature = "tonic")]
    let mut emitted_tonic: Option<TonicEmitOptions> = None;
    #[cfg(feature = "puroro-rpc")]
    let mut emitted_rpc: Option<RpcEmitOptions> = None;
    for file in &targets {
        #[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
        let has_services = file.services().next().is_some();
        #[cfg(feature = "tonic")]
        if has_services && tonic_emit.is_some() {
            emitted_tonic = tonic_emit;
        }
        #[cfg(feature = "puroro-rpc")]
        if has_services && rpc_emit.is_some() {
            emitted_rpc = rpc_emit;
        }
        forest.install_file(prepare_file(file, &emit_ctx)?)?;
    }

    let file_descriptor_set = encode_file_descriptor_set(&request.proto_file_raw)?;
    let mut files = render(
        &forest,
        &ModuleLayout::SingleFile {
            path: "lib.rs".into(),
        },
        &file_descriptor_set,
    )?;
    let file = files
        .pop()
        .ok_or_else(|| Error::internal("layout produced no files"))?;
    let manifest = cargo_manifest(
        &options.crate_name,
        #[cfg(feature = "tonic")]
        emitted_tonic,
        #[cfg(feature = "puroro-rpc")]
        emitted_rpc,
    );
    Ok(CodeGeneratorResponse::from_files(vec![file, manifest]))
}

/// Validate `(puroro.child_parse) = CHILD_PARSE_LAZY` /
/// `(puroro.message_child_parse) = CHILD_PARSE_LAZY`.
///
/// Currently allows `CHILD_PARSE_LAZY` only on non-`oneof` singular
/// length-delimited message fields. Rejects `CHILD_PARSE_LAZY` (explicit or
/// inherited without a `CHILD_PARSE_EAGER` override) on `oneof`, `repeated`,
/// `map` message values, and `DELIMITED` group fields, as well as explicit
/// field-level `CHILD_PARSE_LAZY` on non-message fields.
fn validate_lazy_child_parse(file: &File<'_>) -> Result<()> {
    use crate::descriptor::ChildParse;
    use crate::field_kind::{ResolvedChildParse, resolve_child_parse};
    use crate::resolved::{FieldOccurrence, Message, SingularPresence, TypeRef};

    fn walk(message: &Message<'_>) -> Result<()> {
        for field in message.fields() {
            let explicit_lazy = field.child_parse() == Some(ChildParse::Lazy);
            let effective_lazy = resolve_child_parse(message, field) == ResolvedChildParse::Lazy;

            match (field.occurrence(), field.type_ref()) {
                (FieldOccurrence::Singular(SingularPresence::Oneof), TypeRef::Message(_)) => {
                    if effective_lazy {
                        return Err(Error::Codegen(format!(
                            "oneof message field `{}.{}` resolves to `(puroro.child_parse) = CHILD_PARSE_LAZY`, \
                             which is not supported for oneof variants (set `(puroro.child_parse) = CHILD_PARSE_EAGER` to override)",
                            message.fqn(),
                            field.name()
                        )));
                    }
                }
                (FieldOccurrence::Singular(_), TypeRef::Message(_)) => {
                    if field.is_group_wire() && effective_lazy {
                        return Err(Error::Codegen(format!(
                            "delimited/group field `{}.{}` resolves to `(puroro.child_parse) = CHILD_PARSE_LAZY`, \
                             which is not supported for DELIMITED fields (only length-delimited messages support CHILD_PARSE_LAZY; set `(puroro.child_parse) = CHILD_PARSE_EAGER` to override)",
                            message.fqn(),
                            field.name()
                        )));
                    }
                }
                (FieldOccurrence::Repeated(_), TypeRef::Message(_)) => {
                    if effective_lazy {
                        return Err(Error::Codegen(format!(
                            "repeated message field `{}.{}` resolves to `(puroro.child_parse) = CHILD_PARSE_LAZY`, \
                             which is not supported for repeated fields (set `(puroro.child_parse) = CHILD_PARSE_EAGER` to override)",
                            message.fqn(),
                            field.name()
                        )));
                    }
                }
                (FieldOccurrence::Map, TypeRef::Message(entry)) if entry.is_map_entry() => {
                    let is_msg_value = entry
                        .fields()
                        .find(|f| f.number() == 2)
                        .is_some_and(|val| matches!(val.type_ref(), TypeRef::Message(_)));
                    if is_msg_value && effective_lazy {
                        return Err(Error::Codegen(format!(
                            "map field `{}.{}` with message values resolves to `(puroro.child_parse) = CHILD_PARSE_LAZY`, \
                             which is not supported for map values (set `(puroro.child_parse) = CHILD_PARSE_EAGER` to override)",
                            message.fqn(),
                            field.name()
                        )));
                    }
                    if !is_msg_value && explicit_lazy {
                        return Err(Error::Codegen(format!(
                            "field `{}.{}` sets `(puroro.child_parse) = CHILD_PARSE_LAZY`, which is only valid on singular length-delimited message fields",
                            message.fqn(),
                            field.name()
                        )));
                    }
                }
                _ => {
                    if explicit_lazy {
                        return Err(Error::Codegen(format!(
                            "field `{}.{}` sets `(puroro.child_parse) = CHILD_PARSE_LAZY`, which is only valid on singular length-delimited message fields",
                            message.fqn(),
                            field.name()
                        )));
                    }
                }
            }
        }
        for nested in message.nested_messages() {
            if nested.is_map_entry() {
                continue;
            }
            walk(nested)?;
        }
        Ok(())
    }

    for message in file.messages() {
        walk(message)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // Plugin plumbing, codegen errors, and tokens that must not appear.
    // Behaviour of generated types: `puroro-codegen-tests`. Field planning:
    // `field_kind::plan`.
    use super::*;
    use crate::descriptor::features::Utf8Validation;
    use crate::descriptor::test_helpers as desc;
    use crate::descriptor::{
        BytesLayout, CodegenRequest, Comments, Edition, EnumDesc, EnumRepr, EnumValueDesc,
        FeatureSet, FieldDesc, FieldLabel, FieldType, MessageDesc, MessageLayout, MethodDesc,
        ProtoFile, ProtoFqn, StringLayout, Syntax, UnknownFieldsPolicy,
    };
    use crate::plugin_io::{decode_request, encode_file_descriptor_set};
    use ::protobuf_core::{AsRefExtProtobuf, Field, FieldNumber, FieldValue, WriteExtProtobuf};
    use ::std::env;
    use ::std::fs;
    use ::std::path::{Path, PathBuf};
    use ::std::process::{self, Command};
    use ::std::thread;
    use ::syn::{Expr, Item, Lit};

    /// Successful `generate` results are also written under `generated-preview/`
    /// (gitignored) so the pretty-printed Rust can be inspected. Overwritten
    /// whenever that test runs.
    fn generate(request: &CodegenRequest) -> Result<CodeGeneratorResponse> {
        let result = super::generate(request);
        if let Ok(response) = &result {
            write_generated_preview(response);
        }
        result
    }

    fn write_generated_preview(response: &CodeGeneratorResponse) {
        if response.files.is_empty() {
            return;
        }
        let Some(thread_name) = thread::current().name().map(str::to_owned) else {
            return;
        };
        let test = thread_name
            .strip_prefix("generate::tests::")
            .unwrap_or(&thread_name);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("generated-preview")
            .join(test);
        fs::create_dir_all(&dir).unwrap_or_else(|e| {
            panic!(
                "failed to create generated preview dir {}: {e}",
                dir.display()
            )
        });
        for file in &response.files {
            let path = dir.join(&file.name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap_or_else(|e| {
                    panic!(
                        "failed to create generated preview parent {}: {e}",
                        parent.display()
                    )
                });
            }
            fs::write(&path, &file.content).unwrap_or_else(|e| {
                panic!("failed to write generated preview {}: {e}", path.display())
            });
        }
    }

    fn empty_request(message_name: &str) -> CodegenRequest {
        empty_request_with_package(message_name, "")
    }

    fn empty_request_with_package(message_name: &str, package: &str) -> CodegenRequest {
        desc::request(vec![ProtoFile {
            messages: vec![desc::message(message_name)],
            ..desc::proto_file("empty.proto", package)
        }])
    }

    fn file_level_enum_request(enum_name: &str, package: &str) -> CodegenRequest {
        desc::request(vec![ProtoFile {
            enums: vec![desc::enumeration(
                enum_name,
                vec![desc::enum_value("UNSPECIFIED", 0)],
            )],
            ..desc::proto_file("empty.proto", package)
        }])
    }

    fn generate_lib(request: &CodegenRequest) -> String {
        let response = generate(request).unwrap();
        assert_eq!(response.files.len(), 2);
        let manifest = response
            .files
            .iter()
            .find(|file| file.name == "Cargo.toml")
            .expect("Cargo.toml");
        assert!(manifest.content.contains("name = \"generated\""));
        assert!(manifest.content.contains("path = \"lib.rs\""));
        assert!(
            manifest.content.contains("doctest = false"),
            "generated crates must disable doctests: {}",
            manifest.content
        );
        response
            .files
            .iter()
            .find(|file| file.name == "lib.rs")
            .expect("lib.rs")
            .content
            .clone()
    }

    #[test]
    fn cargo_manifest_uses_crate_name() {
        let mut request = empty_request_with_package("Book", "library");
        request.meta.parameter = Some("crate_name=library-proto,proto2_utf8=none".into());
        let response = generate(&request).unwrap();
        let manifest = response
            .files
            .iter()
            .find(|file| file.name == "Cargo.toml")
            .expect("Cargo.toml");
        assert!(manifest.content.contains("name = \"library-proto\""));
        assert!(
            manifest.content.contains("doctest = false"),
            "missing doctest = false: {}",
            manifest.content
        );
        assert!(
            manifest.content.contains("descriptors = []"),
            "missing descriptors feature: {}",
            manifest.content
        );
        for dep in GENERATED_DEPENDENCIES {
            let line = dep.toml_line();
            let line = line.trim_end();
            assert!(manifest.content.contains(line), "missing {line}");
        }
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        assert_eq!(
            env!("PURORO_GEN_DEP_PURORO"),
            package_version(&root.join("Cargo.toml"))
        );
        assert_eq!(
            env!("PURORO_GEN_DEP_PURORO_RT"),
            package_version(&root.join("puroro-rt/Cargo.toml"))
        );
        let unmanaged_version = env!("PURORO_GEN_DEP_UNMANAGED");
        assert!(
            manifest.content.contains(&format!(
                "unmanaged = {{ version = \"{unmanaged_version}\", features = [\"derive\"] }}"
            )),
            "missing unmanaged derive dependency: {}",
            manifest.content
        );
        let lib = response
            .files
            .iter()
            .find(|file| file.name == "lib.rs")
            .expect("lib.rs");
        assert!(lib.content.contains("pub mod library"));
    }

    fn package_version(path: &Path) -> String {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let package = text
            .split("[package]")
            .nth(1)
            .unwrap_or_else(|| panic!("no [package] in {}", path.display()));
        let body = package.split('[').next().expect("package body");
        for line in body.lines() {
            if let Some(rest) = line.trim().strip_prefix("version = \"") {
                let end = rest.find('"').expect("version quote");
                return rest[..end].to_owned();
            }
        }
        panic!("no package version in {}", path.display());
    }

    #[test]
    fn crate_name_rejects_uppercase() {
        let mut request = empty_request("Empty");
        request.meta.parameter = Some("crate_name=Library".into());
        let err = generate(&request).unwrap_err();
        assert!(err.to_string().contains("crate_name"));
    }

    #[test]
    fn plugin_response_is_single_lib_rs_with_generated_header() {
        let content = generate_lib(&empty_request("Empty"));
        assert!(content.contains("@generated"));
        assert!(content.contains("- `empty.proto`"));
        assert!(content.contains("pub use ::puroro"));
    }

    #[test]
    fn proto_comments_become_rustdoc_on_types_and_getters() {
        let mut request = empty_request("Task");
        request.proto_files[0].messages[0].comments = Comments {
            leading: Some("A tracked work item.\n".into()),
            trailing: None,
        };
        request.proto_files[0].messages[0].fields = vec![FieldDesc {
            proto3_optional: true,
            comments: Comments {
                leading: Some("Human-readable title.\n".into()),
                trailing: None,
            },
            ..desc::field("title", 1, FieldType::String)
        }];
        request.proto_files[0].enums.push(EnumDesc {
            comments: Comments {
                leading: Some("Lifecycle state.\n".into()),
                trailing: None,
            },
            ..desc::enumeration(
                "Status",
                vec![
                    EnumValueDesc {
                        comments: Comments {
                            leading: Some("Not started.\n".into()),
                            trailing: None,
                        },
                        ..desc::enum_value("STATUS_UNSPECIFIED", 0)
                    },
                    desc::enum_value("STATUS_DONE", 1),
                ],
            )
        });
        let content = generate_lib(&request);
        assert!(
            content.contains("A tracked work item."),
            "message docs missing: {content}"
        );
        assert!(
            content.contains("Human-readable title."),
            "field docs missing: {content}"
        );
        assert!(
            content.contains("Lifecycle state."),
            "enum docs missing: {content}"
        );
        assert!(
            content.contains("Not started."),
            "enum value docs missing: {content}"
        );
    }

    #[test]
    fn reserved_crate_root_names_are_rejected() {
        let cases: [(&str, CodegenRequest, Option<&str>); 5] = [
            (
                "package puroro",
                empty_request_with_package("Empty", "puroro"),
                None,
            ),
            (
                "package Puroro",
                empty_request_with_package("Empty", "Puroro"),
                None,
            ),
            (
                "package descriptors",
                empty_request_with_package("Empty", "descriptors"),
                Some("descriptors"),
            ),
            ("message Puroro", empty_request("Puroro"), None),
            (
                "message Descriptors",
                empty_request("Descriptors"),
                Some("descriptors"),
            ),
        ];
        for (label, req, also_contains) in cases {
            let err = generate(&req).unwrap_err().to_string();
            assert!(
                err.contains("reserved"),
                "{label}: expected reserved error, got {err}"
            );
            if let Some(extra) = also_contains {
                assert!(
                    err.contains(extra),
                    "{label}: expected error to mention {extra:?}, got {err}"
                );
            }
        }
    }

    #[test]
    fn file_level_enum_puroro_pascal_is_not_the_root_module() {
        for raw_name in ["Puroro", "puroro"] {
            let content = generate_lib(&file_level_enum_request(raw_name, ""));
            assert!(content.contains("pub use ::puroro"));
            assert!(content.contains("struct Puroro"));
            assert!(!content.contains("mod puroro"));
        }
    }

    #[test]
    fn nested_package_puroro_is_not_the_crate_root() {
        let content = generate_lib(&empty_request_with_package("Empty", "shop.puroro"));
        assert!(content.contains("pub mod shop"));
        assert!(content.contains("pub mod puroro"));
        assert!(content.contains("pub use ::puroro"));
    }

    #[test]
    fn empty_message_omits_empty_companion() {
        let content = generate_lib(&empty_request_with_package("Empty", "example.v1"));
        assert!(!content.contains("pub mod empty"));
        assert!(!content.contains("pub trait Layout"));
        assert!(content.contains("pub struct Empty<"));
        assert!(!content.contains("pub struct EmptyLazy<"));
        assert!(!content.contains("pub use empty::Empty"));
    }

    #[test]
    fn lazy_singular_message_emits_lazy_wrapper_and_supports_message_default() {
        use crate::descriptor::ChildParse;

        let mut req = empty_request("Parent");
        req.proto_files[0].messages.push(desc::message("Child"));
        req.proto_files[0].messages[0].child_parse = ChildParse::Lazy;
        req.proto_files[0].messages[0].fields = vec![
            desc::field("tag", 1, FieldType::Int32),
            FieldDesc {
                type_name: Some(ProtoFqn::parse(".Child")),
                ..desc::field("lazy_default", 2, FieldType::Message)
            },
            FieldDesc {
                type_name: Some(ProtoFqn::parse(".Child")),
                child_parse: Some(ChildParse::Eager),
                ..desc::field("eager_override", 3, FieldType::Message)
            },
            FieldDesc {
                type_name: Some(ProtoFqn::parse(".Child")),
                child_parse: Some(ChildParse::Lazy),
                message_layout: Some(MessageLayout::Inline),
                ..desc::field("lazy_inline", 4, FieldType::Message)
            },
        ];
        let content = generate_lib(&req);
        assert!(
            content.contains("::puroro::Lazy<self::_root::Child<A>>"),
            "missing Lazy<Child<A>> in {content}"
        );
        assert!(
            content.contains("::puroro_rt::ProtoMessage<::puroro::Lazy<self::_root::Child<A>>>"),
            "missing ProtoMessage<Lazy<...>> in {content}"
        );
        assert!(
            content.contains("pub fn set_lazy_default(&mut self, src: self::_root::Child<A>)"),
            "missing concrete Child<A> setter in {content}"
        );
        assert!(
            content.contains("::puroro::Lazy::from_message(src)"),
            "missing Lazy::from_message conversion in {content}"
        );
        assert!(
            !content.contains("Into<::puroro::Lazy"),
            "unexpected Into<Lazy> setter in {content}"
        );
        assert!(
            content.contains(
                "pub fn eager_override(&self) -> ::core::option::Option<&self::_root::Child<A>>"
            ),
            "EAGER override must emit eager getter: {content}"
        );
    }

    #[test]
    fn lazy_unsupported_contexts_are_rejected_unless_overridden_to_eager() {
        use crate::descriptor::{ChildParse, OneofDesc};

        // 1. Oneof message field with explicit LAZY.
        let mut oneof_variant = desc::field("c", 1, FieldType::Message);
        oneof_variant.type_name = Some(ProtoFqn::parse(".Child"));
        oneof_variant.oneof_index = Some(0);
        oneof_variant.child_parse = Some(ChildParse::Lazy);
        let oneof_req = desc::request(vec![ProtoFile {
            messages: vec![
                desc::message("Child"),
                MessageDesc {
                    fields: vec![oneof_variant.clone()],
                    oneofs: vec![OneofDesc {
                        name: "choice".into(),
                        comments: Comments::default(),
                    }],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("o.proto", "")
        }]);
        let err = generate(&oneof_req).unwrap_err().to_string();
        assert!(err.contains("oneof"), "got {err}");
        assert!(err.contains("CHILD_PARSE_LAZY"), "got {err}");
        assert!(err.contains("CHILD_PARSE_EAGER"), "got {err}");

        // 2. Repeated message field inheriting message_child_parse = LAZY.
        let mut rep_field = desc::field("items", 1, FieldType::Message);
        rep_field.type_name = Some(ProtoFqn::parse(".Child"));
        rep_field.label = FieldLabel::Repeated;
        let mut rep_req = desc::request(vec![ProtoFile {
            messages: vec![
                desc::message("Child"),
                MessageDesc {
                    child_parse: ChildParse::Lazy,
                    fields: vec![rep_field.clone()],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("r.proto", "")
        }]);
        let err = generate(&rep_req).unwrap_err().to_string();
        assert!(err.contains("repeated"), "got {err}");
        assert!(err.contains("CHILD_PARSE_LAZY"), "got {err}");
        assert!(err.contains("CHILD_PARSE_EAGER"), "got {err}");

        // Overriding the repeated field to EAGER succeeds.
        rep_req.proto_files[0].messages[1].fields[0].child_parse = Some(ChildParse::Eager);
        let _ = generate_lib(&rep_req);

        // 3. Map with message value resolving to LAZY.
        let mut entry = desc::message("ItemsEntry");
        entry.map_entry = true;
        entry.fields = vec![
            desc::field("key", 1, FieldType::String),
            FieldDesc {
                type_name: Some(ProtoFqn::parse(".Child")),
                ..desc::field("value", 2, FieldType::Message)
            },
        ];
        let mut map_field = desc::field("items", 1, FieldType::Message);
        map_field.label = FieldLabel::Repeated;
        map_field.type_name = Some(ProtoFqn::parse(".Holder.ItemsEntry"));
        map_field.child_parse = Some(ChildParse::Lazy);
        let map_req = desc::request(vec![ProtoFile {
            messages: vec![
                desc::message("Child"),
                MessageDesc {
                    fields: vec![map_field],
                    nested_messages: vec![entry],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("m.proto", "")
        }]);
        let err = generate(&map_req).unwrap_err().to_string();
        assert!(err.contains("map"), "got {err}");
        assert!(err.contains("CHILD_PARSE_LAZY"), "got {err}");
        assert!(err.contains("CHILD_PARSE_EAGER"), "got {err}");

        // 4. DELIMITED group field resolving to LAZY.
        let mut grp_field = desc::field("grp", 1, FieldType::Group);
        grp_field.type_name = Some(ProtoFqn::parse(".Child"));
        grp_field.child_parse = Some(ChildParse::Lazy);
        let grp_req = desc::request(vec![ProtoFile {
            syntax: Syntax::Proto2,
            messages: vec![
                desc::message("Child"),
                MessageDesc {
                    fields: vec![grp_field],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("g.proto", "")
        }]);
        let err = generate(&grp_req).unwrap_err().to_string();
        assert!(err.contains("DELIMITED"), "got {err}");
        assert!(err.contains("CHILD_PARSE_LAZY"), "got {err}");
        assert!(err.contains("CHILD_PARSE_EAGER"), "got {err}");

        // 5. Explicit field-level LAZY on scalar field.
        let mut scalar_req = empty_request("Holder");
        scalar_req.proto_files[0].messages[0].fields = vec![FieldDesc {
            child_parse: Some(ChildParse::Lazy),
            ..desc::field("count", 1, FieldType::Int32)
        }];
        let err = generate(&scalar_req).unwrap_err().to_string();
        assert!(err.contains("singular length-delimited"), "got {err}");
        assert!(err.contains("CHILD_PARSE_LAZY"), "got {err}");
    }

    #[test]
    fn lazy_proto3_optional_message_is_accepted_and_inheritance_rules_hold() {
        use crate::descriptor::features::MessageEncoding;
        use crate::descriptor::{ChildParse, OneofDesc};

        // 1. Proto3 `optional` message field (synthetic oneof) accepts CHILD_PARSE_LAZY.
        let mut p3_opt = msg_field("child", 1, ".Child");
        p3_opt.proto3_optional = true;
        p3_opt.oneof_index = Some(0);
        p3_opt.child_parse = Some(ChildParse::Lazy);
        let p3_req = desc::request(vec![ProtoFile {
            syntax: Syntax::Proto3,
            messages: vec![
                desc::message("Child"),
                MessageDesc {
                    fields: vec![p3_opt],
                    oneofs: vec![OneofDesc {
                        name: "_child".into(),
                        comments: Comments::default(),
                    }],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("p3opt.proto", "")
        }]);
        let p3_lib = generate_lib(&p3_req);
        assert!(
            p3_lib.contains("::puroro::Lazy<self::_root::Child<A>>"),
            "proto3 optional message should support LAZY: {p3_lib}"
        );

        // 2. message_child_parse = LAZY rejects inherited oneof / map-msg / DELIMITED until EAGER override.
        let mut oneof_v = msg_field("c", 1, ".Child");
        oneof_v.oneof_index = Some(0);
        let mut inh_oneof = desc::request(vec![ProtoFile {
            messages: vec![
                desc::message("Child"),
                MessageDesc {
                    child_parse: ChildParse::Lazy,
                    fields: vec![oneof_v],
                    oneofs: vec![OneofDesc {
                        name: "choice".into(),
                        comments: Comments::default(),
                    }],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("inh_oneof.proto", "")
        }]);
        assert!(generate(&inh_oneof).is_err());
        inh_oneof.proto_files[0].messages[1].fields[0].child_parse = Some(ChildParse::Eager);
        let _ = generate_lib(&inh_oneof);

        let mut msg_entry = desc::message("ItemsEntry");
        msg_entry.map_entry = true;
        msg_entry.fields = vec![
            desc::field("key", 1, FieldType::String),
            msg_field("value", 2, ".Child"),
        ];
        let mut map_msg_field = desc::field("items", 1, FieldType::Message);
        map_msg_field.label = FieldLabel::Repeated;
        map_msg_field.type_name = Some(ProtoFqn::parse(".Holder.ItemsEntry"));
        let mut inh_map = desc::request(vec![ProtoFile {
            messages: vec![
                desc::message("Child"),
                MessageDesc {
                    child_parse: ChildParse::Lazy,
                    fields: vec![map_msg_field],
                    nested_messages: vec![msg_entry],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("inh_map.proto", "")
        }]);
        assert!(generate(&inh_map).is_err());
        inh_map.proto_files[0].messages[1].fields[0].child_parse = Some(ChildParse::Eager);
        let _ = generate_lib(&inh_map);

        // Editions 2023 DELIMITED inherits message_child_parse = LAZY -> rejected unless EAGER override.
        let mut delim_field = msg_field("d", 1, ".Child");
        delim_field.features = FeatureSet {
            message_encoding: Some(MessageEncoding::Delimited),
            ..FeatureSet::default()
        };
        let mut inh_delim = desc::request(vec![ProtoFile {
            syntax: Syntax::Editions(Edition::Edition2023),
            messages: vec![
                desc::message("Child"),
                MessageDesc {
                    child_parse: ChildParse::Lazy,
                    fields: vec![delim_field],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("inh_delim.proto", "")
        }]);
        let delim_err = generate(&inh_delim).unwrap_err().to_string();
        assert!(delim_err.contains("DELIMITED"), "got {delim_err}");
        inh_delim.proto_files[0].messages[1].fields[0].child_parse = Some(ChildParse::Eager);
        let _ = generate_lib(&inh_delim);

        // 3. map<string, int32> (scalar value) is allowed under message_child_parse = LAZY,
        //    but rejected if explicitly marked CHILD_PARSE_LAZY.
        let mut scalar_entry = desc::message("CountsEntry");
        scalar_entry.map_entry = true;
        scalar_entry.fields = vec![
            desc::field("key", 1, FieldType::String),
            desc::field("value", 2, FieldType::Int32),
        ];
        let mut scalar_map_field = desc::field("counts", 1, FieldType::Message);
        scalar_map_field.label = FieldLabel::Repeated;
        scalar_map_field.type_name = Some(ProtoFqn::parse(".Holder.CountsEntry"));
        let mut scalar_map_req = desc::request(vec![ProtoFile {
            messages: vec![MessageDesc {
                child_parse: ChildParse::Lazy,
                fields: vec![scalar_map_field],
                nested_messages: vec![scalar_entry],
                ..desc::message("Holder")
            }],
            ..desc::proto_file("smap.proto", "")
        }]);
        let _ = generate_lib(&scalar_map_req);
        scalar_map_req.proto_files[0].messages[0].fields[0].child_parse = Some(ChildParse::Lazy);
        assert!(generate(&scalar_map_req).is_err());

        // 4. Nested message does NOT inherit parent's message_child_parse, and invalid LAZY
        //    inside a nested message is caught recursively.
        let mut nested_req = desc::request(vec![ProtoFile {
            messages: vec![
                desc::message("Child"),
                MessageDesc {
                    child_parse: ChildParse::Lazy,
                    nested_messages: vec![MessageDesc {
                        fields: vec![msg_field("eager_child", 1, ".Child")],
                        ..desc::message("Inner")
                    }],
                    ..desc::message("Outer")
                },
            ],
            ..desc::proto_file("nested.proto", "")
        }]);
        let nested_lib = generate_lib(&nested_req);
        assert!(
            !nested_lib.contains("::puroro::Lazy<"),
            "nested message must not inherit parent message_child_parse: {nested_lib}"
        );
        nested_req.proto_files[0].messages[1].nested_messages[0].fields = vec![FieldDesc {
            child_parse: Some(ChildParse::Lazy),
            ..desc::field("bad_scalar", 1, FieldType::Int32)
        }];
        assert!(generate(&nested_req).is_err());
    }

    #[test]
    fn may_have_required_and_transitive_validate_are_emitted() {
        use crate::descriptor::ChildParse;

        let req = desc::request(vec![ProtoFile {
            syntax: Syntax::Proto2,
            messages: vec![
                MessageDesc {
                    fields: vec![FieldDesc {
                        label: FieldLabel::Required,
                        ..desc::field("id", 1, FieldType::Int32)
                    }],
                    ..desc::message("ReqLeaf")
                },
                MessageDesc {
                    fields: vec![FieldDesc {
                        type_name: Some(ProtoFqn::parse(".ReqLeaf")),
                        child_parse: Some(ChildParse::Lazy),
                        ..desc::field("leaf", 1, FieldType::Message)
                    }],
                    ..desc::message("Outer")
                },
            ],
            ..desc::proto_file("req.proto", "")
        }]);
        let content = generate_lib(&req);
        assert!(
            content.contains("const MAY_HAVE_REQUIRED: bool = true;"),
            "Outer and ReqLeaf should emit MAY_HAVE_REQUIRED = true: {content}"
        );
        assert!(
            content.contains("::puroro::Lazy::validate(child)?"),
            "Outer validate() should delegate to Lazy::validate(): {content}"
        );
    }

    #[test]
    fn render_validate_covers_oneof_single_multi_with_and_without_wildcard() {
        use crate::descriptor::{Comments, OneofDesc};

        let mut single_only = msg_field("req_a", 1, ".ReqLeaf");
        single_only.oneof_index = Some(0);

        let mut multi_a = msg_field("req_a", 1, ".ReqLeaf");
        multi_a.oneof_index = Some(0);
        let mut multi_b = msg_field("req_b", 2, ".ReqLeaf");
        multi_b.oneof_index = Some(0);

        let mut mixed_a = msg_field("req_a", 1, ".ReqLeaf");
        mixed_a.oneof_index = Some(0);
        let mut mixed_b = msg_field("req_b", 2, ".ReqLeaf");
        mixed_b.oneof_index = Some(0);
        let mut mixed_scalar = desc::field("num", 3, FieldType::Int32);
        mixed_scalar.oneof_index = Some(0);

        let oneof_desc = |name: &str| OneofDesc {
            name: name.into(),
            comments: Comments::default(),
        };

        let req = desc::request(vec![ProtoFile {
            syntax: Syntax::Proto2,
            messages: vec![
                MessageDesc {
                    fields: vec![FieldDesc {
                        label: FieldLabel::Required,
                        ..desc::field("id", 1, FieldType::Int32)
                    }],
                    ..desc::message("ReqLeaf")
                },
                MessageDesc {
                    fields: vec![single_only],
                    oneofs: vec![oneof_desc("only_req")],
                    ..desc::message("SingleVariantOneof")
                },
                MessageDesc {
                    fields: vec![multi_a, multi_b],
                    oneofs: vec![oneof_desc("all_req")],
                    ..desc::message("AllReqMultiOneof")
                },
                MessageDesc {
                    fields: vec![mixed_a, mixed_b, mixed_scalar],
                    oneofs: vec![oneof_desc("mixed_req")],
                    ..desc::message("MixedMultiOneof")
                },
            ],
            ..desc::proto_file("oneof_val.proto", "")
        }]);

        let content = generate_lib(&req);
        assert!(
            content.contains("_ => {}"),
            "MixedMultiOneof should emit wildcard arm: {content}"
        );
        // All three messages are compile-checked/parsed as valid Rust by generate_lib
        // and carry MAY_HAVE_REQUIRED = true.
        assert_eq!(
            content
                .matches("const MAY_HAVE_REQUIRED: bool = true;")
                .count(),
            4,
            "ReqLeaf + 3 oneof holders must have MAY_HAVE_REQUIRED = true: {content}"
        );
    }

    #[test]
    fn empty_file_to_generate_yields_no_files() {
        let mut request = empty_request("Empty");
        request.meta.file_to_generate.clear();
        let response = generate(&request).unwrap();
        assert!(response.files.is_empty());
    }

    #[test]
    fn unknown_parameter_is_ignored() {
        let mut request = empty_request("Empty");
        request.meta.parameter = Some("not_a_real_option=1".into());
        let _ = generate_lib(&request);
    }

    #[test]
    fn reject_open_enum_without_leading_zero() {
        let mut request = empty_request("Holder");
        request.proto_files[0].enums.push(desc::enumeration(
            "Kind",
            vec![desc::enum_value("KIND_A", 1)],
        ));
        request.proto_files[0].messages[0].fields.push(FieldDesc {
            type_name: Some(ProtoFqn::parse(".Kind")),
            ..desc::field("kind", 1, FieldType::Enum)
        });
        let err = generate(&request).unwrap_err();
        assert!(err.to_string().contains("must define 0 as its first value"));
    }

    #[test]
    fn rust_enum_repr_emits_native_enum() {
        let mut request = empty_request("Holder");
        request.proto_files[0].enums.push(EnumDesc {
            enum_repr: EnumRepr::RustEnum,
            ..desc::enumeration(
                "Status",
                vec![
                    desc::enum_value("STATUS_UNSPECIFIED", 0),
                    desc::enum_value("STATUS_PENDING", 1),
                ],
            )
        });
        request.proto_files[0].messages[0].fields.push(FieldDesc {
            type_name: Some(ProtoFqn::parse(".Status")),
            ..desc::field("status", 1, FieldType::Enum)
        });
        let content = generate_lib(&request);
        assert!(
            content.contains("pub enum Status"),
            "rust_enum must emit a native enum: {content}"
        );
        assert!(
            content.contains("_Unknown"),
            "open rust_enum must keep unknown values: {content}"
        );
        assert!(
            !content.contains("repr(transparent)"),
            "rust_enum must not emit the newtype: {content}"
        );
    }

    #[test]
    fn rust_enum_repr_rejects_aliased_numbers() {
        let mut request = empty_request("Holder");
        request.proto_files[0].enums.push(EnumDesc {
            enum_repr: EnumRepr::RustEnum,
            ..desc::enumeration(
                "Code",
                vec![
                    desc::enum_value("CODE_UNSPECIFIED", 0),
                    desc::enum_value("CODE_OK", 1),
                    desc::enum_value("CODE_SUCCESS", 1),
                ],
            )
        });
        request.proto_files[0].messages[0].fields.push(FieldDesc {
            type_name: Some(ProtoFqn::parse(".Code")),
            ..desc::field("code", 1, FieldType::Enum)
        });
        let err = generate(&request).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("cannot generate a Rust enum for `Code`"),
            "{message}"
        );
        assert!(message.contains("CODE_OK"), "{message}");
        assert!(message.contains("CODE_SUCCESS"), "{message}");
        assert!(message.contains("number 1"), "{message}");
    }

    #[test]
    fn heap_string_layout_does_not_emit_sso() {
        let mut request = empty_request("HeapString");
        request.proto_files[0].messages[0].fields = vec![FieldDesc {
            proto3_optional: true,
            string_layout: Some(StringLayout::Heap),
            ..desc::field("body", 1, FieldType::String)
        }];
        let content = generate_lib(&request);
        assert!(
            !content.contains("InlineOrHeap"),
            "string_layout=HEAP must not emit SSO layout: {content}"
        );
        assert!(
            !content.contains("BIT_BODY_SSO"),
            "string_layout=HEAP must not allocate an SSO bit: {content}"
        );
    }

    #[test]
    fn discard_unknowns_bakes_store_and_generic_skip() {
        let mut request = empty_request("Marker");
        request.proto_files[0].messages[0].unknown_fields = UnknownFieldsPolicy::Discard;
        request.proto_files[0].messages[0].fields = vec![desc::field("n", 1, FieldType::Int32)];
        let content = generate_lib(&request);
        assert!(
            content.contains("DiscardUnknowns"),
            "discard must bake DiscardUnknowns: {content}"
        );
        assert!(
            content.contains("::puroro_rt::forward_record!(Marker, MarkerFields)"),
            "discard still uses the Record shell, which calls skip_field_and_save_in: {content}"
        );
        assert!(
            content.contains("#[derive(::unmanaged::DefaultIn)]"),
            "fields struct must derive DefaultIn: {content}"
        );
        assert!(
            content.contains(
                "#[derive(::unmanaged::CloneIn, ::unmanaged::DefaultIn, ::unmanaged::DeallocateIn)]"
            ),
            "message struct must derive CloneIn, DefaultIn, and DeallocateIn: {content}"
        );
        assert!(
            !content.contains("fn empty_bits("),
            "generated RecordFields must not emit empty_bits: {content}"
        );
        assert!(
            !content.contains("fn new("),
            "generated RecordFields must not emit new: {content}"
        );
    }

    #[test]
    fn reject_unknowns_bakes_store() {
        let mut request = empty_request("Strict");
        request.proto_files[0].messages[0].unknown_fields = UnknownFieldsPolicy::Reject;
        request.proto_files[0].messages[0].fields = vec![desc::field("n", 1, FieldType::Int32)];
        let content = generate_lib(&request);
        assert!(
            content.contains("RejectUnknowns"),
            "reject must bake RejectUnknowns: {content}"
        );
        assert!(
            !content.contains("DiscardUnknowns"),
            "reject must not bake DiscardUnknowns: {content}"
        );
    }

    #[test]
    fn heap_bytes_layout_does_not_emit_sso() {
        let mut request = empty_request("HeapBytes");
        request.proto_files[0].messages[0].fields = vec![FieldDesc {
            proto3_optional: true,
            bytes_layout: Some(BytesLayout::Heap),
            ..desc::field("body", 1, FieldType::Bytes)
        }];
        let content = generate_lib(&request);
        assert!(
            !content.contains("InlineOrHeap"),
            "bytes_layout=HEAP must not emit SSO layout: {content}"
        );
        assert!(
            !content.contains("BIT_BODY_SSO"),
            "bytes_layout=HEAP must not allocate an SSO bit: {content}"
        );
    }

    fn msg_field(name: &str, number: i32, type_name: &str) -> FieldDesc {
        FieldDesc {
            type_name: Some(ProtoFqn::parse(type_name)),
            ..desc::field(name, number, FieldType::Message)
        }
    }

    #[test]
    fn nested_message_auto_inline_emits_explicit_bit() {
        let request = desc::request(vec![ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![
                        desc::field("x", 1, FieldType::Int32),
                        desc::field("y", 2, FieldType::Int32),
                    ],
                    ..desc::message("Point")
                },
                MessageDesc {
                    fields: vec![msg_field("origin", 1, ".Point")],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("t.proto", "")
        }]);
        let content = generate_lib(&request);
        assert!(
            content.contains("Explicit<{ holder::BIT_ORIGIN }>"),
            "auto-inlined origin must use a presence bit: {content}"
        );
        assert!(
            !content.contains("Boxed"),
            "auto-inlined origin must not emit Boxed: {content}"
        );
        assert!(
            content.contains("pub fn set_origin"),
            "singular message fields move-replace via set_*: {content}"
        );
        assert!(
            content.contains("self.record.field_mut::<{ holder::FIELD_ORIGIN }>().set(src)"),
            "follow-parent set_origin sets the eager child directly: {content}"
        );
    }

    #[test]
    fn nested_message_default_boxed_emits_boxed_layout() {
        let request = desc::request(vec![ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![FieldDesc {
                        proto3_optional: true,
                        ..desc::field("street", 1, FieldType::String)
                    }],
                    ..desc::message("Address")
                },
                MessageDesc {
                    fields: vec![msg_field("assignee", 1, ".Address")],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("t.proto", "")
        }]);
        let content = generate_lib(&request);
        assert!(
            content.contains("::puroro_rt::Boxed"),
            "Address-like child must emit Boxed: {content}"
        );
        assert!(
            content.contains("::puroro_rt::Message"),
            "boxed singular must use Message presence: {content}"
        );
        assert!(
            !content.contains("BIT_ASSIGNEE"),
            "boxed assignee must not allocate a presence bit: {content}"
        );
        assert!(
            content.contains("self.record.field_mut::<{ holder::FIELD_ASSIGNEE }>().set(src)"),
            "boxed follow-parent set_assignee sets the eager child directly: {content}"
        );
    }

    #[test]
    fn recursive_inline_hint_still_emits_boxed() {
        let request = desc::request(vec![ProtoFile {
            messages: vec![MessageDesc {
                fields: vec![FieldDesc {
                    message_layout: Some(MessageLayout::Inline),
                    ..msg_field("child", 1, ".Nest")
                }],
                ..desc::message("Nest")
            }],
            ..desc::proto_file("t.proto", "")
        }]);
        let content = generate_lib(&request);
        assert!(
            content.contains("::puroro_rt::Boxed"),
            "recursive Nest.child must stay Boxed: {content}"
        );
        assert!(
            content.contains("::puroro_rt::Message"),
            "recursive child must use Message presence: {content}"
        );
    }

    #[test]
    fn oneof_tiny_message_variant_emits_inline() {
        let request = desc::request(vec![ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![desc::field("x", 1, FieldType::Int32)],
                    ..desc::message("Point")
                },
                MessageDesc {
                    fields: vec![FieldDesc {
                        oneof_index: Some(0),
                        ..msg_field("postal", 1, ".Point")
                    }],
                    oneofs: vec![desc::oneof("note")],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("t.proto", "")
        }]);
        let content = generate_lib(&request);
        assert!(
            !content.contains("Boxed"),
            "auto-inlined oneof Point must not emit Boxed: {content}"
        );
        assert!(
            !content.contains("BIT_POSTAL"),
            "oneof message variant must not allocate a presence bit: {content}"
        );
        assert!(
            content.contains("::puroro_rt::Oneof"),
            "oneof message variant must keep Oneof presence: {content}"
        );
        assert_eq!(
            content.matches("fn after_deallocate").count(),
            1,
            "oneof group wipes parent bits once: {content}"
        );
    }

    #[test]
    fn oneof_address_variant_emits_boxed() {
        let request = desc::request(vec![ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![FieldDesc {
                        proto3_optional: true,
                        ..desc::field("street", 1, FieldType::String)
                    }],
                    ..desc::message("Address")
                },
                MessageDesc {
                    fields: vec![FieldDesc {
                        oneof_index: Some(0),
                        ..msg_field("postal", 1, ".Address")
                    }],
                    oneofs: vec![desc::oneof("note")],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("t.proto", "")
        }]);
        let content = generate_lib(&request);
        assert!(
            content.contains("::puroro_rt::Boxed"),
            "Address-like oneof variant must emit Boxed: {content}"
        );
        assert!(
            !content.contains("BIT_POSTAL"),
            "oneof message variant must not allocate a presence bit: {content}"
        );
    }

    #[test]
    fn oneof_recursive_inline_hint_still_emits_boxed() {
        let request = desc::request(vec![ProtoFile {
            messages: vec![MessageDesc {
                fields: vec![FieldDesc {
                    oneof_index: Some(0),
                    message_layout: Some(MessageLayout::Inline),
                    ..msg_field("child", 1, ".Nest")
                }],
                oneofs: vec![desc::oneof("nest")],
                ..desc::message("Nest")
            }],
            ..desc::proto_file("t.proto", "")
        }]);
        let content = generate_lib(&request);
        assert!(
            content.contains("::puroro_rt::Boxed"),
            "recursive oneof Nest.child must stay Boxed: {content}"
        );
        assert!(
            !content.contains("BIT_CHILD"),
            "oneof message variant must not allocate a presence bit: {content}"
        );
    }

    #[test]
    fn utf8_validation_none_emits_unchecked_marker() {
        // Contract: IR records utf8_validation=NONE; plan selects
        // `ProtoStringUnchecked` (VERIFY keeps `ProtoString`).
        let request = desc::request(vec![ProtoFile {
            syntax: Syntax::Editions(Edition::Edition2023),
            messages: vec![MessageDesc {
                fields: vec![FieldDesc {
                    features: FeatureSet {
                        utf8_validation: Some(Utf8Validation::None),
                        ..FeatureSet::default()
                    },
                    ..desc::field("title", 1, FieldType::String)
                }],
                ..desc::message("M")
            }],
            ..desc::proto_file("t.proto", "")
        }]);
        let content = generate_lib(&request);
        assert!(content.contains("ProtoStringUnchecked"));
        assert!(!content.contains("ProtoBytes"));
        assert!(content.contains("BytesMut"));
    }

    #[test]
    fn proto2_string_emits_unchecked_bytes_views() {
        let mut request = empty_request("M");
        request.proto_files[0].syntax = Syntax::Proto2;
        request.proto_files[0].messages[0].fields =
            vec![desc::field("title", 1, FieldType::String)];
        let content = generate_lib(&request);
        assert!(content.contains("ProtoStringUnchecked"));
        assert!(content.contains("BytesMut"));
        assert!(!content.contains("StringMut"));
    }

    #[test]
    fn proto2_required_boxed_message_emits_validate() {
        let request = desc::request(vec![ProtoFile {
            syntax: Syntax::Proto2,
            messages: vec![
                MessageDesc {
                    fields: vec![desc::field("street", 1, FieldType::String)],
                    ..desc::message("Address")
                },
                MessageDesc {
                    fields: vec![FieldDesc {
                        label: FieldLabel::Required,
                        ..msg_field("addr", 1, ".Address")
                    }],
                    ..desc::message("Holder")
                },
            ],
            ..desc::proto_file("t.proto", "")
        }]);
        let content = generate_lib(&request);
        assert!(
            content.contains("::puroro_rt::Boxed"),
            "required Address stays boxed: {content}"
        );
        assert!(
            content.contains("validate_required"),
            "boxed required message must participate in validate(): {content}"
        );
        assert!(
            !content.contains("BIT_ADDR"),
            "boxed required message must not allocate a presence bit: {content}"
        );
    }

    #[test]
    fn proto2_utf8_verify_emits_proto_string() {
        let mut request = empty_request("M");
        request.proto_files[0].syntax = Syntax::Proto2;
        request.proto_files[0].messages[0].fields =
            vec![desc::field("title", 1, FieldType::String)];
        request.meta.parameter = Some("proto2_utf8=verify".into());
        let content = generate_lib(&request);
        assert!(!content.contains("ProtoStringUnchecked"));
        assert!(content.contains("ProtoString"));
        assert!(content.contains("StringMut"));
    }

    #[test]
    fn proto2_utf8_does_not_override_editions_none() {
        let mut request = desc::request(vec![ProtoFile {
            syntax: Syntax::Editions(Edition::Edition2023),
            messages: vec![MessageDesc {
                fields: vec![FieldDesc {
                    features: FeatureSet {
                        utf8_validation: Some(Utf8Validation::None),
                        ..FeatureSet::default()
                    },
                    ..desc::field("title", 1, FieldType::String)
                }],
                ..desc::message("M")
            }],
            ..desc::proto_file("t.proto", "")
        }]);
        request.meta.parameter = Some("proto2_utf8=verify".into());
        let content = generate_lib(&request);
        assert!(content.contains("ProtoStringUnchecked"));
        assert!(content.contains("BytesMut"));
    }

    #[test]
    fn proto2_utf8_unknown_value_is_error() {
        let mut request = empty_request("M");
        request.meta.parameter = Some("proto2_utf8=utf8".into());
        let err = generate(&request).unwrap_err();
        assert!(err.to_string().contains("proto2_utf8"));
    }

    #[test]
    fn map_does_not_emit_entry_struct_or_retired_apis() {
        let request = desc::request(vec![ProtoFile {
            messages: vec![MessageDesc {
                fields: vec![FieldDesc {
                    label: FieldLabel::Repeated,
                    type_name: Some(ProtoFqn::parse(".Holder.AttributesEntry")),
                    ..desc::field("attributes", 1, FieldType::Message)
                }],
                nested_messages: vec![desc::map_entry(
                    "AttributesEntry",
                    desc::field("key", 1, FieldType::String),
                    desc::field("value", 2, FieldType::Int32),
                )],
                ..desc::message("Holder")
            }],
            ..desc::proto_file("t.proto", "")
        }]);
        let content = generate_lib(&request);
        assert!(!content.contains("struct AttributesEntry"));
        assert!(!content.contains("RepeatedField"));
        assert!(!content.contains("MapStrInsert"));
        assert!(!content.contains("MapEntryInsert"));
        assert!(!content.contains("MapEntryMut"));
    }

    #[test]
    fn type_zero_default_does_not_emit_custom_marker() {
        let mut request = empty_request("Holder");
        request.proto_files[0].syntax = Syntax::Proto2;
        request.proto_files[0].messages[0].fields = vec![FieldDesc {
            default_value: Some("0".into()),
            ..desc::field("zero_int", 1, FieldType::Int32)
        }];
        let content = generate_lib(&request);
        assert!(!content.contains("ZeroIntDefault"));
        assert!(content.contains("pub fn zero_int(&self) -> ::core::option::Option<i32>"));
        assert!(!content.contains("::puroro::Optional"));
    }

    #[test]
    fn model2_option_vs_optional_and_implicit_enum() {
        use crate::descriptor::Edition;
        use crate::descriptor::features::{EnumType, FeatureSet, FieldPresence};

        let request = desc::request(vec![ProtoFile {
            syntax: Syntax::Editions(Edition::Edition2023),
            enums: vec![EnumDesc {
                features: FeatureSet {
                    enum_type: Some(EnumType::Open),
                    ..Default::default()
                },
                ..desc::enumeration(
                    "Status",
                    vec![
                        desc::enum_value("UNSPECIFIED", 0),
                        desc::enum_value("ACTIVE", 1),
                    ],
                )
            }],
            messages: vec![MessageDesc {
                fields: vec![
                    desc::field("plain_opt", 1, FieldType::Int32),
                    FieldDesc {
                        default_value: Some("5".into()),
                        ..desc::field("custom_opt", 2, FieldType::Int32)
                    },
                    FieldDesc {
                        type_name: Some(ProtoFqn::parse(".Status")),
                        features: FeatureSet {
                            field_presence: Some(FieldPresence::Implicit),
                            ..Default::default()
                        },
                        ..desc::field("implicit_enum", 3, FieldType::Enum)
                    },
                    FieldDesc {
                        type_name: Some(ProtoFqn::parse(".Status")),
                        ..desc::field("explicit_enum", 4, FieldType::Enum)
                    },
                    FieldDesc {
                        type_name: Some(ProtoFqn::parse(".Status")),
                        default_value: Some("ACTIVE".into()),
                        ..desc::field("custom_enum", 5, FieldType::Enum)
                    },
                    FieldDesc {
                        oneof_index: Some(0),
                        ..desc::field("plain_oneof", 6, FieldType::String)
                    },
                    FieldDesc {
                        oneof_index: Some(0),
                        default_value: Some("hi".into()),
                        ..desc::field("custom_oneof", 7, FieldType::String)
                    },
                ],
                oneofs: vec![desc::oneof("choice")],
                ..desc::message("Holder")
            }],
            ..desc::proto_file("m2.proto", "")
        }]);
        let content = generate_lib(&request);
        let flat = content.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("pub fn plain_opt(&self) -> ::core::option::Option<i32>"),
            "{content}"
        );
        assert!(
            flat.contains(
                "pub fn custom_opt( &self, ) -> ::puroro::Optional<i32, impl ::puroro::HasDefault<i32> + use<A>>"
            ),
            "{content}"
        );
        assert!(
            flat.contains("pub fn implicit_enum(&self) -> self::_root::Status"),
            "{content}"
        );
        assert!(
            flat.contains(
                "pub fn explicit_enum(&self) -> ::core::option::Option<self::_root::Status>"
            ),
            "{content}"
        );
        assert!(
            flat.contains(
                "pub fn custom_enum( &self, ) -> ::puroro::Optional< self::_root::Status, impl ::puroro::HasDefault<self::_root::Status> + use<A>, >"
            ),
            "{content}"
        );
        assert!(
            flat.contains("pub fn plain_oneof(&self) -> ::core::option::Option<&str>"),
            "{content}"
        );
        assert!(
            flat.contains(
                "pub fn custom_oneof<'a>( &'a self, ) -> ::puroro::Optional<&'a str, impl ::puroro::HasDefault<&'a str> + use<'a, A>>"
            ),
            "{content}"
        );
    }

    #[test]
    fn implicit_field_with_default_value_is_rejected() {
        use crate::descriptor::Edition;
        use crate::descriptor::features::{EnumType, FeatureSet, FieldPresence};

        let request = desc::request(vec![ProtoFile {
            syntax: Syntax::Editions(Edition::Edition2023),
            messages: vec![MessageDesc {
                fields: vec![FieldDesc {
                    default_value: Some("3".into()),
                    features: FeatureSet {
                        field_presence: Some(FieldPresence::Implicit),
                        ..Default::default()
                    },
                    ..desc::field("bad", 1, FieldType::Int32)
                }],
                ..desc::message("Holder")
            }],
            ..desc::proto_file("bad.proto", "")
        }]);
        let err = generate(&request).expect_err("implicit field with default should fail");
        assert!(
            err.to_string()
                .contains("implicit-presence fields cannot have default values"),
            "unexpected error: {err}"
        );

        let enum_request = desc::request(vec![ProtoFile {
            syntax: Syntax::Editions(Edition::Edition2023),
            enums: vec![EnumDesc {
                features: FeatureSet {
                    enum_type: Some(EnumType::Open),
                    ..Default::default()
                },
                ..desc::enumeration(
                    "Status",
                    vec![
                        desc::enum_value("UNSPECIFIED", 0),
                        desc::enum_value("ACTIVE", 1),
                    ],
                )
            }],
            messages: vec![MessageDesc {
                fields: vec![FieldDesc {
                    type_name: Some(ProtoFqn::parse(".Status")),
                    default_value: Some("ACTIVE".into()),
                    features: FeatureSet {
                        field_presence: Some(FieldPresence::Implicit),
                        ..Default::default()
                    },
                    ..desc::field("bad_enum", 1, FieldType::Enum)
                }],
                ..desc::message("Holder")
            }],
            ..desc::proto_file("bad_enum.proto", "")
        }]);
        let err = generate(&enum_request).expect_err("implicit enum with default should fail");
        assert!(
            err.to_string()
                .contains("implicit-presence fields cannot have default values"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn legacy_required_and_rust_enum_follow_model2() {
        use crate::descriptor::features::{EnumType, FeatureSet, FieldPresence};
        use crate::descriptor::{Edition, FieldLabel};

        let request = desc::request(vec![ProtoFile {
            syntax: Syntax::Editions(Edition::Edition2023),
            enums: vec![EnumDesc {
                features: FeatureSet {
                    enum_type: Some(EnumType::Open),
                    ..Default::default()
                },
                enum_repr: EnumRepr::RustEnum,
                ..desc::enumeration(
                    "Mode",
                    vec![
                        desc::enum_value("MODE_ZERO", 0),
                        desc::enum_value("MODE_ONE", 1),
                    ],
                )
            }],
            messages: vec![MessageDesc {
                fields: vec![
                    FieldDesc {
                        label: FieldLabel::Required,
                        default_value: Some("0".into()),
                        ..desc::field("req_zero", 1, FieldType::Int32)
                    },
                    FieldDesc {
                        label: FieldLabel::Required,
                        default_value: Some("7".into()),
                        ..desc::field("req_custom", 2, FieldType::Int32)
                    },
                    FieldDesc {
                        type_name: Some(ProtoFqn::parse(".Mode")),
                        features: FeatureSet {
                            field_presence: Some(FieldPresence::Implicit),
                            ..Default::default()
                        },
                        ..desc::field("implicit_mode", 3, FieldType::Enum)
                    },
                    FieldDesc {
                        type_name: Some(ProtoFqn::parse(".Mode")),
                        ..desc::field("explicit_mode", 4, FieldType::Enum)
                    },
                    FieldDesc {
                        type_name: Some(ProtoFqn::parse(".Mode")),
                        default_value: Some("MODE_ONE".into()),
                        ..desc::field("custom_mode", 5, FieldType::Enum)
                    },
                ],
                ..desc::message("Holder")
            }],
            ..desc::proto_file("req_enum.proto", "")
        }]);
        let content = generate_lib(&request);
        let flat = content.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("pub fn req_zero(&self) -> ::core::option::Option<i32>"),
            "{content}"
        );
        assert!(
            flat.contains(
                "pub fn req_custom( &self, ) -> ::puroro::Optional<i32, impl ::puroro::HasDefault<i32> + use<A>>"
            ),
            "{content}"
        );
        assert!(
            flat.contains("pub fn implicit_mode(&self) -> self::_root::Mode"),
            "{content}"
        );
        assert!(
            flat.contains(
                "pub fn explicit_mode(&self) -> ::core::option::Option<self::_root::Mode>"
            ),
            "{content}"
        );
        assert!(
            flat.contains(
                "pub fn custom_mode( &self, ) -> ::puroro::Optional< self::_root::Mode, impl ::puroro::HasDefault<self::_root::Mode> + use<A>, >"
            ),
            "{content}"
        );
    }

    #[cfg(feature = "tonic")]
    #[test]
    fn generate_greeter_service_stubs() {
        let request = desc::request(vec![ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![desc::field("name", 1, FieldType::String)],
                    ..desc::message("HelloRequest")
                },
                MessageDesc {
                    fields: vec![desc::field("message", 1, FieldType::String)],
                    ..desc::message("HelloReply")
                },
            ],
            services: vec![desc::service(
                "Greeter",
                vec![
                    desc::method(
                        "SayHello",
                        ProtoFqn::parse(".helloworld.HelloRequest"),
                        ProtoFqn::parse(".helloworld.HelloReply"),
                    ),
                    MethodDesc {
                        server_streaming: true,
                        ..desc::method(
                            "SayHelloStream",
                            ProtoFqn::parse(".helloworld.HelloRequest"),
                            ProtoFqn::parse(".helloworld.HelloReply"),
                        )
                    },
                ],
            )],
            ..desc::proto_file("greeter.proto", "helloworld")
        }]);
        let response = generate(&request).expect("generate greeter");
        let lib = response
            .files
            .iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs");
        assert!(
            lib.content.contains("GreeterClient"),
            "missing GreeterClient"
        );
        assert!(
            lib.content.contains("GreeterServer"),
            "missing GreeterServer"
        );
        assert!(
            lib.content.contains("PuroroCodec"),
            "missing PuroroCodec path"
        );
        assert!(
            lib.content.contains("cfg(feature = \"tonic\")"),
            "stubs should be cfg-gated"
        );
        assert!(
            lib.content.contains("say_hello_stream"),
            "streaming method should be snake_case"
        );
        let manifest = response
            .files
            .iter()
            .find(|f| f.name == "Cargo.toml")
            .expect("Cargo.toml");
        assert!(
            manifest.content.contains(&format!(
                "tonic = {{ version = \"{GENERATED_TONIC_VERSION}\", default-features = false, features = [\"codegen\", \"transport\"], optional = true }}"
            )),
            "manifest should trim tonic to codegen+transport: {}",
            manifest.content
        );
        assert!(
            manifest.content.contains("puroro/tonic"),
            "manifest should enable puroro/tonic via feature"
        );
    }

    #[cfg(feature = "tonic")]
    #[test]
    fn tonic_client_false_trims_tonic_to_codegen_only() {
        let mut request = greeter_service_request();
        request.meta.parameter = Some("tonic_client=false".into());
        let response = generate(&request).expect("generate with tonic_client=false");
        let manifest = response
            .files
            .iter()
            .find(|f| f.name == "Cargo.toml")
            .expect("Cargo.toml");
        assert!(
            manifest.content.contains(&format!(
                "tonic = {{ version = \"{GENERATED_TONIC_VERSION}\", default-features = false, features = [\"codegen\"], optional = true }}"
            )),
            "server-only tonic should trim features to codegen only: {}",
            manifest.content
        );
        assert!(
            !manifest.content.contains("\"transport\""),
            "server-only tonic should omit transport feature: {}",
            manifest.content
        );
    }

    fn greeter_service_request() -> CodegenRequest {
        desc::request(vec![ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![desc::field("name", 1, FieldType::String)],
                    ..desc::message("HelloRequest")
                },
                MessageDesc {
                    fields: vec![desc::field("message", 1, FieldType::String)],
                    ..desc::message("HelloReply")
                },
            ],
            services: vec![desc::service(
                "Greeter",
                vec![
                    desc::method(
                        "SayHello",
                        ProtoFqn::parse(".helloworld.HelloRequest"),
                        ProtoFqn::parse(".helloworld.HelloReply"),
                    ),
                    MethodDesc {
                        server_streaming: true,
                        ..desc::method(
                            "SayHelloStream",
                            ProtoFqn::parse(".helloworld.HelloRequest"),
                            ProtoFqn::parse(".helloworld.HelloReply"),
                        )
                    },
                    MethodDesc {
                        client_streaming: true,
                        ..desc::method(
                            "SayHelloClientStream",
                            ProtoFqn::parse(".helloworld.HelloRequest"),
                            ProtoFqn::parse(".helloworld.HelloReply"),
                        )
                    },
                ],
            )],
            ..desc::proto_file("greeter.proto", "helloworld")
        }])
    }

    #[cfg(not(feature = "tonic"))]
    #[test]
    fn service_without_tonic_feature_is_codegen_error() {
        let params: &[Option<&str>] = &[
            None,
            #[cfg(feature = "puroro-rpc")]
            Some("rpc=true"),
            Some("tonic_client=false"),
            Some("tonic_server=false"),
        ];
        for &param in params {
            let mut request = greeter_service_request();
            request.meta.parameter = param.map(str::to_owned);
            let err = generate(&request)
                .expect_err(&format!("param `{param:?}` should fail without tonic"));
            let msg = err.to_string();
            assert!(
                msg.contains("tonic` Cargo feature") && msg.contains("tonic=false"),
                "unexpected error for `{param:?}`: {msg}"
            );
        }
    }

    #[cfg(not(feature = "puroro-rpc"))]
    #[test]
    fn explicit_rpc_true_without_puroro_rpc_feature_is_codegen_error() {
        for (param, expected_flag) in [
            ("rpc=true", "rpc=true"),
            ("rpc", "rpc"),
            ("tonic=false,rpc=true", "rpc=true"),
            ("tonic=false,rpc", "rpc"),
            ("rpc=true,tonic=false", "rpc=true"),
            ("rpc,rpc=true", "rpc=true"),
            ("rpc=true,rpc", "rpc"),
            ("rpc_client=true", "rpc_client=true"),
            ("rpc_server=true", "rpc_server=true"),
            ("rpc=true,rpc_client=false", "rpc=true"),
            ("tonic=false,rpc_client=true", "rpc_client=true"),
            ("tonic=false,rpc_server=true", "rpc_server=true"),
        ] {
            for mut request in [empty_request("M"), greeter_service_request()] {
                request.meta.parameter = Some(param.into());
                let err = generate(&request)
                    .expect_err(&format!("param `{param}` should fail without puroro-rpc"));
                let msg = err.to_string();
                assert!(
                    msg.contains(&format!("`--puroro_opt={expected_flag}`"))
                        && msg.contains("puroro-rpc` Cargo feature"),
                    "unexpected error for `{param}`: {msg}"
                );
            }
        }
        for param in [
            "rpc=false",
            "rpc=true,rpc=false",
            "rpc,rpc=false",
            "rpc=true,rpc_client=false,rpc_server=false",
            "rpc=false,rpc_server=true",
            "rpc_client=true,rpc=false",
            "rpc_client=false,rpc_server=false",
        ] {
            let mut request = empty_request("M");
            request.meta.parameter = Some(param.into());
            let response = generate(&request)
                .unwrap_or_else(|e| panic!("param `{param}` should succeed: {e}"));
            let manifest = response
                .files
                .iter()
                .find(|f| f.name == "Cargo.toml")
                .expect("Cargo.toml");
            assert!(
                !manifest.content.contains("\nrpc =")
                    && !manifest.content.contains("\nrpc-h2 =")
                    && !manifest.content.contains("puroro-rpc"),
                "unexpected rpc dep for `{param}`: {}",
                manifest.content
            );
        }
        for param in [
            "tonic=false,rpc=false",
            "tonic=false,rpc=true,rpc=false",
            "tonic=false,rpc=true,rpc_client=false,rpc_server=false",
            "tonic=false,rpc=false,rpc_server=true",
            "tonic=false,rpc_client=true,rpc=false",
            "tonic=false,rpc_client=false,rpc_server=false",
        ] {
            let mut request = greeter_service_request();
            request.meta.parameter = Some(param.into());
            let response = generate(&request)
                .unwrap_or_else(|e| panic!("service param `{param}` should succeed: {e}"));
            let manifest = response
                .files
                .iter()
                .find(|f| f.name == "Cargo.toml")
                .expect("Cargo.toml");
            assert!(
                !manifest.content.contains("\nrpc =")
                    && !manifest.content.contains("\nrpc-h2 =")
                    && !manifest.content.contains("puroro-rpc"),
                "unexpected rpc dep for `{param}`: {}",
                manifest.content
            );
        }
        let mut request = greeter_service_request();
        request.meta.file_to_generate.clear();
        request.meta.parameter = Some("rpc=true".into());
        let err =
            generate(&request).expect_err("explicit rpc=true should fail even with no targets");
        assert!(
            err.to_string().contains("puroro-rpc` Cargo feature"),
            "unexpected error: {err}"
        );
    }

    #[cfg(not(feature = "tonic"))]
    #[test]
    fn explicit_tonic_true_without_tonic_feature_is_codegen_error() {
        for (param, expected_flag) in [
            ("tonic=true", "tonic=true"),
            ("tonic_client=true", "tonic_client=true"),
            ("tonic_server=true", "tonic_server=true"),
            ("tonic=true,tonic_client=false", "tonic=true"),
            ("tonic_client=false,tonic_server=true", "tonic_server=true"),
        ] {
            let mut request = empty_request("M");
            request.meta.parameter = Some(param.into());
            let err = generate(&request)
                .expect_err(&format!("param `{param}` should fail without tonic"));
            let msg = err.to_string();
            assert!(
                msg.contains(&format!("`--puroro_opt={expected_flag}`"))
                    && msg.contains("tonic` Cargo feature"),
                "unexpected error for `{param}`: {msg}"
            );
        }
        for param in [
            None,
            Some("tonic=false"),
            Some("tonic=true,tonic=false"),
            Some("tonic_client=false"),
            Some("tonic_server=false"),
            Some("tonic_client=false,tonic_server=false"),
            Some("tonic=false,tonic_client=true"),
            Some("tonic_client=true,tonic=false"),
            Some("tonic=false,tonic_server=true"),
            Some("tonic=true,tonic_client=false,tonic_server=false"),
        ] {
            let mut request = empty_request("M");
            request.meta.parameter = param.map(str::to_owned);
            let response = generate(&request)
                .unwrap_or_else(|e| panic!("param `{param:?}` should succeed: {e}"));
            let manifest = response
                .files
                .iter()
                .find(|f| f.name == "Cargo.toml")
                .expect("Cargo.toml");
            assert!(
                !manifest.content.contains("tonic ="),
                "unexpected tonic dep for `{param:?}`: {}",
                manifest.content
            );
        }
        for param in [
            "tonic=false,tonic_client=true",
            "tonic_client=true,tonic=false",
            "tonic=false,tonic_server=true",
            "tonic=true,tonic_client=false,tonic_server=false",
        ] {
            let mut request = greeter_service_request();
            request.meta.parameter = Some(param.into());
            let response = generate(&request).unwrap_or_else(|e| {
                panic!("suppressed service param `{param}` should succeed: {e}")
            });
            let manifest = response
                .files
                .iter()
                .find(|f| f.name == "Cargo.toml")
                .expect("Cargo.toml");
            assert!(
                !manifest.content.contains("tonic ="),
                "unexpected tonic dep for `{param}`: {}",
                manifest.content
            );
        }
    }

    #[cfg(not(feature = "tonic"))]
    fn two_file_msg_and_service_request() -> CodegenRequest {
        desc::request(vec![
            ProtoFile {
                messages: vec![desc::message("OnlyMsg")],
                ..desc::proto_file("msg.proto", "helloworld")
            },
            ProtoFile {
                messages: vec![
                    MessageDesc {
                        fields: vec![desc::field("name", 1, FieldType::String)],
                        ..desc::message("HelloRequest")
                    },
                    MessageDesc {
                        fields: vec![desc::field("message", 1, FieldType::String)],
                        ..desc::message("HelloReply")
                    },
                ],
                services: vec![desc::service(
                    "Greeter",
                    vec![desc::method(
                        "SayHello",
                        ProtoFqn::parse(".helloworld.HelloRequest"),
                        ProtoFqn::parse(".helloworld.HelloReply"),
                    )],
                )],
                ..desc::proto_file("svc.proto", "helloworld")
            },
        ])
    }

    #[cfg(not(feature = "tonic"))]
    #[test]
    fn imported_service_only_does_not_error_without_tonic_feature() {
        let mut request = two_file_msg_and_service_request();
        request.meta.file_to_generate = vec!["msg.proto".into()];
        let response = generate(&request).expect("imported service only should succeed");
        let manifest = response
            .files
            .iter()
            .find(|f| f.name == "Cargo.toml")
            .expect("Cargo.toml");
        assert!(
            !manifest.content.contains("tonic ="),
            "unexpected tonic dep: {}",
            manifest.content
        );
    }

    #[cfg(not(feature = "tonic"))]
    #[test]
    fn multi_file_target_with_service_errors_without_tonic_feature() {
        let mut request = two_file_msg_and_service_request();
        request.meta.file_to_generate = vec!["msg.proto".into(), "svc.proto".into()];
        let err = generate(&request).expect_err("multi-file target with service should fail");
        let msg = err.to_string();
        assert!(
            msg.contains("svc.proto") && msg.contains("Greeter"),
            "unexpected error: {msg}"
        );
    }

    #[cfg(not(feature = "tonic"))]
    #[test]
    fn empty_file_to_generate_with_service_in_proto_files_without_tonic_feature() {
        let mut request = greeter_service_request();
        request.meta.file_to_generate.clear();
        let response = generate(&request).expect("empty targets with no option should succeed");
        assert!(response.files.is_empty());

        request.meta.parameter = Some("tonic=true".into());
        let err =
            generate(&request).expect_err("explicit tonic=true should fail even with no targets");
        let msg = err.to_string();
        assert!(
            msg.contains("`--puroro_opt=tonic=true`") && msg.contains("tonic` Cargo feature"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn tonic_false_skips_service_stubs() {
        let mut request = greeter_service_request();
        request.meta.parameter = Some("tonic=false".into());
        let response = generate(&request).expect("generate with tonic=false");
        let lib = response
            .files
            .iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs");
        assert!(!lib.content.contains("GreeterClient"));
        assert!(!lib.content.contains("GreeterServer"));
        let manifest = response
            .files
            .iter()
            .find(|f| f.name == "Cargo.toml")
            .expect("Cargo.toml");
        assert!(
            !manifest.content.contains("tonic ="),
            "no tonic dep when stubs suppressed"
        );
    }

    #[test]
    fn tonic_client_and_server_false_skips_tonic_dep() {
        let mut request = greeter_service_request();
        request.meta.parameter = Some("tonic_client=false,tonic_server=false".into());
        let response = generate(&request).expect("generate with both sides off");
        let lib = response
            .files
            .iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs");
        assert!(!lib.content.contains("GreeterClient"));
        assert!(!lib.content.contains("GreeterServer"));
        let manifest = response
            .files
            .iter()
            .find(|f| f.name == "Cargo.toml")
            .expect("Cargo.toml");
        assert!(
            !manifest.content.contains("tonic ="),
            "no tonic dep when neither stub side emits: {}",
            manifest.content
        );
    }

    #[test]
    fn rpc_false_by_default_skips_companion_modules() {
        #[cfg(feature = "tonic")]
        let request = greeter_service_request();
        #[cfg(not(feature = "tonic"))]
        let request = {
            let mut request = greeter_service_request();
            request.meta.parameter = Some("tonic=false".into());
            request
        };
        let response = generate(&request).expect("generate default");
        let lib = response
            .files
            .iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs");
        assert!(
            !lib.content.contains("pub mod rpc"),
            "rpc parent module is opt-in"
        );
        assert!(!lib.content.contains("cfg(feature = \"rpc\")"));
        assert!(!lib.content.contains("cfg(feature = \"rpc-h2\")"));
        let manifest = response
            .files
            .iter()
            .find(|f| f.name == "Cargo.toml")
            .expect("Cargo.toml");
        assert!(
            !manifest.content.contains("\nrpc =") && !manifest.content.contains("\nrpc-h2 ="),
            "no rpc feature without opt-in: {}",
            manifest.content
        );
    }

    #[test]
    fn invalid_rpc_client_or_server_flag_is_error() {
        for flag in ["rpc_client=maybe", "rpc_server=nope"] {
            let mut request = empty_request("M");
            request.meta.parameter = Some(flag.into());
            let err = generate(&request).unwrap_err();
            let key = flag.split('=').next().unwrap();
            assert!(
                err.to_string().contains(key),
                "expected `{key}` in error: {err}"
            );
        }
    }

    #[cfg(feature = "puroro-rpc")]
    #[test]
    fn rpc_true_emits_companion_modules() {
        let mut request = greeter_service_request();
        request.meta.parameter = Some("tonic=false,rpc=true".into());
        let response = generate(&request).expect("generate with rpc=true");
        let lib = response
            .files
            .iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs");
        assert!(
            lib.content.contains("pub mod rpc"),
            "missing rpc parent module: {}",
            lib.content
        );
        assert!(
            lib.content.contains("pub mod greeter_server"),
            "missing greeter_server under rpc: {}",
            lib.content
        );
        assert!(
            lib.content.contains("pub mod greeter_client"),
            "missing greeter_client under rpc"
        );
        assert!(
            lib.content.contains("pub use self::rpc::greeter_server::*"),
            "missing rpc greeter_server glob re-export"
        );
        assert!(
            lib.content.contains("pub use self::rpc::greeter_client::*"),
            "missing rpc greeter_client glob re-export"
        );
        assert!(
            lib.content.contains("cfg(feature = \"rpc\")"),
            "rpc modules should be cfg-gated"
        );
        assert!(
            lib.content.contains("cfg(feature = \"rpc-h2\")"),
            "rpc client module should be gated on rpc-h2: {}",
            lib.content
        );
        assert!(
            lib.content.contains("::puroro_rpc::codegen::Service"),
            "server should implement Service"
        );
        assert!(
            lib.content
                .contains("pub const SERVICE_NAME: &'static str = \"helloworld.Greeter\""),
            "server should expose SERVICE_NAME constant"
        );
        assert!(
            lib.content
                .contains("fn handles_path(&self, path: &str) -> bool"),
            "server should implement Service::handles_path"
        );
        assert!(
            lib.content.contains(
                "::core::matches!(\n                    path,\n                    \"/helloworld.Greeter/SayHello\" | \"/helloworld.Greeter/SayHelloStream\"\n                    | \"/helloworld.Greeter/SayHelloClientStream\"\n                )"
            ) || (lib.content.contains("::core::matches!(")
                && lib.content.contains("\"/helloworld.Greeter/SayHello\"")
                && lib.content.contains("\"/helloworld.Greeter/SayHelloStream\"")
                && lib.content.contains("\"/helloworld.Greeter/SayHelloClientStream\"")),
            "handles_path should match all generated method paths: {}",
            lib.content
        );
        assert!(
            lib.content.contains("::puroro_rpc::h2::Channel"),
            "client should wrap h2::Channel"
        );
        assert!(
            lib.content.contains("call_unary"),
            "unary client methods should call Channel::call_unary"
        );
        assert!(
            lib.content.contains("async fn say_hello("),
            "unary methods should be async"
        );
        assert!(
            lib.content.contains("/helloworld.Greeter/SayHello"),
            "unary path should be registered"
        );
        assert!(
            lib.content.contains("/helloworld.Greeter/SayHelloStream"),
            "server-streaming path should be registered"
        );
        assert!(
            lib.content.contains("invoke_server_streaming"),
            "server-streaming should use invoke_server_streaming"
        );
        assert!(
            lib.content.contains("invoke_client_streaming"),
            "client-streaming should use invoke_client_streaming"
        );
        assert!(
            lib.content.contains("call_client_streaming"),
            "client-streaming client methods should call Channel::call_client_streaming"
        );
        assert!(
            lib.content
                .contains("/helloworld.Greeter/SayHelloClientStream"),
            "client-streaming path should be registered"
        );
        assert!(
            lib.content.contains("async fn say_hello_client_stream"),
            "client-streaming methods should be async"
        );
        assert!(
            lib.content.contains("impl ::puroro_rpc::Stream"),
            "server-streaming should return RPITIT Stream (no associated type)"
        );
        assert!(
            lib.content.contains("async fn say_hello_stream"),
            "server-streaming methods should be async"
        );
        assert!(
            lib.content.contains("::puroro_rpc::Stream"),
            "server-streaming should use puroro_rpc::Stream (no Send bound)"
        );
        assert!(
            !lib.content.contains("PuroroCodec"),
            "tonic stubs stay off when tonic=false"
        );
        assert!(
            !lib.content.contains("pub mod tonic"),
            "tonic parent stays off when tonic=false"
        );
        let manifest = response
            .files
            .iter()
            .find(|f| f.name == "Cargo.toml")
            .expect("Cargo.toml");
        assert!(
            manifest.content.contains("rpc = [\"dep:puroro-rpc\"]"),
            "manifest should wire rpc feature to puroro-rpc: {}",
            manifest.content
        );
        assert!(
            manifest
                .content
                .contains("rpc-h2 = [\"rpc\", \"puroro-rpc/h2\"]"),
            "manifest should wire rpc-h2 feature to rpc + puroro-rpc/h2: {}",
            manifest.content
        );
        assert!(
            manifest.content.contains(
                "puroro-rpc = { git = \"https://github.com/wada314/puroro\", optional = true }"
            ),
            "manifest should inject git puroro-rpc dependency without unconditional h2: {}",
            manifest.content
        );
        assert!(
            !manifest.content.contains("features = [\"h2\"]"),
            "manifest must not force features = [\"h2\"] on puroro-rpc: {}",
            manifest.content
        );
        assert!(
            manifest.content.contains("[patch.crates-io]")
                && manifest
                    .content
                    .contains("[patch.\"https://github.com/wada314/puroro\"]")
                && manifest.content.contains("rev = \"<commit>\""),
            "manifest should document git rev pinning and local checkout patching: {}",
            manifest.content
        );
        assert!(
            !manifest.content.contains("tonic ="),
            "no tonic dep when tonic=false"
        );
    }

    #[cfg(feature = "puroro-rpc")]
    #[test]
    fn rpc_server_only_omits_client_and_rpc_h2() {
        for param in [
            "tonic=false,rpc=true,rpc_client=false",
            "tonic=false,rpc_server=true",
        ] {
            let mut request = greeter_service_request();
            request.meta.parameter = Some(param.into());
            let response = generate(&request).unwrap_or_else(|e| panic!("{param}: {e}"));
            let lib = response
                .files
                .iter()
                .find(|f| f.name == "lib.rs")
                .expect("lib.rs");
            assert!(lib.content.contains("pub mod greeter_server"), "{param}");
            assert!(!lib.content.contains("greeter_client"), "{param}");
            assert!(!lib.content.contains("GreeterClient"), "{param}");
            assert!(!lib.content.contains("rpc-h2"), "{param}");
            assert!(lib.content.contains("cfg(feature = \"rpc\")"), "{param}");

            let manifest = response
                .files
                .iter()
                .find(|f| f.name == "Cargo.toml")
                .expect("Cargo.toml");
            assert!(
                manifest.content.contains("rpc = [\"dep:puroro-rpc\"]"),
                "{param}: {}",
                manifest.content
            );
            assert!(
                !manifest.content.contains("rpc-h2"),
                "{param}: {}",
                manifest.content
            );
            assert!(
                !manifest.content.contains("features = [\"h2\"]"),
                "{param}: {}",
                manifest.content
            );
            assert!(
                manifest.content.contains("[patch.crates-io]")
                    && manifest
                        .content
                        .contains("[patch.\"https://github.com/wada314/puroro\"]"),
                "{param}: {}",
                manifest.content
            );
        }
    }

    #[cfg(feature = "puroro-rpc")]
    #[test]
    fn rpc_client_rejects_reserved_method_while_server_only_allows_it() {
        let make_req = |param: &str| {
            let mut request = desc::request(vec![ProtoFile {
                messages: vec![desc::message("Req"), desc::message("Resp")],
                services: vec![desc::service(
                    "Echo",
                    vec![desc::method(
                        "Connect",
                        ProtoFqn::parse(".example.Req"),
                        ProtoFqn::parse(".example.Resp"),
                    )],
                )],
                ..desc::proto_file("echo.proto", "example")
            }]);
            request.meta.parameter = Some(param.into());
            request
        };

        for param in ["tonic=false,rpc=true", "tonic=false,rpc_client=true"] {
            let err = generate(&make_req(param))
                .expect_err(&format!("expected Connect collision error for {param}"));
            let msg = err.to_string();
            assert!(
                matches!(err, Error::Codegen(_)),
                "expected Error::Codegen for {param}: {msg}"
            );
            assert!(
                msg.contains("example.Echo") && msg.contains("Connect") && msg.contains("connect"),
                "unexpected error message for {param}: {msg}"
            );
        }

        for param in [
            "tonic=false,rpc_server=true",
            "tonic=false,rpc=true,rpc_client=false",
        ] {
            let response = generate(&make_req(param)).unwrap_or_else(|e| panic!("{param}: {e}"));
            let lib = response
                .files
                .iter()
                .find(|f| f.name == "lib.rs")
                .expect("lib.rs");
            assert!(lib.content.contains("pub mod echo_server"), "{param}");
            assert!(lib.content.contains("async fn connect"), "{param}");
            assert!(!lib.content.contains("echo_client"), "{param}");
        }
    }

    #[cfg(feature = "puroro-rpc")]
    #[test]
    fn rpc_client_only_gates_container_on_rpc_h2() {
        for param in [
            "tonic=false,rpc=true,rpc_server=false",
            "tonic=false,rpc_client=true",
        ] {
            let mut request = greeter_service_request();
            request.meta.parameter = Some(param.into());
            let response = generate(&request).unwrap_or_else(|e| panic!("{param}: {e}"));
            let lib = response
                .files
                .iter()
                .find(|f| f.name == "lib.rs")
                .expect("lib.rs");
            assert!(lib.content.contains("pub mod greeter_client"), "{param}");
            assert!(!lib.content.contains("greeter_server"), "{param}");
            assert!(!lib.content.contains("GreeterServer"), "{param}");
            assert!(lib.content.contains("cfg(feature = \"rpc-h2\")"), "{param}");
            assert!(!lib.content.contains("cfg(feature = \"rpc\")"), "{param}");

            let manifest = response
                .files
                .iter()
                .find(|f| f.name == "Cargo.toml")
                .expect("Cargo.toml");
            assert!(
                manifest
                    .content
                    .contains("rpc-h2 = [\"dep:puroro-rpc\", \"puroro-rpc/h2\"]"),
                "{param}: {}",
                manifest.content
            );
            assert!(
                !manifest.content.contains("\nrpc ="),
                "{param}: {}",
                manifest.content
            );
            assert!(
                manifest.content.contains("[patch.crates-io]")
                    && manifest
                        .content
                        .contains("[patch.\"https://github.com/wada314/puroro\"]"),
                "{param}: {}",
                manifest.content
            );
        }
    }

    #[cfg(feature = "puroro-rpc")]
    #[test]
    fn rpc_suppressed_combinations_skip_module_and_dep() {
        for param in [
            "tonic=false,rpc=true,rpc_client=false,rpc_server=false",
            "tonic=false,rpc_client=false,rpc_server=false",
            "tonic=false,rpc=false,rpc_client=true",
            "tonic=false,rpc_server=true,rpc=false",
        ] {
            let mut request = greeter_service_request();
            request.meta.parameter = Some(param.into());
            let response = generate(&request).unwrap_or_else(|e| panic!("{param}: {e}"));
            let lib = response
                .files
                .iter()
                .find(|f| f.name == "lib.rs")
                .expect("lib.rs");
            assert!(!lib.content.contains("pub mod rpc"), "{param}");
            assert!(!lib.content.contains("GreeterClient"), "{param}");
            assert!(!lib.content.contains("GreeterServer"), "{param}");
            let manifest = response
                .files
                .iter()
                .find(|f| f.name == "Cargo.toml")
                .expect("Cargo.toml");
            assert!(!manifest.content.contains("puroro-rpc"), "{param}");
            assert!(!manifest.content.contains("\nrpc ="), "{param}");
            assert!(!manifest.content.contains("\nrpc-h2 ="), "{param}");
        }
    }

    #[cfg(feature = "puroro-rpc")]
    #[test]
    fn rpc_generate_forwards_proto_service_and_method_comments() {
        use crate::descriptor::{Comments, ServiceDesc};

        let mut request = desc::request(vec![ProtoFile {
            messages: vec![desc::message("Req"), desc::message("Resp")],
            services: vec![ServiceDesc {
                comments: Comments {
                    leading: Some(" End-to-end service comment.\n".into()),
                    trailing: None,
                },
                ..desc::service(
                    "DocsSvc",
                    vec![MethodDesc {
                        comments: Comments {
                            leading: Some(" End-to-end method comment.\n".into()),
                            trailing: None,
                        },
                        ..desc::method(
                            "Echo",
                            ProtoFqn::parse(".docpkg.Req"),
                            ProtoFqn::parse(".docpkg.Resp"),
                        )
                    }],
                )
            }],
            ..desc::proto_file("docs.proto", "docpkg")
        }]);
        request.meta.parameter = Some("tonic=false,rpc=true".into());
        let lib = generate_lib(&request);
        assert!(
            lib.contains("End-to-end service comment."),
            "missing service doc comment:\n{lib}"
        );
        assert!(
            lib.contains("End-to-end method comment."),
            "missing method doc comment:\n{lib}"
        );
    }

    #[cfg(feature = "puroro-rpc")]
    #[test]
    fn rpc_empty_package_and_empty_service_codegen() {
        let mut request = desc::request(vec![ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![desc::field("text", 1, FieldType::String)],
                    ..desc::message("PingReq")
                },
                MessageDesc {
                    fields: vec![desc::field("text", 1, FieldType::String)],
                    ..desc::message("PingResp")
                },
            ],
            services: vec![
                desc::service(
                    "Ping",
                    vec![desc::method(
                        "Call",
                        ProtoFqn::parse(".PingReq"),
                        ProtoFqn::parse(".PingResp"),
                    )],
                ),
                desc::service("Noop", vec![]),
            ],
            ..desc::proto_file("ping.proto", "")
        }]);
        request.meta.parameter = Some("tonic=false,rpc=true".into());
        let response = generate(&request).expect("generate empty-package rpc");
        let lib = response
            .files
            .iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs");
        assert!(
            lib.content
                .contains("pub const SERVICE_NAME: &'static str = \"Ping\""),
            "empty package SERVICE_NAME should omit package prefix: {}",
            lib.content
        );
        assert!(
            lib.content.contains("\"/Ping/Call\""),
            "empty package gRPC path should omit package prefix: {}",
            lib.content
        );
        assert!(
            lib.content
                .contains("pub const SERVICE_NAME: &'static str = \"Noop\""),
            "empty service should emit SERVICE_NAME: {}",
            lib.content
        );
        assert!(
            lib.content
                .contains("fn handles_path(&self, _path: &str) -> bool"),
            "empty service should underscore unused _path: {}",
            lib.content
        );
    }

    #[cfg(feature = "tonic")]
    #[test]
    fn tonic_true_emits_parent_module_and_globs() {
        let request = greeter_service_request();
        let response = generate(&request).expect("generate default tonic");
        let lib = response
            .files
            .iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs");
        assert!(
            lib.content.contains("pub mod tonic"),
            "missing tonic parent module: {}",
            lib.content
        );
        assert!(
            lib.content
                .contains("pub use self::tonic::greeter_client::*"),
            "missing tonic greeter_client glob"
        );
        assert!(
            lib.content
                .contains("pub use self::tonic::greeter_server::*"),
            "missing tonic greeter_server glob"
        );
    }

    #[cfg(feature = "tonic")]
    #[test]
    fn invalid_service_name_is_codegen_error() {
        let request = desc::request(vec![ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![desc::field("name", 1, FieldType::String)],
                    ..desc::message("HelloRequest")
                },
                MessageDesc {
                    fields: vec![desc::field("message", 1, FieldType::String)],
                    ..desc::message("HelloReply")
                },
            ],
            services: vec![desc::service(
                "bad-name",
                vec![desc::method(
                    "SayHello",
                    ProtoFqn::parse(".helloworld.HelloRequest"),
                    ProtoFqn::parse(".helloworld.HelloReply"),
                )],
            )],
            ..desc::proto_file("greeter.proto", "helloworld")
        }]);
        let err = generate(&request).expect_err("hyphenated service name");
        assert!(
            err.to_string().contains("service name"),
            "expected service-name error, got: {err}"
        );
    }

    #[cfg(feature = "puroro-rpc")]
    #[test]
    fn rpc_keyword_service_and_method_names_escape_and_preserve_paths() {
        let req = ProtoFqn::parse(".keywordrpc.EchoRequest");
        let resp = ProtoFqn::parse(".keywordrpc.EchoReply");
        let mut request = desc::request(vec![ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![desc::field("value", 1, FieldType::String)],
                    ..desc::message("EchoRequest")
                },
                MessageDesc {
                    fields: vec![desc::field("value", 1, FieldType::String)],
                    ..desc::message("EchoReply")
                },
            ],
            services: vec![
                desc::service(
                    "KeywordService",
                    vec![
                        desc::method("Match", req.clone(), resp.clone()),
                        MethodDesc {
                            server_streaming: true,
                            ..desc::method("Type", req.clone(), resp.clone())
                        },
                        MethodDesc {
                            client_streaming: true,
                            ..desc::method("Async", req.clone(), resp.clone())
                        },
                        MethodDesc {
                            client_streaming: true,
                            server_streaming: true,
                            ..desc::method("For", req.clone(), resp.clone())
                        },
                        desc::method("Gen", req.clone(), resp.clone()),
                    ],
                ),
                desc::service("match", vec![desc::method("Mod", req, resp)]),
            ],
            ..desc::proto_file("keyword.proto", "keywordrpc")
        }]);
        request.meta.parameter = Some("tonic=false,rpc=true".into());

        let response = generate(&request).expect("generate keyword rpc");
        let lib = response
            .files
            .iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs");

        // Idiomatic Rust identifiers: `service match` -> `Match` / `match_server` / `match_client`.
        assert!(
            lib.content.contains("pub trait Match<AReq, AResp = AReq>"),
            "lowercase keyword service trait should convert to UpperCamelCase: {}",
            lib.content
        );
        assert!(
            lib.content.contains("pub struct MatchServer<"),
            "lowercase keyword service server struct should convert to UpperCamelCase: {}",
            lib.content
        );
        assert!(
            lib.content.contains("pub struct MatchClient"),
            "lowercase keyword service client struct should convert to UpperCamelCase: {}",
            lib.content
        );
        assert!(
            lib.content.contains("pub mod match_server"),
            "keyword service server module should be emitted: {}",
            lib.content
        );
        assert!(
            lib.content.contains("pub mod match_client"),
            "keyword service client module should be emitted: {}",
            lib.content
        );
        for method in ["r#match", "r#type", "r#async", "r#for", "r#gen", "r#mod"] {
            assert!(
                lib.content.contains(&format!("async fn {method}")),
                "expected escaped method `async fn {method}`: {}",
                lib.content
            );
            assert!(
                lib.content
                    .contains(&format!(">::{method}(&self.inner, request)")),
                "expected escaped UFCS dispatch `>::{method}(&self.inner, request)`: {}",
                lib.content
            );
        }

        // Unescaped wire service names and gRPC paths.
        assert!(
            lib.content
                .contains("pub const SERVICE_NAME: &'static str = \"keywordrpc.match\""),
            "SERVICE_NAME should stay unescaped: {}",
            lib.content
        );
        for path in [
            "\"/keywordrpc.KeywordService/Match\"",
            "\"/keywordrpc.KeywordService/Type\"",
            "\"/keywordrpc.KeywordService/Async\"",
            "\"/keywordrpc.KeywordService/For\"",
            "\"/keywordrpc.KeywordService/Gen\"",
            "\"/keywordrpc.match/Mod\"",
        ] {
            assert!(
                lib.content.contains(path),
                "expected unescaped wire path {path}: {}",
                lib.content
            );
        }
    }

    #[cfg(feature = "tonic")]
    #[test]
    fn tonic_keyword_service_and_method_names_escape_and_preserve_paths() {
        let req = ProtoFqn::parse(".keywordrpc.EchoRequest");
        let resp = ProtoFqn::parse(".keywordrpc.EchoReply");
        let request = desc::request(vec![ProtoFile {
            messages: vec![
                MessageDesc {
                    fields: vec![desc::field("value", 1, FieldType::String)],
                    ..desc::message("EchoRequest")
                },
                MessageDesc {
                    fields: vec![desc::field("value", 1, FieldType::String)],
                    ..desc::message("EchoReply")
                },
            ],
            services: vec![
                desc::service(
                    "KeywordService",
                    vec![
                        desc::method("Match", req.clone(), resp.clone()),
                        MethodDesc {
                            server_streaming: true,
                            ..desc::method("Type", req.clone(), resp.clone())
                        },
                        MethodDesc {
                            client_streaming: true,
                            ..desc::method("Async", req.clone(), resp.clone())
                        },
                        MethodDesc {
                            client_streaming: true,
                            server_streaming: true,
                            ..desc::method("For", req.clone(), resp.clone())
                        },
                        desc::method("Gen", req.clone(), resp.clone()),
                    ],
                ),
                desc::service("match", vec![desc::method("Mod", req, resp)]),
            ],
            ..desc::proto_file("keyword.proto", "keywordrpc")
        }]);

        let response = generate(&request).expect("generate keyword tonic");
        let lib = response
            .files
            .iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs");

        assert!(lib.content.contains("pub mod tonic"), "{}", lib.content);
        assert!(
            lib.content.contains("pub trait Match:"),
            "tonic lowercase keyword service trait should convert to UpperCamelCase: {}",
            lib.content
        );
        for method in ["r#match", "r#type", "r#async", "r#for", "r#gen", "r#mod"] {
            assert!(
                lib.content.contains(&format!("async fn {method}(")),
                "expected escaped method `async fn {method}`: {}",
                lib.content
            );
        }
        assert!(
            lib.content
                .contains("pub const SERVICE_NAME: &str = \"keywordrpc.match\";"),
            "tonic SERVICE_NAME should stay unescaped: {}",
            lib.content
        );
        for path in [
            "\"/keywordrpc.KeywordService/Match\"",
            "\"/keywordrpc.KeywordService/Type\"",
            "\"/keywordrpc.KeywordService/Async\"",
            "\"/keywordrpc.KeywordService/For\"",
            "\"/keywordrpc.KeywordService/Gen\"",
            "\"/keywordrpc.match/Mod\"",
        ] {
            assert!(
                lib.content.contains(path),
                "expected unescaped wire path {path}: {}",
                lib.content
            );
        }
    }

    #[cfg(all(feature = "tonic", feature = "puroro-rpc"))]
    #[test]
    fn tonic_and_puroro_rpc_features_coexist_via_runtime_options() {
        for (param, expect_tonic, expect_rpc) in [
            (None, true, false),
            (Some("tonic=false,rpc=true"), false, true),
            (Some("rpc=true"), true, true),
            (Some("tonic=false,rpc=false"), false, false),
        ] {
            let mut request = greeter_service_request();
            request.meta.parameter = param.map(str::to_owned);
            let response =
                generate(&request).unwrap_or_else(|e| panic!("param `{param:?}` failed: {e}"));
            let lib = response
                .files
                .iter()
                .find(|f| f.name == "lib.rs")
                .expect("lib.rs");
            let manifest = response
                .files
                .iter()
                .find(|f| f.name == "Cargo.toml")
                .expect("Cargo.toml");
            assert_eq!(
                lib.content.contains("pub mod tonic"),
                expect_tonic,
                "param `{param:?}` pub mod tonic mismatch"
            );
            assert_eq!(
                manifest.content.contains("tonic ="),
                expect_tonic,
                "param `{param:?}` manifest tonic mismatch: {}",
                manifest.content
            );
            assert_eq!(
                lib.content.contains("pub mod rpc"),
                expect_rpc,
                "param `{param:?}` pub mod rpc mismatch"
            );
            assert_eq!(
                manifest.content.contains("\nrpc ="),
                expect_rpc,
                "param `{param:?}` manifest rpc mismatch: {}",
                manifest.content
            );
        }
    }

    #[cfg(any(feature = "tonic", feature = "puroro-rpc"))]
    #[test]
    fn rpc_non_raw_keyword_and_invalid_derived_names_return_codegen_error() {
        let make_req = |param: &str, service_name: &str, method_name: &str| {
            let mut request = desc::request(vec![ProtoFile {
                messages: vec![
                    MessageDesc {
                        fields: vec![desc::field("value", 1, FieldType::String)],
                        ..desc::message("Req")
                    },
                    MessageDesc {
                        fields: vec![desc::field("value", 1, FieldType::String)],
                        ..desc::message("Resp")
                    },
                ],
                services: vec![desc::service(
                    service_name,
                    vec![desc::method(
                        method_name,
                        ProtoFqn::parse(".pkg.Req"),
                        ProtoFqn::parse(".pkg.Resp"),
                    )],
                )],
                ..desc::proto_file("bad.proto", "pkg")
            }]);
            request.meta.parameter = Some(param.into());
            request
        };

        let params: &[&str] = &[
            #[cfg(feature = "puroro-rpc")]
            "tonic=false,rpc=true",
            #[cfg(feature = "tonic")]
            "rpc=false",
        ];
        for &param in params {
            // `super` / `crate` convert cleanly to `Super` / `Crate` + `super_server` / `crate_server`.
            // Only names landing on `Self` or invalid idents fail.
            for bad_service in [
                "self", "Self", "_self", "SELF", "_", "__", "_2foo", "bad-name",
            ] {
                let err = generate(&make_req(param, bad_service, "Call"))
                    .expect_err(&format!("service `{bad_service}` ({param}) should fail"));
                let msg = err.to_string();
                assert!(
                    msg.contains("service name") && msg.contains(bad_service),
                    "unexpected error for service `{bad_service}` ({param}): {msg}"
                );
            }

            for bad_method in [
                "Self",
                "self",
                "_self",
                "Super",
                "Crate",
                "_",
                "__",
                "_2foo",
                "bad-method",
            ] {
                let err = generate(&make_req(param, "Svc", bad_method))
                    .expect_err(&format!("method `{bad_method}` ({param}) should fail"));
                let msg = err.to_string();
                assert!(
                    msg.contains("method name") && msg.contains(bad_method),
                    "unexpected error for method `{bad_method}` ({param}): {msg}"
                );
            }
        }
    }

    #[test]
    fn non_rpc_unusable_identifiers_return_codegen_error() {
        // Invalid or non-raw-keyword package segments.
        for bad_pkg in [
            "self", "super", "crate", "Self", "Super", "Crate", "_", "__", "_2foo", "a.self",
            "bad-pkg",
        ] {
            let request = desc::request(vec![ProtoFile {
                messages: vec![desc::message("OkMsg")],
                ..desc::proto_file("p.proto", bad_pkg)
            }]);
            let err = generate(&request).expect_err(&format!("package `{bad_pkg}` should fail"));
            assert!(
                err.to_string().contains("package segment"),
                "unexpected error for package `{bad_pkg}`: {err}"
            );
        }

        // Invalid or non-raw-keyword message names (including derived companion modules).
        for bad_msg in [
            "self", "Self", "super", "crate", "Super", "Crate", "_self", "SELF", "_", "__", "_2foo",
        ] {
            let request = desc::request(vec![ProtoFile {
                messages: vec![desc::message(bad_msg)],
                ..desc::proto_file("m.proto", "")
            }]);
            let err = generate(&request).expect_err(&format!("message `{bad_msg}` should fail"));
            assert!(
                err.to_string().contains("message name") && err.to_string().contains(bad_msg),
                "unexpected error for message `{bad_msg}`: {err}"
            );
        }

        // Invalid or non-raw-keyword enum names and values.
        // (`super`/`crate` become `Super`/`Crate` types; `self`/`super`/`crate` values become `SELF`/`SUPER`/`CRATE`.)
        for bad_enum in ["self", "Self", "_self", "SELF", "_", "__", "_2foo"] {
            let request = desc::request(vec![ProtoFile {
                enums: vec![desc::enumeration(
                    bad_enum,
                    vec![desc::enum_value("ZERO", 0)],
                )],
                ..desc::proto_file("e.proto", "")
            }]);
            let err = generate(&request).expect_err(&format!("enum `{bad_enum}` should fail"));
            assert!(
                err.to_string().contains("enum name") && err.to_string().contains(bad_enum),
                "unexpected error for enum `{bad_enum}`: {err}"
            );
        }
        for bad_val in ["_", "__", "_2foo", "bad-val"] {
            let request = desc::request(vec![ProtoFile {
                enums: vec![desc::enumeration(
                    "Status",
                    vec![desc::enum_value(bad_val, 0)],
                )],
                ..desc::proto_file("e.proto", "")
            }]);
            let err = generate(&request).expect_err(&format!("enum value `{bad_val}` should fail"));
            assert!(
                err.to_string().contains(bad_val),
                "unexpected error for enum value `{bad_val}`: {err}"
            );
        }

        // Invalid or non-raw-keyword field names and derived default markers.
        for bad_field in [
            "self", "Self", "super", "crate", "Super", "Crate", "_", "__", "_2foo",
        ] {
            let request = desc::request(vec![ProtoFile {
                messages: vec![MessageDesc {
                    fields: vec![desc::field(bad_field, 1, FieldType::Int32)],
                    ..desc::message("Holder")
                }],
                ..desc::proto_file("f.proto", "")
            }]);
            let err = generate(&request).expect_err(&format!("field `{bad_field}` should fail"));
            assert!(
                err.to_string().contains("field name") && err.to_string().contains(bad_field),
                "unexpected error for field `{bad_field}`: {err}"
            );
        }
        // `_2foo` with custom default produces `2fooDefault` -> Codegen error.
        {
            use crate::descriptor::Syntax;
            let mut field = desc::field("_2foo", 1, FieldType::Int32);
            field.default_value = Some("7".into());
            let request = desc::request(vec![ProtoFile {
                syntax: Syntax::Proto2,
                messages: vec![MessageDesc {
                    fields: vec![field],
                    ..desc::message("Holder")
                }],
                ..desc::proto_file("f.proto", "")
            }]);
            let err = generate(&request).expect_err("`_2foo` custom default should fail");
            assert!(
                err.to_string().contains("_2foo") && err.to_string().contains("2fooDefault"),
                "unexpected error for `_2foo` custom default: {err}"
            );
        }

        // Invalid or non-raw-keyword oneof and oneof variant names.
        use crate::descriptor::{Comments, OneofDesc};
        for bad_oneof in [
            "self", "Self", "super", "crate", "_self", "SELF", "_", "__", "_2foo",
        ] {
            let mut variant = desc::field("ok", 1, FieldType::Int32);
            variant.oneof_index = Some(0);
            let request = desc::request(vec![ProtoFile {
                messages: vec![MessageDesc {
                    fields: vec![variant],
                    oneofs: vec![OneofDesc {
                        name: bad_oneof.into(),
                        comments: Comments::default(),
                    }],
                    ..desc::message("Holder")
                }],
                ..desc::proto_file("o.proto", "")
            }]);
            let err = generate(&request).expect_err(&format!("oneof `{bad_oneof}` should fail"));
            assert!(
                err.to_string().contains("oneof name") && err.to_string().contains(bad_oneof),
                "unexpected error for oneof `{bad_oneof}`: {err}"
            );
        }
        for bad_var in [
            "self", "Self", "super", "crate", "_self", "SELF", "_", "__", "_2foo",
        ] {
            let mut variant = desc::field(bad_var, 1, FieldType::Int32);
            variant.oneof_index = Some(0);
            let request = desc::request(vec![ProtoFile {
                messages: vec![MessageDesc {
                    fields: vec![variant],
                    oneofs: vec![OneofDesc {
                        name: "choice".into(),
                        comments: Comments::default(),
                    }],
                    ..desc::message("Holder")
                }],
                ..desc::proto_file("o.proto", "")
            }]);
            let err =
                generate(&request).expect_err(&format!("oneof variant `{bad_var}` should fail"));
            assert!(
                err.to_string().contains("oneof variant name") && err.to_string().contains(bad_var),
                "unexpected error for oneof variant `{bad_var}`: {err}"
            );
        }
    }

    #[test]
    fn keyword_package_and_enum_values_escape_cleanly() {
        let request = desc::request(vec![ProtoFile {
            enums: vec![desc::enumeration(
                "Kind",
                vec![
                    desc::enum_value("KIND_type", 0),
                    desc::enum_value("KIND_self", 1),
                ],
            )],
            messages: vec![MessageDesc {
                fields: vec![FieldDesc {
                    type_name: Some(ProtoFqn::parse(".type.match.Kind")),
                    ..desc::field("kind", 1, FieldType::Enum)
                }],
                ..desc::message("Item")
            }],
            ..desc::proto_file("kw.proto", "type.match")
        }]);
        let response = generate(&request).expect("generate keyword package & enum values");
        let lib = response
            .files
            .iter()
            .find(|f| f.name == "lib.rs")
            .expect("lib.rs");
        assert!(lib.content.contains("pub mod r#type"), "{}", lib.content);
        assert!(lib.content.contains("pub mod r#match"), "{}", lib.content);
        assert!(
            lib.content.contains("pub const TYPE: Self = Self(0i32);"),
            "{}",
            lib.content
        );
        assert!(
            lib.content.contains("pub const SELF: Self = Self(1i32);"),
            "{}",
            lib.content
        );
    }

    #[test]
    fn non_idiomatic_proto_names_convert_to_rust_context_casing() {
        use crate::descriptor::{Comments, OneofDesc};

        let mut variant = desc::field("EmailAddress", 2, FieldType::String);
        variant.oneof_index = Some(0);
        let request = desc::request(vec![ProtoFile {
            enums: vec![desc::enumeration(
                "my_status",
                vec![desc::enum_value("my_status_okVal", 0)],
            )],
            messages: vec![MessageDesc {
                fields: vec![desc::field("myField", 1, FieldType::Int32), variant],
                oneofs: vec![OneofDesc {
                    name: "MyChoice".into(),
                    comments: Comments::default(),
                }],
                ..desc::message("my_item")
            }],
            ..desc::proto_file("mixed.proto", "MyPkg.SubPkg")
        }]);
        let lib = generate_lib(&request);
        assert!(lib.contains("pub mod my_pkg"), "{lib}");
        assert!(lib.contains("pub mod sub_pkg"), "{lib}");
        assert!(lib.contains("pub struct MyStatus(i32);"), "{lib}");
        assert!(
            lib.contains("pub const OK_VAL: Self = Self(0i32);"),
            "{lib}"
        );
        assert!(lib.contains("pub struct MyItem<"), "{lib}");
        assert!(lib.contains("pub(crate) struct MyItemFields<"), "{lib}");
        assert!(lib.contains("pub fn my_field(&self)"), "{lib}");
        assert!(lib.contains("pub fn my_field_mut<"), "{lib}");
        assert!(lib.contains("pub fn clear_my_field(&mut self)"), "{lib}");
        assert!(lib.contains("mod my_choice"), "{lib}");
        assert!(lib.contains("pub enum MyChoice<"), "{lib}");
        assert!(lib.contains("pub fn email_address(&self)"), "{lib}");
        assert!(lib.contains("pub fn email_address_mut<"), "{lib}");
        // Wire FULL_NAME stays verbatim proto spelling.
        assert!(
            lib.contains("const FULL_NAME: &'static str = \"MyPkg.SubPkg.my_item\";"),
            "{lib}"
        );
    }

    const DESCRIPTOR_PROTO: &str = "google/protobuf/descriptor.proto";
    const PLUGIN_PROTO: &str = "google/protobuf/compiler/plugin.proto";

    fn official_plugin_fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../puroro-codegen-tests/fixtures/official_plugin")
    }

    fn resolve_protoc() -> PathBuf {
        env::var_os("PROTOC")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("protoc"))
    }

    /// Compile the vendored official schemas to a `FileDescriptorSet`.
    fn official_file_descriptor_set() -> Vec<u8> {
        let fixture = official_plugin_fixture_dir();
        let out = env::temp_dir().join(format!("puroro-official-fds-{}.bin", process::id()));
        let protoc = resolve_protoc();
        let mut cmd = Command::new(&protoc);
        cmd.arg(format!("-I{}", fixture.display()))
            .arg(format!("--descriptor_set_out={}", out.display()))
            .arg(DESCRIPTOR_PROTO)
            .arg(PLUGIN_PROTO);
        let output = cmd
            .output()
            .unwrap_or_else(|e| panic!("failed to spawn `{}`: {e}", protoc.display()));
        if !output.status.success() {
            let _ = fs::remove_file(&out);
            panic!(
                "protoc --descriptor_set_out failed (status {}):\n\
                 command: {cmd:?}\n\
                 stdout:\n{}\n\
                 stderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
        }
        let bytes = fs::read(&out)
            .unwrap_or_else(|e| panic!("failed to read descriptor set {}: {e}", out.display()));
        let _ = fs::remove_file(&out);
        bytes
    }

    /// Wrap `FileDescriptorSet.file` blobs as `CodeGeneratorRequest.proto_file`.
    fn request_from_descriptor_set(
        descriptor_set: &[u8],
        file_to_generate: &[&str],
    ) -> CodegenRequest {
        let mut request = Vec::new();
        for name in file_to_generate {
            // CodeGeneratorRequest.file_to_generate = 1;
            let field = Field::new(
                FieldNumber::try_new(1).expect("file_to_generate field number"),
                FieldValue::Len(name.as_bytes()),
            );
            request
                .write_protobuf_field(&field)
                .expect("write file_to_generate");
        }
        for field in AsRefExtProtobuf::read_protobuf_fields(&descriptor_set) {
            let field = field.expect("FileDescriptorSet field");
            // FileDescriptorSet.file = 1;
            if field.field_number.as_u32() != 1 {
                continue;
            }
            let FieldValue::Len(bytes) = field.value else {
                panic!("FileDescriptorSet.file must be length-delimited");
            };
            // CodeGeneratorRequest.proto_file = 15;
            let wrapped = Field::new(
                FieldNumber::try_new(15).expect("proto_file field number"),
                FieldValue::Len(bytes),
            );
            request
                .write_protobuf_field(&wrapped)
                .expect("write proto_file");
        }
        decode_request(&request).expect("decode CodeGeneratorRequest from descriptor set")
    }

    #[test]
    fn generate_official_descriptor_and_plugin_proto() {
        let fds = official_file_descriptor_set();
        let request = request_from_descriptor_set(&fds, &[DESCRIPTOR_PROTO, PLUGIN_PROTO]);
        assert_eq!(
            request.meta.file_to_generate,
            vec![DESCRIPTOR_PROTO, PLUGIN_PROTO]
        );
        assert_eq!(request.proto_files.len(), 2);
        assert_eq!(request.proto_file_raw.len(), 2);

        let expected_set = encode_file_descriptor_set(&request.proto_file_raw).unwrap();
        assert_eq!(expected_set, fds);

        let response = generate(&request).unwrap();
        assert_eq!(response.files.len(), 2);
        let lib = response
            .files
            .iter()
            .find(|file| file.name == "lib.rs")
            .expect("lib.rs");
        assert!(response.files.iter().any(|file| file.name == "Cargo.toml"));

        let embedded = extract_file_descriptor_set_literal(&lib.content);
        assert_eq!(embedded, expected_set);
    }

    /// Pull `descriptors::FILE_DESCRIPTOR_SET`'s byte literal out of generated Rust.
    fn extract_file_descriptor_set_literal(lib_rs: &str) -> Vec<u8> {
        let file: syn::File = syn::parse_str(lib_rs).expect("parse generated lib.rs");
        for item in file.items {
            let Item::Mod(module) = item else {
                continue;
            };
            if module.ident != "descriptors" {
                continue;
            }
            let (_, items) = module.content.expect("descriptors mod has a body");
            for item in items {
                let Item::Const(item) = item else {
                    continue;
                };
                if item.ident != "FILE_DESCRIPTOR_SET" {
                    continue;
                }
                let Expr::Lit(expr) = *item.expr else {
                    panic!("FILE_DESCRIPTOR_SET is not a literal");
                };
                let Lit::ByteStr(lit) = expr.lit else {
                    panic!("FILE_DESCRIPTOR_SET is not a byte string");
                };
                return lit.value();
            }
            panic!("FILE_DESCRIPTOR_SET const missing");
        }
        panic!("descriptors module missing");
    }
}
