//! Pane kinds (ticket #10): what a pane is running right now, observed rather
//! than declared.
//!
//! The problem: the agents list and the pane titles need to say whether a
//! pane is a shell at a prompt, a command that will finish, a server that is
//! listening, or an agent program -- and whether it is running, idle or
//! exited. Nobody declares this; a shell becomes a command the moment the
//! person presses enter, so the answer has to be re-observed on every read.
//!
//! What other systems do. tmux (man page, `pane_current_command` row) reports
//! the foreground command of each pane, observed from the terminal -- the same
//! `tcgetpgrp` idea our reader uses, but tmux stops at the command name and
//! never asks about listening ports. herdr (its `--help` output, read on this
//! machine) goes the other way: `pane report-agent` and `report-metadata` let
//! the agent *declare* its own lifecycle state and label, and `pane
//! process-info` reads the observed side. We do both: observe first, and let
//! an optional label from the agent that started the pane override the
//! observation, which covers the case observation cannot see (a renamed
//! binary, a script that never listens).
//!
//! Shape: pure `classify` over caller-supplied `PaneFacts` (unit-testable with
//! fabricated facts, no `/proc` anywhere near it) plus a thin Linux-only
//! `read_facts` that gathers those facts from `/proc`. Detection is polled on
//! request by the server, not by a background thread: kinds are read when the
//! TUI asks, so there is no cache to go stale and no thread to join on
//! shutdown. The cost is one `/proc` scan per pane per request, which is
//! cheap beside the full-screen grids the TUI already polls.
//!
//! NAIVE, labeled: the foreground *group* may hold several processes (a
//! pipeline); we classify by its leader, or the oldest member when the leader
//! is gone. Port ownership is by socket inode, which cannot see a script that
//! never listens or a server on another machine's port forward. A renamed
//! binary is not matched -- the label exists for exactly that case.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// What a pane is running right now. Observed, so it can change while the
/// pane lives. `Unknown` is what non-Linux builds report: they have no
/// `/proc` reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneKind {
    Shell,
    Command,
    Server,
    Agent,
    Unknown,
}

impl PaneKind {
    /// One word for pane titles.
    pub fn describe(&self) -> &'static str {
        match self {
            PaneKind::Shell => "shell",
            PaneKind::Command => "command",
            PaneKind::Server => "server",
            PaneKind::Agent => "agent",
            PaneKind::Unknown => "unknown",
        }
    }
}

/// Whether the pane's program is producing output. "Blocked" detection is out
/// of scope (ticket #10 says so): a pane waiting on input looks idle here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneState {
    Running,
    Idle,
    Exited,
}

impl PaneState {
    /// Glyph for the agents list, matching the parent spec's sketch.
    pub fn glyph(&self) -> &'static str {
        match self {
            PaneState::Running => "●",
            PaneState::Idle => "◐",
            PaneState::Exited => "○",
        }
    }

    pub fn describe(&self) -> &'static str {
        match self {
            PaneState::Running => "running",
            PaneState::Idle => "idle",
            PaneState::Exited => "exited",
        }
    }
}

/// One pane's observed kind, for the protocol and the TUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneKindInfo {
    pub pane: String,
    pub kind: PaneKind,
    /// Set only for `Server`: the lowest listening port in the pane's tree.
    pub port: Option<u16>,
    pub state: PaneState,
    /// The starting agent's label, if it set one. Present means the kind was
    /// overridden to `Agent` (or the pane exited since).
    pub label: Option<String>,
    /// Permanent sub-agent marker (ticket #11): true once the pane ran an
    /// agent-table program or carried a starter's label. Never cleared, so an
    /// old reply without this field reads as "not marked".
    #[serde(default)]
    pub ungoverned: bool,
}

