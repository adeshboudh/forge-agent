//! The `forge` binary. It reads configuration, wires the parts together and
//! renders events. No agent logic here (ARCHITECTURE.md section 16).

mod approval;
mod attach;
mod chat;
mod connect;
mod detach;
mod doctor;
mod input;
mod render;
mod server_flow;
mod tui;
mod update;

use std::env;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use chat::{Accounts, Input};
use clap::{Parser, Subcommand, ValueEnum};
use forge::agent::compaction::CompactionConfig;
use forge::agent::events::StopReason;
use forge::agent::instructions;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::catalog::{ProviderInfo, find};
use forge::providers::credentials::{Credentials, Resolved, resolve_key};
use forge::providers::openai_compatible::OpenAiCompatible;
use forge::providers::selection::Selection;
use forge::providers::switchboard::Switchboard;
use forge::security::permissions::{Approver, PermissionMode};
use forge::session::control;
use forge::session::store::JsonlSession;
use forge::session::{EventLog, last_cwd};
use forge::skills;
use forge::tools::bash::Bash;
use forge::tools::edit_file::EditFile;
use forge::tools::find_files::FindFiles;
use forge::tools::grep::Grep;
use forge::tools::list_directory::ListDirectory;
use forge::tools::load_skill::LoadSkill;
use forge::tools::pty::Ptys;
use forge::tools::read_file::ReadFile;
use forge::tools::registry::ToolRegistry;
use forge::tools::todo_write::TodoWrite;
use forge::tools::write_file::WriteFile;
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
    /// What the agent should do. Without one, forge starts a chat.
    prompt: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
    /// Model to use [env: FORGE_MODEL]
    #[arg(long)]
    model: Option<String>,
    /// What forge may do without asking.
    #[arg(long, value_enum, default_value_t = Mode::Work)]
    mode: Mode,
    /// The model's context window in tokens. Turns on pruning of old tool
    /// results once 75% of it is used; without it nothing is ever pruned.
    #[arg(long)]
    context_window: Option<u64>,
    /// Continue an earlier session, by the id forge printed when it started.
    /// The prompt becomes the next message in that conversation.
    #[arg(long, value_name = "ID")]
    resume: Option<String>,
    /// Run in the background and print the session id. Approvals wait until
    /// `forge attach` answers them; `forge cancel` stops the session.
    #[arg(long)]
    detach: bool,
    /// Internal: this process is the per-user server, started by
    /// `forge server start`.
    #[arg(long, hide = true)]
    server_daemon: bool,
    /// Internal: this process is the detached session with this id.
    #[arg(long, hide = true, value_name = "ID")]
    worker: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// List sessions and what each is doing.
    Ps,
    /// A live fleet view of every session, with CPU and RAM. Read only.
    Tui,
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
    /// Check the config, state dir, server, credentials, reachability,
    /// terminal and installed version, one line per check.
    Doctor,
    /// Inspect and change the config file.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Print shell completions.
    Completion {
        /// Which shell to complete for.
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    /// Manage the per-user server that owns spaces and shells.
    Server {
        #[command(subcommand)]
        command: ServerCommand,
    },
    /// Replace this forge with the latest release.
    Update,
}

/// What `forge config` should do.
#[derive(Subcommand)]
enum ConfigCommand {
    /// Validate the config file, naming the file, line and key of any
    /// invalid entry. Unknown keys only warn.
    Check,
    /// Print a complete commented default config.
    Default,
    /// Back the config file up, then remove its `[keys]` section.
    ResetKeys,
}

/// Shells `forge completion` knows. Kept as our own enum (rather than
/// `clap_complete::Shell` directly) so the CLI accepts exactly the shells
/// the ticket lists however that crate's variants move.
#[derive(Clone, Copy, ValueEnum)]
enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    /// Read only.
    Plan,
    /// Ask before changes.
    Work,
    /// Edit files without asking.
    Full,
}

/// What `forge server` should do.
#[derive(Subcommand)]
enum ServerCommand {
    /// Start the server, or do nothing if it is already running.
    Start,
    /// Stop the server and everything it owns.
    Stop,
    /// Show whether the server is running and what it owns.
    Status,
    /// Make the running server re-read the config file without restarting.
    ReloadConfig,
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
    let cli = Cli::parse();

    // The per-user server, started detached by `forge server start`.
    if cli.server_daemon {
        return server_daemon().await;
    }

