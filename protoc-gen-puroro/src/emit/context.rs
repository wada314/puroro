//! Global and per-message context passed across the [`super`] emit pipeline.

use super::TonicEmitOptions;
use crate::error::Result;
use crate::field_kind::{MessageFieldPlan, MessageStoragePlan, RequiredFieldsPlan, plan_fields};
use crate::module_tree::type_name_to_module_ident;
use crate::proto_ident::RustIdentKind;
use crate::resolved::Message;
use ::proc_macro2::Ident;

/// FileSet-wide emission context shared across every file, message, and field.
pub(crate) struct EmitContext<'a> {
    pub(crate) storage: MessageStoragePlan<'a>,
    pub(crate) required: RequiredFieldsPlan<'a>,
    pub(crate) tonic: Option<TonicEmitOptions>,
    pub(crate) emit_rpc: bool,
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
    pub(super) global: &'ctx EmitContext<'a>,
    pub(super) message: &'a Message<'a>,
    pub(super) field_plan: MessageFieldPlan<'a>,
    pub(super) type_name: Ident,
    pub(super) companion: Ident,
    pub(super) fields_name: Ident,
    pub(super) type_name_str: String,
    pub(super) may_have_required: bool,
}
