//! The permission decision (ARCHITECTURE.md sections 3.5 and 11). Enforced in
//! code: a system prompt is not a security boundary.
//!
//! NAIVE: looks only at the mode and the tool's declared risk. Production also
//! weighs the parsed arguments and the command line, and can remember an
//! approval. Every write asks again here.

use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

use crate::agent::events::ApprovalChoice;
use crate::tools::tool::ToolRisk;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PermissionMode {
    /// Look, do not touch.
    Plan,
    /// Ask before anything that changes something.
    #[default]
    Work,
    /// Edit the workspace freely. Commands still ask until there is a sandbox.
    Full,
    /// The sandbox: edit and run commands without asking. For a machine or
    /// container that is thrown away (a benchmark run, CI), where there is
    /// nobody to answer and nothing to protect. Never a default, and only
    /// chosen by name. Destructive actions still ask, which unattended means
    /// refused: the permission table is still what decides, only its answers
    /// differ.
    Sandbox,
}

impl PermissionMode {
    /// The word a log or a header shows. Lowercase, and stable: it is written
    /// into session logs, so renaming one would orphan old logs' display.
    pub fn label(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Work => "work",
            Self::Full => "full",
            Self::Sandbox => "sandbox",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    Ask { reason: String },
    Deny { reason: String },
}

pub fn decide(mode: PermissionMode, risk: ToolRisk) -> PermissionDecision {
    use PermissionMode::{Full, Plan, Sandbox, Work};
    use ToolRisk::{Destructive, ExternalEffect, ReadOnly, WorkspaceWrite};

    let ask = |reason: &str| PermissionDecision::Ask {
        reason: reason.into(),
    };
    let deny = |reason: &str| PermissionDecision::Deny {
        reason: reason.into(),
    };
    // Every pair is written out, so a new mode or risk cannot slip through.
    match (mode, risk) {
        (_, ReadOnly) | (Full | Sandbox, WorkspaceWrite) | (Sandbox, ExternalEffect) => {
            PermissionDecision::Allow
        }
        (Plan, WorkspaceWrite | ExternalEffect | Destructive) => deny("plan mode is read-only"),
        (Work, WorkspaceWrite) => ask("changes files in the workspace"),
        (Work | Full, ExternalEffect) => ask("can do anything you can, including use the network"),
        (Work, Destructive) => deny("destructive actions need full mode"),
        (Full | Sandbox, Destructive) => ask("destructive"),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    pub id: String,
    pub tool: String,
    pub args: Value,
    pub reason: String,
}

pub type ApprovalFuture<'a> = Pin<Box<dyn Future<Output = ApprovalChoice> + Send + 'a>>;

/// Whoever can answer an `Ask`: a terminal, a socket, a test.
pub trait Approver: Send + Sync {
    fn ask(&self, request: ApprovalRequest) -> ApprovalFuture<'_>;
}

/// The default: with nobody to ask, the answer is no.
pub struct DenyAll;

impl Approver for DenyAll {
    fn ask(&self, _: ApprovalRequest) -> ApprovalFuture<'_> {
        Box::pin(async { ApprovalChoice::Deny })
    }
}
