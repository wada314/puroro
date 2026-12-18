//! Global and per-message context passed across the [`super`] emit pipeline.

use super::TonicEmitOptions;
use crate::descriptor::Comments;
use crate::error::Result;
use crate::field_kind::{
    MessageFieldPlan, MessageStoragePlan, RequiredFieldsPlan, plan_fields, plan_may_have_required,
    plan_message_storage,
};
use crate::module_tree::type_name_to_module_ident;
use crate::proto_ident::RustIdentKind;
use crate::resolved::{FileSet, Message};
use ::proc_macro2::Ident;

/// FileSet-wide emission context shared across every file, message, and field.
pub(crate) struct EmitContext<'a> {
    storage: MessageStoragePlan<'a>,
    required: RequiredFieldsPlan<'a>,
    tonic: Option<TonicEmitOptions>,
    emit_rpc: bool,
}

impl<'a> EmitContext<'a> {
    /// Plan global schema state for `file_set` and capture codegen emit options.
    pub(crate) fn new(
        file_set: &FileSet<'a>,
        tonic: Option<TonicEmitOptions>,
        emit_rpc: bool,
    ) -> Self {
        Self {
            storage: plan_message_storage(file_set),
            required: plan_may_have_required(file_set),
            tonic,
            emit_rpc,
        }
    }

    pub(crate) fn tonic(&self) -> Option<TonicEmitOptions> {
        self.tonic
    }

    pub(crate) fn emit_rpc(&self) -> bool {
        self.emit_rpc
    }

    pub(super) fn may_have_required(&self, message: &Message<'a>) -> bool {
        self.required.may_have_required(message)
    }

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
    global: &'ctx EmitContext<'a>,
    message: &'a Message<'a>,
    field_plan: MessageFieldPlan<'a>,
    type_name: Ident,
    companion: Ident,
    fields_name: Ident,
    type_name_str: String,
    may_have_required: bool,
}

impl<'a> MessageEmitContext<'_, 'a> {
    pub(super) fn field_plan(&self) -> &MessageFieldPlan<'a> {
        &self.field_plan
    }

    pub(super) fn type_name(&self) -> &Ident {
        &self.type_name
    }

    pub(super) fn type_name_str(&self) -> &str {
        &self.type_name_str
    }

    pub(super) fn proto_name_str(&self) -> &str {
        self.message.name().as_str()
    }

    pub(super) fn companion(&self) -> &Ident {
        &self.companion
    }

    pub(super) fn fields_name(&self) -> &Ident {
        &self.fields_name
    }

    pub(super) fn full_name(&self) -> &str {
        self.message.fqn().without_leading_dot()
    }

    pub(super) fn comments(&self) -> &Comments {
        self.message.comments()
    }

    pub(super) fn may_have_required(&self) -> bool {
        self.may_have_required
    }

    pub(super) fn child_may_have_required(&self, child: &Message<'a>) -> bool {
        self.global.may_have_required(child)
    }
}
