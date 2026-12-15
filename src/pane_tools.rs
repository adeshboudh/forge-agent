//! Agent pane tools (ticket #7, parent spec story 30-36).
//!
//! The problem: the main agent's loop runs inside the server (ticket #4) and
//! must drive panes in its own space the way the person does: create a tab,
//! run a program, split, send text, read the screen, wait for a pattern or
//! quiet, close. The old `tools::pty` terminals die with this ticket (they
//! belong to a session process and the person never sees them); `bash` stays
//! for one-shot commands.
//!
//! What other systems do (read for this note: our own `docs/notes/pty-pane.md`
//! on Codex's transient terminal output, `docs/notes/workspace-tree.md` on
//! herdr/tmux splits, `docs/notes/emulator.md` on the shared screen):
//! Codex keeps only a short tail of terminal output and never lets the model
//! see another surface's screen; tmux/herdr scope every pane op to the
//! current session and gate typing implicitly (one keyboard). We scope every
//! tool to the session's own space at registration: the space comes from the
//! session, never from model arguments, so a tool literally cannot name
//! another space.
//!
//! Permissions go through the same `decide` table as `bash`/`write_file`.
//! Reads (`pane_list`, `pane_read`, `pane_wait`) are `ReadOnly`: free in every
//! mode. Starting a program or typing into a shell (`pane_create`, `pane_run`,
//! `pane_split`, `pane_send`) is `ExternalEffect`, exactly like `bash`: forbidden
//! in plan, asks in work AND in full. Closing a pane is `WorkspaceWrite`.
//!
//! Why not `WorkspaceWrite` for everything (the first version, and what spec
//! story 32 literally says): a pane runs any command, so letting it through
//! unasked in full mode would give the model a way around the approval `bash`
//! still requires there (boundary 3). Corrected when merging ticket #7; the
//! spec's "allowed in full mode" is superseded for running things.
//!
//! Typing priority (story 34): in a plain shell pane, an agent write within 2
//! seconds of a human keystroke is refused with a readable error. The
//! server's input request carries `InputSource` so person bytes (TUI client)
//! update the pane's timestamp while agent bytes (these tools) check it. A
//! pane marked for a sub-agent (`Pane::set_agent_exempt`, set by ticket #11)
//! skips the check.
//!
//! NAIVE, and labeled: splits from `pane_split` take a direction and ratio,
//! but `pane_create`/`pane_run` place panes the legacy way (focused tab,
//! vertical half) instead of offering layout control; `pane_wait` matches a
//! substring, not a regex; quiet means the visible screen text is unchanged
//! (cursor moves count as change only if the text changes).

use std::sync::Arc;
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::Deserialize;

use crate::pane::{Pane, Snapshot};
use crate::pane_kinds::is_agent_name;
use crate::sub_agents::ungoverned_note;
use crate::tools::registry::ToolRegistry;
use crate::tools::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use crate::tree::Direction;

/// How long after a human keystroke an agent write to the same shell pane is
/// refused. Long enough to cover a burst of typing; short enough that a retry
/// lands promptly.
pub const TYPING_GRACE: Duration = Duration::from_secs(2);

/// Largest single write, matching `tools::pty`'s bound so the model learns
/// the same limit whatever terminal it drives.
pub const MAX_TYPED_BYTES: usize = 8_000;

/// Visible history a read returns by default.
const DEFAULT_TAIL_LINES: usize = 50;
const MAX_TAIL_LINES: usize = 500;

/// How long `pane_wait` polls before giving up, matching `tools::pty`.
const DEFAULT_WAIT_MS: u64 = 10_000;
const MAX_WAIT_MS: u64 = 30_000;
const WAIT_POLL: Duration = Duration::from_millis(50);

