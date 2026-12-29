//! The permission decision (ARCHITECTURE.md sections 3.5 and 11). Enforced in
//! code: a system prompt is not a security boundary.
//!
//! The rule: ask only about what cannot be undone or what leaves this machine.
//! How risky a call is comes from the tool, and for `bash` from the command's
//! text (`security::command`); what follows from it is decided here alone.
//!
//! NAIVE: an approval is not remembered, so the same question is asked again.
//! And an edit counts as undoable, which holds for what git has seen; Claude
//! Code and Gemini CLI save a checkpoint before edits to make it hold always.

use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

use crate::agent::events::ApprovalChoice;
use crate::tools::tool::ToolRisk;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PermissionMode {
    /// Look, do not touch.
    Plan,
    /// Work in the workspace without asking: edits and commands. Ask before
    /// what cannot be undone and what reaches outside this machine.
    #[default]
    Work,
    /// The same table as `Work` today. Kept apart because it is where `Work`
    /// and `Full` will differ once there is a sandbox (ARCHITECTURE.md 11),
    /// and because saved sessions and scripts name it.
    Full,
    /// The sandbox: edit and run commands without asking. For a machine or
    /// container that is thrown away (a benchmark run, CI), where there is
    /// nobody to answer and nothing to protect. Never a default, and only
    /// chosen by name. Nothing asks here, a destructive command included:
    /// unattended, a question is a refusal, and a benchmark task may well need
    /// an `rm`.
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

impl PermissionMode {
    /// The mode named by a `label`, or `None`.
    pub fn from_label(label: &str) -> Option<Self> {
        [Self::Plan, Self::Work, Self::Full, Self::Sandbox]
            .into_iter()
            .find(|m| m.label() == label)
    }

    /// The next mode when a person cycles with a key: plan, work, full, and
    /// round again. Sandbox is not in the ring, in either direction. It is
    /// "only chosen by name" (see above), so a key that is easy to hit by
    /// accident can neither enter it nor, from it, wander into a mode that
    /// asks questions nobody is there to answer.
    pub fn next(self) -> Self {
        match self {
            Self::Plan => Self::Work,
            Self::Work => Self::Full,
            Self::Full => Self::Plan,
            Self::Sandbox => Self::Sandbox,
        }
    }
}

/// A mode somebody asked for while the run was going. Shared between the
/// control socket, which sets it, and the loop, which reads it before every
/// tool check. `None` means nobody asked: the run keeps the mode it started in.
///
/// Python anchor: a `threading.Lock` around one value. NAIVE: a mutex held for
/// a copy, so a reader never sees half of a write; there is no history of
/// requests, only the latest.
#[derive(Debug, Clone, Default)]
pub struct LiveMode(std::sync::Arc<std::sync::Mutex<Option<PermissionMode>>>);

impl LiveMode {
    pub fn get(&self) -> Option<PermissionMode> {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set(&self, mode: PermissionMode) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(mode);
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
        (_, ReadOnly) | (Work | Full, WorkspaceWrite) => PermissionDecision::Allow,
        (Sandbox, WorkspaceWrite | ExternalEffect | Destructive) => PermissionDecision::Allow,
        (Plan, WorkspaceWrite | ExternalEffect | Destructive) => deny("plan mode is read-only"),
        (Work | Full, ExternalEffect) => ask("can do anything you can, including use the network"),
        (Work | Full, Destructive) => ask("cannot be undone"),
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
