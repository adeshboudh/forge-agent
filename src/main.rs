//! The `forge` binary. It reads configuration, wires the parts together and
//! renders events. No agent logic here (ARCHITECTURE.md section 16).

mod approval;
mod attach;
mod chat;
mod connect;
mod detach;
mod input;
mod render;
mod tui;

use std::env;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::SystemTime;

use clap::{Parser, Subcommand, ValueEnum};
use forge::agent::compaction::CompactionConfig;
use forge::agent::events::StopReason;
use forge::agent::instructions;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::catalog::{ProviderInfo, find};
use forge::providers::credentials::{Credentials, Resolved, resolve_key};
use forge::providers::openai_compatible::OpenAiCompatible;
use forge::providers::selection::Selection;
use forge::security::permissions::{Approver, PermissionMode};
use forge::session::control::{self, Request};
use forge::session::list::list;
use forge::session::store::JsonlSession;
use forge::session::{EventLog, last_cwd};
use forge::skills;
use forge::tools::bash::Bash;
use forge::tools::edit_file::EditFile;
use forge::tools::find_files::FindFiles;
use forge::tools::grep::Grep;
use forge::tools::list_directory::ListDirectory;
use forge::tools::load_skill::LoadSkill;
use forge::tools::pty::{PtyClose, PtyStart, PtyWrite, Ptys};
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

    // None of these involve the model, so none needs a key.
    match &cli.command {
        Some(Command::Ps) => return ps(),
        Some(Command::Tui) => return tui().await,
        Some(Command::Attach { id }) => return attach(id).await,
        Some(Command::Cancel { id }) => return cancel(id).await,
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

/// Which provider, key and model this process starts with.
struct Startup {
    provider: &'static ProviderInfo,
    key: Option<String>,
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
    let key = match resolved {
        Resolved::Key(key, _) => Some(key.expose().to_owned()),
        Resolved::NoKeyNeeded => None,
        Resolved::Missing => {
            let var = provider.key_env.unwrap_or("the provider's key variable");
            return Err(format!(
                "set {var} to your {} key, or run forge with no prompt and use /connect.",
                provider.name
            ));
        }
    };
    Ok(Startup {
        provider,
        key,
        chosen_model: selected.map(|s| s.model),
    })
}

fn home_sessions() -> Result<PathBuf, String> {
    let home = env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(sessions_dir(Path::new(&home)))
}

/// What the worker is run with: this command's own options, minus `--detach`.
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

fn ps() -> ExitCode {
    let listed = env::var_os("HOME")
        .ok_or_else(|| "HOME is not set".to_owned())
        .and_then(|home| list(&sessions_dir(Path::new(&home))).map_err(|e| e.to_string()));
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
    let model = cli
        .model
        .or_else(|| env::var("FORGE_MODEL").ok())
        .or(startup.chosen_model)
        .or_else(|| startup.provider.default_model.map(str::to_owned))
        .ok_or("no model chosen: pass --model, or run forge with no prompt and use /connect")?;

    // Meta's discounted models are paid for with data, so say so every time.
    if model.ends_with("-contributor") {
        eprintln!(
            "forge: {model} lets Meta train on your prompts, files and replies. \
             Use --model without -contributor to opt out."
        );
    }

    let provider = OpenAiCompatible::new(
        startup.provider.id,
        &startup.provider.endpoint(|name| env::var(name).ok()),
        startup.key,
    )?;
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(ReadFile))?;
    registry.register(Arc::new(ListDirectory))?;
    registry.register(Arc::new(FindFiles))?;
    registry.register(Arc::new(Grep))?;
    registry.register(Arc::new(EditFile))?;
    registry.register(Arc::new(WriteFile))?;
    registry.register(Arc::new(Bash))?;
    // One set of terminals per session process, shared by the three tools.
    let ptys = Arc::new(Ptys::default());
    registry.register(Arc::new(PtyStart::new(ptys.clone())))?;
    registry.register(Arc::new(PtyWrite::new(ptys.clone())))?;
    registry.register(Arc::new(PtyClose::new(ptys.clone())))?;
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
    let mut config = RunConfig::new(model, workspace);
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
        Runtime::new(Arc::new(provider), Arc::new(registry), config).with_approver(approver);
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
            drop(sender);
            let mut out = std::io::stderr();
            let mut renderer = render::Renderer::stdout();
            let mut accounts = connect::Connections::new(
                home.join(".forge-agent"),
                |name: &str| env::var(name).ok(),
                connect::Live,
            );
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