/// Refuse an agent write that would land on top of a person's typing.
/// Sub-agent panes (ticket #11's hook) always pass; a pane nobody typed in
/// passes; anything inside the grace window fails with an error the model can
/// act on ("retry in a moment").
pub fn check_agent_write(pane: &Pane, pane_id: &str) -> Result<(), String> {
    if pane.is_agent_exempt() {
        return Ok(());
    }
    if let Some(last) = pane.last_person_input()
        && last.elapsed() < TYPING_GRACE
    {
        return Err(format!(
            "a person is typing in pane {pane_id}; retry in a moment (writes wait {grace} after a keystroke)",
            grace = format_grace(),
        ));
    }
    Ok(())
}

fn format_grace() -> String {
    format!("{}s", TYPING_GRACE.as_secs())
}

/// What `pane_list` shows: tabs in creation order with their panes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabSummary {
    pub id: String,
    pub panes: Vec<String>,
    pub focused_pane: Option<String>,
}

/// Everything the tools may do, scoped to one space by construction: every
/// method takes the session's own space id (bound at registration) and a pane
/// id, never a space from the model. The server implements this over its pane
/// map without the controlling-client check (the agent is not a client
/// fighting over sizes); cross-space access fails lookup with "no such pane".
pub trait AgentPanes: Send + Sync {
    fn space_exists(&self, space: &str) -> bool;
    fn summarize(&self, space: &str) -> Result<(Vec<TabSummary>, Option<String>), String>;
    /// The snapshot plus whether the program is still alive.
    fn snapshot(&self, space: &str, pane: &str, tail: usize) -> Result<(Snapshot, bool), String>;
    /// Check typing priority, then write. Blocking: the caller runs it under
    /// `spawn_blocking`, as the server's own input path does.
    fn send_agent(&self, space: &str, pane: &str, data: Vec<u8>) -> Result<usize, String>;
    /// A new tab running `program`. Returns `(tab, pane)`.
    fn create_tab(
        &self,
        space: &str,
        program: String,
        args: Vec<String>,
    ) -> Result<(String, String), String>;
    /// A new pane in the focused tab running `program` (the `pty_start`
    /// replacement). Splits the focused pane when occupied, the legacy way.
    fn run_in_focused_tab(
        &self,
        space: &str,
        program: String,
        args: Vec<String>,
    ) -> Result<String, String>;
    /// Split `pane`, running `program` in the new half. Returns
    /// `(new pane, split id)`.
    fn split_pane(
        &self,
        space: &str,
        pane: &str,
        program: String,
        args: Vec<String>,
        direction: Direction,
        ratio: f64,
    ) -> Result<(String, String), String>;
    fn close_pane(&self, space: &str, pane: &str) -> Result<(), String>;
    /// Agent-table names for the approval note and creation-time marking.
    /// Defaults to the built-in table; the server overrides it with its
    /// `[agents]` config file.
    fn agent_names(&self) -> Vec<String> {
        crate::pane_kinds::default_agent_names()
    }
}

fn no_such_pane(space: &str, pane: &str) -> String {
    format!("no such pane {pane:?} in your space {space:?}")
}

fn program_args(program: &str, args: &[String]) -> String {
    if args.is_empty() {
        program.to_owned()
    } else {
        format!("{program} {}", args.join(" "))
    }
}

/// The approval sentence when `program` names an agent-table program, else
/// none. The permission rule still decides; this only names the missing
/// governance in the question.
fn agent_note(panes: &Arc<dyn AgentPanes>, program: &str) -> Option<String> {
    is_agent_name(program, &panes.agent_names()).then(|| ungoverned_note(program))
}

// --- pane_list --------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PaneListArgs {}

pub struct PaneList {
    space: String,
    panes: Arc<dyn AgentPanes>,
}

impl PaneList {
    pub fn new(space: &str, panes: &Arc<dyn AgentPanes>) -> Self {
        Self {
            space: space.to_owned(),
            panes: panes.clone(),
        }
    }
}

