//! `subagent`: hand a bounded job to a second agent and get back a
//! summary (ARCHITECTURE.md checkpoint 5; research in docs/notes/subagents.md).
//!
//! What this version is, said plainly, because it is the toy:
//!
//! - **Blocking.** The parent waits while the child works. Claude Code and
//!   opencode run children in the background; that needs a second approval
//!   channel and a place for the child in the screen, so it comes later.
//! - **One level deep.** The child's tool set has no `subagent`, so a
//!   child cannot start a child. (opencode defaults to depth 2.)
//! - **Read-only unless its profile says otherwise.** A profile may add the
//!   editing tools, held to the files the manager names. The child runs in the
//!   parent's mode. It is boundary 3 applied to a second loop: every call the
//!   child makes still goes through validation, permission, execute, record,
//!   with nobody to ask, so what only a person may allow is refused.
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

use super::ask_manager::AskManager;
use super::edit_file::EditFile;
use super::find_files::FindFiles;
use super::grep::Grep;
use super::list_directory::ListDirectory;
use super::read_file::ReadFile;
use super::write_file::WriteFile;
use super::registry::ToolRegistry;
use super::tool::{BoxFuture, Invocation, Tool, ToolContext, ToolOutcome, ToolRisk, truncate};
use crate::agent::events::{EventPayload, StopReason};
use crate::agent::instructions::Instructions;
use crate::agent::runtime::{RunConfig, Runtime};
use crate::agents::profile::{Kind, Profile};
use crate::security::lock::WriteLock;
use crate::providers::provider::LlmProvider;
use crate::session::EventLog;
use crate::session::store::{JsonlSession, log_path, read_events};
use std::path::PathBuf;

/// The most a report may be: it goes into the parent's context, and a long one
/// is the thing the notes warn about.
const MAX_REPORT: usize = 8_000;
/// A bounded job: a child that cannot finish in this much is told so.
const CHILD_TURNS: u32 = 15;
const CHILD_CALLS: u32 = 40;

/// What a sub-agent has when its profile lists no tools: only looking.
const READ_ONLY: [&str; 4] = ["find_files", "grep", "list_directory", "read_file"];
/// What a profile may add by listing it. A worker that edits is a choice made
/// in the profile file, not something a model can ask for. `bash` is not here:
/// a worker's questions are answered for it, and a command can do more than its
/// text shows. What the text does show is refused (`Checked::needs_a_person`).
/// The day `bash` is added, the person's `command_rules`, `confine` and
/// `allowed` must be handed to the worker too: today it gets none of them.
const EDITING: [&str; 2] = ["write_file", "edit_file"];

pub struct Subagent {
    provider: Arc<dyn LlmProvider>,
    /// Where sessions live; the child's log goes next to the parent's.
    sessions: PathBuf,
    parent: String,
    profiles: Vec<Profile>,
    /// The workspace a worker's file lists are resolved against, which is the
    /// parent's: a lock must be checked when the worker is started, and only
    /// the parent's workspace can say whether a path leaves it.
    workspace: PathBuf,
    /// The project's rules (`AGENTS.md`), as the parent loaded them.
    instructions: Option<Instructions>,
    /// Which profile each worker started by this process was, and the scope it
    /// was given, so a resume does not depend on reading the parent's log back.
    /// After a restart the map is empty, and the parent's log answers instead.
    started: std::sync::Mutex<std::collections::HashMap<String, (String, Lock)>>,
}

/// A worker's scope as asked for: the two lists, as the manager wrote them.
type Lock = (Vec<String>, Vec<String>);

impl Subagent {
    /// `profiles` are the person's own, already loaded. Only native ones are
    /// kept: an external harness is launched differently.
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        sessions: PathBuf,
        parent: String,
        profiles: Vec<Profile>,
        workspace: PathBuf,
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
            workspace,
            instructions: None,
            started: Default::default(),
        })
    }

    /// The project's rules, for every worker. The parent's copy and not a fresh
    /// read, so that a worker started after `AGENTS.md` was edited does not
    /// follow other rules than its manager.
    pub fn with_instructions(mut self, instructions: Option<Instructions>) -> Self {
        self.instructions = instructions;
        self
    }
}

