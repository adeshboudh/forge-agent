//! The agent loop (ARCHITECTURE.md section 6): build context, call the model,
//! run the approved tools, append results, repeat.
//!
//! The loop knows no vendor and prints nothing. It writes each event to the
//! log first and only then offers it to whoever is rendering.

use super::hooks::{Hook, HookOutcome, Hooks, after_call};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::{self, error::TrySendError};
use tokio_util::sync::CancellationToken;

use super::compaction::{
    Compaction, CompactionConfig, Leaving, plan_compaction, plan_picture_prune,
};
use super::context::build_messages_with;
use super::events::{ApprovalChoice, ErrorCategory, Event, EventPayload, StopReason};
use super::inbox::Inbox;
use super::instructions::Instructions;
use super::reminders::{Budget, reminder, stale_check, tampered, unfinished};
use super::summary::write_checkpoint;
use crate::providers::pricing::PriceBook;
use crate::providers::provider::{
    LlmProvider, ModelRequest, ModelResponse, ModelStopReason, ModelToolCall, ModelUsage,
    ProviderError,
};
use crate::security::allow::Allowed;
use crate::security::commands::CommandRules;
use crate::security::confine::Confine;
use crate::security::permissions::{
    ApprovalRequest, Approver, DenyAll, LiveMode, PermissionDecision, PermissionMode,
};
use crate::session::pictures;
use crate::session::repair::answer_dangling_calls;
use crate::session::{EventLog, SessionError};
use crate::undo::Snapshots;
use crate::tasks::{self, Tasks};
use crate::tools::dispatcher::{Checked, Remember, check, execute};
use crate::tools::registry::ToolRegistry;
use crate::tools::tool::{PICTURES, ToolContext, ToolOutcome, ToolRisk};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stored {
    NotYet,
    Yes,
    No,
}

/// A check the model cannot satisfy must not keep it working for ever. Claude
/// Code stops after eight in a row; each round here can cost many turns.
const MAX_SENT_BACK: u32 = 3;

#[derive(Debug, Clone)]
pub struct RunConfig {
    pub model: String,
    pub workspace_root: PathBuf,
    /// Hard caps: an accidental endless tool loop must be impossible.
    /// NAIVE: no token or cost budget yet.
    pub max_turns: u32,
    /// Where the model is made to stop working and report, counted in turns
    /// from the end: on that one turn no tools are offered, so the reply is a
    /// final answer, and the finish gate can still send it back to work with
    /// turns to spare. 0 turns it off.
    pub wrap_up_turns: u32,
    /// Wall-clock budget for one run. When it is spent the run is cancelled
    /// from inside, the tool that was running included, and ends in
    /// `StopReason::TimeLimit` with `run.open` written. `None`: no limit.
    /// NAIVE: counted from the start of `run`, not of the session, and a
    /// model reply already streaming is cut rather than finished.
    pub time_limit: Option<std::time::Duration>,
    pub max_tool_calls: u32,
    pub max_output_bytes: usize,
    /// Loaded by whoever starts the session. Only the session's first is used.
    pub instructions: Option<Instructions>,
    /// One line per skill, for the system prompt. Only the first is used.
    pub skill_manifest: Option<String>,
    pub mode: PermissionMode,
    /// The person's own `bash` rules, on top of the mode. Only ever stricter.
    pub command_rules: CommandRules,
    /// Commands they always allow in this folder, and where a new one is saved.
    /// `None`: "always" is not offered.
    pub allowed: Option<Arc<Allowed>>,
    /// Limits the system puts on every command (see `security::confine`).
    pub confine: Option<Arc<Confine>>,
    /// Stores the workspace before a run changes it. `None`: no undo.
    pub snapshots: Option<Arc<Snapshots>>,
    /// The person's own programs, run at fixed moments.
    pub hooks: Hooks,
    /// Where full command output is saved. Without it the cut part is lost.
    pub artifacts_dir: Option<PathBuf>,
    /// The background tasks of this session. `None`: there can be none.
    pub tasks: Option<Tasks>,
    /// Nobody typed anything: the run is there because a task ended, and its
    /// `task.end` takes the place of the message.
    pub woken: bool,
    /// `None` sends the whole history however long it grows.
    pub compaction: Option<CompactionConfig>,
    /// A worker's setting: a call the mode would ask about is allowed, and
    /// logged as allowed, because there is nobody to ask. What only a person
    /// may allow is refused instead (`Checked::needs_a_person`). The mode still
    /// forbids what it forbids (plan mode writes nothing); this only answers
    /// the questions. Never on for the agent a person is talking to.
    pub auto_allow: bool,
    /// A worker's scope: the files it may change (see `security::lock`). Every
    /// write tool call in this run is held to it.
    pub write_lock: Option<std::sync::Arc<crate::security::lock::WriteLock>>,
}

