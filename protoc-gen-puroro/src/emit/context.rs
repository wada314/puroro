//! Global and per-message context passed across the [`super`] emit pipeline.

use super::{RpcEmitOptions, TonicEmitOptions};
use crate::error::Result;
use crate::field_kind::{MessageFieldPlan, MessageStoragePlan, RequiredFieldsPlan, plan_fields};
use crate::module_tree::type_name_to_module_ident;
use crate::proto_ident::RustIdentKind;
use crate::resolved::Message;
use ::proc_macro2::Ident;

/// FileSet-wide emission context shared across every file, message, and field.
pub(crate) struct EmitContext<'a> {
    /// Boxed vs. inlined storage plan for every singular message field in the `FileSet`.
    pub(crate) storage: MessageStoragePlan<'a>,
    /// Transitive `LEGACY_REQUIRED` reachability plan across the `FileSet`.
    pub(crate) required: RequiredFieldsPlan<'a>,
    /// Tonic client/server stub emission options (`None` disables tonic stubs).
    pub(crate) tonic: Option<TonicEmitOptions>,
    /// `puroro-rpc` client/server stub emission options (`None` disables `rpc` stubs).
    pub(crate) rpc: Option<RpcEmitOptions>,
}

impl<'a> EmitContext<'a> {
    /// Derive per-message emission context (planned fields, idents, flags) for `message`.
    pub(super) fn for_message<'ctx>(
        &'ctx self,
        message: &'a Message<'a>,
    ) -> Result<MessageEmitContext<'ctx, 'a>> {
        let type_name = message.name().to_ident(RustIdentKind::Type)?;
        let companion = type_name_to_module_ident(message.name())?;
        let fields_name = message
            .name()
            .with_suffix("Fields")
            .to_ident(RustIdentKind::Type)?;
        let type_name_str = type_name.to_string();
        let field_plan = plan_fields(message, &self.storage)?;
        let may_have_required = self.required.may_have_required(message);

        Ok(MessageEmitContext {
            global: self,
            message,
            field_plan,
            type_name,
            companion,
            fields_name,
            type_name_str,
            may_have_required,
        })
    }
}

/// Per-message emission context shared between message and field emitters.
pub(super) struct MessageEmitContext<'ctx, 'a> {
    /// FileSet-wide emission context.
    pub(super) global: &'ctx EmitContext<'a>,
    /// Resolved message currently being emitted.
    pub(super) message: &'a Message<'a>,
    /// Planned fields, oneofs, presence/SSO bits, and unknown-field policy.
    pub(super) field_plan: MessageFieldPlan<'a>,
    /// Rust struct ident — e.g. `Task`.
    pub(super) type_name: Ident,
    /// Snake-case companion module ident — e.g. `task`.
    pub(super) companion: Ident,
    /// Backing fields-struct ident — e.g. `TaskFields`.
    pub(super) fields_name: Ident,
    /// Stringified `type_name` used to build slot type-alias names.
    pub(super) type_name_str: String,
    /// Baked `MAY_HAVE_REQUIRED` flag for this message.
    pub(super) may_have_required: bool,
}
