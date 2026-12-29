//! The permission decision (ARCHITECTURE.md sections 3.5 and 11). Enforced in
//! code: a system prompt is not a security boundary.
//!
//! This table looks only at the mode and the risk. The dispatcher adds what
//! depends on the command itself: its risk (`command`, `destructive`), the person's rules
//! (`commands`) and what they always allow (`allow`).

use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

use crate::agent::events::ApprovalChoice;
use crate::tools::tool::ToolRisk;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PermissionMode {
    /// Look, do not touch.
    Plan,
    /// Ask before anything that changes something. Confined commands can be an
    /// exception, if the person's settings say so (`security::confine`).
    #[default]
    Work,
    /// Edit and run commands without asking, except what destroys something,
    /// reaches outside this machine or cannot be read (`security::command`,
    /// `security::destructive`), and MCP tools forge cannot see into.
    /// With nobody to answer, those are refused.
    Auto,
    /// Ask nothing. For a machine or container that is thrown away (a benchmark
    /// run, CI). Only `--dangerously-skip-permissions` gives it: no key and no
    /// message to a running session does. The person's own `deny` and `ask`
    /// rules and leaving confinement still count: they are applied after this.
    Bypass,
}

impl PermissionMode {
    /// The word a log or a header shows. Lowercase, and stable: it is written
    /// into session logs, so renaming one would orphan old logs' display.
    pub fn label(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Work => "work",
            Self::Auto => "auto",
            Self::Bypass => "bypass",
        }
    }
}

impl PermissionMode {
    /// The mode named by a `label`, or `None`. Older logs say `full` or
    /// `sandbox`. Those are not read as today's modes, which allow other things.
    pub fn from_label(label: &str) -> Option<Self> {
        [Self::Plan, Self::Work, Self::Auto, Self::Bypass]
            .into_iter()
            .find(|m| m.label() == label)
    }

    /// The next mode when a person cycles with a key: plan, work, auto, and
    /// round again. Bypass is not in the ring, in either direction: a key that
    /// is easy to hit by accident can neither enter it nor, from it, wander
    /// into a mode that asks questions nobody is there to answer.
    pub fn next(self) -> Self {
        match self {
            Self::Plan => Self::Work,
            Self::Work => Self::Auto,
            Self::Auto => Self::Plan,
            Self::Bypass => Self::Bypass,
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
    use PermissionMode::{Auto, Bypass, Plan, Work};
    use ToolRisk::{Destructive, ExternalEffect, ReadOnly, RemoteEffect, WorkspaceWrite};

    let ask = |reason: &str| PermissionDecision::Ask {
        reason: reason.into(),
    };
    let deny = |reason: &str| PermissionDecision::Deny {
        reason: reason.into(),
    };
    // Every pair is written out, so a new mode or risk cannot slip through.
    match (mode, risk) {
        (_, ReadOnly)
        | (Auto, WorkspaceWrite | ExternalEffect)
        | (Bypass, WorkspaceWrite | ExternalEffect | RemoteEffect | Destructive) => {
            PermissionDecision::Allow
        }
        (Plan, WorkspaceWrite | ExternalEffect | RemoteEffect | Destructive) => {
            deny("plan mode is read-only")
        }
        (Work, WorkspaceWrite) => ask("changes files in the workspace"),
        (Work, ExternalEffect) => ask("can do anything you can, including use the network"),
        (Work | Auto, RemoteEffect) => ask("runs on a server, where forge cannot see what it does"),
        (Work | Auto, Destructive) => ask("destructive"),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    pub id: String,
    pub tool: String,
    pub args: Value,
    pub reason: String,
    /// The answer may be `AllowAlways`.
    pub can_remember: bool,
    /// See `EventPayload::ApprovalRequired`.
    pub covers: Option<String>,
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