/// The tools a child gets: the read-only set, and for a profile that lists
/// `tools`, only those of them that are in it.
fn child_registry(wanted: Option<&[String]>) -> Result<ToolRegistry, String> {
    if let Some(names) = wanted {
        for name in names {
            if !READ_ONLY.contains(&name.as_str()) && !EDITING.contains(&name.as_str()) {
                return Err(format!(
                    "profile asks for tool \"{name}\", which a sub-agent may not have yet \
                     (it may have: {}, {})",
                    READ_ONLY.join(", "),
                    EDITING.join(", ")
                ));
            }
        }
    }
    let allowed = |name: &str| wanted.is_none_or(|w| w.iter().any(|n| n == name));
    let mut registry = ToolRegistry::default();
    let all: [(&str, Arc<dyn Tool>, bool); 6] = [
        ("find_files", Arc::new(FindFiles), true),
        ("grep", Arc::new(Grep), true),
        ("list_directory", Arc::new(ListDirectory), true),
        ("read_file", Arc::new(ReadFile), true),
        // Only when the profile names them: `None` means the read-only set.
        ("write_file", Arc::new(WriteFile), false),
        ("edit_file", Arc::new(EditFile), false),
    ];
    for (name, tool, by_default) in all {
        let listed = wanted.is_some_and(|w| w.iter().any(|n| n == name));
        if (wanted.is_none() && by_default) || (wanted.is_some() && listed && allowed(name)) {
            registry.register(tool)?;
        }
    }
    // Whatever the profile lists, a worker can always ask.
    registry.register(Arc::new(AskManager))?;
    Ok(registry)
}

impl Tool for Subagent {
    fn name(&self) -> &'static str {
        "subagent"
    }

    fn description(&self) -> &'static str {
        "Hand a bounded job (explore code, find where something is, review a file, or change \
         the files its profile allows) to a sub-agent that starts with a fresh context and \
         returns only a short report. Use it only when the user asks or a skill says to: a \
         sub-agent costs a second context, so do not start one on your own for work you can do \
         yourself. Write a complete brief: the sub-agent knows nothing of this \
         conversation. A sub-agent that can edit must be given `files`, the only paths it may \
         change, and may be given `locked`, paths it may not change even inside those (the \
         test it must make pass). It cannot run commands, and it is never allowed more than \
         you are (in plan mode it cannot edit). If a sub-agent comes back with a question, answer it yourself \
         if you can, or ask the user, then call this again with `resume` (its session) and \
         `answer` to let it go on."
    }

    // NAIVE: spawning is called read-only so plan mode may use it, even though
    // a worker with editing tools in work or auto mode can change files, its
    // questions answered for it. In plan mode the worker is in plan mode too,
    // so it changes nothing there. A per-call risk (a profile's tools decide)
    // would make the manager ask once per delegation in work mode.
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
                "files": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "For a sub-agent that edits: the only files or folders it \
                                    may change, relative to the workspace. Enforced: a write \
                                    anywhere else is refused.",
                },
                "locked": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Files or folders it may not change, even inside `files`. \
                                    Put the test it must make pass here. Enforced.",
                },
                "resume": {
                    "type": "string",
                    "description": "Instead of profile and brief: the session of a sub-agent \
                                    that stopped with a question, to run again.",
                },
                "answer": {
                    "type": "string",
                    "description": "With resume: the answer to its question.",
                },
            },
            "required": [],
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
                .ok_or_else(|| format!("Invalid arguments for subagent: {key} is required"))
        };
        if args.get("resume").is_some() {
            return self.prepare_resume(&text("resume")?, &text("answer")?);
        }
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
        let list = |key: &str| -> Result<Vec<String>, String> {
            match args.get(key) {
                None | Some(Value::Null) => Ok(Vec::new()),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|i| i.as_str().map(str::to_owned))
                    .collect::<Option<_>>()
                    .ok_or_else(|| format!("{key} must be a list of paths")),
                Some(_) => Err(format!("{key} must be a list of paths")),
            }
        };
        let (files, locked) = (list("files")?, list("locked")?);
        // A worker that can edit with no scope may change anything in the
        // workspace, which is what the lock exists to prevent. The manager
        // names the files, so a forgotten list is an error, not a default.
        let edits = EDITING.iter().any(|n| registry.get(n).is_some());
        if edits && files.is_empty() {
            return Err(format!(
                "profile \"{profile}\" can edit files, so say which: put the only paths it \
                 may change in `files`"
            ));
        }
        // Checked now, so a bad list fails before any worker or log exists.
        WriteLock::new(&self.workspace, &files, &locked)?;
        // Chosen now, so `announce` and `execute` agree on it.
        let session = self.next_session()?;
        self.started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session.clone(), (found.name.clone(), (files.clone(), locked.clone())));
        Ok(Box::new(Prepared {
            tool: self,
            profile: found,
            brief,
            registry,
            session,
            answer: None,
            files,
            locked,
        }))
    }
}