/// The observable facts `classify` needs. The server's reader fills these from
/// `/proc`; tests fabricate them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneFacts {
    /// Foreground process-group id from `tcgetpgrp`, if the PTY has one.
    pub fg_pgid: Option<i32>,
    /// The classified foreground process, if it still exists.
    pub fg_pid: Option<u32>,
    /// Whether that process is the pane's own root program.
    pub fg_is_root: bool,
    /// Its `/proc/<pid>/comm` (already a basename), if read.
    pub fg_comm: Option<String>,
    /// Basename of its `argv[0]`, if read. Catches interpreters whose comm is
    /// truncated and wrappers whose comm differs from the command.
    pub fg_argv0: Option<String>,
    /// Basename of its script argument, if it runs one: when `argv[0]` is an
    /// interpreter (a shell, `python3`, `node`), the program's real name is
    /// `argv[1]` (a shebang script, `sh /tmp/x/codex`). `None` otherwise.
    pub fg_script: Option<String>,
    /// The pane root program's comm, for when the foreground is gone.
    pub root_comm: Option<String>,
    /// Basename of the root's script argument, same rule as `fg_script`.
    /// Catches a pane whose root is `sh` running a script named `codex` while
    /// a `sleep` child holds the foreground.
    pub root_script: Option<String>,
    /// Listening ports owned by sockets in the pane's process tree.
    pub listening_ports: Vec<u16>,
    /// Time since the pane last produced output.
    pub quiet_for: Duration,
    /// The root program has exited.
    pub exited: bool,
    /// The starting agent's label, if it set one.
    pub label: Option<String>,
}

/// The answer: a kind, the server's port if it is one, and a state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
    pub kind: PaneKind,
    pub port: Option<u16>,
    pub state: PaneState,
}

/// Programs that count as interactive shells for the shell/command split.
fn shell_names() -> &'static [&'static str] {
    &[
        "sh",
        "bash",
        "dash",
        "zsh",
        "fish",
        "ksh",
        "ash",
        "tcsh",
        "csh",
        "nu",
        "elvish",
        "pwsh",
        "powershell",
        "xonsh",
        "ion",
    ]
}

/// Basename of a program name for table matching: the path stripped, a leading
/// `-` (login shells) dropped, lowercased. `true` when it names an agent.
pub fn is_agent_name(raw: &str, agent_names: &[String]) -> bool {
    let want = short_name(raw);
    agent_names.iter().any(|n| n.to_lowercase() == want)
}

/// Programs whose `argv[1]` names the real program: shells plus the usual
/// script interpreters. `env` covers `#!/usr/bin/env node` shims (the script
/// is `argv[2]` there, handled in `script_arg`).
fn interpreter_names() -> &'static [&'static str] {
    &[
        "sh",
        "bash",
        "dash",
        "zsh",
        "fish",
        "ksh",
        "ash",
        "tcsh",
        "csh",
        "nu",
        "elvish",
        "pwsh",
        "powershell",
        "xonsh",
        "ion",
        "python",
        "python3",
        "node",
        "deno",
        "bun",
        "ruby",
        "perl",
        "env",
    ]
}

/// The script a process runs, if `cmdline` shows an interpreter up front:
/// `argv[1]`, or `argv[2]` behind `env` (`env node script.js`). Flags are
/// never a script, so `-c` and friends yield `None`.
///
/// NAIVE: a data file handed to an interpreter reads as a program
/// (`python3 codex` where `codex` is not code). The name has to collide with
/// the agent table for that to bite, and the starter's label cannot fix a
/// false negative the other way -- observation is heuristic by design, and
/// the marker is permanent either way.
fn script_arg(cmdline: &[String]) -> Option<String> {
    let (first, rest) = cmdline.split_first()?;
    let interp = short_name(first);
    if !interpreter_names().contains(&interp.as_str()) {
        return None;
    }
    // `env` names its program in argv[1] and the script after it.
    let rest = if interp == "env" {
        let (_, rest) = rest.split_first()?;
        // `env VAR=x prog` puts assignments first; the script is the first
        // word that is neither an assignment nor a flag.
        let pos = rest
            .iter()
            .position(|w| !w.contains('=') && !w.starts_with('-'))
            .unwrap_or(0);
        &rest[pos..]
    } else {
        rest
    };
    let (script, _) = rest.split_first()?;
    // `sh -c '...'` runs inline text, not a program under our table.
    if script.starts_with('-') {
        return None;
    }
    Some(short_name(script))
}

