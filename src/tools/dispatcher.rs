//! One tool call, in the order of ARCHITECTURE.md section 8.2: lookup,
//! validate, permit, execute, truncate.
//!
//! It is two functions because approval sits between them: the runtime records
//! the question, waits for the answer and only then calls `execute`.
//!
//! Every failure becomes a `ToolOutcome`. Providers reject a history with an
//! unanswered call, and the model learns from a failure it can read.

use super::registry::ToolRegistry;
use super::tool::{Invocation, ToolContext, ToolOutcome, ToolRisk, truncate};
use crate::mcp::screen::Verdict;
use crate::providers::provider::ModelToolCall;
use crate::security::allow::Allowed;
use crate::security::command;
use crate::security::commands::CommandRules;
use crate::security::confine::Confine;
use crate::security::destructive;
use crate::security::permissions::{PermissionDecision, PermissionMode, decide};

const ADMIN: &str = "forge never runs a command with administrator rights. Do not look for a way around it, and do not \
     ask for sudo without a password. Ask the user to run it: in the forge screen they type `!` and then the command, and \
     you are shown what it printed with their next message";

/// Room above the limit for a tool's own notice and continuation hint.
const NOTICE_ALLOWANCE: usize = 1024;

/// A call that exists and has valid arguments. Nothing has run.
pub struct Checked {
    invocation: Box<dyn Invocation>,
    risk: ToolRisk,
    unconfined: bool,
    /// The person's own `ask` rule asked, not the mode.
    by_rule: bool,
    /// Set when "always" may be offered: the command it would be for.
    can_remember: Option<Remember>,
    /// A plain yes already counts as the "always" above.
    yes_covers_place: bool,
    pub decision: PermissionDecision,
}

/// What an "always" would save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Remember {
    /// This command in this folder, in the person's settings.
    Command(String),
    /// A website or an app, until this forge process ends. In words.
    Place(String),
}

/// `confine`: set when the person has commands confined. `allowed`: what they
/// always allow here; `None` means "always" is not offered.
pub fn check(
    registry: &ToolRegistry,
    mode: PermissionMode,
    rules: &CommandRules,
    confine: Option<&Confine>,
    allowed: Option<&Allowed>,
    call: &ModelToolCall,
) -> Result<Checked, ToolOutcome> {
    let Some(tool) = registry.get(&call.name) else {
        return Err(ToolOutcome::fail(format!(
            "Unknown tool \"{}\". Available tools: {}",
            call.name,
            registry.names().join(", ")
        )));
    };
    let mut risk = tool.risk();
    let invocation = tool.prepare(call.args.clone()).map_err(ToolOutcome::fail)?;
    let mut decision = decide(mode, risk);
    let mut unconfined = false;
    let mut by_rule = false;
    let mut can_remember = None;
    let mut yes_covers_place = false;
    if let Some(command) = invocation.command() {
        // `bash` has one risk for everything from `ls` to `mkfs`. The text says
        // more, so the mode decides again with what it says.
        // Two readers, and either can raise the risk: `command` knows what
        // programs do, `destructive` is the short list that also holds every
        // `rm`. A miss in one is often a hit in the other.
        let judged = command::judge(command);
        let why = destructive::reason(command).or(judged.why.map(str::to_owned));
        let destroys =
            judged.risk == ToolRisk::Destructive || destructive::reason(command).is_some();
        if let Some(why) = &why {
            risk = if destroys {
                ToolRisk::Destructive
            } else {
                judged.risk
            };
            decision = decide(mode, risk);
            if let PermissionDecision::Ask { reason } = &mut decision {
                reason.clone_from(why);
            }
        }
        // Only a question can become a yes here, so `plan` still refuses. The
        // person's own rules come after, and can make it a question again.
        if !destroys && matches!(decision, PermissionDecision::Ask { .. }) {
            if allowed.is_some_and(|a| a.permits(command)) {
                decision = PermissionDecision::Allow;
            } else if let Some(confine) = confine {
                decision = if confine.unasked() {
                    PermissionDecision::Allow
                } else {
                    let confined = "confined to what your settings allow";
                    PermissionDecision::Ask {
                        reason: why.map_or(confined.into(), |why| format!("{why}; {confined}")),
                    }
                };
            }
        }
        let by_mode = decision.clone();
        decision = rules.tighten(decision, command);
        by_rule = decision != by_mode;
        // Last, so nothing softens it: leaving is a question in every mode that
        // does not refuse outright, `bypass` included. Forge writes the
        // warning; the model's own reason shows below it, with the arguments.
        unconfined = confine.is_some() && invocation.unconfined().is_some();
        if unconfined && !matches!(decision, PermissionDecision::Deny { .. }) {
            decision = PermissionDecision::Ask {
                reason: "OUTSIDE CONFINEMENT, with all your access".into(),
            };
        }
        // In every mode, `bypass` too. A password is the person's to type, and
        // without one the command would hang or fail anyway.
        if command::is_admin(command) {
            decision = PermissionDecision::Deny { reason: ADMIN.into() };
        }
        // Only for a question the mode alone asked. The others are there to be
        // asked every time.
        if allowed.is_some()
            && !destroys
            && !unconfined
            && matches!(decision, PermissionDecision::Ask { .. })
            && decision == by_mode
        {
            can_remember = Some(Remember::Command(command.to_owned()));
        }
    }
    if let Some(reach) = invocation.reach() {
        // `RemoteEffect` stands for "forge cannot see what it does". Here it can.
        match &reach.verdict {
            Verdict::Reads => {
                risk = ToolRisk::ReadOnly;
                decision = decide(mode, risk);
            }
            // Not in `bypass`, which is for a machine that is thrown away.
            Verdict::Refused(why) if mode != PermissionMode::Bypass => {
                decision = PermissionDecision::Deny {
                    reason: why.clone(),
                };
            }
            Verdict::Granted
            | Verdict::Local
            | Verdict::Harmless
            | Verdict::Asks
            | Verdict::Refused(_) => {
                risk = if matches!(reach.verdict, Verdict::Local | Verdict::Harmless) {
                    ToolRisk::ExternalEffect
                } else {
                    ToolRisk::RemoteEffect
                };
                decision = decide(mode, risk);
                // Only a question can become a yes, so `plan` still refuses.
                if let PermissionDecision::Ask { reason } = &mut decision {
                    if reach.verdict == Verdict::Granted {
                        decision = PermissionDecision::Allow;
                    } else {
                        reason.clone_from(&reach.what);
                        can_remember = reach.covers.clone().map(Remember::Place);
                        // One question per website in `auto`, not one per click:
                        // people stop reading the tenth. The question says what
                        // the yes covers. `work` still offers "once".
                        yes_covers_place = mode == PermissionMode::Auto && reach.is_website();
                    }
                }
            }
        }
    }
    Ok(Checked {
        invocation,
        risk,
        unconfined,
        by_rule,
        can_remember,
        yes_covers_place,
        decision,
    })
}

