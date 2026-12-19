//! `spawn_subagent`: hand a bounded job to a second agent and get back a
//! summary (ARCHITECTURE.md checkpoint 5; research in docs/notes/subagents.md).
//!
//! What this version is, said plainly, because it is the toy:
//!
//! - **Blocking.** The parent waits while the child works. Claude Code and
//!   opencode run children in the background; that needs a second approval
//!   channel and a place for the child in the screen, so it comes later.
//! - **One level deep.** The child's tool set has no `spawn_subagent`, so a
//!   child cannot start a child. (opencode defaults to depth 2.)
//! - **Read-only.** The child runs in plan mode *and* is given only read
//!   tools. Two locks, so either one failing leaves the other. It is
//!   boundary 3 applied to a second loop: every call the child makes still
//!   goes through validation, permission, execute, record, with nobody to ask,
//!   so anything that would ask is refused.
//! - **The parent's model.** A profile that names its own model is refused
//!   with a message, until the provider/credential step is built.
//! - **Its own session.** The child writes `<parent>-sub-<n>`, an ordinary
//!   session log a screen can follow. The parent's log gets `subagent.start`
//!   (which profile, which session, the brief) and then the usual
//!   `tool.result`, whose text is the child's final answer.
//!
//! The model chooses a profile by name and writes the brief; it chooses
//! nothing else. Python anchor: this is `await run_agent(...)` called from
//! inside a tool function, with a fresh message list.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::find_files::FindFiles;
use super::grep::Grep;
use super::list_directory::ListDirectory;
use super::read_file::ReadFile;
use super::registry::ToolRegistry;
use super::tool::{BoxFuture, Invocation, Tool, ToolContext, ToolOutcome, ToolRisk, truncate};
use crate::agent::events::{EventPayload, StopReason};
use crate::agent::runtime::{RunConfig, Runtime};
use crate::agents::profile::{Kind, Profile};
use crate::providers::provider::LlmProvider;
use crate::security::permissions::PermissionMode;
use crate::session::EventLog;
use crate::session::store::{JsonlSession, log_path};
use std::path::PathBuf;

/// The most a report may be: it goes into the parent's context, and a long one
/// is the thing the notes warn about.
const MAX_REPORT: usize = 8_000;
/// A bounded job: a child that cannot finish in this much is told so.
const CHILD_TURNS: u32 = 15;
const CHILD_CALLS: u32 = 40;

/// What a sub-agent may use, whatever its profile asks for.
const READ_ONLY: [&str; 4] = ["find_files", "grep", "list_directory", "read_file"];

pub struct SpawnSubagent {
    provider: Arc<dyn LlmProvider>,
    /// Where sessions live; the child's log goes next to the parent's.
    sessions: PathBuf,
    parent: String,
    profiles: Vec<Profile>,
}

impl SpawnSubagent {
    /// `profiles` are the person's own, already loaded. Only native ones are
    /// kept: an external harness is launched differently.
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        sessions: PathBuf,
        parent: String,
        profiles: Vec<Profile>,
    ) -> Option<Self> {
        let profiles: Vec<Profile> = profiles
            .into_iter()
            .filter(|p| matches!(p.kind, Kind::Native { .. }))
            .collect();
        // A tool nobody can use would only cost tokens on every request.
        (!profiles.is_empty()).then_some(Self {
            provider,
            sessions,
            parent,
            profiles,
        })
    }
}

/// The tools a child gets: the read-only set, and for a profile that lists
/// `tools`, only those of them that are in it.
fn child_registry(wanted: Option<&[String]>) -> Result<ToolRegistry, String> {
    if let Some(names) = wanted {
        for name in names {
            if !READ_ONLY.contains(&name.as_str()) {
                return Err(format!(
                    "profile asks for tool \"{name}\", which a sub-agent may not have yet \
                     (read-only tools only: {})",
                    READ_ONLY.join(", ")
                ));
            }
        }
    }
    let allowed = |name: &str| wanted.is_none_or(|w| w.iter().any(|n| n == name));
    let mut registry = ToolRegistry::default();
    let all: [(&str, Arc<dyn Tool>); 4] = [
        ("find_files", Arc::new(FindFiles)),
        ("grep", Arc::new(Grep)),
        ("list_directory", Arc::new(ListDirectory)),
        ("read_file", Arc::new(ReadFile)),
    ];
    for (name, tool) in all {
        if allowed(name) {
            registry.register(tool)?;
        }
    }
    Ok(registry)
}