impl RunConfig {
    pub fn new(model: impl Into<String>, workspace_root: PathBuf) -> Self {
        Self {
            model: model.into(),
            workspace_root,
            max_turns: 30,
            wrap_up_turns: 3,
            time_limit: None,
            max_tool_calls: 100,
            max_output_bytes: 20_000,
            instructions: None,
            skill_manifest: None,
            mode: PermissionMode::default(),
            command_rules: CommandRules::default(),
            allowed: None,
            confine: None,
            snapshots: None,
            hooks: Hooks::default(),
            artifacts_dir: None,
            tasks: None,
            woken: false,
            compaction: None,
            auto_allow: false,
            write_lock: None,
        }
    }
}

pub struct Runtime {
    provider: Arc<dyn LlmProvider>,
    registry: Arc<ToolRegistry>,
    approver: Arc<dyn Approver>,
    inbox: Inbox,
    /// Prices for working out what each response cost. Without it `costUsd`
    /// is left out. It only reads: fetching is somebody else's job.
    pricing: Option<Arc<PriceBook>>,
    /// A mode asked for while running; see `mode()`.
    live_mode: Option<LiveMode>,
    pub config: RunConfig,
}

/// Stops the timer task when the run ends, however it ends.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Records an event, then passes it to the renderer.
struct Emitter<'a, L: EventLog> {
    log: &'a mut L,
    render: mpsc::Sender<Event>,
    cancel: CancellationToken,
}

impl<L: EventLog> Emitter<'_, L> {
    async fn emit(&mut self, turn: u32, payload: EventPayload) -> Result<(), SessionError> {
        let event = self.log.append(turn, payload)?;
        // A full channel makes the loop wait, so the renderer misses nothing.
        // Cancellation ends the wait, and the log still has the event. A closed
        // channel means nobody is watching, which is fine.
        if let Err(TrySendError::Full(event)) = self.render.try_send(event) {
            tokio::select! {
                biased;
                _ = self.render.send(event) => {}
                () = self.cancel.cancelled() => {}
            }
        }
        Ok(())
    }
}