/// Basename of a path or argv[0], without a leading `-` (login shells exec as
/// `-bash`). Lowercased for matching.
fn short_name(raw: &str) -> String {
    let base = raw.rsplit('/').next().unwrap_or(raw);
    let base = base.strip_prefix('-').unwrap_or(base);
    base.to_lowercase()
}

/// Pure classification: facts in, kind out. Order matters, most specific
/// first: an explicit label beats everything (the starter knows what it
/// started, e.g. a renamed binary); the foreground program's name beats ports
/// (a shell running `codex` is an agent pane, not a server); the pane root's
/// name beats ports too (an agent's own listener does not make it a server);
/// ports beat the shell/command split (a shell with a dev server behind it is
/// a server); and a foreground program whose name is a shell is a shell, any
/// other foreground program a command that will finish.
pub fn classify(facts: &PaneFacts, agent_names: &[String], idle_after: Duration) -> Classified {
    let state = if facts.exited {
        PaneState::Exited
    } else if facts.quiet_for >= idle_after {
        PaneState::Idle
    } else {
        PaneState::Running
    };
    if facts.label.as_deref().is_some_and(|l| !l.is_empty()) {
        return Classified {
            kind: PaneKind::Agent,
            port: None,
            state,
        };
    }
    let table: Vec<String> = agent_names.iter().map(|n| n.to_lowercase()).collect();
    let is_agent = |name: &str| table.iter().any(|n| n == name);
    for candidate in [
        &facts.fg_comm,
        &facts.fg_argv0,
        &facts.fg_script,
        &facts.root_script,
    ]
    .into_iter()
    .flatten()
    {
        if is_agent(&short_name(candidate)) {
            return Classified {
                kind: PaneKind::Agent,
                port: None,
                state,
            };
        }
    }
    if let Some(root) = &facts.root_comm
        && is_agent(&short_name(root))
    {
        return Classified {
            kind: PaneKind::Agent,
            port: None,
            state,
        };
    }
    if !facts.listening_ports.is_empty() {
        return Classified {
            kind: PaneKind::Server,
            port: facts.listening_ports.iter().min().copied(),
            state,
        };
    }
    let name = facts
        .fg_comm
        .as_deref()
        .map(short_name)
        .or_else(|| facts.fg_argv0.as_deref().map(short_name))
        .or_else(|| facts.root_comm.as_deref().map(short_name));
    let kind = match name {
        // No name at all (the processes raced away): assume the prompt is
        // waiting rather than invent a command that may never have existed.
        None => PaneKind::Shell,
        Some(name) if shell_names().contains(&name.as_str()) => PaneKind::Shell,
        Some(_) => PaneKind::Command,
    };
    Classified {
        kind,
        port: None,
        state,
    }
}

/// The state half of classification for platforms with no reader (non-Linux):
/// the kind is always `Unknown`, but aliveness and quiet time still hold.
pub fn unknown_state(quiet_for: Duration, exited: bool, idle_after: Duration) -> PaneState {
    if exited {
        PaneState::Exited
    } else if quiet_for >= idle_after {
        PaneState::Idle
    } else {
        PaneState::Running
    }
}

/// One `/proc/<pid>/stat` row: `(pid, comm, ppid, pgrp)`. Pure so tests can
/// feed fabricated rows. `comm` may itself hold spaces and parens, so it is
/// whatever sits between the first `(` and the last `)`.
pub fn parse_proc_stat(line: &str) -> Option<(u32, String, u32, i32)> {
    let open = line.find('(')?;
    let close = line.rfind(')')?;
    if close <= open {
        return None;
    }
    let pid: u32 = line[..open].trim().parse().ok()?;
    let comm = line[open + 1..close].to_owned();
    let after: Vec<&str> = line[close + 1..].split_whitespace().collect();
    if after.len() < 3 {
        return None;
    }
    let ppid: u32 = after[1].parse().ok()?;
    let pgrp: i32 = after[2].parse().ok()?;
    Some((pid, comm, ppid, pgrp))
}