impl Subagent {
    /// Run a worker that stopped on a question again, with the answer. Only a
    /// session of this parent, and only one whose last run ended on a
    /// question: anything else is refused, so `resume` cannot be used to
    /// restart finished work or to reach another session's log.
    fn prepare_resume(
        self: Arc<Self>,
        session: &str,
        answer: &str,
    ) -> Result<Box<dyn Invocation>, String> {
        let own = format!("{}-sub-", self.parent);
        let ours = session
            .strip_prefix(&own)
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        if !ours {
            return Err(format!(
                "\"{session}\" is not one of this session's sub-agents (they are named \
                 {own}<number>)"
            ));
        }
        let child = read_events(&log_path(&self.sessions, session))
            .map_err(|_| format!("no sub-agent session \"{session}\""))?;
        let paused = child.iter().rev().find_map(|e| match &e.payload {
            EventPayload::RunEnd { reason } => Some(*reason),
            _ => None,
        }) == Some(StopReason::NeedsInput);
        if !paused {
            return Err(format!(
                "sub-agent {session} is not waiting for an answer; only one that stopped with a \
                 question can be resumed"
            ));
        }
        // Which profile it was: the parent's log says, next to the session.
        let remembered = self
            .started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session)
            .cloned();
        // The lock is part of what it was started as: a resume that dropped it
        // would be a way round it. Both come from this process's memory, or,
        // after a restart, from the parent's log (the first `subagent.start`
        // of the session is the one that carries the scope the manager chose).
        let (name, (files, locked)) = remembered
            .or_else(|| {
                read_events(&log_path(&self.sessions, &self.parent))
                    .ok()
                    .and_then(|events| {
                        events.into_iter().find_map(|e| match e.payload {
                            EventPayload::SubagentStart {
                                session: s,
                                profile,
                                files,
                                locked,
                                ..
                            } if s == session => Some((profile, (files, locked))),
                            _ => None,
                        })
                    })
            })
            .ok_or_else(|| format!("cannot tell which profile {session} was"))?;
        let found = self
            .profiles
            .iter()
            .find(|p| p.name == name)
            .cloned()
            .ok_or_else(|| format!("the profile \"{name}\" is no longer defined"))?;
        let Kind::Native { tools, .. } = &found.kind else {
            return Err("that profile runs another program".into());
        };
        let registry = child_registry(tools.as_deref())?;
        let brief = String::new();
        Ok(Box::new(Prepared {
            tool: self,
            profile: found,
            brief,
            registry,
            session: session.to_owned(),
            answer: Some(answer.to_owned()),
            files,
            locked,
        }))
    }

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
    tool: Arc<Subagent>,
    profile: Profile,
    brief: String,
    registry: ToolRegistry,
    session: String,
    /// Set when this runs a paused worker again: the manager's answer.
    answer: Option<String>,
    /// The scope the worker was started with (see `security::lock`).
    files: Vec<String>,
    locked: Vec<String>,
}

impl Invocation for Prepared {
    fn announce(&self, call_id: &str) -> Option<EventPayload> {
        Some(EventPayload::SubagentStart {
            call_id: call_id.to_owned(),
            session: self.session.clone(),
            profile: self.profile.name.clone(),
            brief: self.brief.clone(),
            files: self.files.clone(),
            locked: self.locked.clone(),
        })
    }

    fn execute(self: Box<Self>, ctx: ToolContext) -> BoxFuture<ToolOutcome> {
        Box::pin(async move { self.run(ctx).await })
    }
}

/// The question a worker stopped on: the `ask_manager` call's own text.
fn asked(log: &JsonlSession) -> Option<String> {
    log.events().iter().rev().find_map(|e| match &e.payload {
        EventPayload::ToolCall { tool, args, .. } if tool == "ask_manager" => args
            .get("question")
            .and_then(|q| q.as_str())
            .map(|q| truncate(q, MAX_REPORT).0),
        _ => None,
    })
}

