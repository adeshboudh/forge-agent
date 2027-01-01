//! The `forge` binary. It reads configuration, wires the parts together and
//! renders events. No agent logic here (ARCHITECTURE.md section 16).

/// HOME on Unix and in Git Bash, USERPROFILE otherwise.
const NO_HOME: &str = "neither HOME nor USERPROFILE is set";

mod approval;
mod attach;
mod chat;
mod connect;
mod detach;
mod input;
mod render;
mod tui;
mod update;

use std::env;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::SystemTime;

use chat::{Accounts, Input};
use clap::{Parser, Subcommand};
use forge::agent::compaction::CompactionConfig;
use forge::agent::events::StopReason;
use forge::agent::instructions;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::catalog::{ProviderInfo, find};
use forge::providers::credentials::{Resolved, resolve_key};
use forge::providers::selection::Selection;
use forge::providers::switchboard::Switchboard;
use forge::providers::vault::Vault;
use forge::security::allow::Allowed;
use forge::security::permissions::{Approver, PermissionMode};
use forge::session::control::{self, Request};
use forge::session::list::list;
use forge::session::store::JsonlSession;
use forge::session::{EventLog, last_cwd};
use forge::skills;
use forge::tasks::Tasks;
use forge::tools::bash::{Bash, BashOrTask};
use forge::tools::edit_file::EditFile;
use forge::tools::find_files::FindFiles;
use forge::tools::grep::Grep;
use forge::tools::list_directory::ListDirectory;
use forge::tools::load_skill::LoadSkill;
use forge::tools::read_file::ReadFile;
use forge::tools::registry::ToolRegistry;
use forge::tools::stop_task::StopTask;
use forge::tools::todo_write::TodoWrite;
use forge::tools::write_file::WriteFile;
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

/// An educational coding-agent harness.
#[derive(Parser)]
// `forge ps` would otherwise be read as the prompt "ps", and the prompt is
// required only when no subcommand is given.
#[command(
    version,
    about,
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
struct Cli {
    /// What the agent should do. Without one, forge opens the full-screen
    /// interface (the same as `forge tui`).
    prompt: Option<String>,
    /// With no prompt, chat on plain lines instead of the full screen.
    #[arg(long)]
    plain: bool,
    #[command(subcommand)]
    command: Option<Command>,
    /// Model to use [env: FORGE_MODEL]
    #[arg(long)]
    model: Option<String>,
    /// What forge may do without asking.
    #[arg(long, value_name = MODES, value_parser = parse_mode, default_value = DEFAULT_MODE)]
    mode: PermissionMode,
    /// Ask nothing, destructive commands included. Only for a machine or
    /// container you can throw away. Your own deny and ask rules still count.
    #[arg(long, conflicts_with = "mode")]
    dangerously_skip_permissions: bool,
    /// The model's context window in tokens. Turns on pruning of old tool
    /// results once 75% of it, or 400k tokens, is used. Without it, the window is taken from
    /// the cached model list (models.dev) when the model is in it; when it
    /// is not, nothing is ever pruned.
    #[arg(long)]
    context_window: Option<u64>,
    #[command(flatten)]
    limits: Limits,
    /// Continue an earlier session, by the id forge printed when it started.
    /// The prompt becomes the next message in that conversation.
    #[arg(long, value_name = "ID")]
    resume: Option<String>,
    /// Run in the background and print the session id. Approvals wait until
    /// `forge attach` answers them; `forge cancel` stops the session.
    #[arg(long)]
    detach: bool,
    /// Internal: this process is the detached session with this id.
    #[arg(long, hide = true, value_name = "ID")]
    worker: Option<String>,
    /// Internal: nobody typed anything, a background task of this session ended.
    #[arg(long, hide = true, requires = "resume")]
    woken: bool,
    /// Internal: this process runs the background task in this folder
    /// (`tasks::runner`).
    #[arg(long, hide = true, value_name = "DIR", exclusive = true)]
    task: Option<PathBuf>,
    /// Internal: a person is at a screen that can show `ask_user`'s questions
    /// (the TUI passes it). Without one the tool is not offered, because a
    /// script that stopped to ask would never be answered.
    #[arg(long, hide = true)]
    ask_user: bool,
    /// Internal: read the prompt from this file, and delete it. A prompt too
    /// long for a command line comes this way (see `detach::start`).
    #[arg(long, hide = true, value_name = "PATH", conflicts_with = "prompt")]
    prompt_file: Option<std::path::PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// List sessions and what each is doing.
    Ps,
    /// Type a task and watch the agent do it, answering its questions.
    /// Closing it never stops it.
    Tui {
        /// What the agent should do. Without one, the screen asks.
        prompt: Option<String>,
        /// Watch an existing session (the id `forge ps` shows) instead.
        #[arg(long, value_name = "ID", conflicts_with = "prompt")]
        session: Option<String>,
        /// Model to use [env: FORGE_MODEL]
        #[arg(long)]
        model: Option<String>,
        /// What forge may do without asking.
        #[arg(long, value_name = MODES, value_parser = parse_mode, default_value = DEFAULT_MODE)]
        mode: PermissionMode,
        /// Ask nothing, destructive commands included. Only for a machine or
        /// container you can throw away. Your own deny and ask rules still count.
        #[arg(long, conflicts_with = "mode")]
        dangerously_skip_permissions: bool,
        /// The model's context window in tokens (see `forge --help`). Without
        /// it the window is read from the model list (models.dev), when listed.
        #[arg(long)]
        context_window: Option<u64>,
        #[command(flatten)]
        limits: Limits,
    },
    /// Watch a session and answer its approvals. Closing this never stops it.
    Attach {
        /// The id `forge ps` shows.
        id: String,
    },
    /// Stop a running session.
    Cancel {
        /// The id `forge ps` shows.
        id: String,
    },
    /// List the other agent programs installed here (Claude Code, Codex,
    /// OpenCode). Nothing is run to find them.
    Agents,
    /// Replace this forge with the latest release.
    Update,
    /// Add skills from a plugin: a git repository or a folder.
    Plugin {
        #[command(subcommand)]
        action: PluginAction,
    },
    /// Give a finished session a name (`forge ps` shows it). Without one, a
    /// session is called what its first message said.
    Rename {
        /// The id `forge ps` shows.
        id: String,
        /// The new name (several words are fine).
        #[arg(required = true)]
        name: Vec<String>,
    },
    /// Take back what the last run did to the files, commands included. Shows
    /// the list and asks first. Files changed since the run are left alone.
    Undo {
        /// The id `forge ps` shows. Default: the newest session of this folder
        /// that has something to undo.
        id: Option<String>,
        /// Do not ask.
        #[arg(short, long)]
        yes: bool,
    },
    /// Add single skills from a git repository or a folder.
    Skill {
        #[command(subcommand)]
        action: SkillAction,
    },
}

