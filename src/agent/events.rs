//! The event stream.
//!
//! Everything the runtime does becomes an event. The CLI renders events, the
//! session store appends them to JSONL, and tests assert on them. Nothing else
//! prints or persists (ARCHITECTURE.md sections 15 and 16).
//!
//! Prior art: Codex CLI's `EventMsg` (`codex-rs/protocol/src/protocol.rs`) is
//! the same shape, a serde enum tagged on `type`. See `docs/notes/events.md`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::providers::provider::ImageKind;

/// One line of the session log.
///
/// `seq`, `ts` and `turn` exist for readers of the log rather than of live
/// state: after a crash `seq` says what had already happened, and `ts` with
/// `turn` say where time and tokens went. Cheap now, impossible to backfill.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Monotonic within a session, from 0. A gap means data loss.
    pub seq: u64,
    /// RFC 3339 wall clock at emit time.
    pub ts: String,
    /// Agent loop iteration. 0 for events before the loop.
    pub turn: u32,
    /// `flatten` puts the payload's fields beside `seq`, not in a nested object.
    #[serde(flatten)]
    pub payload: EventPayload,
}

/// Why a run stopped (section 6.3). Every exit from the loop must name one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The model returned no tool calls: the good ending.
    FinalResponse,
    Cancelled,
    MaxTurns,
    MaxToolCalls,
    /// The wall-clock budget ran out. Written by forge itself, with `run.open`,
    /// instead of the run being killed from outside with nothing recorded.
    TimeLimit,
    BudgetExhausted,
    PolicyBlocked,
    /// A sub-agent asked its manager a question and stopped to wait for the
    /// answer. Only a worker's run ends this way; the session can be resumed
    /// with the answer.
    NeedsInput,
    Error,
}

/// Error categories from section 18.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    ProviderAuth,
    ProviderTransient,
    MalformedToolCall,
    Validation,
    PermissionDenied,
    ToolExecution,
    Filesystem,
    Cancelled,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalChoice {
    Allow,
    /// An answer only, never in the log: there it is `Allow` with `remembered`,
    /// which says whether it could really be saved.
    AllowAlways,
    Deny,
}

/// A picture a tool returned (`session::pictures`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picture {
    /// Its name in the session's artifacts folder. Not a path, so a session
    /// that is moved keeps its pictures.
    pub file: String,
    #[serde(rename = "type")]
    pub kind: ImageKind,
    pub bytes: u64,
}