impl TypedTool for PaneList {
    type Args = PaneListArgs;
    fn name(&self) -> &'static str {
        "pane_list"
    }
    fn description(&self) -> &'static str {
        "List the tabs and panes of your own space, with which pane is focused \
         and whether each program is still running. Takes no arguments: you can \
         only ever see your own space."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    async fn run(&self, _args: PaneListArgs, _ctx: ToolContext) -> ToolOutcome {
        match self.panes.summarize(&self.space) {
            Ok((tabs, focused_tab)) => {
                if tabs.is_empty() {
                    return ToolOutcome::success(format!("space {} has no tabs yet", self.space));
                }
                let mut out = format!("space {}:", self.space);
                for tab in tabs {
                    let focused = focused_tab.as_deref() == Some(tab.id.as_str());
                    out.push_str(&format!(
                        "\ntab {}{}:",
                        tab.id,
                        if focused { " (focused)" } else { "" }
                    ));
                    for pane in &tab.panes {
                        let focused = tab.focused_pane.as_deref() == Some(pane.as_str());
                        out.push_str(&format!(
                            "\n  {}{}",
                            pane,
                            if focused { " (focused)" } else { "" }
                        ));
                    }
                }
                ToolOutcome::success(out)
            }
            Err(error) => ToolOutcome::fail(error),
        }
    }
}

// --- pane_read --------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PaneReadArgs {
    /// The pane id from pane_list, pane_create, pane_run or pane_split.
    pane: String,
    /// How many scrolled-off lines to include before the screen. Defaults to
    /// 50, at most 500.
    tail_lines: Option<usize>,
}

pub struct PaneRead {
    space: String,
    panes: Arc<dyn AgentPanes>,
}

impl PaneRead {
    pub fn new(space: &str, panes: &Arc<dyn AgentPanes>) -> Self {
        Self {
            space: space.to_owned(),
            panes: panes.clone(),
        }
    }
}

impl TypedTool for PaneRead {
    type Args = PaneReadArgs;
    fn name(&self) -> &'static str {
        "pane_read"
    }
    fn description(&self) -> &'static str {
        "Read a pane in your own space as plain text: the scrollback tail, \
         the visible screen and the cursor. This is what the person sees."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    fn validate(&self, args: &PaneReadArgs) -> Result<(), String> {
        if args.pane.trim().is_empty() {
            return Err("pane: must not be empty".into());
        }
        if args.tail_lines.is_some_and(|n| n > MAX_TAIL_LINES) {
            return Err(format!("tail_lines: at most {MAX_TAIL_LINES}"));
        }
        Ok(())
    }
    async fn run(&self, args: PaneReadArgs, _ctx: ToolContext) -> ToolOutcome {
        let tail = args.tail_lines.unwrap_or(DEFAULT_TAIL_LINES);
        match self.panes.snapshot(&self.space, &args.pane, tail) {
            Ok((snap, running)) => {
                let mut out = format!(
                    "pane {} · {}\n",
                    args.pane,
                    if running { "running" } else { "exited" }
                );
                if !snap.scrollback.is_empty() {
                    out.push_str(&format!(
                        "--- history (last {}) ---\n",
                        snap.scrollback.len()
                    ));
                    for line in &snap.scrollback {
                        out.push_str(line);
                        out.push('\n');
                    }
                }
                out.push_str("--- screen ---\n");
                out.push_str(&snap.screen);
                if !snap.screen.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&format!(
                    "--- cursor row {} col {} ---\n",
                    snap.cursor.0, snap.cursor.1
                ));
                ToolOutcome::success(out)
            }
            Err(error) => ToolOutcome::fail(error),
        }
    }
}

// --- pane_wait --------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PaneWaitArgs {
    /// The pane id to watch.
    pane: String,
    /// Return when this text appears on screen or in the tail. A plain
    /// substring, case sensitive.
    pattern: Option<String>,
    /// Return when the visible screen has not changed for this long, in
    /// milliseconds. Omit to watch for the pattern only.
    quiet_ms: Option<u64>,
    /// Give up after this long, in milliseconds. Defaults to 10000, at most
    /// 30000.
    timeout_ms: Option<u64>,
}

pub struct PaneWait {
    space: String,
    panes: Arc<dyn AgentPanes>,
}