#[derive(Subcommand)]
enum SkillAction {
    /// Install skills, like `npx skills add`. It looks first: it clones the
    /// repository, shows the skills it holds, and asks before copying. They go
    /// to .agents/skills in this project, or in your home folder with -g.
    Install {
        /// owner/repo (GitHub), an https:// git address, or a folder.
        #[arg(allow_hyphen_values = false)]
        target: String,
        /// Install this skill (repeat for more; '*' for all of them).
        #[arg(short, long = "skill", value_name = "NAME")]
        skills: Vec<String>,
        /// Only list the skills the source holds.
        #[arg(short, long)]
        list: bool,
        /// Look for skills only inside this folder of the source.
        #[arg(long, value_name = "FOLDER")]
        path: Option<String>,
        /// Install into ~/.agents/skills instead of this project's.
        #[arg(short, long)]
        global: bool,
        /// Name for a single skill (default: its folder's name).
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
        /// Install without asking. Needed when there is no terminal.
        #[arg(short, long)]
        yes: bool,
    },
    /// List the skills in this project and in your home folder.
    List,
    /// Delete an installed skill's folder. It asks first; there is no undo.
    Remove {
        /// The name `forge skill list` shows.
        name: String,
        /// The one in your home folder (~/.agents/skills), not this project's.
        #[arg(short, long)]
        global: bool,
        /// Remove without asking. Needed when there is no terminal.
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum PluginAction {
    /// Install a plugin. It looks first: it clones the repository, prints the
    /// skills it holds and what will not load, and asks before copying
    /// anything. Nothing in a plugin is run.
    Install {
        /// owner/repo (GitHub), an https:// git address, or a folder.
        #[arg(allow_hyphen_values = false)]
        target: String,
        /// Name to install it under (default: the repository or folder name).
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
        /// Install without asking. Needed when there is no terminal.
        #[arg(short, long)]
        yes: bool,
    },
    /// List what is installed, whether it is on, and what will not load.
    List,
    /// Delete an installed plugin's folder. It asks first; there is no undo.
    Remove {
        /// The name `forge plugin list` shows.
        name: String,
        /// Remove without asking. Needed when there is no terminal.
        #[arg(short, long)]
        yes: bool,
    },
}

/// How long one run may go. The defaults (30 turns, 100 tool calls) are for
/// working with a person watching; a long unattended task needs more.
#[derive(clap::Args, Clone, Copy, Default)]
struct Limits {
    /// Most model replies in one run [default: 30]
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    max_turns: Option<u32>,
    /// Most tool calls in one run [default: 100]
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    max_tool_calls: Option<u32>,
    /// Most seconds one run may take; at the limit it stops and records what
    /// is open [default: none]
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
    time_limit: Option<u64>,
}

const MODES: &str = "plan|work|auto";
/// What `forge` starts in when nobody says. Not `PermissionMode::default()`,
/// which is for code that uses forge as a library and named no mode: that stays
/// `work`, the one that asks more.
const DEFAULT_MODE: &str = "auto";
const SKIP: &str = "--dangerously-skip-permissions";

/// `plan` reads only, `work` asks before changes, `auto` asks before destroying
/// something. The old names are errors, not aliases: `full` asked about every
/// command and `auto` does not, so an alias would quietly drop a protection.
fn parse_mode(name: &str) -> Result<PermissionMode, String> {
    match PermissionMode::from_label(name) {
        Some(PermissionMode::Bypass) => Err(format!("use {SKIP}")),
        Some(mode) => Ok(mode),
        None => Err(match name {
            "full" => "`full` is gone. `auto` edits files and runs commands without asking, and \
                       asks before destructive ones; `work` asks about each"
                .into(),
            "sandbox" => format!("`sandbox` is gone. In a disposable container, use {SKIP}"),
            _ => format!("the modes are {MODES}"),
        }),
    }
}

/// The flag wins over the default of `--mode`; clap refuses both together.
fn mode_of(mode: PermissionMode, skip: bool) -> PermissionMode {
    if skip { PermissionMode::Bypass } else { mode }
}

/// A problem with how forge was invoked, as opposed to a failed run.
const USAGE: u8 = 2;

/// How a detached worker says it hit an error, as opposed to a run that ended
/// for a recorded reason (exit 1) or well (exit 0). The command that started
/// it reads this, because its stderr text is not a protocol: it also carries
/// notices that look just like errors.
pub const WORKER_ERROR: u8 = 70;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    // Diagnostics go to stderr so stdout stays clean for the answer.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let mut cli = Cli::parse();
    if let Some(path) = cli.prompt_file.take() {
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let _ = std::fs::remove_file(&path);
                cli.prompt = Some(text);
            }
            Err(e) => {
                eprintln!("forge: cannot read the prompt file {}: {e}", path.display());
                return ExitCode::from(WORKER_ERROR);
            }
        }
    }

    if let Some(dir) = &cli.task {
        return match forge::tasks::runner::run(dir).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("forge: {error}");
                ExitCode::FAILURE
            }
        };
    }

    // None of these involve the model, so none needs a key.
    match &cli.command {
        Some(Command::Ps) => return ps(),
        Some(Command::Tui {
            prompt,
            session,
            model,
            mode,
            dangerously_skip_permissions,
            context_window,
            limits,
        }) => {
            // The same options a detached run takes, minus the prompt.
            let mode = mode_of(*mode, *dangerously_skip_permissions);
            let worker = worker_args(model, mode, *context_window, *limits, None, None);
            return tui(worker, prompt.clone(), session.clone()).await;
        }
        Some(Command::Attach { id }) => return attach(id).await,
        Some(Command::Cancel { id }) => return cancel(id).await,
        Some(Command::Update) => return update::update().await,
        Some(Command::Agents) => return agents(),
        Some(Command::Plugin { action }) => return plugin(action).await,
        Some(Command::Skill { action }) => return skill(action).await,
        Some(Command::Rename { id, name }) => return rename(id, &name.join(" ")),
        Some(Command::Undo { id, yes }) => return undo(id.as_deref(), *yes).await,
        None => {}
    }

    // No prompt means a chat, which needs a person: approvals are typed and
    // Ctrl-C is a keypress. Piped input is a mistake in how forge was invoked.
    if cli.detach && cli.prompt.is_none() {
        eprintln!("forge: --detach needs a prompt: there is nobody to chat with in the background");
        return ExitCode::from(USAGE);
    }
    if cli.prompt.is_none() && !std::io::stdin().is_terminal() {
        eprintln!(
            "forge: no prompt given, and stdin is not a terminal, so there is nobody to chat \
             with. Give a prompt: forge \"...\""
        );
        return ExitCode::from(USAGE);
    }

    // Bare `forge` opens the screen. A resumed session, a detached run, a
    // worker and `--plain` keep the line chat: each of them is something the
    // screen does not take (the screen starts its own workers, and resumes by
    // watching a session, not by continuing it).
    if cli.prompt.is_none() && !cli.plain && cli.resume.is_none() && cli.worker.is_none() {
        let mode = mode_of(cli.mode, cli.dangerously_skip_permissions);
        let worker = worker_args(&cli.model, mode, cli.context_window, cli.limits, None, None);
        return tui(worker, None, None).await;
    }

    // Commands run as the same user, and would otherwise read the API key from
    // /proc/<forge>/environ. A non-dumpable process hides it and refuses
    // debuggers.
    #[cfg(target_os = "linux")]
    if let Err(error) =
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
    {
        tracing::warn!(%error, "cannot hide this process from the commands it runs");
    }

    let startup = match startup() {
        Ok(startup) => startup,
        Err(error) => {
            eprintln!("forge: {error}");
            return ExitCode::from(USAGE);
        }
    };
    // With a prompt there is no chat to type /connect in, so a missing key is
    // an error. Without one the chat opens and /connect can fix it.
    if startup.needs_key && cli.prompt.is_some() {
        eprintln!("forge: {}", startup.missing_key_message());
        return ExitCode::from(USAGE);
    }
    let worker = cli.worker.is_some();
    // The worker is the detached copy; this is the command that started it.
    let outcome = if cli.detach && !worker {
        detach(&cli).await.map(|()| StopReason::FinalResponse)
    } else {
        run(cli, startup).await
    };
    match outcome {
        Ok(StopReason::FinalResponse) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("forge: {error}");
            ExitCode::from(if worker { WORKER_ERROR } else { 1 })
        }
    }
}