/// Where an edit landed, as the file was just before it ran. Numbers in a
/// later edit of the same file are relative to the file as it was then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditSite {
    /// The line (counting from 1) the replaced text starts on.
    pub line: u64,
    /// Up to three whole lines just above it, nearest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    /// Up to three whole lines just below the replaced text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum EventPayload {
    #[serde(rename = "run.start")]
    RunStart {
        input: String,
        cwd: String,
        /// Per run, not per session: the model may change mid-session.
        provider: String,
        model: String,
        /// The window compaction measures against, recorded so a viewer can
        /// show how full the context is. Absent when compaction is off, and in
        /// logs written before this field existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_window: Option<u64>,
        /// The permission mode the run started in ("plan", "work", ...), so a
        /// viewer can say what the agent may do without being the one that
        /// holds the setting. Absent in logs written before this field existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
        /// How hard the model was told to think, in the provider's own word.
        /// Absent when it was left to the model, and in logs written before
        /// this field existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    #[serde(rename = "run.end")]
    RunEnd { reason: StopReason },
    /// Forge's own statement, written just before `run.end`, of what the run
    /// leaves open: facts read from the log (reminders.rs `unfinished`), not
    /// the model's opinion. Never sent to the model.
    #[serde(rename = "run.open")]
    RunOpen { facts: Vec<String> },
    /// The permission mode changed while the run was going (a person asked,
    /// from the TUI). Written before the first decision that uses it, so the
    /// log says which mode every tool call was judged under. Never sent to the
    /// model.
    #[serde(rename = "mode.change")]
    ModeChange { from: String, to: String },
    /// A person named the session. The latest one wins; without one, the name
    /// is the first message of the first run (`session::name`). Written only
    /// when no worker holds the log. Never sent to the model.
    #[serde(rename = "session.rename")]
    SessionRename { name: String },
    /// A sub-agent was started for this tool call. Its work is in its own
    /// session log (`session`); this parent log holds only that it began,
    /// which profile, and the brief it was given. How it ended is the
    /// `tool.result` of `call_id`: the summary, and whether it succeeded. Never
    /// sent to the model, which already has the call and its result.
    #[serde(rename = "subagent.start")]
    SubagentStart {
        call_id: String,
        session: String,
        profile: String,
        brief: String,
        /// The worker's scope (see `security::lock`): the only files it may
        /// change, and the ones locked even inside them. In the log so a replay
        /// shows what the worker was held to. Absent in older logs.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        locked: Vec<String>,
    },

    /// Project instructions as read at the start of the session. Recorded so
    /// that replay and resume send the same bytes even if the file changed.
    #[serde(rename = "context.instructions")]
    ProjectInstructions { paths: Vec<String>, text: String },

    /// One line per available skill, as found when the session started.
    #[serde(rename = "context.skills")]
    SkillManifest { manifest: String },
    /// A late reminder, sent with one request and left out of later ones. It is
    /// recorded so a replay shows exactly what the model saw.
    #[serde(rename = "context.reminder")]
    ContextReminder { text: String },
    /// Compaction tier 1 (section 12.2): the results of these tool calls are
    /// sent as a stub from now on. The log keeps the originals.
    ///
    /// Ids, not a cutoff: which results are safe to drop is a policy that will
    /// change, and a rule applied at build time would then change what an old
    /// session sends when resumed. Recording the decision pins it, the same
    /// reason project instructions are recorded.
    #[serde(rename = "context.pruned")]
    ContextPruned { ids: Vec<String> },
    /// Compaction tier 2 (section 12.2): events before `first_kept_seq` are
    /// replaced by `summary` from now on. Nothing is deleted; pi stores its
    /// compactions the same way (`firstKeptEntryId`).
    #[serde(rename = "context.checkpoint")]
    ContextCheckpoint {
        summary: String,
        first_kept_seq: u64,
    },

    #[serde(rename = "user.message")]
    UserMessage { text: String },
    /// One streamed chunk. Live rendering only.
    #[serde(rename = "assistant.delta")]
    AssistantDelta { text: String },
    #[serde(rename = "assistant.message")]
    AssistantMessage {
        text: String,
        /// `final` is a reserved word in Rust, hence the rename.
        #[serde(rename = "final")]
        is_final: bool,
    },

    /// The model *asked* for a tool. Nothing has run (section 3.3), which is
    /// why this is not called `tool.start`.
    #[serde(rename = "tool.call")]
    ToolCall {
        id: String,
        tool: String,
        /// Untrusted model output. Deliberately left as raw JSON.
        args: Value,
    },
    /// One chunk of live output from a long-running tool.
    #[serde(rename = "tool.output")]
    ToolOutput { id: String, chunk: String },
    #[serde(rename = "tool.result")]
    ToolResult {
        id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(rename = "durationMs")]
        duration_ms: u64,
        /// Output hit the size limit and was cut.
        truncated: bool,
        /// For a successful `edit_file`: where in the file it landed, so a
        /// viewer can show real line numbers and context without reading the
        /// file (which by then may have changed again). Absent for every other
        /// tool, and in logs written before it existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        site: Option<EditSite>,
        /// Pictures that came with the text. Absent when there are none, and
        /// in logs written before they could be kept.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pictures: Vec<Picture>,
    },

    #[serde(rename = "approval.required")]
    ApprovalRequired {
        id: String,
        tool: String,
        args: Value,
        reason: String,
        /// The answer may be "always". Left out when it may not.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        can_remember: bool,
        /// What "always" covers, in words, when it is a website or an app for
        /// this session. Absent for a command, where it is the command itself.
        /// With `can_remember` left out, a plain yes covers it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        covers: Option<String>,
    },
    #[serde(rename = "approval.decision")]
    ApprovalDecision {
        id: String,
        decision: ApprovalChoice,
        /// The user chose "always allow" and policy was widened.
        remembered: bool,
    },

    /// The workspace as a tree in forge's own repository (`undo`): before the
    /// first change of a run, and at its end. Never sent to the model.
    #[serde(rename = "workspace.snapshot")]
    WorkspaceSnapshot { tree: String, end: bool },
    /// The person took back what the last run did to the files. The model is
    /// told, or it would go on from files that are no longer so.
    #[serde(rename = "workspace.undo")]
    WorkspaceUndo {
        restored: Vec<String>,
        removed: Vec<String>,
        /// The tree from just before the undo.
        was: String,
    },
    /// A background task ended (`tasks`). The model reads it as a message. Kept
    /// whole here, so that a replay needs no file of the task.
    #[serde(rename = "task.end")]
    TaskEnd {
        task: String,
        command: String,
        /// Absent when it was killed, could not start, or its runner died.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// How it ended, in words.
        outcome: String,
        duration_ms: u64,
        /// The file with all it printed.
        log: String,
        /// Its last lines.
        tail: String,
        /// The person ran it, in shell mode.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        person: bool,
    },
    /// A program of the person's ran at a fixed moment (`agent::hooks`).
    #[serde(rename = "hook.run")]
    HookRun {
        /// `PostToolUse` or `Stop`.
        on: String,
        hook: String,
        /// The call it ran after. Its text is then part of that call's result.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// The hook itself failed to do its work. Never sent to the model.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        output: String,
        duration_ms: u64,
        /// Whether the model was told. For `Stop` this means it was sent back
        /// to work, and the context builder makes a message of this event.
        told: bool,
    },

    #[serde(rename = "usage", rename_all = "camelCase")]
    Usage {
        /// The whole prompt, cached part included.
        input_tokens: u64,
        output_tokens: u64,
        /// How much of the prompt came from the provider's cache. Absent when
        /// not reported (not the same as zero). Old logs have none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_read_tokens: Option<u64>,
        /// What this response cost, worked out when it arrived so a later
        /// price change cannot rewrite history. Absent when the model has no
        /// published price (not the same as free).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        /// The request that wrote a checkpoint, not a turn of the conversation.
        /// It was paid for like any other, but its prompt says nothing about how
        /// full the context is. A field and not an event of its own, so that an
        /// older forge can still read the log.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        summary: bool,
    },
    /// `recoverable` matters: a failing test command is data for the model,
    /// not a crash.
    #[serde(rename = "error")]
    Error {
        message: String,
        category: ErrorCategory,
        recoverable: bool,
    },
}