impl Runtime {
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        registry: Arc<ToolRegistry>,
        config: RunConfig,
    ) -> Self {
        Self {
            provider,
            registry,
            approver: Arc::new(DenyAll),
            inbox: Inbox::default(),
            pricing: None,
            live_mode: None,
            config,
        }
    }

    /// Where messages sent to the running session wait for the loop. Without
    /// one, nothing ever arrives.
    pub fn with_inbox(mut self, inbox: Inbox) -> Self {
        self.inbox = inbox;
        self
    }

    /// Let a person change the permission mode while the run goes on.
    pub fn with_live_mode(mut self, live: LiveMode) -> Self {
        self.live_mode = Some(live);
        self
    }

    /// The mode to judge the next call by: what somebody asked for since the
    /// run began, else the one it started in. Read at each check, never
    /// cached, so a change applies to the very next call.
    fn mode(&self) -> PermissionMode {
        self.live_mode
            .as_ref()
            .and_then(LiveMode::get)
            .unwrap_or(self.config.mode)
    }

    /// Write `mode.change` if the mode is not the one the log last said, so
    /// every decision after it is judged under a mode the log names.
    async fn note_mode<L: EventLog>(
        &self,
        out: &mut Emitter<'_, L>,
        turn: u32,
        logged: &mut PermissionMode,
    ) -> Result<(), SessionError> {
        let now = self.mode();
        if now != *logged {
            let change = EventPayload::ModeChange {
                from: logged.label().into(),
                to: now.label().into(),
            };
            out.emit(turn, change).await?;
            *logged = now;
        }
        Ok(())
    }

    pub fn with_pricing(mut self, book: Arc<PriceBook>) -> Self {
        self.pricing = Some(book);
        self
    }

    /// Without one, anything that needs approval is refused.
    pub fn with_approver(mut self, approver: Arc<dyn Approver>) -> Self {
        self.approver = approver;
        self
    }

    /// The model for the next request: the provider's own choice when it has
    /// one, else what the run was configured with. Read each time, because
    /// `/connect` can change it between turns.
    fn model(&self) -> String {
        self.provider
            .model()
            .unwrap_or_else(|| self.config.model.clone())
    }

    /// The running background tasks, a line each for the reminder. This is how
    /// the model still knows of them after the history was summarized.
    fn running_tasks(&self) -> Vec<String> {
        let running = self.config.tasks.iter().flat_map(Tasks::list).filter(|t| t.is_running() && !t.is_attached());
        running
            .map(|t| {
                format!("- {} `{}`, for {}, output: {}", t.id, t.spec.command, tasks::words(t.took()), t.log().display())
            })
            .collect()
    }

    /// How compaction is set up for this run. What the run was configured
    /// with wins (`--context-window`). Otherwise the model's own window from
    /// models.dev, looked up each run, because `/model` can change the model.
    /// With neither, nothing: forge does not guess a window.
    fn compaction(&self) -> Option<CompactionConfig> {
        self.config.compaction.or_else(|| {
            let book = self.pricing.as_ref()?;
            let window = book.window(self.provider.id(), &self.model())?;
            Some(CompactionConfig::new(window))
        })
    }

    /// Run one user turn to a stopping condition. `Err` only when the log
    /// itself fails; every other problem is recorded and ends in a reason.
    pub async fn run<L: EventLog>(
        &self,
        input: &str,
        log: &mut L,
        render: mpsc::Sender<Event>,
        cancel: CancellationToken,
    ) -> Result<StopReason, SessionError> {
        // A child, so the timer below can cancel this run without cancelling
        // whoever started it; their cancel still reaches us through it.
        let cancel = cancel.child_token();
        let started_at = Instant::now();
        let timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _timer = self.config.time_limit.map(|limit| {
            let (token, flag) = (cancel.clone(), timed_out.clone());
            AbortOnDrop(tokio::spawn(async move {
                tokio::select! {
                    () = tokio::time::sleep(limit) => {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        token.cancel();
                    }
                    () = token.cancelled() => {}
                }
            }))
        });
        let mut out = Emitter {
            log,
            render,
            cancel: cancel.clone(),
        };
        let compaction = self.compaction();
        let start = EventPayload::RunStart {
            input: input.into(),
            cwd: self.config.workspace_root.display().to_string(),
            provider: self.provider.id().into(),
            model: self.model(),
            context_window: compaction.as_ref().map(|c| c.context_window),
            mode: Some(self.mode().label().into()),
            effort: self.provider.effort(),
        };
        out.emit(0, start).await?;
        // A log a dead process left behind may end in calls with no result.
        // Answer them before anything else, so the history is valid to send.
        for (turn, payload) in answer_dangling_calls(out.log.events()) {
            out.emit(turn, payload).await?;
        }
        let recorded = out
            .log
            .events()
            .iter()
            .any(|e| matches!(e.payload, EventPayload::ProjectInstructions { .. }));
        if let Some(found) = self.config.instructions.clone()
            && !recorded
        {
            let event = EventPayload::ProjectInstructions {
                paths: found.paths,
                text: found.text,
            };
            out.emit(0, event).await?;
        }
        let recorded = out
            .log
            .events()
            .iter()
            .any(|e| matches!(e.payload, EventPayload::SkillManifest { .. }));
        if let Some(manifest) = self.config.skill_manifest.clone()
            && !recorded
        {
            out.emit(0, EventPayload::SkillManifest { manifest })
                .await?;
        }
        if !self.config.woken {
            out.emit(0, EventPayload::UserMessage { text: input.into() })
                .await?;
        }

        let mut turn = 0;
        let mut calls_made = 0;
        let mut logged_mode = self.mode();
        // The finish gate speaks once per run, as Claude Code's Stop hook does
        // once `stop_hook_active` is set: a gate that blocked again would trap
        // a model that cannot satisfy it.
        let mut gated = false;
        let mut gate_note: Option<String> = None;
        let mut leaving = Leaving::default();
        // What the snapshot before this run's first change came to.
        let mut stored = Stored::NotYet;
        // How often `Stop` hooks sent the model back, and which still fail.
        let mut sent_back = 0;
        let mut failing: Vec<String> = Vec::new();
        let reason = loop {
            if cancel.is_cancelled() {
                break StopReason::Cancelled;
            }
            if turn >= self.config.max_turns {
                break StopReason::MaxTurns;
            }
            turn += 1;

            // Both before the reminder: the builder only sends a reminder that
            // is the last event. Pictures first, since they need no window,
            // and once some are gone the last measurement no longer counts.
            let ids = leaving.step(out.log.events(), turn);
            if !ids.is_empty() {
                out.emit(turn, EventPayload::ContextPruned { ids }).await?;
            }
            let ids = plan_picture_prune(out.log.events());
            if !ids.is_empty() {
                out.emit(turn, EventPayload::ContextPruned { ids }).await?;
            }
            if let Some(compaction) = &compaction {
                match plan_compaction(out.log.events(), compaction) {
                    Some(Compaction::Prune(ids)) => {
                        out.emit(turn, EventPayload::ContextPruned { ids }).await?;
                    }
                    Some(Compaction::Checkpoint(first_kept_seq)) => {
                        let written = write_checkpoint(
                            self.provider.as_ref(),
                            &self.model(),
                            out.log.events(),
                            first_kept_seq,
                            cancel.clone(),
                        )
                        .await;
                        if let Some(usage) = written.usage {
                            out.emit(turn, self.used(usage, true)).await?;
                        }
                        match written.text {
                            Ok(summary) => {
                                let event = EventPayload::ContextCheckpoint {
                                    summary,
                                    first_kept_seq,
                                };
                                out.emit(turn, event).await?;
                            }
                            // The next request is asked for next, and sees the
                            // cancellation at once.
                            Err(ProviderError::Cancelled) => {}
                            // Carry on unsummarized: the run may still finish,
                            // and a request that really overflows fails with
                            // its own, clearer error.
                            Err(error) => {
                                let message = format!("could not summarize: {error}");
                                let category = error_category(&error);
                                out.emit(
                                    turn,
                                    EventPayload::Error {
                                        message,
                                        category,
                                        recoverable: true,
                                    },
                                )
                                .await?;
                            }
                        }
                    }
                    None => {}
                }
            }

            // After compaction (which measures the history as it stands) and
            // before the reminder (the builder only sends a reminder that is the
            // last event). Never inside a tool batch: every call must be answered
            // before anything else follows it.
            let mut told = false;
            if let Some(tasks) = &self.config.tasks {
                for task in tasks::untold(tasks.list(), out.log.events()) {
                    out.emit(turn, tasks::end_event(&task)).await?;
                    told = true;
                }
            }
            // Another run was faster. There is nothing new, so nothing to ask.
            if self.config.woken && turn == 1 && !told && self.inbox.is_empty() {
                break StopReason::FinalResponse;
            }
            for text in self.inbox.drain() {
                out.emit(turn, EventPayload::UserMessage { text }).await?;
            }

            self.note_mode(&mut out, turn, &mut logged_mode).await?;
            let turns_left = self.config.max_turns - turn + 1;
            // One turn, never the first: tools are withheld so the model must
            // answer. If work is open, the gate (below) then has turns left
            // to send it back, which a run that used every turn never had.
            let wrap_up = self.config.wrap_up_turns > 0
                && turn > 1
                && turns_left == self.config.wrap_up_turns;
            let budget = Budget {
                turns_left,
                turns_total: self.config.max_turns,
                time: self
                    .config
                    .time_limit
                    .map(|total| (total.saturating_sub(started_at.elapsed()), total)),
                wrap_up,
                calls_left: self.config.max_tool_calls.saturating_sub(calls_made),
                unfinished: gate_note.take(),
                tasks: self.running_tasks(),
                // Not on the turn whose reply is the report itself.
                leaving: if wrap_up { None } else { leaving.note() },
            };
            if let Some(text) = reminder(out.log.events(), self.mode(), &budget) {
                out.emit(turn, EventPayload::ContextReminder { text })
                    .await?;
            }
            let response = match self.ask_model(turn, !wrap_up, &mut out, &cancel).await? {
                Ok(response) => response,
                Err(ProviderError::Cancelled) => break StopReason::Cancelled,
                Err(error) => {
                    let category = error_category(&error);
                    out.emit(turn, failure(error.to_string(), category)).await?;
                    break StopReason::Error;
                }
            };
            if let Some(usage) = response.usage {
                out.emit(turn, self.used(usage, false)).await?;
            }

            // A reply cut off mid-way may carry half-written arguments.
            let cut_off = response.stop_reason == ModelStopReason::MaxTokens;
            let unusable = matches!(
                response.stop_reason,
                ModelStopReason::ContentFilter | ModelStopReason::Error
            ) || (cut_off && response.tool_calls.is_empty());
            let done = response.tool_calls.is_empty() && !unusable;

            if done || !response.text.is_empty() {
                let message = EventPayload::AssistantMessage {
                    text: response.text,
                    is_final: done,
                };
                out.emit(turn, message).await?;
            }
            // A message that arrived while the model was giving its answer would
            // otherwise be lost; it starts another turn (pi and Codex do the same).
            if done && self.inbox.is_empty() {
                // NAIVE: with no turn left there is nobody to ask, so the run
                // ends as it was. Forge should then say what is open itself.
                let facts = unfinished(out.log.events());
                let may_ask = !gated
                    && self.mode() != PermissionMode::Plan
                    && turn < self.config.max_turns
                    && !facts.is_empty();
                if !may_ask {
                    let may_send =
                        sent_back < MAX_SENT_BACK && turn < self.config.max_turns;
                    failing = self.run_stop_hooks(turn, may_send, &mut out, &cancel).await?;
                    if cancel.is_cancelled() {
                        break StopReason::Cancelled;
                    }
                    if may_send && !failing.is_empty() {
                        sent_back += 1;
                        continue;
                    }
                    // Someone may have written while the hooks ran.
                    if !self.inbox.is_empty() && turn < self.config.max_turns {
                        continue;
                    }
                    break StopReason::FinalResponse;
                }
                gated = true;
                gate_note = Some(format!(
                    "You gave a final answer, but: {} Finish the work, or say plainly in \
                     your answer what is not done.",
                    facts.join(" ")
                ));
                continue;
            }
            if done {
                continue;
            }
            if unusable {
                let message = format!("unusable model reply: {:?}", response.stop_reason);
                out.emit(turn, failure(message, ErrorCategory::Internal))
                    .await?;
                break StopReason::Error;
            }

            let mut over_limit = false;
            // A worker's `ask_manager` call: after this batch the run stops.
            let mut paused = false;
            for call in response.tool_calls {
                let requested = EventPayload::ToolCall {
                    id: call.id.clone(),
                    tool: call.name.clone(),
                    args: call.args.clone(),
                };
                out.emit(turn, requested).await?;

                // Refused calls still get a result, so none is left unanswered.
                let started = Instant::now();
                let mut outcome = if cut_off {
                    ToolOutcome::fail("not run: the reply was cut off, so send the call again")
                } else if calls_made >= self.config.max_tool_calls {
                    over_limit = true;
                    ToolOutcome::fail("not run: tool call limit reached")
                } else {
                    calls_made += 1;
                    // A change asked for during the model's reply applies to
                    // this call, and the log says so before the decision.
                    self.note_mode(&mut out, turn, &mut logged_mode).await?;
                    match check(
                        &self.registry,
                        self.mode(),
                        &self.config.command_rules,
                        self.config.confine.as_deref(),
                        self.config.allowed.as_deref(),
                        &call,
                    ) {
                        Err(refused) => refused,
                        // Needs the log, which a tool cannot see.
                        Ok(_)
                            if call.name == "todo_write"
                                && let Some(why) = stale_check(out.log.events(), &call.args) =>
                        {
                            ToolOutcome::fail(why)
                        }
                        Ok(_)
                            if call.name == "todo_write"
                                && let Some(why) = tampered(out.log.events(), &call.args) =>
                        {
                            ToolOutcome::fail(why)
                        }
                        Ok(checked) => self.permit(checked, &call, turn, &mut stored, &mut out, &cancel).await?,
                    }
                };
                paused |= outcome
                    .metadata
                    .as_ref()
                    .is_some_and(|m| m.get(crate::tools::ask_manager::PAUSE).is_some());
                // The tool's own time, without the hooks'.
                let took = started.elapsed();
                self.run_tool_hooks(&call, &mut outcome, turn, &mut out, &cancel)
                    .await?;
                out.emit(turn, result(call.id, outcome, took)).await?;
            }
            if cancel.is_cancelled() {
                break StopReason::Cancelled;
            }
            // Every call in the batch has its result in the log, so the
            // session can be run again from here with the answer.
            if paused {
                break StopReason::NeedsInput;
            }
            if over_limit {
                break StopReason::MaxToolCalls;
            }
        };

        let reason = if reason == StopReason::Cancelled
            && timed_out.load(std::sync::atomic::Ordering::SeqCst)
        {
            StopReason::TimeLimit
        } else {
            reason
        };
        // Said by forge, not the model: a model that ran out of turns, or
        // argued past the gate, cannot be trusted to list what it left undone.
        // Not for a cancelled or failed run, where the person already knows.
        if matches!(
            reason,
            StopReason::FinalResponse
                | StopReason::MaxTurns
                | StopReason::MaxToolCalls
                | StopReason::TimeLimit
        ) && self.mode() != PermissionMode::Plan
        {
            let mut facts = unfinished(out.log.events());
            facts.extend(
                failing
                    .iter()
                    .map(|hook| format!("Your check `{hook}` failed when it last ran.")),
            );
            if !facts.is_empty() {
                out.emit(turn, EventPayload::RunOpen { facts }).await?;
            }
        }
        // Also after a cancellation: that is when undo is wanted most.
        if stored == Stored::Yes {
            self.snapshot(turn, true, &mut out).await?;
        }
        out.emit(turn, EventPayload::RunEnd { reason }).await?;
        Ok(reason)
    }

    /// Without a snapshot the run goes on, and the person hears that there is
    /// no undo. Stopping would make a convenience into a way to fail.
    async fn snapshot<L: EventLog>(
        &self,
        turn: u32,
        end: bool,
        out: &mut Emitter<'_, L>,
    ) -> Result<Stored, SessionError> {
        let Some(snapshots) = &self.config.snapshots else {
            return Ok(Stored::No);
        };
        match snapshots.take().await {
            Ok(tree) => {
                out.emit(turn, EventPayload::WorkspaceSnapshot { tree, end })
                    .await?;
                Ok(Stored::Yes)
            }
            Err(why) => {
                let what = if end { "the end of" } else { "" };
                let event = EventPayload::Error {
                    message: format!("no undo for {what} this run: {why}").replace("  ", " "),
                    category: ErrorCategory::Filesystem,
                    recoverable: true,
                };
                out.emit(turn, event).await?;
                Ok(Stored::No)
            }
        }
    }

    /// After a call that worked: what a failing hook says joins the result.
    /// Before `tool.result` is written, so that event is what the model saw,
    /// and nothing comes between the calls of a batch and their results.
    async fn run_tool_hooks<L: EventLog>(
        &self,
        call: &ModelToolCall,
        outcome: &mut ToolOutcome,
        turn: u32,
        out: &mut Emitter<'_, L>,
        cancel: &CancellationToken,
    ) -> Result<(), SessionError> {
        // Plan mode changes nothing, and a hook is free to change something.
        if !outcome.ok || self.mode() == PermissionMode::Plan {
            return Ok(());
        }
        let result = outcome.output.clone().unwrap_or_default();
        for hook in &self.config.hooks.post_tool_use {
            if !hook.wants(&call.name) || cancel.is_cancelled() {
                continue;
            }
            let event = serde_json::json!({
                "event": "PostToolUse",
                "cwd": self.config.workspace_root,
                "tool": call.name,
                "args": call.args,
                "output": result,
            });
            let started = Instant::now();
            let ran = self.run_hook(hook, &event, cancel).await;
            let told = ran.complains();
            if told {
                outcome
                    .output
                    .get_or_insert_default()
                    .push_str(&after_call(&hook.label, ran.exit_code, &ran.output));
            }
            let call_id = Some(call.id.clone());
            out.emit(turn, hook_run("PostToolUse", hook, call_id, ran, started, told))
                .await?;
        }
        Ok(())
    }

    /// When the model has given its answer. Returns the hooks that complained;
    /// with `may_send` their output goes to the model.
    async fn run_stop_hooks<L: EventLog>(
        &self,
        turn: u32,
        may_send: bool,
        out: &mut Emitter<'_, L>,
        cancel: &CancellationToken,
    ) -> Result<Vec<String>, SessionError> {
        let mut failing = Vec::new();
        if self.mode() == PermissionMode::Plan {
            return Ok(failing);
        }
        let answer = out.log.events().iter().rev().find_map(|e| match &e.payload {
            EventPayload::AssistantMessage { text, .. } => Some(text.clone()),
            _ => None,
        });
        let event = serde_json::json!({
            "event": "Stop",
            "cwd": self.config.workspace_root,
            "answer": answer,
        });
        for hook in &self.config.hooks.stop {
            if cancel.is_cancelled() {
                break;
            }
            let started = Instant::now();
            let ran = self.run_hook(hook, &event, cancel).await;
            let complains = ran.complains();
            if complains {
                failing.push(hook.label.clone());
            }
            let told = complains && may_send;
            out.emit(turn, hook_run("Stop", hook, None, ran, started, told))
                .await?;
        }
        Ok(failing)
    }

    async fn run_hook(
        &self,
        hook: &Hook,
        event: &serde_json::Value,
        cancel: &CancellationToken,
    ) -> HookOutcome {
        let confine = self.config.confine.as_deref();
        hook.run(event, &self.config.workspace_root, confine, cancel)
            .await
    }

    /// The log's record of what a request used. Priced by whoever answered, read
    /// now: `/connect` can switch provider between turns.
    fn used(&self, usage: ModelUsage, summary: bool) -> EventPayload {
        let price = self.pricing.as_ref().and_then(|book| book.get(self.provider.id(), &self.model()));
        EventPayload::Usage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cached_input_tokens,
            cost_usd: price.map(|p| p.cost(usage.input_tokens, usage.cached_input_tokens, usage.output_tokens)),
            summary,
        }
    }

    /// The outer `Result` is the log failing; the inner one is the provider.
    async fn ask_model<L: EventLog>(
        &self,
        turn: u32,
        offer_tools: bool,
        out: &mut Emitter<'_, L>,
        cancel: &CancellationToken,
    ) -> Result<Result<ModelResponse, ProviderError>, SessionError> {
        // Built once: a retry asks the same question again. The errors logged
        // in between are not part of what the model sees.
        let sees = self
            .pricing
            .as_ref()
            .is_some_and(|book| book.sees_images(self.provider.id(), &self.model()));
        let dir = self.config.artifacts_dir.as_deref();
        let request = ModelRequest {
            messages: build_messages_with(out.log.events(), &|picture| {
                // Checked here and not when it was taken: `/model` can change
                // the model, and a picture already in the log stays there.
                if sees {
                    pictures::load(dir, picture)
                } else {
                    Err("this model takes no pictures".into())
                }
            }),
            tools: if offer_tools {
                self.registry.schemas_for(sees)
            } else {
                Vec::new()
            },
            model: self.model(),
            max_tokens: None,
            effort: self.provider.effort(),
        };
        let mut retries = 0;
        loop {
            let (sender, mut deltas) = mpsc::channel(64);
            let mut reply =
                self.provider
                    .generate_streaming(request.clone(), sender, cancel.clone());
            let mut shown = false;
            // Forward text while the reply is still arriving. Both must be
            // polled together, or a full channel would stall the provider for
            // ever.
            let response = loop {
                tokio::select! {
                    biased;
                    // Cancel even if an adapter ignores its token.
                    () = cancel.cancelled() => break Err(ProviderError::Cancelled),
                    Some(text) = deltas.recv() => {
                        shown = true;
                        out.emit(turn, EventPayload::AssistantDelta { text }).await?;
                    }
                    response = &mut reply => break response,
                }
            };
            while let Ok(text) = deltas.try_recv() {
                shown = true;
                out.emit(turn, EventPayload::AssistantDelta { text })
                    .await?;
            }
            let error = match response {
                Err(error @ ProviderError::Transient(_)) if retries < MAX_RETRIES => error,
                other => return Ok(other),
            };
            // NAIVE: fixed waits. The server's `Retry-After` is not read, and
            // there is no jitter, so sub-agents hit by one rate limit would
            // all come back together.
            let wait = RETRY_DELAY * 2u32.pow(retries);
            retries += 1;
            // Text already on the screen cannot be taken back, only disowned.
            let disowned = if shown {
                "; the partial reply above is discarded"
            } else {
                ""
            };
            let event = EventPayload::Error {
                message: format!(
                    "{error}; retrying in {} s ({retries} of {MAX_RETRIES}){disowned}",
                    wait.as_secs()
                ),
                category: error_category(&error),
                recoverable: true,
            };
            out.emit(turn, event).await?;
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(Err(ProviderError::Cancelled)),
                () = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// Save an "always". Off the async thread, because it writes to disk and may
    /// wait for another session.
    async fn remember(&self, command: &str) -> Result<(), String> {
        let Some(allowed) = self.config.allowed.clone() else {
            return Err("there is nowhere to save it".into());
        };
        let command = command.to_owned();
        tokio::task::spawn_blocking(move || allowed.remember(&command))
            .await
            .map_err(|e| e.to_string())?
    }

    /// Act on the permission decision for a checked call.
    async fn permit<L: EventLog>(
        &self,
        checked: Checked,
        call: &ModelToolCall,
        turn: u32,
        stored: &mut Stored,
        out: &mut Emitter<'_, L>,
        cancel: &CancellationToken,
    ) -> Result<ToolOutcome, SessionError> {
        match &checked.decision {
            PermissionDecision::Allow => {}
            PermissionDecision::Deny { reason } => {
                return Ok(ToolOutcome::fail(format!("Permission denied: {reason}")));
            }
            // A worker has nobody to ask: what does not need a person is
            // allowed, and what does is refused. Both are in the log like any decision.
            PermissionDecision::Ask { reason } if self.config.auto_allow => {
                let id = call.id.clone();
                let refused = checked.needs_a_person();
                let choice = if refused {
                    ApprovalChoice::Deny
                } else {
                    ApprovalChoice::Allow
                };
                let required = EventPayload::ApprovalRequired {
                    id: id.clone(),
                    tool: call.name.clone(),
                    args: call.args.clone(),
                    reason: reason.clone(),
                    can_remember: false,
                    covers: None,
                };
                out.emit(turn, required).await?;
                let decided = EventPayload::ApprovalDecision {
                    id,
                    decision: choice,
                    remembered: false,
                };
                out.emit(turn, decided).await?;
                if refused {
                    return Ok(ToolOutcome::fail(
                        "Permission denied: this needs a person's yes, and a sub-agent has nobody to \
                         ask. Do not look for another way to do it; say in your report that it is \
                         left to do, and why",
                    ));
                }
            }
            PermissionDecision::Ask { reason } => {
                let request = ApprovalRequest {
                    id: call.id.clone(),
                    tool: call.name.clone(),
                    args: call.args.clone(),
                    reason: reason.clone(),
                    can_remember: checked.can_remember().is_some()
                        && !checked.yes_covers_place(),
                    covers: match checked.can_remember() {
                        Some(Remember::Place(words)) => Some(words.clone()),
                        _ => None,
                    },
                };
                let required = EventPayload::ApprovalRequired {
                    id: request.id.clone(),
                    tool: request.tool.clone(),
                    args: request.args.clone(),
                    reason: request.reason.clone(),
                    can_remember: request.can_remember,
                    covers: request.covers.clone(),
                };
                out.emit(turn, required).await?;
                let choice = tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        return Ok(ToolOutcome::fail("cancelled while waiting for approval"));
                    }
                    choice = self.approver.ask(request) => choice,
                };
                // A client may say "always" to anything. What may be saved was
                // settled in `check`; for the rest it is a yes for this once.
                let saved = match (choice, checked.can_remember()) {
                    (ApprovalChoice::AllowAlways, Some(Remember::Command(command))) => {
                        Some(self.remember(command).await)
                    }
                    (choice, Some(Remember::Place(_)))
                        if choice == ApprovalChoice::AllowAlways
                            || (choice == ApprovalChoice::Allow
                                && checked.yes_covers_place()) =>
                    {
                        checked.grant();
                        Some(Ok(()))
                    }
                    _ => None,
                };
                let choice = match choice {
                    ApprovalChoice::AllowAlways => ApprovalChoice::Allow,
                    other => other,
                };
                let decided = EventPayload::ApprovalDecision {
                    id: call.id.clone(),
                    decision: choice,
                    remembered: matches!(saved, Some(Ok(()))),
                };
                out.emit(turn, decided).await?;
                if let Some(Err(why)) = saved {
                    let event = EventPayload::Error {
                        message: format!("allowed once, but not saved: {why}"),
                        category: ErrorCategory::Filesystem,
                        recoverable: true,
                    };
                    out.emit(turn, event).await?;
                }
                if choice == ApprovalChoice::Deny {
                    return Ok(ToolOutcome::fail(
                        "Permission denied: the user declined this call",
                    ));
                }
            }
        }
        // After permission, before it runs: a tool that wants something in the
        // log while it is still working says so here.
        let announced = checked.announce(&call.id);
        // A sub-agent counts as read-only, since its own calls are judged one by
        // one, but it edits this workspace. It is the tool that announces.
        if *stored == Stored::NotYet
            && (checked.risk() != ToolRisk::ReadOnly || announced.is_some())
        {
            *stored = self.snapshot(turn, false, out).await?;
        }
        if let Some(event) = announced {
            out.emit(turn, event).await?;
        }
        let ctx = ToolContext {
            cwd: self.config.workspace_root.clone(),
            workspace_root: self.config.workspace_root.clone(),
            cancel: cancel.clone(),
            max_output_bytes: self.config.max_output_bytes,
            call_id: call.id.clone(),
            artifacts_dir: self.config.artifacts_dir.clone(),
            mode: self.mode(),
            write_lock: self.config.write_lock.clone(),
            confine: self.config.confine.clone(),
        };
        Ok(execute(checked, ctx).await)
    }
}