/// First run after keys moved to the OS secret store: carry the old plaintext
/// file's keys over and delete it. Says what it did; on failure the file is
/// left whole and the person is told how to keep using it.
fn move_old_keys(vault: &Vault) {
    use forge::providers::vault::Migration;
    match vault.migrate_legacy_file() {
        Ok(Migration::Nothing) => {}
        Ok(Migration::Moved(names)) => eprintln!(
            "forge: moved your stored keys ({}) into the secret store and deleted credentials.json",
            names.join(", ")
        ),
        Err(why) => eprintln!(
            "forge: could not move credentials.json into the secret store: {why}. \
             It is untouched; to keep using the file, set FORGE_SECRET_STORE=file"
        ),
    }
}

/// Which provider, key and model this process starts with.
struct Startup {
    provider: &'static ProviderInfo,
    key: Option<String>,
    /// The provider wants a key and there is none. Not an error by itself: a
    /// chat can still open and `/connect` can supply one.
    needs_key: bool,
    /// What `/connect` chose, used when no flag or variable names a model.
    chosen_model: Option<String>,
}

/// The provider is what `/connect` selected, else Meta (the only one before
/// `/connect` existed). The key is the provider's environment variable if set,
/// else the stored one. A damaged settings file is an error, not a quiet
/// fallback to Meta: that would send a user's code to a provider they did
/// not choose.
fn startup() -> Result<Startup, String> {
    let home = forge::platform::home_dir().ok_or(NO_HOME)?;
    let dir = home.join(".forge-agent");
    let selected = Selection::in_dir(&dir)
        .selected()
        .map_err(|e| e.to_string())?;
    let id = selected.as_ref().map_or("meta", |s| s.provider.as_str());
    let provider = find(id).ok_or_else(|| {
        format!("the selected provider {id:?} is not one this forge knows; run /connect again")
    })?;
    let env_var = |name: &str| env::var(name).ok();
    let vault = Vault::open(&dir, &env_var);
    move_old_keys(&vault);
    // A secret store that cannot be reached is a warning, not the end: the
    // chat still opens, and the environment variable or /connect can supply a key.
    let resolved = resolve_key(provider, env_var, &vault).unwrap_or_else(|why| {
        eprintln!("forge: cannot read the stored key: {why}");
        Resolved::Missing
    });
    let needs_key = matches!(resolved, Resolved::Missing);
    let key = match resolved {
        Resolved::Key(key, _) => Some(key.expose().to_owned()),
        Resolved::NoKeyNeeded | Resolved::Missing => None,
    };
    Ok(Startup {
        provider,
        key,
        needs_key,
        chosen_model: selected.map(|s| s.model),
    })
}