impl EventPayload {
    /// Whether the session store writes this event.
    ///
    /// No `_` arm on purpose: adding a variant stops the build until someone
    /// decides whether it survives a restart. Deltas are dropped because the
    /// assembled message already carries their text.
    pub fn is_durable(&self) -> bool {
        match self {
            Self::AssistantDelta { .. } | Self::ToolOutput { .. } => false,
            Self::RunStart { .. }
            | Self::RunEnd { .. }
            | Self::RunOpen { .. }
            | Self::ModeChange { .. }
            | Self::SessionRename { .. }
            | Self::SubagentStart { .. }
            | Self::HookRun { .. }
            | Self::TaskEnd { .. }
            | Self::WorkspaceSnapshot { .. }
            | Self::WorkspaceUndo { .. }
            | Self::ProjectInstructions { .. }
            | Self::SkillManifest { .. }
            | Self::ContextReminder { .. }
            | Self::ContextPruned { .. }
            | Self::ContextCheckpoint { .. }
            | Self::UserMessage { .. }
            | Self::AssistantMessage { .. }
            | Self::ToolCall { .. }
            | Self::ToolResult { .. }
            | Self::ApprovalRequired { .. }
            | Self::ApprovalDecision { .. }
            | Self::Usage { .. }
            | Self::Error { .. } => true,
        }
    }
}