/// How often one request is sent again after a passing failure, and the first
/// wait, which doubles: 1, 2 and 4 seconds (Gemini CLI's mid-stream numbers).
const MAX_RETRIES: u32 = 3;
const RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(1);

fn error_category(error: &ProviderError) -> ErrorCategory {
    match error {
        ProviderError::Auth(_) => ErrorCategory::ProviderAuth,
        ProviderError::Transient(_) => ErrorCategory::ProviderTransient,
        ProviderError::Cancelled | ProviderError::Other(_) => ErrorCategory::Internal,
    }
}

fn failure(message: String, category: ErrorCategory) -> EventPayload {
    EventPayload::Error {
        message,
        category,
        recoverable: false,
    }
}

fn millis(took: Duration) -> u64 {
    u64::try_from(took.as_millis()).unwrap_or(u64::MAX)
}

fn hook_run(
    on: &str,
    hook: &Hook,
    call_id: Option<String>,
    ran: HookOutcome,
    started: Instant,
    told: bool,
) -> EventPayload {
    EventPayload::HookRun {
        on: on.into(),
        hook: hook.label.clone(),
        call_id,
        exit_code: ran.exit_code,
        error: ran.error,
        output: ran.output,
        duration_ms: millis(started.elapsed()),
        told,
    }
}

fn result(id: String, outcome: ToolOutcome, took: Duration) -> EventPayload {
    let truncated = outcome
        .metadata
        .as_ref()
        .is_some_and(|m| m["truncated"] == true);
    let extra = |key: &str| outcome.metadata.as_ref().and_then(|m| m.get(key)).cloned();
    let (site, pictures) = (extra("site"), extra(PICTURES));
    EventPayload::ToolResult {
        id,
        ok: outcome.ok,
        output: outcome.output,
        error: outcome.error,
        duration_ms: millis(took),
        truncated,
        site: site.and_then(|v| serde_json::from_value(v).ok()),
        pictures: pictures
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
    }
}