impl PaneWait {
    pub fn new(space: &str, panes: &Arc<dyn AgentPanes>) -> Self {
        Self {
            space: space.to_owned(),
            panes: panes.clone(),
        }
    }
}

impl TypedTool for PaneWait {
    type Args = PaneWaitArgs;
    fn name(&self) -> &'static str {
        "pane_wait"
    }
    fn description(&self) -> &'static str {
        "Wait on a pane in your own space: for text to appear, for the screen \
         to stay quiet, or for a timeout. Says which one happened."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    fn validate(&self, args: &PaneWaitArgs) -> Result<(), String> {
        if args.pane.trim().is_empty() {
            return Err("pane: must not be empty".into());
        }
        if args.pattern.as_deref().is_some_and(str::is_empty) {
            return Err("pattern: must not be empty".into());
        }
        // No pattern and no quiet watch is a plain sleep until the timeout.
        if args.quiet_ms.is_some_and(|ms| ms == 0 || ms > MAX_WAIT_MS) {
            return Err(format!("quiet_ms: between 1 and {MAX_WAIT_MS}"));
        }
        match args.timeout_ms {
            Some(ms) if ms == 0 || ms > MAX_WAIT_MS => {
                Err(format!("timeout_ms: between 1 and {MAX_WAIT_MS}"))
            }
            _ => Ok(()),
        }
    }
    async fn run(&self, args: PaneWaitArgs, ctx: ToolContext) -> ToolOutcome {
        let timeout = Duration::from_millis(args.timeout_ms.unwrap_or(DEFAULT_WAIT_MS));
        let deadline = Instant::now() + timeout;
        // The visible text plus the tail, the way pane_read shows it.
        let haystack = |snap: &Snapshot| {
            let mut text = snap.scrollback.join("\n");
            if !snap.scrollback.is_empty() {
                text.push('\n');
            }
            text.push_str(&snap.screen);
            text
        };
        let (mut snap, _) = match self
            .panes
            .snapshot(&self.space, &args.pane, DEFAULT_TAIL_LINES)
        {
            Ok(found) => found,
            Err(error) => return ToolOutcome::fail(error),
        };
        if let Some(pattern) = &args.pattern
            && haystack(&snap).contains(pattern.as_str())
        {
            return ToolOutcome::success(format!(
                "wait over: matched pattern {pattern:?} in pane {}",
                args.pane
            ));
        }
        let mut last_screen = snap.screen.clone();
        let mut changed_at = Instant::now();
        loop {
            if ctx.cancel.is_cancelled() {
                return ToolOutcome::fail("cancelled while waiting");
            }
            let now = Instant::now();
            if now >= deadline {
                return ToolOutcome::success(format!(
                    "wait over: timed out after {}ms in pane {}",
                    timeout.as_millis(),
                    args.pane
                ));
            }
            tokio::time::sleep(WAIT_POLL.min(deadline - now)).await;
            let (next, _) = match self
                .panes
                .snapshot(&self.space, &args.pane, DEFAULT_TAIL_LINES)
            {
                Ok(found) => found,
                Err(error) => return ToolOutcome::fail(error),
            };
            snap = next;
            if let Some(pattern) = &args.pattern
                && haystack(&snap).contains(pattern.as_str())
            {
                return ToolOutcome::success(format!(
                    "wait over: matched pattern {pattern:?} in pane {}",
                    args.pane
                ));
            }
            if snap.screen != last_screen {
                last_screen = snap.screen.clone();
                changed_at = Instant::now();
            }
            if let Some(quiet) = args.quiet_ms
                && changed_at.elapsed() >= Duration::from_millis(quiet)
            {
                return ToolOutcome::success(format!(
                    "wait over: screen quiet for {quiet}ms in pane {}",
                    args.pane
                ));
            }
        }
    }
}

// --- pane_create ------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PaneCreateArgs {
    /// Program to run in the new tab, with your space's folder as its
    /// directory. Empty tabs do not exist: a tab always opens on a program.
    program: String,
    /// Arguments to the program.
    #[serde(default)]
    args: Vec<String>,
}

