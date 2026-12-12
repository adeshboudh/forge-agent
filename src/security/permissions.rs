//! The permission decision (ARCHITECTURE.md sections 3.5 and 11). Enforced in
//! code: a system prompt is not a security boundary.
//!
//! NAIVE: looks only at the tool's declared risk. Production also weighs the
//! mode, the parsed arguments and the command line. That arrives with `bash`.

use crate::tools::tool::ToolRisk;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    Ask { reason: String },
    Deny { reason: String },
}

pub fn decide(risk: ToolRisk) -> PermissionDecision {
    match risk {
        ToolRisk::ReadOnly => PermissionDecision::Allow,
        ToolRisk::WorkspaceWrite | ToolRisk::ExternalEffect | ToolRisk::Destructive => {
            PermissionDecision::Deny {
                reason: "only read-only tools are allowed".into(),
            }
        }
    }
}