impl Tool for SpawnSubagent {
    fn name(&self) -> &'static str {
        "spawn_subagent"
    }

    fn description(&self) -> &'static str {
        "Hand a bounded, read-only job (explore code, find where something is, review a file) \
         to a sub-agent that starts with a fresh context and returns only a short report. Use \
         it when the answer needs many reads you do not want in your own context. Write a \
         complete brief: the sub-agent knows nothing of this conversation. It cannot edit \
         files or run commands."
    }

    // The child is read-only, so spawning is too: plan mode may use it.
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn parameters(&self) -> Value {
        let names: Vec<&str> = self.profiles.iter().map(|p| p.name.as_str()).collect();
        let listing: Vec<String> = self
            .profiles
            .iter()
            .map(|p| format!("{}: {}", p.name, p.description))
            .collect();
        json!({
            "type": "object",
            "properties": {
                "profile": {
                    "type": "string",
                    "enum": names,
                    "description": format!("Which sub-agent. {}", listing.join(" | ")),
                },
                "brief": {
                    "type": "string",
                    "description": "The whole task, written out: what to find or check, \
                                    where to look, and what form the report should take.",
                },
            },
            "required": ["profile", "brief"],
            "additionalProperties": false,
        })
    }

    fn prepare(self: Arc<Self>, args: Value) -> Result<Box<dyn Invocation>, String> {
        let text = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| format!("Invalid arguments for spawn_subagent: {key} is required"))
        };
        let (profile, brief) = (text("profile")?, text("brief")?);
        let Some(found) = self.profiles.iter().find(|p| p.name == profile).cloned() else {
            let names: Vec<&str> = self.profiles.iter().map(|p| p.name.as_str()).collect();
            return Err(format!(
                "No sub-agent profile \"{profile}\". Available: {}",
                names.join(", ")
            ));
        };
        let Kind::Native { model, tools } = &found.kind else {
            return Err("that profile runs another program, which is not started here yet".into());
        };
        if model.is_some() {
            return Err(format!(
                "profile \"{profile}\" names its own model; sub-agents run on the main \
                 agent's model until per-profile models are built"
            ));
        }
        let registry = child_registry(tools.as_deref())?;
        // Chosen now, so `announce` and `execute` agree on it.
        let session = self.next_session()?;
        Ok(Box::new(Prepared {
            tool: self,
            profile: found,
            brief,
            registry,
            session,
        }))
    }
}

impl SpawnSubagent {
    /// The first `<parent>-sub-<n>` with no log yet.
    fn next_session(&self) -> Result<String, String> {
        for n in 1..=999 {
            let id = format!("{}-sub-{n}", self.parent);
            if !log_path(&self.sessions, &id).exists() {
                return Ok(id);
            }
        }
        Err("this session has started 999 sub-agents".into())
    }
}

struct Prepared {
    tool: Arc<SpawnSubagent>,
    profile: Profile,
    brief: String,
    registry: ToolRegistry,
    session: String,
}

impl Invocation for Prepared {
    fn announce(&self, call_id: &str) -> Option<EventPayload> {
        Some(EventPayload::SubagentStart {
            call_id: call_id.to_owned(),
            session: self.session.clone(),
            profile: self.profile.name.clone(),
            brief: self.brief.clone(),
        })
    }

    fn execute(self: Box<Self>, ctx: ToolContext) -> BoxFuture<ToolOutcome> {
        Box::pin(async move { self.run(ctx).await })
    }
}

impl Prepared {
    async fn run(self, ctx: ToolContext) -> ToolOutcome {
        let mut log = match JsonlSession::create(&self.tool.sessions, &self.session) {
            Ok(log) => log,
            Err(e) => return ToolOutcome::fail(format!("cannot start the sub-agent: {e}")),
        };
        let mut config = RunConfig::new(String::new(), ctx.workspace_root.clone());
        config.mode = PermissionMode::Plan;
        config.max_turns = CHILD_TURNS;
        config.max_tool_calls = CHILD_CALLS;
        config.max_output_bytes = ctx.max_output_bytes;
        let runtime = Runtime::new(self.tool.provider.clone(), Arc::new(self.registry), config);
        // A fresh context: the profile's instructions and the brief, nothing
        // of the parent's conversation. NAIVE: they go in as the first
        // message, not as a system prompt of their own.
        let input = format!(
            "You are the \"{}\" sub-agent. {}\n\nTask from the main agent:\n{}\n\n\
             You can only read. When you are done, answer with a short report of what you \
             found, naming files and lines, and nothing else.",
            self.profile.name, self.profile.instructions, self.brief
        );
        // Nobody watches the child through this channel; a screen follows its
        // log file. The receiver is dropped at once on purpose: a receiver
        // that is kept but never read fills up, and the loop then waits on it
        // for ever (it did, in the first version of this code).
        let (render, _) = mpsc::channel(1);
        let reason = runtime
            .run(&input, &mut log, render, ctx.cancel.clone())
            .await;
        let report = log.events().iter().rev().find_map(|e| match &e.payload {
            EventPayload::AssistantMessage {
                text,
                is_final: true,
            } => Some(text.clone()),
            _ => None,
        });
        let metadata = json!({"session": self.session, "profile": self.profile.name});
        let mut outcome = match (reason, report) {
            (Ok(StopReason::FinalResponse), Some(text)) => {
                ToolOutcome::success(truncate(&text, MAX_REPORT).0)
            }
            (Ok(reason), _) => ToolOutcome::fail(format!(
                "the sub-agent stopped without an answer ({reason:?}); its work is in \
                 session {}",
                self.session
            )),
            (Err(e), _) => ToolOutcome::fail(format!("the sub-agent's log failed: {e}")),
        };
        outcome.metadata = Some(metadata);
        outcome
    }
}