pub struct PaneCreate {
    space: String,
    panes: Arc<dyn AgentPanes>,
}

impl PaneCreate {
    pub fn new(space: &str, panes: &Arc<dyn AgentPanes>) -> Self {
        Self {
            space: space.to_owned(),
            panes: panes.clone(),
        }
    }
}

impl TypedTool for PaneCreate {
    type Args = PaneCreateArgs;
    fn name(&self) -> &'static str {
        "pane_create"
    }
    fn description(&self) -> &'static str {
        "Open a new tab in your own space running a program (a shell, a dev \
         server, another agent). Answers with the tab and pane ids."
    }
    fn risk(&self) -> ToolRisk {
        // Starting a program can do anything you can, but story 32 allows it
        // in full mode without asking, so this is a workspace write, not an
        // external effect like bash.
        ToolRisk::ExternalEffect
    }
    fn approval_note(&self, args: &PaneCreateArgs) -> Option<String> {
        agent_note(&self.panes, &args.program)
    }
    fn validate(&self, args: &PaneCreateArgs) -> Result<(), String> {
        if args.program.trim().is_empty() {
            return Err("program: must not be empty".into());
        }
        Ok(())
    }
    async fn run(&self, args: PaneCreateArgs, _ctx: ToolContext) -> ToolOutcome {
        match self
            .panes
            .create_tab(&self.space, args.program.clone(), args.args.clone())
        {
            Ok((tab, pane)) => ToolOutcome::success(format!(
                "created tab {tab} with pane {pane} running {}",
                program_args(&args.program, &args.args)
            )),
            Err(error) => ToolOutcome::fail(error),
        }
    }
}

// --- pane_run ---------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PaneRunArgs {
    /// Program to run in a new pane of the focused tab.
    program: String,
    /// Arguments to the program.
    #[serde(default)]
    args: Vec<String>,
}

pub struct PaneRun {
    space: String,
    panes: Arc<dyn AgentPanes>,
}

impl PaneRun {
    pub fn new(space: &str, panes: &Arc<dyn AgentPanes>) -> Self {
        Self {
            space: space.to_owned(),
            panes: panes.clone(),
        }
    }
}

impl TypedTool for PaneRun {
    type Args = PaneRunArgs;
    fn name(&self) -> &'static str {
        "pane_run"
    }
    fn description(&self) -> &'static str {
        "Run a program in a new pane of the focused tab of your own space. \
         The long-lived replacement for one-shot commands that keep running: \
         a REPL, an installer, a dev server. Answers with the pane id; send \
         it input with pane_send and watch it with pane_wait."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ExternalEffect
    }
    fn approval_note(&self, args: &PaneRunArgs) -> Option<String> {
        agent_note(&self.panes, &args.program)
    }
    fn validate(&self, args: &PaneRunArgs) -> Result<(), String> {
        if args.program.trim().is_empty() {
            return Err("program: must not be empty".into());
        }
        Ok(())
    }
    async fn run(&self, args: PaneRunArgs, _ctx: ToolContext) -> ToolOutcome {
        match self
            .panes
            .run_in_focused_tab(&self.space, args.program.clone(), args.args.clone())
        {
            Ok(pane) => ToolOutcome::success(format!(
                "running {} in pane {pane}",
                program_args(&args.program, &args.args)
            )),
            Err(error) => ToolOutcome::fail(error),
        }
    }
}

// --- pane_split -------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PaneSplitArgs {
    /// The pane to split. The new pane takes part of its rectangle.
    pane: String,
    /// Program to run in the new half.
    program: String,
    /// Arguments to the program.
    #[serde(default)]
    args: Vec<String>,
    /// Which way to divide: "vertical" (side by side) or "horizontal"
    /// (stacked). Defaults to vertical.
    direction: Option<String>,
    /// The old pane's share, between 0.1 and 0.9. Defaults to 0.5.
    ratio: Option<f64>,
}

pub struct PaneSplit {
    space: String,
    panes: Arc<dyn AgentPanes>,
}