impl Startup {
    fn missing_key_message(&self) -> String {
        let var = self
            .provider
            .key_env
            .unwrap_or("the provider's key variable");
        format!(
            "set {var} to your {} key, or run forge with no prompt and use /connect.",
            self.provider.name
        )
    }

    /// What to talk to, or `None` when there is no key or no model yet.
    /// `named` is a model asked for on the command line or in `FORGE_MODEL`.
    fn connection(self, named: Option<String>) -> Option<Connection> {
        if self.needs_key {
            return None;
        }
        let model = named
            .or(self.chosen_model)
            .or_else(|| self.provider.default_model.map(str::to_owned))?;
        let effort = forge::platform::home_dir().and_then(|home| {
            Selection::in_dir(home.join(".forge-agent")).thinking(self.provider.id, &model)
        });
        Some(Connection {
            provider: self.provider,
            key: self.key,
            effort,
            model,
        })
    }
}

/// A provider, its key and a model: everything needed to make requests.
/// No `Debug`, because the key is in it.
struct Connection {
    provider: &'static ProviderInfo,
    key: Option<String>,
    model: String,
    /// How hard the model should think, as chosen for it with `/thinking`.
    effort: Option<String>,
}

impl PartialEq for Connection {
    fn eq(&self, other: &Self) -> bool {
        self.provider.id == other.provider.id
            && self.key == other.key
            && self.model == other.model
            && self.effort == other.effort
    }
}

impl Connection {
    /// Send the session's requests here from now on.
    fn attach(self, board: &Switchboard) -> Result<(), Box<dyn std::error::Error>> {
        let endpoint = self.provider.endpoint(|name| env::var(name).ok());
        let adapter = forge::providers::connect(self.provider, &endpoint, self.key)?;
        board.connect_thinking(self.provider.id, adapter, self.model, self.effort);
        Ok(())
    }

    /// Meta's discounted models are paid for with data, so say so each time
    /// one is picked.
    fn data_notice(&self) -> Option<String> {
        self.model.ends_with("-contributor").then(|| {
            format!(
                "{} lets Meta train on your prompts, files and replies. \
                 Use a model without -contributor to opt out.",
                self.model
            )
        })
    }
}

/// Points the running session at whatever `/connect` or `/logout` just left on
/// disk. Compares before and after, so cancelling a prompt, or logging out of
/// a provider that is not in use, changes nothing.
struct LiveAccounts<A> {
    inner: A,
    board: Arc<Switchboard>,
}

impl<A: Accounts> LiveAccounts<A> {
    fn current() -> Option<Connection> {
        startup().ok()?.connection(None)
    }

    fn apply<W: Write>(&self, before: Option<Connection>, out: &mut W) -> std::io::Result<()> {
        let after = Self::current();
        if after == before {
            return Ok(());
        }
        match after {
            Some(connection) => {
                let notice = connection.data_notice();
                let label = format!("{} / {}", connection.provider.id, connection.model);
                match connection.attach(&self.board) {
                    Ok(()) => writeln!(out, "now using {label}")?,
                    Err(error) => writeln!(out, "connected, but cannot use it: {error}")?,
                }
                if let Some(notice) = notice {
                    writeln!(out, "{notice}")?;
                }
            }
            None => {
                self.board.disconnect();
                writeln!(out, "no provider connected. Type /connect to add one.")?;
            }
        }
        Ok(())
    }
}

impl<A: Accounts> Accounts for LiveAccounts<A> {
    async fn connect<I: Input, W: Write>(
        &mut self,
        args: &str,
        input: &mut I,
        out: &mut W,
        interrupt: &Notify,
    ) -> std::io::Result<()> {
        let before = Self::current();
        self.inner.connect(args, input, out, interrupt).await?;
        self.apply(before, out)
    }

    async fn logout<W: Write>(&mut self, args: &str, out: &mut W) -> std::io::Result<()> {
        let before = Self::current();
        self.inner.logout(args, out).await?;
        self.apply(before, out)
    }
}

fn home_sessions() -> Result<PathBuf, String> {
    let home = forge::platform::home_dir().ok_or(NO_HOME)?;
    Ok(sessions_dir(&home))
}