/// Every process id in the tree under `root` (including `root`), from a
/// `pid -> ppid` map. Pure so tests can fabricate a tree.
pub fn descendants(root: u32, ppid_of: &HashMap<u32, u32>) -> HashSet<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, &ppid) in ppid_of {
        children.entry(ppid).or_default().push(pid);
    }
    let mut out = HashSet::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        if !out.insert(pid) {
            continue;
        }
        if let Some(kids) = children.get(&pid) {
            stack.extend(kids.iter().copied());
        }
    }
    // A root nobody knows (already reaped) is still its own tree of one.
    out
}

/// `(local_port, socket_inode)` for every `LISTEN` (`0A`) row in a
/// `/proc/net/tcp`-shaped table. Pure so tests can feed fabricated tables;
/// IPv6 rows parse the same way (the address is longer hex, the port still
/// follows the last `:`).
pub fn parse_tcp_listeners(table: &str) -> Vec<(u16, u64)> {
    let mut out = Vec::new();
    for line in table.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 || fields[3] != "0A" {
            continue;
        }
        let port = fields[1]
            .rsplit(':')
            .next()
            .and_then(|hex| u16::from_str_radix(hex, 16).ok());
        let inode = fields[9].parse::<u64>().ok();
        if let (Some(port), Some(inode)) = (port, inode) {
            out.push((port, inode));
        }
    }
    out
}

/// The inode in a `/proc/<pid>/fd` symlink target like `socket:[12345]`.
pub fn parse_socket_inode(target: &str) -> Option<u64> {
    target
        .strip_prefix("socket:[")
        .and_then(|rest| rest.strip_suffix(']'))
        .and_then(|digits| digits.parse::<u64>().ok())
}

/// The default agent-name table, per the ticket. Extended, never replaced, by
/// `[agents] names` in the config file.
pub fn default_agent_names() -> Vec<String> {
    ["claude", "codex", "opencode", "pi", "agy"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// How long a pane must be quiet before it reads as idle, when the config
/// does not say otherwise.
pub const DEFAULT_IDLE_AFTER: Duration = Duration::from_secs(10);

/// The `[agents]` section of the state dir's `config.toml`:
/// `names = ["my-agent"]` extends the default table (a renamed binary the
/// defaults cannot know), `idle_after_secs = 5` replaces the default above.
/// Missing file, missing section and unparseable lines all fall back to the
/// defaults: kinds are polled on every TUI tick, so a strict error here would
/// turn one typo into a permanently broken agents list. Full `forge config
/// check` validation is ticket #12's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    pub names: Vec<String>,
    pub idle_after: Duration,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            names: default_agent_names(),
            idle_after: DEFAULT_IDLE_AFTER,
        }
    }
}

pub fn load_agent_config(state_dir: &Path) -> AgentConfig {
    let text = match std::fs::read_to_string(state_dir.join("config.toml")) {
        Ok(text) => text,
        Err(_) => return AgentConfig::default(),
    };
    parse_agent_config(&text)
}

fn parse_agent_config(text: &str) -> AgentConfig {
    let mut config = AgentConfig::default();
    let mut extra: Vec<String> = Vec::new();
    let mut in_agents = false;
    for raw in text.lines() {
        let line = strip_comment(raw).trim().to_owned();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            in_agents = rest
                .strip_suffix(']')
                .is_some_and(|name| name.trim() == "agents");
            continue;
        }
        if !in_agents {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        match name.trim() {
            "names" => extra.extend(parse_string_list(value)),
            "idle_after_secs" => {
                if let Ok(secs) = value.trim().parse::<u64>() {
                    config.idle_after = Duration::from_secs(secs);
                }
            }
            _ => {}
        }
    }
    for name in extra {
        if !config.names.iter().any(|n| n == &name) {
            config.names.push(name);
        }
    }
    config
}

/// `"a", 'b'` items inside `[...]`, quotes stripped. Anything unquoted or
/// unterminated is skipped, not fatal (see the module note on leniency).
fn parse_string_list(value: &str) -> Vec<String> {
    let inner = value.trim();
    let inner = inner.strip_prefix('[').unwrap_or(inner);
    let inner = inner.strip_suffix(']').unwrap_or(inner);
    let mut out = Vec::new();
    for item in inner.split(',') {
        let item = item.trim();
        if item.len() >= 2
            && ((item.starts_with('"') && item.ends_with('"'))
                || (item.starts_with('\'') && item.ends_with('\'')))
        {
            out.push(item[1..item.len() - 1].to_owned());
        }
    }
    out
}