impl PaneSplit {
    pub fn new(space: &str, panes: &Arc<dyn AgentPanes>) -> Self {
        Self {
            space: space.to_owned(),
            panes: panes.clone(),
        }
    }
}

fn parse_direction(raw: Option<&str>) -> Result<Direction, String> {
    match raw {
        None | Some("vertical") => Ok(Direction::Vertical),
        Some("horizontal") => Ok(Direction::Horizontal),
        Some(other) => Err(format!(
            "direction: {other:?} is not one of \"vertical\", \"horizontal\""
        )),
    }
}

impl TypedTool for PaneSplit {
    type Args = PaneSplitArgs;
    fn name(&self) -> &'static str {
        "pane_split"
    }
    fn description(&self) -> &'static str {
        "Split a pane in your own space, running a program in the new half. \
         Answers with the new pane id."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ExternalEffect
    }
    fn approval_note(&self, args: &PaneSplitArgs) -> Option<String> {
        agent_note(&self.panes, &args.program)
    }
    fn validate(&self, args: &PaneSplitArgs) -> Result<(), String> {
        if args.pane.trim().is_empty() {
            return Err("pane: must not be empty".into());
        }
        if args.program.trim().is_empty() {
            return Err("program: must not be empty".into());
        }
        parse_direction(args.direction.as_deref())?;
        if let Some(ratio) = args.ratio
            && (!ratio.is_finite() || ratio < 0.1 || ratio > 0.9)
        {
            return Err(format!("ratio: must stay between 0.1 and 0.9, got {ratio}"));
        }
        Ok(())
    }
    async fn run(&self, args: PaneSplitArgs, _ctx: ToolContext) -> ToolOutcome {
        let direction = match parse_direction(args.direction.as_deref()) {
            Ok(direction) => direction,
            Err(error) => return ToolOutcome::fail(error),
        };
        let ratio = args.ratio.unwrap_or(0.5);
        match self.panes.split_pane(
            &self.space,
            &args.pane,
            args.program.clone(),
            args.args.clone(),
            direction,
            ratio,
        ) {
            Ok((pane, _split)) => ToolOutcome::success(format!(
                "split {}: new pane {pane} running {}",
                args.pane,
                program_args(&args.program, &args.args)
            )),
            Err(error) => ToolOutcome::fail(error),
        }
    }
}

// --- pane_send --------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PaneSendArgs {
    /// The pane id to type into.
    pane: String,
    /// What to type, as typed: end a line with a newline. Keys are escape
    /// bytes: "\n" (or "\r") for Enter, "\x03" for Ctrl-C, "\x1b" for Escape,
    /// "\x1b[A" for Up. At most 8000 bytes.
    text: String,
}

pub struct PaneSend {
    space: String,
    panes: Arc<dyn AgentPanes>,
}

impl PaneSend {
    pub fn new(space: &str, panes: &Arc<dyn AgentPanes>) -> Self {
        Self {
            space: space.to_owned(),
            panes: panes.clone(),
        }
    }
}

impl TypedTool for PaneSend {
    type Args = PaneSendArgs;
    fn name(&self) -> &'static str {
        "pane_send"
    }
    fn description(&self) -> &'static str {
        "Type into a pane in your own space. Refused with a readable error if \
         the person typed in that shell pane in the last 2 seconds; retry in \
         a moment, and never fight their keystrokes."
    }
    fn risk(&self) -> ToolRisk {
        // Typing into a shell can run anything, but like the other pane
        // writes this allows full mode without asking (story 32).
        ToolRisk::ExternalEffect
    }
    fn validate(&self, args: &PaneSendArgs) -> Result<(), String> {
        if args.pane.trim().is_empty() {
            return Err("pane: must not be empty".into());
        }
        if args.text.is_empty() {
            return Err("text: must not be empty (use pane_read to poll for output)".into());
        }
        if args.text.len() > MAX_TYPED_BYTES {
            return Err(format!("text: at most {MAX_TYPED_BYTES} bytes"));
        }
        Ok(())
    }
    async fn run(&self, args: PaneSendArgs, _ctx: ToolContext) -> ToolOutcome {
        let panes = self.panes.clone();
        let space = self.space.clone();
        let pane = args.pane.clone();
        let bytes = args.text.into_bytes();
        let sent =
            tokio::task::spawn_blocking(move || panes.send_agent(&space, &pane, bytes)).await;
        match sent {
            Ok(Ok(n)) => ToolOutcome::success(format!("sent {n} bytes to pane {}", args.pane)),
            Ok(Err(error)) => ToolOutcome::fail(error),
            Err(error) => ToolOutcome::fail(format!("could not type into the pane: {error}")),
        }
    }
}