impl Prepared {
    async fn run(self, ctx: ToolContext) -> ToolOutcome {
        let opened = match &self.answer {
            Some(_) => JsonlSession::open(&self.tool.sessions, &self.session),
            None => JsonlSession::create(&self.tool.sessions, &self.session),
        };
        let mut log = match opened {
            Ok(log) => log,
            Err(e) => return ToolOutcome::fail(format!("cannot start the sub-agent: {e}")),
        };
        let mut config = RunConfig::new(String::new(), ctx.workspace_root.clone());
        // The manager's own mode, as it is now: a worker is never more
        // permitted than the agent that started it. In plan mode it cannot
        // edit even if its profile lists the tools. Its questions are
        // answered for it (allowed, or refused if it takes a person), and the log
        // says so; nobody can be asked in the middle of a call.
        config.mode = ctx.mode;
        config.auto_allow = true;
        // `config.snapshots` stays empty: the agent that started this one has
        // stored the workspace already, and its undo covers both.
        // `config.hooks` stays empty: the person's checks run for the agent they
        // talk to, once, not again for each worker's part of the job.
        config.instructions = self.tool.instructions.clone();
        config.max_turns = CHILD_TURNS;
        config.max_tool_calls = CHILD_CALLS;
        config.max_output_bytes = ctx.max_output_bytes;
        // Checked once more here, against the workspace the run really has.
        // It was valid when the worker was prepared; a path may have turned
        // into a link since. An empty scope is no lock at all (a reader).
        match WriteLock::new(&ctx.workspace_root, &self.files, &self.locked) {
            Ok(lock) if !lock.is_empty() => config.write_lock = Some(Arc::new(lock)),
            Ok(_) => {}
            Err(e) => return ToolOutcome::fail(format!("cannot start the sub-agent: {e}")),
        }
        let edits = EDITING.iter().any(|n| self.registry.get(n).is_some());
        let runtime = Runtime::new(self.tool.provider.clone(), Arc::new(self.registry), config);
        // A fresh context: the project's rules, the profile's instructions and
        // the brief, nothing of the parent's conversation. NAIVE: the last two
        // go in as the first message, not as a system prompt of their own.
        // Resumed: the log already holds its history, so the answer is all
        // that is new. The runtime reads the whole log as the conversation.
        let input = if let Some(answer) = &self.answer {
            format!(
                "The manager's answer to your question:\n{answer}\n\nGo on with the task, and \
                 finish with the short report."
            )
        } else {
            format!(
            "You are the \"{}\" sub-agent. {}\n\nTask from the main agent:\n{}\n\n\
             {} When you are done, answer with a short report of what you found or changed, \
             naming files and lines, and nothing else. If you cannot go on without a \
             decision or a fact the code does not hold, call ask_manager once with one \
             specific question, instead of guessing.",
                self.profile.name,
                self.profile.instructions,
                self.brief,
                // The lock holds the worker to its files; this tells it so, so
                // it does not find out by being refused.
                if edits {
                    "You may change only the files you were given, and nothing locked."
                } else {
                    "You can only read."
                }
            )
        };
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
        // Stopped to ask: the question is the result, with where to resume.
        let question = (matches!(reason, Ok(StopReason::NeedsInput)))
            .then(|| asked(&log))
            .flatten();
        // After the worker's words, so the manager reads the claim and the
        // record together. Cut-off reports are cut before this is added.
        let record = crate::agent::report::facts(log.events());
        let mut outcome = match (reason, report) {
            (Ok(StopReason::NeedsInput), _) => ToolOutcome::success(format!(
                "sub-agent {} needs an answer before it can go on:\n{}\nAnswer it yourself if \
                 you can, or ask the user in your reply. Then call subagent with \
                 resume \"{}\" and your answer to let it go on.",
                self.session,
                question.unwrap_or_else(|| "(no question was recorded)".into()),
                self.session,
            ) + &format!("\n\n{record}")),
            (Ok(StopReason::FinalResponse), Some(text)) => {
                ToolOutcome::success(format!("{}\n\n{record}", truncate(&text, MAX_REPORT).0))
            }
            (Ok(reason), _) => ToolOutcome::fail(format!(
                "the sub-agent stopped without an answer ({reason:?}); its work is in \
                 session {}\n\n{record}",
                self.session
            )),
            (Err(e), _) => ToolOutcome::fail(format!("the sub-agent's log failed: {e}")),
        };
        outcome.metadata = Some(metadata);
        outcome
    }
}