/// What the worker is run with: this command's own options, minus `--detach`.
fn worker_args(
    model: &Option<String>,
    mode: PermissionMode,
    context_window: Option<u64>,
    limits: Limits,
    resume: Option<&String>,
    prompt: Option<&String>,
) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(model) = model {
        args.extend(["--model".into(), model.clone()]);
    }
    if mode == PermissionMode::Bypass {
        args.push(SKIP.into());
    } else {
        args.extend(["--mode".into(), mode.label().to_owned()]);
    }
    if let Some(window) = context_window {
        args.extend(["--context-window".into(), window.to_string()]);
    }
    if let Some(n) = limits.max_turns {
        args.extend(["--max-turns".into(), n.to_string()]);
    }
    if let Some(n) = limits.max_tool_calls {
        args.extend(["--max-tool-calls".into(), n.to_string()]);
    }
    if let Some(n) = limits.time_limit {
        args.extend(["--time-limit".into(), n.to_string()]);
    }
    if let Some(id) = resume {
        args.extend(["--resume".into(), id.clone()]);
    }
    args.extend(prompt.cloned());
    args
}

async fn detach(cli: &Cli) -> Result<(), Box<dyn std::error::Error>> {
    let sessions = home_sessions()?;
    // A resumed session keeps its id; a new one gets a fresh one.
    let id = cli.resume.clone().unwrap_or_else(new_session_id);
    let args = worker_args(
        &cli.model,
        mode_of(cli.mode, cli.dangerously_skip_permissions),
        cli.context_window,
        cli.limits,
        cli.resume.as_ref(),
        None,
    );
    detach::start(&sessions, &id, &args, cli.prompt.as_deref()).await?;
    println!("{id}");
    eprintln!("forge: running in the background. Watch it with: forge attach {id}");
    Ok(())
}