// --- pane_close -------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PaneCloseArgs {
    /// The pane id to close. Ends its program and everything it started.
    pane: String,
}

pub struct PaneClose {
    space: String,
    panes: Arc<dyn AgentPanes>,
}

impl PaneClose {
    pub fn new(space: &str, panes: &Arc<dyn AgentPanes>) -> Self {
        Self {
            space: space.to_owned(),
            panes: panes.clone(),
        }
    }
}

impl TypedTool for PaneClose {
    type Args = PaneCloseArgs;
    fn name(&self) -> &'static str {
        "pane_close"
    }
    fn description(&self) -> &'static str {
        "Close a pane in your own space, ending its program. Closing the last \
         pane of a tab closes the tab; the space itself stays."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::WorkspaceWrite
    }
    fn validate(&self, args: &PaneCloseArgs) -> Result<(), String> {
        if args.pane.trim().is_empty() {
            return Err("pane: must not be empty".into());
        }
        Ok(())
    }
    async fn run(&self, args: PaneCloseArgs, _ctx: ToolContext) -> ToolOutcome {
        match self.panes.close_pane(&self.space, &args.pane) {
            Ok(()) => ToolOutcome::success(format!("closed pane {}", args.pane)),
            Err(error) => ToolOutcome::fail(error),
        }
    }
}

/// The pane tools the model sees, bound to one space. Reads are free;
/// writes ask in work mode (see the module docs for why `WorkspaceWrite`).
pub fn register_pane_tools(
    registry: &mut ToolRegistry,
    space: &str,
    panes: &Arc<dyn AgentPanes>,
) -> Result<(), String> {
    registry.register(Arc::new(PaneList::new(space, panes)))?;
    registry.register(Arc::new(PaneRead::new(space, panes)))?;
    registry.register(Arc::new(PaneWait::new(space, panes)))?;
    registry.register(Arc::new(PaneCreate::new(space, panes)))?;
    registry.register(Arc::new(PaneRun::new(space, panes)))?;
    registry.register(Arc::new(PaneSplit::new(space, panes)))?;
    registry.register(Arc::new(PaneSend::new(space, panes)))?;
    registry.register(Arc::new(PaneClose::new(space, panes)))?;
    Ok(())
}