    // None of these involve the model, so none needs a key.
    match &cli.command {
        Some(Command::Ps) => return server_flow::ps().await,
        Some(Command::Tui) => return tui().await,
        Some(Command::Attach { id }) => return attach(id).await,
        Some(Command::Cancel { id }) => return cancel(id).await,
        Some(Command::Doctor) => return doctor::doctor().await,
        Some(Command::Config { command }) => return config_command(command).await,
        Some(Command::Completion { shell }) => return completion(*shell),
        Some(Command::Server { command }) => return server_command(command).await,
        Some(Command::Update) => return update::update().await,
        None => {}
    }

    // Plain `forge` with no prompt opens the single-screen workspace TUI on
    // the current folder's space (tickets #6 and #8) -- but only on a
    // terminal. Into a pipe the old line chat (or its "nobody to chat with"
    // error) stays, so scripts and tests keep the old behaviour. The chat
    // pane owns sessions now, so --resume/--model/--context-window ride along
    // to the workspace instead of keeping the old chat.
    if cli.prompt.is_none()
        && cli.command.is_none()
        && !cli.detach
        && cli.worker.is_none()
        && std::io::stdout().is_terminal()
    {
        return workspace(cli.resume, cli.model, cli.context_window).await;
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
    // Headless prompts run on the server now (ticket #4); the old worker
    // path below stays for sessions it already started.
    let outcome = if cli.detach && !worker {
        let mode = match cli.mode {
            Mode::Plan => "plan",
            Mode::Work => "work",
            Mode::Full => "full",
        };
        let model = cli.model.clone().or_else(|| env::var("FORGE_MODEL").ok());
        match server_flow::detach(
            cli.prompt.as_deref().unwrap_or(""),
            cli.resume.clone(),
            model,
            mode,
            cli.context_window,
        )
        .await
        {
            Ok(_) => Ok(StopReason::FinalResponse),
            Err(error) => Err(error),
        }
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
    let home = env::var_os("HOME").ok_or("HOME is not set")?;
    let dir = Path::new(&home).join(".forge-agent");
    let selected = Selection::in_dir(&dir)
        .selected()
        .map_err(|e| e.to_string())?;
    let id = selected.as_ref().map_or("meta", |s| s.provider.as_str());
    let provider = find(id).ok_or_else(|| {
        format!("the selected provider {id:?} is not one this forge knows; run /connect again")
    })?;
    let resolved = resolve_key(
        provider,
        |name| env::var(name).ok(),
        &Credentials::in_dir(&dir),
    )
    .map_err(|e| e.to_string())?;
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
        Some(Connection {
            provider: self.provider,
            key: self.key,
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
}

impl PartialEq for Connection {
    fn eq(&self, other: &Self) -> bool {
        self.provider.id == other.provider.id && self.key == other.key && self.model == other.model
    }
}

impl Connection {
    /// Send the session's requests here from now on.
    fn attach(self, board: &Switchboard) -> Result<(), Box<dyn std::error::Error>> {
        let endpoint = self.provider.endpoint(|name| env::var(name).ok());
        let adapter = OpenAiCompatible::new(self.provider.id, &endpoint, self.key)?;
        board.connect(self.provider.id, Arc::new(adapter), self.model);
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
    let home = env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(sessions_dir(Path::new(&home)))
}

/// What the `--worker` copy is run with: this command's own options, minus
/// `--detach`. Kept for sessions the old path already started.
#[allow(dead_code)]
fn worker_args(cli: &Cli) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(model) = &cli.model {
        args.extend(["--model".into(), model.clone()]);
    }
    if let Some(name) = cli.mode.to_possible_value() {
        args.extend(["--mode".into(), name.get_name().to_owned()]);
    }
    if let Some(window) = cli.context_window {
        args.extend(["--context-window".into(), window.to_string()]);
    }
    if let Some(id) = &cli.resume {
        args.extend(["--resume".into(), id.clone()]);
    }
    args.extend(cli.prompt.clone());
    args
}

/// The old detached start (per-session worker). Kept for sessions it already
/// started; new `--detach` runs go to the server (see `server_flow`).
#[allow(dead_code)]
async fn detach(cli: &Cli) -> Result<(), Box<dyn std::error::Error>> {
    let sessions = home_sessions()?;
    // A resumed session keeps its id; a new one gets a fresh one.
    let id = cli.resume.clone().unwrap_or_else(new_session_id);
    detach::start(&sessions, &id, &worker_args(cli)).await?;
    println!("{id}");
    eprintln!("forge: running in the background. Watch it with: forge attach {id}");
    Ok(())
}

async fn attach(id: &str) -> ExitCode {
    match server_flow::attach(id).await {
        Ok(StopReason::FinalResponse) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("forge: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn cancel(id: &str) -> ExitCode {
    match server_flow::cancel(id).await {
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
/// lists them, so nobody has to. Kept for the old worker path.
#[allow(dead_code)]
fn new_session_id() -> String {
    format!(
        "{}-{}",
        jiff::Timestamp::now().as_millisecond(),
        std::process::id()
    )
}

fn sessions_dir(home: &Path) -> PathBuf {
    home.join(".forge-agent/sessions")
}

async fn tui() -> ExitCode {
    // A full-screen view needs a screen; into a pipe it would write escape codes.
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("forge: tui needs a terminal. For a script, use: forge ps");
        return ExitCode::from(USAGE);
    }
    // The view blocks on the keyboard, so it gets its own thread; it sends
    // requests back through this runtime's handle.
    let runtime = tokio::runtime::Handle::current();
    let result = match home_sessions() {
        Ok(dir) => tokio::task::spawn_blocking(move || tui::run(&dir, runtime))
            .await
            .map_err(|e| e.to_string())
            .and_then(|ran| ran.map_err(|e| e.to_string())),
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("forge: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Plain `forge` on a terminal: the single-screen workspace (tickets #6 and
/// #8) with the chat pane. Kept beside `tui()` until ticket #13 deletes the
/// old view.
async fn workspace(
    resume: Option<String>,
    model: Option<String>,
    context_window: Option<u64>,
) -> ExitCode {
    if !std::io::stdin().is_terminal() {
        eprintln!("forge: the workspace needs a terminal. For a script, use: forge ps");
        return ExitCode::from(USAGE);
    }
    let runtime = tokio::runtime::Handle::current();
    let result = match state_dir().and_then(|dir| {
        env::current_dir()
            .map(|cwd| (dir, cwd))
            .map_err(|e| format!("cannot read the current folder: {e}"))
    }) {
        Ok((dir, cwd)) => tokio::task::spawn_blocking(move || {
            forge::workspace_tui::run(
                &dir,
                &cwd,
                runtime,
                forge::workspace_tui::WorkspaceOptions {
                    resume,
                    model,
                    context_window,
                },
            )
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|ran| ran.map_err(|e| e.to_string())),
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("forge: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The server, its socket and its log live here. Sessions stay where they are
/// (`sessions/`), so this ticket changes nothing about them.
fn state_dir() -> Result<PathBuf, String> {
    let home = env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(Path::new(&home).join(".forge-agent"))
}

/// The detached server process itself.
async fn server_daemon() -> ExitCode {
    let dir = match state_dir() {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("forge: {error}");
            return ExitCode::from(USAGE);
        }
    };
    match forge::server::run_until_shutdown(&dir).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("forge: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn server_command(command: &ServerCommand) -> ExitCode {
    let dir = match state_dir() {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("forge: {error}");
            return ExitCode::from(USAGE);
        }
    };
    let client = forge::server::Client::new(&dir);
    match command {
        // `ensure_running` is idempotent, so starting twice is fine.
        ServerCommand::Start => match forge::server::ensure_running(&dir).await {
            Ok(true) => {
                println!("server started");
                ExitCode::SUCCESS
            }
            Ok(false) => {
                println!("server already running");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("forge: {error}");
                ExitCode::FAILURE
            }
        },
        // Stopping is "stop everything on purpose": force, no questions.
        ServerCommand::Stop => {
            if !forge::server::is_running(&dir).await {
                eprintln!("server is not running");
                return ExitCode::SUCCESS;
            }
            match client.shutdown(true).await {
                Ok(()) => {
                    eprintln!("server stopped");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("forge: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        ServerCommand::Status => match client.status().await {
            Ok(status) => {
                println!(
                    "running: pid {} spaces {} panes {}",
                    status.pid, status.spaces, status.panes
                );
                ExitCode::SUCCESS
            }
            Err(_) => {
                println!("not running");
                ExitCode::SUCCESS
            }
        },
        ServerCommand::ReloadConfig => match client.reload_config().await {
            Ok(()) => {
                println!("config reloaded");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("forge: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

/// What `forge config check|default|reset-keys` should do. None of these
/// involves the model, so none needs a key.
async fn config_command(command: &ConfigCommand) -> ExitCode {
    let dir = match state_dir() {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("forge: {error}");
            return ExitCode::from(USAGE);
        }
    };
    match command {
        ConfigCommand::Check => match forge::config_cmd::check(&dir) {
            Ok(warnings) => {
                for warning in &warnings {
                    println!("warning: {warning}");
                }
                println!(
                    "config ok: {}",
                    forge::config_cmd::config_path(&dir).display()
                );
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("forge: {error}");
                ExitCode::FAILURE
            }
        },
        ConfigCommand::Default => {
            print!("{}", forge::config_cmd::default_config());
            ExitCode::SUCCESS
        }
        ConfigCommand::ResetKeys => match forge::config_cmd::reset_keys(&dir) {
            Ok(None) => {
                println!("no config file, nothing to reset");
                ExitCode::SUCCESS
            }
            Ok(Some(backup)) => {
                println!("backed up to {} and removed [keys]", backup.display());
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("forge: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

/// Print completions for `shell` on stdout. Generated from the real
/// `Cli`, so a new subcommand completes without touching this again.
fn completion(shell: CompletionShell) -> ExitCode {
    use clap::CommandFactory;
    let mut command = Cli::command();
    let shell = match shell {
        CompletionShell::Bash => clap_complete::Shell::Bash,
        CompletionShell::Zsh => clap_complete::Shell::Zsh,
        CompletionShell::Fish => clap_complete::Shell::Fish,
    };
    clap_complete::generate(shell, &mut command, "forge", &mut std::io::stdout());
    ExitCode::SUCCESS
}

async fn run(cli: Cli, startup: Startup) -> Result<StopReason, Box<dyn std::error::Error>> {
    // Headless prompts run on the server (ticket #4): the CLI only renders
    // events. The chat (no prompt) and `--worker` copies stay local.
    if cli.prompt.is_some() && cli.worker.is_none() {
        let mode = match cli.mode {
            Mode::Plan => "plan",
            Mode::Work => "work",
            Mode::Full => "full",
        };
        let model = cli.model.clone().or_else(|| env::var("FORGE_MODEL").ok());
        return server_flow::headless(
            cli.prompt.as_deref().unwrap_or(""),
            cli.resume.clone(),
            model,
            mode,
            cli.context_window,
        )
        .await;
    }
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
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(ReadFile))?;
    registry.register(Arc::new(ListDirectory))?;
    registry.register(Arc::new(FindFiles))?;
    registry.register(Arc::new(Grep))?;
    registry.register(Arc::new(EditFile))?;
    registry.register(Arc::new(WriteFile))?;
    registry.register(Arc::new(Bash))?;
    // One set of terminals per session process for the old watch pane, which
    // still reads them through `session::terminals` until ticket #13 deletes
    // it. The model-facing `pty_*` tools are gone (ticket #7): server-hosted
    // loops drive panes through the pane tools instead, and this local path
    // has no spaces to bind them to.
    let ptys = Arc::new(Ptys::default());
    registry.register(Arc::new(TodoWrite))?;

    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is not set")?);
    // The command that detached us chose the id, so it can print it.
    let id = cli.worker.clone().unwrap_or_else(new_session_id);
    let worker = cli.worker.is_some();
    if worker {
        // Leave the terminal's session, so closing the terminal does not hang
        // this process up. A fresh child is never a group leader, so this holds.
        if let Err(error) = rustix::process::setsid() {
            tracing::warn!(%error, "cannot leave the terminal's session");
        }
    }
    let skills = skills::discover(&workspace, Some(&home));
    let skill_manifest = skills::manifest(&skills);
    // A tool that could load nothing would only cost tokens.
    if !skills.is_empty() {
        registry.register(Arc::new(LoadSkill::new(skills)))?;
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
    let mut config = RunConfig::new(String::new(), workspace);
    config.instructions = instructions;
    config.skill_manifest = skill_manifest;
    config.artifacts_dir = Some(sessions.join(&id).join("artifacts"));
    config.compaction = cli.context_window.map(CompactionConfig::new);
    config.mode = match cli.mode {
        Mode::Plan => PermissionMode::Plan,
        Mode::Work => PermissionMode::Work,
        Mode::Full => PermissionMode::Full,
    };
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
    let mut runtime =
        Runtime::new(board.clone(), Arc::new(registry), config).with_approver(approver);
    // Only a worker has a socket, so only a worker can be told things mid-run.
    if let Some(server) = &control {
        runtime = runtime.with_inbox(server.inbox());
        server.offer_terminals(ptys.clone());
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