/// Cut a `#` comment, unless it sits inside a double-quoted string.
fn strip_comment(line: &str) -> String {
    let mut out = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for ch in line.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if ch == '#' {
            break;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Whole `argv` words of one process, split on NUL. `None` when the process
/// raced away or its command line is not UTF-8 text.
#[cfg(target_os = "linux")]
fn read_cmdline(pid: u32) -> Option<Vec<String>> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .ok()
        .and_then(|bytes| {
            let words: Vec<String> = bytes
                .split(|b| *b == 0)
                .filter(|w| !w.is_empty())
                .map(|w| String::from_utf8_lossy(w).into_owned())
                .collect();
            (!words.is_empty()).then_some(words)
        })
}
/// Gather the facts for one pane from `/proc`. Every lookup is best-effort --
/// processes exit and file descriptors vanish mid-scan, so a missing row means
/// "unknown", never an error.
#[cfg(target_os = "linux")]
pub fn read_facts(
    root_pid: Option<u32>,
    fg_pgid: Option<i32>,
    quiet_for: Duration,
    exited: bool,
    label: Option<String>,
) -> PaneFacts {
    let mut procs: HashMap<u32, (String, u32, i32)> = HashMap::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return PaneFacts {
            fg_pgid,
            fg_pid: None,
            fg_is_root: false,
            fg_comm: None,
            fg_argv0: None,
            fg_script: None,
            root_comm: None,
            root_script: None,
            listening_ports: Vec::new(),
            quiet_for,
            exited,
            label,
        };
    };
    for entry in dir.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        if let Some((_, comm, ppid, pgrp)) = parse_proc_stat(&stat) {
            procs.insert(pid, (comm, ppid, pgrp));
        }
    }
    let ppid_of: HashMap<u32, u32> = procs.iter().map(|(&p, (_, ppid, _))| (p, *ppid)).collect();
    let tree: HashSet<u32> = root_pid
        .map(|root| descendants(root, &ppid_of))
        .unwrap_or_default();
    // The foreground group may hold a pipeline; prefer its leader, then the
    // oldest member still in the pane's tree, then the oldest member anywhere.
    let fg_pid = fg_pgid.and_then(|pgid| {
        let mut members: Vec<u32> = procs
            .iter()
            .filter(|(_, (_, _, pgrp))| *pgrp == pgid)
            .map(|(&pid, _)| pid)
            .collect();
        members.sort_unstable();
        members
            .iter()
            .find(|pid| **pid as i64 == pgid as i64)
            .copied()
            .or_else(|| members.iter().find(|pid| tree.contains(pid)).copied())
            .or_else(|| members.into_iter().next())
    });
    let fg_comm = fg_pid.and_then(|pid| procs.get(&pid).map(|(comm, _, _)| comm.clone()));
    let fg_cmdline = fg_pid.and_then(read_cmdline);
    let fg_argv0 = fg_cmdline
        .as_deref()
        .and_then(|words| words.first().map(|argv0| short_name(argv0)));
    let fg_script = fg_cmdline.as_deref().and_then(script_arg);
    let root_cmdline = root_pid.and_then(read_cmdline);
    let root_comm = root_pid.and_then(|root| procs.get(&root).map(|(comm, _, _)| comm.clone()));
    let root_script = root_cmdline.as_deref().and_then(script_arg);
    // Sockets owned by the pane's tree, matched against the kernel's listener
    // tables by inode.
    let mut inodes: HashSet<u64> = HashSet::new();
    for pid in &tree {
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(target) = std::fs::read_link(fd.path())
                && let Some(inode) = target.to_str().and_then(parse_socket_inode)
            {
                inodes.insert(inode);
            }
        }
    }
    let mut ports: Vec<u16> = ["tcp", "tcp6"]
        .into_iter()
        .filter_map(|table| std::fs::read_to_string(format!("/proc/net/{table}")).ok())
        .flat_map(|text| parse_tcp_listeners(&text))
        .filter(|(_, inode)| inodes.contains(inode))
        .map(|(port, _)| port)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    PaneFacts {
        fg_pgid,
        fg_pid,
        fg_is_root: matches!((fg_pid, root_pid), (Some(fg), Some(root)) if fg == root),
        fg_comm,
        fg_argv0,
        fg_script,
        root_comm,
        root_script,
        listening_ports: ports,
        quiet_for,
        exited,
        label,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> PaneFacts {
        PaneFacts {
            fg_pgid: Some(100),
            fg_pid: Some(100),
            fg_is_root: true,
            fg_comm: Some("bash".into()),
            fg_argv0: Some("bash".into()),
            fg_script: None,
            root_comm: Some("bash".into()),
            root_script: None,
            listening_ports: vec![],
            quiet_for: Duration::from_secs(1),
            exited: false,
            label: None,
        }
    }

    fn agents() -> Vec<String> {
        default_agent_names()
    }

    #[test]
    fn prompt_shell_is_a_shell() {
        let out = classify(&facts(), &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(
            out,
            Classified {
                kind: PaneKind::Shell,
                port: None,
                state: PaneState::Running,
            }
        );
    }

    #[test]
    fn direct_command_is_a_command() {
        let mut f = facts();
        f.fg_comm = Some("sleep".into());
        f.fg_argv0 = Some("sleep".into());
        f.root_comm = Some("sleep".into());
        let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(out.kind, PaneKind::Command);
    }

    #[test]
    fn shell_with_a_foreground_child_is_a_command() {
        let mut f = facts();
        f.fg_pid = Some(101);
        f.fg_is_root = false;
        f.fg_comm = Some("cargo".into());
        f.fg_argv0 = Some("cargo".into());
        let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(out.kind, PaneKind::Command);
    }

    #[test]
    fn login_shell_dash_prefix_still_a_shell() {
        let mut f = facts();
        f.fg_comm = Some("bash".into());
        f.fg_argv0 = Some("-bash".into());
        let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(out.kind, PaneKind::Shell);
    }

    #[test]
    fn listener_in_the_tree_is_a_server_with_lowest_port() {
        let mut f = facts();
        f.fg_comm = Some("cargo".into());
        f.listening_ports = vec![8080, 3000];
        let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(
            out,
            Classified {
                kind: PaneKind::Server,
                port: Some(3000),
                state: PaneState::Running,
            }
        );
    }

    #[test]
    fn agent_name_in_foreground_is_an_agent() {
        for name in ["codex", "Claude", "/usr/local/bin/pi"] {
            let mut f = facts();
            f.fg_comm = Some(name.into());
            f.fg_argv0 = Some(name.into());
            let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
            assert_eq!(out.kind, PaneKind::Agent, "for {name}");
        }
    }

    #[test]
    fn extended_agent_table_matches() {
        let mut f = facts();
        f.fg_comm = Some("my-agent".into());
        let table = load_extra(&["my-agent"]);
        let out = classify(&f, &table, DEFAULT_IDLE_AFTER);
        assert_eq!(out.kind, PaneKind::Agent);
    }

    fn load_extra(extra: &[&str]) -> Vec<String> {
        let mut names = default_agent_names();
        names.extend(extra.iter().map(|s| s.to_string()));
        names
    }

    #[test]
    fn agent_root_stays_agent_behind_its_listener() {
        let mut f = facts();
        f.root_comm = Some("codex".into());
        f.fg_comm = Some("python3".into());
        f.listening_ports = vec![3000];
        let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(out.kind, PaneKind::Agent);
    }

    #[test]
    fn label_beats_even_a_server() {
        let mut f = facts();
        f.listening_ports = vec![3000];
        f.label = Some("worker".into());
        let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(
            out,
            Classified {
                kind: PaneKind::Agent,
                port: None,
                state: PaneState::Running,
            }
        );
    }

    #[test]
    fn empty_label_is_no_label() {
        let mut f = facts();
        f.label = Some(String::new());
        let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(out.kind, PaneKind::Shell);
    }

    #[test]
    fn quiet_pane_is_idle_and_dead_pane_is_exited() {
        let mut f = facts();
        f.quiet_for = Duration::from_secs(30);
        let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(out.state, PaneState::Idle);
        f.exited = true;
        let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(out.state, PaneState::Exited);
    }

    #[test]
    fn stat_with_parens_in_comm_parses() {
        // `comm` itself may hold spaces and parens; only the first `(` and
        // the last `)` delimit it.
        let row = "42 (my (weird) prog) S 7 42 42 0";
        assert_eq!(
            parse_proc_stat(row),
            Some((42, "my (weird) prog".into(), 7, 42))
        );
        assert_eq!(parse_proc_stat("garbage"), None);
    }

    #[test]
    fn tcp_table_keeps_only_listeners_with_ports() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 111 1 0000000000000000 100 0 0 10 0\n\
             1: 0100007F:0BB9 00000000:0000 06 00000000:00000000 00:00000000 00000000     0        0 222 1 0000000000000000 100 0 0 10 0\n";
        // 0BB8 is 3000, 0BB9 is 3001 but not listening (06).
        assert_eq!(parse_tcp_listeners(table), vec![(3000, 111)]);
    }

    #[test]
    fn socket_target_parses() {
        assert_eq!(parse_socket_inode("socket:[12345]"), Some(12345));
        assert_eq!(parse_socket_inode("pipe:[12345]"), None);
        assert_eq!(parse_socket_inode("/dev/pts/3"), None);
    }

    #[test]
    fn tree_collects_transitive_children() {
        // 1 -> 2 -> 3, plus an unrelated 9.
        let map: HashMap<u32, u32> = [(2, 1), (3, 2), (9, 1 - 1)].into_iter().collect();
        let tree = descendants(1, &map);
        assert!(tree.contains(&1) && tree.contains(&2) && tree.contains(&3));
        assert!(!tree.contains(&9));
    }

    #[test]
    fn script_behind_an_interpreter_is_an_agent() {
        // `sh /tmp/x/codex` with a `sleep` child in front: the foreground
        // names are the interpreter and the sleeper, but the root runs the
        // agent-table script.
        let mut f = facts();
        f.fg_pid = Some(101);
        f.fg_is_root = false;
        f.fg_comm = Some("sleep".into());
        f.fg_argv0 = Some("sleep".into());
        f.fg_script = None;
        f.root_comm = Some("sh".into());
        f.root_script = Some("codex".into());
        let out = classify(&f, &agents(), DEFAULT_IDLE_AFTER);
        assert_eq!(out.kind, PaneKind::Agent);
    }

    #[test]
    fn inline_shell_text_is_not_a_script() {
        // `sh -c '...'` has no script argument: the flag is never a program.
        assert_eq!(
            script_arg(&["sh".into(), "-c".into(), "codex".into()]),
            None
        );
        assert_eq!(
            script_arg(&["/bin/sh".into(), "/tmp/x/codex".into()]),
            Some("codex".into())
        );
        assert_eq!(
            script_arg(&["/usr/bin/env".into(), "node".into(), "/tmp/x/pi".into()]),
            Some("pi".into())
        );
        assert_eq!(script_arg(&["sleep".into(), "30".into()]), None);
    }

    #[test]
    fn program_names_match_by_basename() {
        assert!(is_agent_name("/usr/local/bin/codex", &agents()));
        assert!(is_agent_name("Claude", &agents()));
        assert!(!is_agent_name("sleep", &agents()));
        assert!(!is_agent_name("", &agents()));
    }

    #[test]
    fn config_extends_names_and_idle() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[agents]\nnames = [\"my-agent\", 'other']\nidle_after_secs = 5\n",
        )
        .unwrap();
        let config = load_agent_config(dir.path());
        assert!(config.names.contains(&"my-agent".to_owned()));
        assert!(config.names.contains(&"claude".to_owned()));
        assert_eq!(config.idle_after, Duration::from_secs(5));
    }

    #[test]
    fn missing_config_means_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let config = load_agent_config(dir.path());
        assert_eq!(config, AgentConfig::default());
    }
}