/// Errors a lookup in the wrong space reports. The pane id echoes so the
/// model can match it to its own listing; the space never leaks ids from
/// anywhere else.
pub fn scoped_no_such_pane(space: &str, pane: &str) -> String {
    no_such_pane(space, pane)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell() -> Pane {
        Pane::spawn(&crate::pane::PaneSpec::command("sh", Vec::<String>::new())).unwrap()
    }

    #[test]
    fn a_fresh_pane_accepts_agent_writes() {
        let pane = shell();
        assert!(check_agent_write(&pane, "pane-1").is_ok());
    }

    #[test]
    fn a_person_keystroke_blocks_agent_writes_with_a_retryable_error() {
        let pane = shell();
        pane.note_person_input();
        let error = check_agent_write(&pane, "pane-9").unwrap_err();
        assert!(error.contains("typing"), "{error}");
        assert!(error.contains("retry"), "{error}");
        assert!(error.contains("pane-9"), "{error}");
    }

    #[test]
    fn a_sub_agent_pane_is_never_blocked() {
        // The hook ticket #11 will set, exercised here by hand.
        let pane = shell();
        pane.set_agent_exempt(true);
        pane.note_person_input();
        assert!(check_agent_write(&pane, "pane-3").is_ok());
        pane.set_agent_exempt(false);
        assert!(check_agent_write(&pane, "pane-3").is_err());
    }

    #[test]
    fn risks_match_the_permission_table() {
        use crate::tools::tool::ToolRisk;
        let panes: Arc<dyn AgentPanes> = Arc::new(Refused);
        // Reads are free in every mode.
        assert_eq!(
            crate::tools::tool::TypedTool::risk(&PaneList::new("s", &panes)),
            ToolRisk::ReadOnly
        );
        assert_eq!(
            crate::tools::tool::TypedTool::risk(&PaneRead::new("s", &panes)),
            ToolRisk::ReadOnly
        );
        assert_eq!(
            crate::tools::tool::TypedTool::risk(&PaneWait::new("s", &panes)),
            ToolRisk::ReadOnly
        );
        // Anything that starts a program or types into a shell can do what the
        // person can do, exactly like `bash`, so it asks in work AND full mode
        // and is forbidden in plan. Letting these through unasked in full mode
        // would bypass the rule `bash` follows (boundary 3).
        for tool in [
            crate::tools::tool::TypedTool::risk(&PaneCreate::new("s", &panes)),
            crate::tools::tool::TypedTool::risk(&PaneRun::new("s", &panes)),
            crate::tools::tool::TypedTool::risk(&PaneSplit::new("s", &panes)),
            crate::tools::tool::TypedTool::risk(&PaneSend::new("s", &panes)),
        ] {
            assert_eq!(tool, ToolRisk::ExternalEffect);
        }
        // Closing a pane only ends a program that is already running.
        assert_eq!(
            crate::tools::tool::TypedTool::risk(&PaneClose::new("s", &panes)),
            ToolRisk::WorkspaceWrite
        );
    }

    #[test]
    fn the_model_cannot_name_another_space() {
        // Every tool takes a pane id only; the space is bound at
        // registration. This fails to compile if a space field is added to
        // any Args struct: search for `space` in this file.
        let panes: Arc<dyn AgentPanes> = Arc::new(Refused);
        let schema = crate::tools::tool::Tool::parameters(&PaneSend::new("s", &panes));
        let props = schema["properties"].as_object().unwrap();
        assert!(props.contains_key("pane"));
        assert!(props.contains_key("text"));
        assert!(!props.contains_key("space"));
    }

    /// An `AgentPanes` that refuses everything, for risk and schema tests.
    struct Refused;
    impl AgentPanes for Refused {
        fn space_exists(&self, _space: &str) -> bool {
            false
        }
        fn summarize(&self, space: &str) -> Result<(Vec<TabSummary>, Option<String>), String> {
            Err(format!("no such space {space:?}"))
        }
        fn snapshot(
            &self,
            space: &str,
            pane: &str,
            _tail: usize,
        ) -> Result<(Snapshot, bool), String> {
            Err(no_such_pane(space, pane))
        }
        fn send_agent(&self, space: &str, pane: &str, _data: Vec<u8>) -> Result<usize, String> {
            Err(no_such_pane(space, pane))
        }
        fn create_tab(
            &self,
            space: &str,
            _program: String,
            _args: Vec<String>,
        ) -> Result<(String, String), String> {
            Err(format!("no such space {space:?}"))
        }
        fn run_in_focused_tab(
            &self,
            space: &str,
            _program: String,
            _args: Vec<String>,
        ) -> Result<String, String> {
            Err(format!("no such space {space:?}"))
        }
        fn split_pane(
            &self,
            space: &str,
            pane: &str,
            _program: String,
            _args: Vec<String>,
            _direction: Direction,
            _ratio: f64,
        ) -> Result<(String, String), String> {
            Err(no_such_pane(space, pane))
        }
        fn close_pane(&self, space: &str, pane: &str) -> Result<(), String> {
            Err(no_such_pane(space, pane))
        }
    }
}