impl Checked {
    pub fn risk(&self) -> ToolRisk {
        self.risk
    }

    /// What an "always" would be for, when it may be offered.
    pub fn can_remember(&self) -> Option<&Remember> {
        self.can_remember.as_ref()
    }

    /// Whether there is no "once" to choose: a yes is for the whole place.
    pub fn yes_covers_place(&self) -> bool {
        self.yes_covers_place
    }

    /// See `Invocation::grant`.
    pub fn grant(&self) {
        self.invocation.grant();
    }

    /// Only a person may allow this, never a worker on their behalf. What is
    /// left is ordinary work: an edit, or a command whose text shows nothing.
    pub fn needs_a_person(&self) -> bool {
        matches!(self.risk, ToolRisk::Destructive | ToolRisk::RemoteEffect)
            || self.unconfined
            || self.by_rule
            || self.invocation.reach().is_some()
    }

    /// See `Invocation::announce`.
    pub fn announce(&self, call_id: &str) -> Option<crate::agent::events::EventPayload> {
        self.invocation.announce(call_id)
    }
}

pub async fn execute(checked: Checked, ctx: ToolContext) -> ToolOutcome {
    if ctx.cancel.is_cancelled() {
        return ToolOutcome::fail("cancelled before it ran");
    }
    let cancel = ctx.cancel.clone();
    let limit = ctx.max_output_bytes.saturating_add(NOTICE_ALLOWANCE);
    let running = checked.invocation.execute(ctx);
    let mut outcome = if checked.risk == ToolRisk::ReadOnly {
        tokio::select! {
            // Finished work wins over a cancellation that arrives with it.
            biased;
            outcome = running => outcome,
            () = cancel.cancelled() => ToolOutcome::fail("cancelled while running"),
        }
    } else {
        // Abandoning a write would report "cancelled" while it still happened.
        // These tools watch the token themselves and report what they did.
        running.await
    };

    // Backstop for tools that forget to bound themselves.
    for text in [&mut outcome.output, &mut outcome.error]
        .into_iter()
        .flatten()
    {
        let (bounded, cut) = truncate(text, limit);
        if cut {
            *text = bounded;
            let metadata = outcome
                .metadata
                .get_or_insert_with(|| serde_json::json!({}));
            metadata["truncated"] = true.into();
        }
    }
    outcome
}