async fn attach(id: &str) -> ExitCode {
    let result = match home_sessions() {
        Ok(sessions) => attach::attach(&sessions, id)
            .await
            .map_err(|e| e.to_string()),
        Err(error) => Err(error),
    };
    match result {
        Ok(StopReason::FinalResponse) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("forge: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn cancel(id: &str) -> ExitCode {
    let sent = match home_sessions() {
        Ok(sessions) => control::send(&sessions, id, &Request::Cancel)
            .await
            .map_err(|e| e.to_string()),
        Err(error) => Err(error),
    };
    match sent {
        Ok(()) => {
            eprintln!("forge: asked {id} to stop");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("forge: {error}");
            ExitCode::FAILURE
        }
    }
}

/// NAIVE: unique enough for one user, but a long number to copy. `forge ps`
/// lists them, so nobody has to.
pub(crate) fn new_session_id() -> String {
    format!(
        "{}-{}",
        jiff::Timestamp::now().as_millisecond(),
        std::process::id()
    )
}

fn sessions_dir(home: &Path) -> PathBuf {
    home.join(".forge-agent/sessions")
}

async fn tui(worker: Vec<String>, prompt: Option<String>, session: Option<String>) -> ExitCode {
    // A full-screen view needs a screen; into a pipe it would write escape codes.
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("forge: tui needs a terminal. For a script, use: forge ps");
        return ExitCode::from(USAGE);
    }
    // The view blocks on the keyboard, so it gets its own thread; it sends
    // requests back through this runtime's handle.
    let runtime = tokio::runtime::Handle::current();
    // A day-old or missing price list is refreshed in the background, for the
    // next session to read: a plain GET of a public file, carrying nothing
    // about the user. `FORGE_PRICES_URL` points it elsewhere, or "off".
    if let Some(home) = forge::platform::home_dir() {
        let dir = home.join(".forge-agent");
        // `forge tui` is often the first thing run after an update.
        move_old_keys(&Vault::open(&dir, &|name| env::var(name).ok()));
        let url = env::var("FORGE_PRICES_URL")
            .unwrap_or_else(|_| forge::providers::pricing::SOURCE.to_owned());
        tokio::spawn(async move {
            let _ = forge::providers::pricing::refresh(&dir, &url, false).await;
        });
        // The same once a day for "is there a newer forge?", asked of GitHub.
        // `FORGE_UPDATE_URL=off` stops it.
        let dir = home.join(".forge-agent");
        tokio::spawn(async move { update::check(&dir).await });
    }
    let result = match home_sessions() {
        Ok(dir) => {
            tokio::task::spawn_blocking(move || tui::run(&dir, runtime, worker, session, prompt))
                .await
                .map_err(|e| e.to_string())
                .and_then(|ran| ran.map_err(|e| e.to_string()))
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(last) => {
            if let Some(id) = last {
                eprintln!(
                    "forge: session {id} keeps running. Back to it: forge tui --session {id}"
                );
            }
            // Again here, where the command can be typed. Whoever opened
            // straight into a session never saw the start screen.
            if let Some(version) = forge::platform::home_dir()
                .and_then(|home| update::available(&home.join(".forge-agent")))
            {
                eprintln!(
                    "forge: v{version} is out, this is v{}. Update with: forge update",
                    env!("CARGO_PKG_VERSION")
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("forge: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `forge plugin ...`. The work is in `forge::plugin_cli`; this only gathers
/// what it needs from the process (home, cwd, whether a person is there) and
/// turns Ctrl-C into a cancel, so a clone in progress is deleted, not left behind.
async fn plugin(action: &PluginAction) -> ExitCode {
    let Some(home) = forge::platform::home_dir() else {
        eprintln!("forge plugin: {NO_HOME}");
        return ExitCode::from(USAGE);
    };
    let (target, name, yes) = match action {
        PluginAction::List => {
            let code = forge::plugin_cli::list(&home, &mut std::io::stdout(), &mut std::io::stderr());
            return ExitCode::from(code);
        }
        PluginAction::Remove { name, yes } => {
            let code = forge::plugin_cli::remove(
                &home,
                name,
                *yes,
                std::io::stdin().is_terminal(),
                &mut std::io::stdin().lock(),
                &mut std::io::stdout(),
                &mut std::io::stderr(),
            );
            return ExitCode::from(code);
        }
        PluginAction::Install { target, name, yes } => (target.clone(), name.clone(), *yes),
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let interactive = std::io::stdin().is_terminal();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = cancel.clone();
    let work = tokio::task::spawn_blocking(move || {
        let stdin = std::io::stdin();
        forge::plugin_cli::install(
            &forge::plugin_cli::Install {
                home: &home,
                cwd: &cwd,
                target: &target,
                name: name.as_deref(),
                yes,
                interactive,
                protocols: &["https"],
            },
            &mut stdin.lock(),
            &mut std::io::stdout(),
            &mut std::io::stderr(),
            &flag,
        )
    });
    tokio::pin!(work);
    let code = tokio::select! {
        done = &mut work => done,
        _ = tokio::signal::ctrl_c() => {
            // The clone stops and deletes itself; wait for that to finish.
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            work.await
        }
    };
    ExitCode::from(code.unwrap_or(1))
}

/// `forge skill ...`. Same shape as `plugin`: the work is in `forge::skill_cli`,
/// and Ctrl-C cancels a clone in progress so it is deleted, not left behind.
async fn skill(action: &SkillAction) -> ExitCode {
    let Some(home) = forge::platform::home_dir() else {
        eprintln!("forge skill: {NO_HOME}");
        return ExitCode::from(USAGE);
    };
    let (target, skills, list, path, global, name, yes) = match action {
        SkillAction::List => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let code = forge::skill_cli::list(&home, &cwd, &mut std::io::stdout(), &mut std::io::stderr());
            return ExitCode::from(code);
        }
        SkillAction::Remove { name, global, yes } => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let code = forge::skill_cli::remove(
                &home,
                &cwd,
                name,
                *global,
                *yes,
                std::io::stdin().is_terminal(),
                &mut std::io::stdin().lock(),
                &mut std::io::stdout(),
                &mut std::io::stderr(),
            );
            return ExitCode::from(code);
        }
        SkillAction::Install { target, skills, list, path, global, name, yes } => {
            (target, skills, list, path, global, name, yes)
        }
    };
    let (target, skills, list, path, global, name, yes) =
        (target.clone(), skills.clone(), *list, path.clone(), *global, name.clone(), *yes);
    let cwd = std::env::current_dir().unwrap_or_default();
    let interactive = std::io::stdin().is_terminal();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = cancel.clone();
    let work = tokio::task::spawn_blocking(move || {
        let stdin = std::io::stdin();
        forge::skill_cli::install(
            &forge::skill_cli::Install {
                home: &home,
                cwd: &cwd,
                target: &target,
                skills: &skills,
                path: path.as_deref(),
                name: name.as_deref(),
                list,
                global,
                yes,
                interactive,
                protocols: &["https"],
            },
            &mut stdin.lock(),
            &mut std::io::stdout(),
            &mut std::io::stderr(),
            &flag,
        )
    });
    tokio::pin!(work);
    let code = tokio::select! {
        done = &mut work => done,
        _ = tokio::signal::ctrl_c() => {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            work.await
        }
    };
    ExitCode::from(code.unwrap_or(1))
}

/// `forge rename <id> <name...>`. The work is `session::name::rename`.
fn rename(id: &str, name: &str) -> ExitCode {
    let Some(home) = forge::platform::home_dir() else {
        eprintln!("forge rename: {NO_HOME}");
        return ExitCode::from(USAGE);
    };
    match forge::session::name::rename(&sessions_dir(&home), id, name) {
        Ok(done) => {
            println!("{id} is now called: {done}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("forge rename: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn undo(id: Option<&str>, yes: bool) -> ExitCode {
    match try_undo(id, yes).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("forge undo: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn try_undo(id: Option<&str>, yes: bool) -> Result<bool, Box<dyn std::error::Error>> {
    use forge::session::store::{log_path, read_events};
    let home = forge::platform::home_dir().ok_or(NO_HOME)?;
    let sessions = sessions_dir(&home);
    let here = std::env::current_dir()?.canonicalize()?;
    let id = match id {
        Some(id) => id.to_owned(),
        None => forge::session::list::list(&sessions)?
            .into_iter()
            .filter(|s| {
                s.summary
                    .as_ref()
                    .is_ok_and(|s| s.cwd.as_deref() == Some(here.to_string_lossy().as_ref()))
            })
            .map(|s| s.id)
            .find(|id| {
                read_events(&log_path(&sessions, id)).is_ok_and(|e| forge::undo::can_undo(&e))
            })
            .ok_or("no session of this folder has anything to undo")?,
    };
    let pending = forge::undo::Pending::open(&home, &sessions, &id).await?;
    let skipped = |list: &[(String, &str)]| {
        for (name, why) in list {
            println!("  leave    {} ({why})", render::clean(name));
        }
    };
    println!("{} in {}:", id, pending.workspace.display());
    for name in &pending.plan.restore {
        println!("  put back {}", render::clean(name));
    }
    for name in &pending.plan.remove {
        println!("  delete   {}", render::clean(name));
    }
    skipped(&pending.plan.skipped);
    if !pending.plan.is_empty() && !yes {
        if !std::io::stdin().is_terminal() {
            return Err("there is no terminal to ask on; add --yes to undo without asking".into());
        }
        eprint!("Undo this? [y/N] ");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
            println!("Nothing was changed.");
            return Ok(false);
        }
    }
    let known = pending.plan.skipped.len();
    let done = pending.confirm().await?;
    skipped(&done.skipped[known..]);
    println!("{} put back, {} deleted.", done.restore.len(), done.remove.len());
    Ok(true)
}

fn agents() -> ExitCode {
    let dirs = forge::agents::search_path(
        std::env::var_os("PATH"),
        forge::platform::home_dir().as_deref(),
    );
    print!("{}", forge::agents::table(&forge::agents::discover(&dirs)));
    if let Some(home) = forge::platform::home_dir() {
        let folder = forge::agents::profile::user_dir(&home);
        println!();
        print!(
            "{}",
            forge::agents::profile::table(&forge::agents::profile::load(&folder), &folder)
        );
    }
    ExitCode::SUCCESS
}

fn ps() -> ExitCode {
    let listed = forge::platform::home_dir()
        .ok_or_else(|| NO_HOME.to_owned())
        .and_then(|home| list(&sessions_dir(&home)).map_err(|e| e.to_string()));
    match listed {
        Ok(sessions) => {
            print!("{}", render::session_table(&sessions, SystemTime::now()));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("forge: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli, startup: Startup) -> Result<StopReason, Box<dyn std::error::Error>> {
    let prompt = cli.prompt.clone();
    let workspace = env::current_dir()?;
    // The runtime holds one provider for the whole session. A first-time user
    // has none yet, so it holds this, and /connect points it somewhere.
    let board = Arc::new(Switchboard::new());
    let named = cli.model.clone().or_else(|| env::var("FORGE_MODEL").ok());
    let needs_key = startup.needs_key;
    match startup.connection(named) {
        Some(connection) => {
            if let Some(notice) = connection.data_notice() {
                eprintln!("forge: {notice}");
            }
            connection.attach(&board)?;
        }
        None if needs_key => {}
        None => {
            return Err(
                "no model chosen: pass --model, or run forge with no prompt and use /connect"
                    .into(),
            );
        }
    }
    let home = forge::platform::home_dir().ok_or(NO_HOME)?;
    // Before anything starts: limits that cannot be applied stop the run.
    let limits = forge::security::settings::load(&home)?;
    let hooks = forge::agent::hooks::load(&home, &workspace)?;
    let confine = limits
        .confine
        .map(|c| forge::security::confine::Confine::new(&c, &home, &workspace))
        .transpose()?;
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(ReadFile))?;
    registry.register(Arc::new(ListDirectory))?;
    registry.register(Arc::new(FindFiles))?;
    registry.register(Arc::new(Grep))?;
    registry.register(Arc::new(EditFile))?;
    registry.register(Arc::new(WriteFile))?;
    registry.register(Arc::new(TodoWrite))?;
    if cli.ask_user {
        registry.register(Arc::new(forge::tools::ask_user::AskUser))?;
    }

    // The command that detached us chose the id, so it can print it.
    let id = cli.worker.clone().unwrap_or_else(new_session_id);
    // Only with a screen: somebody has to hear that a task ended.
    let owner = cli.resume.as_ref().unwrap_or(&id);
    let tasks = match env::current_exe() {
        Ok(forge) if cli.ask_user => Some(Tasks::new(&sessions_dir(&home), owner, forge)),
        _ => None,
    };
    match &tasks {
        Some(tasks) => {
            registry.register(Arc::new(BashOrTask(tasks.clone())))?;
            registry.register(Arc::new(StopTask(tasks.clone())))?;
        }
        None => registry.register(Arc::new(Bash))?,
    }
    let worker = cli.worker.is_some();
    if !worker && let Some(notice) = forge::project_dir::warning(&workspace) {
        eprintln!("forge: {notice}");
    }
    // On Windows the parent starts the worker with no console (see detach.rs).
    #[cfg(unix)]
    if worker {
        // Leave the terminal's session, so closing the terminal does not hang
        // this process up. A fresh child is never a group leader, so this holds.
        if let Err(error) = rustix::process::setsid() {
            tracing::warn!(%error, "cannot leave the terminal's session");
        }
    }
    let skills = skills::with_builtin(skills::discover(&workspace, Some(&home)));
    let skill_manifest = skills::manifest(&skills);
    // A tool that could load nothing would only cost tokens.
    if !skills.is_empty() {
        registry.register(Arc::new(LoadSkill::new(skills)))?;
    }

    // MCP servers the person listed in ~/.forge-agent/mcp.json (never a project
    // file: it names programs to run). A server that fails costs a notice.
    let mcp = forge::mcp::config::load(&home);
    let mut mcp_notes = mcp.warnings;
    if !mcp.servers.is_empty() {
        let started = forge::mcp::servers::start(&mcp.servers).await;
        mcp_notes.extend(started.warnings);
        for tool in started.tools {
            if let Err(note) = registry.register(tool) {
                mcp_notes.push(note);
            }
        }
    }
    // Known to the model from the start, started by its first call.
    for tool in forge::mcp::browser::tools(&home, &mcp.servers) {
        if let Err(note) = registry.register(tool) {
            mcp_notes.push(note);
        }
    }
    if !worker {
        for note in &mcp_notes {
            eprintln!("forge: {note}");
        }
        // A notice, not an error: the tool may belong to a server that is down.
        for name in hooks.unknown_tools(&registry.names()) {
            eprintln!("forge: a hook waits for the tool \"{name}\", which does not exist");
        }
    }

    let sessions = sessions_dir(&home);
    // A session is run from the directory it started in: its relative paths
    // and the model's picture of the repo both assume it.
    let (id, mut session) = match &cli.resume {
        Some(old) => {
            let session = JsonlSession::open(&sessions, old)?;
            if let Some(started) = last_cwd(session.events())
                && started != workspace.display().to_string()
            {
                return Err(format!(
                    "session {old} was started in {started}; run forge from there to resume it"
                )
                .into());
            }
            (old.clone(), session)
        }
        None => (id.clone(), JsonlSession::create(&sessions, &id)?),
    };
    if !worker {
        eprintln!("session: {id}");
    }

    let instructions = instructions::load(&workspace);
    // Only a fallback: the board names the model once something is connected.
    let mut config = RunConfig::new(String::new(), workspace.clone());
    config.instructions = instructions;
    config.allowed = Allowed::new(&home, &workspace, &limits.allow).map(Arc::new);
    config.command_rules = limits.commands;
    config.confine = confine.map(Arc::new);
    config.hooks = hooks;
    match forge::undo::Snapshots::new(&home, &workspace, &id) {
        Ok(snapshots) => config.snapshots = Some(Arc::new(snapshots)),
        Err(why) if !worker => eprintln!("forge: `forge undo` will not work here: {why}"),
        Err(_) => {}
    }
    config.skill_manifest = skill_manifest;
    config.artifacts_dir = Some(sessions.join(&id).join("artifacts"));
    config.tasks = tasks;
    config.woken = cli.woken;
    config.compaction = cli.context_window.map(CompactionConfig::new);
    config.mode = mode_of(cli.mode, cli.dangerously_skip_permissions);
    if let Some(n) = cli.limits.max_turns {
        config.max_turns = n;
    }
    if let Some(n) = cli.limits.max_tool_calls {
        config.max_tool_calls = n;
    }
    config.time_limit = cli.limits.time_limit.map(std::time::Duration::from_secs);
    let cancel = CancellationToken::new();
    // A worker has no terminal, so approvals and cancellation arrive on its
    // socket. The session's lock is held by now, which is what makes it safe
    // to take over the socket path. The server must outlive the run.
    let (approver, control): (Arc<dyn Approver>, _) = if worker {
        let (server, approver) = control::serve(&sessions, &id, cancel.clone())?;
        (Arc::new(approver), Some(server))
    } else {
        (Arc::new(approval::Terminal), None)
    };
    // Sub-agents: only the person's own profiles, and only when there are any.
    // The child shares the board, so it runs on whatever model this does.
    let profiles = forge::agents::profile::load(&forge::agents::profile::in_forge_dir(
        &home.join(".forge-agent"),
    ));
    if let Some(spawn) = forge::tools::subagent::Subagent::new(
        board.clone(),
        sessions.clone(),
        id.clone(),
        profiles.profiles,
        workspace.clone(),
    ) {
        let spawn = spawn.with_instructions(config.instructions.clone());
        registry.register(Arc::new(spawn))?;
    }
    let mut runtime =
        Runtime::new(board.clone(), Arc::new(registry), config).with_approver(approver);
    // Costs come from a cached price list, which `forge tui` keeps fresh.
    // Not refreshed here: this runtime has one thread, and building an HTTP
    // client blocks it long enough that a Ctrl-C at the prompt arrived before
    // its handler was ready and killed the chat.
    let forge_dir = home.join(".forge-agent");
    if let Some(book) = forge::providers::pricing::PriceBook::load(&forge_dir) {
        runtime = runtime.with_pricing(Arc::new(book));
    }
    // Only a worker has a socket, so only a worker can be told things mid-run.
    if let Some(server) = &control {
        runtime = runtime
            .with_inbox(server.inbox())
            .with_live_mode(server.live_mode());
    }

    // Ctrl-C stops a one-shot run. In a chat it means different things at the
    // prompt and during a run, which only the loop knows, so it is just reported.
    let pressed = Arc::new(Notify::new());
    {
        let (cancel, pressed) = (cancel.clone(), pressed.clone());
        let chatting = prompt.is_none();
        tokio::spawn(async move {
            while tokio::signal::ctrl_c().await.is_ok() {
                if chatting {
                    pressed.notify_waiters();
                } else {
                    cancel.cancel();
                    break;
                }
            }
        });
    }
    #[cfg(unix)]
    if worker {
        // `kill <pid>` should end the run properly, not leave it interrupted.
        let terminate = cancel.clone();
        tokio::spawn(async move {
            if let Ok(mut signal) = signal(SignalKind::terminate()) {
                signal.recv().await;
                terminate.cancel();
            }
        });
    }

    let (sender, mut events) = mpsc::channel(64);
    // The worker prints nothing: its events are in the log, for `attach`. A
    // closed channel is how the runtime learns nobody is watching. A chat
    // renders in its own loop, so its output stays in order with the prompt.
    let printer = if worker || prompt.is_none() {
        drop(events);
        None
    } else {
        Some(tokio::spawn(async move {
            let mut renderer = render::Renderer::stdout();
            while let Some(event) = events.recv().await {
                renderer.render(&event);
            }
        }))
    };
    let reason = match prompt {
        Some(prompt) => runtime.run(&prompt, &mut session, sender, cancel).await?,
        None => {
            eprintln!("chat: /help for commands, Ctrl-D to leave");
            if !board.is_connected() {
                eprintln!("no provider connected yet. Type /connect to add one.");
            }
            drop(sender);
            let mut out = std::io::stderr();
            let mut renderer = render::Renderer::stdout();
            let mut accounts = LiveAccounts {
                inner: connect::Connections::new(
                    home.join(".forge-agent"),
                    |name: &str| env::var(name).ok(),
                    connect::Live,
                ),
                board: board.clone(),
            };
            chat::chat(
                &runtime,
                &mut session,
                &mut input::StdinInput,
                &mut out,
                &mut accounts,
                &mut |event| renderer.render(event),
                &pressed,
            )
            .await?;
            StopReason::FinalResponse
        }
    };
    if let Some(printer) = printer {
        printer.await?;
    }
    Ok(reason)
}
