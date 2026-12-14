//! The `forge` binary. It reads configuration, wires the parts together and
//! renders events. No agent logic here (ARCHITECTURE.md section 16).

mod approval;
mod render;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, ValueEnum};
use forge::agent::compaction::CompactionConfig;
use forge::agent::events::StopReason;
use forge::agent::instructions;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::openai_compatible::{META_DEFAULT_MODEL, OpenAiCompatible};
use forge::security::permissions::PermissionMode;
use forge::session::store::JsonlSession;
use forge::session::{EventLog, last_cwd};
use forge::skills;
use forge::tools::bash::Bash;
use forge::tools::edit_file::EditFile;
use forge::tools::find_files::FindFiles;
use forge::tools::grep::Grep;
use forge::tools::list_directory::ListDirectory;
use forge::tools::load_skill::LoadSkill;
use forge::tools::read_file::ReadFile;
use forge::tools::registry::ToolRegistry;
use forge::tools::todo_write::TodoWrite;
use forge::tools::write_file::WriteFile;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// An educational coding-agent harness.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// What the agent should do.
    prompt: String,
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

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    // Diagnostics go to stderr so stdout stays clean for the answer.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();

    // Commands run as the same user, and would otherwise read the API key from
    // /proc/<forge>/environ. A non-dumpable process hides it and refuses
    // debuggers.
    #[cfg(target_os = "linux")]
    if let Err(error) =
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
    {
        tracing::warn!(%error, "cannot hide this process from the commands it runs");
    }

    let Ok(api_key) = env::var("MODEL_API_KEY") else {
        eprintln!("forge: set MODEL_API_KEY to your Meta Model API key.");
        return ExitCode::from(USAGE);
    };
    match run(cli, api_key).await {
        Ok(StopReason::FinalResponse) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("forge: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli, api_key: String) -> Result<StopReason, Box<dyn std::error::Error>> {
    let workspace = env::current_dir()?;
    let model = cli
        .model
        .or_else(|| env::var("FORGE_MODEL").ok())
        .unwrap_or_else(|| META_DEFAULT_MODEL.into());

    // Meta's discounted models are paid for with data, so say so every time.
    if model.ends_with("-contributor") {
        eprintln!(
            "forge: {model} lets Meta train on your prompts, files and replies. \
             Use --model without -contributor to opt out."
        );
    }

    let mut provider = OpenAiCompatible::meta(api_key)?;
    if let Ok(url) = env::var("FORGE_BASE_URL") {
        provider = provider.with_base_url(&url);
    }
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(ReadFile))?;
    registry.register(Arc::new(ListDirectory))?;
    registry.register(Arc::new(FindFiles))?;
    registry.register(Arc::new(Grep))?;
    registry.register(Arc::new(EditFile))?;
    registry.register(Arc::new(WriteFile))?;
    registry.register(Arc::new(Bash))?;
    registry.register(Arc::new(TodoWrite))?;

    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is not set")?);
    // NAIVE: unique enough for one user, but a long number to copy for `--resume`.
    // `forge ps` will list them.
    let id = format!(
        "{}-{}",
        jiff::Timestamp::now().as_millisecond(),
        std::process::id()
    );
    let skills = skills::discover(&workspace, Some(&home));
    let skill_manifest = skills::manifest(&skills);
    // A tool that could load nothing would only cost tokens.
    if !skills.is_empty() {
        registry.register(Arc::new(LoadSkill::new(skills)))?;
    }

    let sessions = home.join(".forge-agent/sessions");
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
    eprintln!("session: {id}");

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
    let runtime = Runtime::new(Arc::new(provider), Arc::new(registry), config)
        .with_approver(Arc::new(approval::Terminal));
    let cancel = CancellationToken::new();
    let interrupt = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            interrupt.cancel();
        }
    });

    let (sender, mut events) = mpsc::channel(64);
    let printer = tokio::spawn(async move {
        let mut renderer = render::Renderer::stdout();
        while let Some(event) = events.recv().await {
            renderer.render(&event);
        }
    });
    let reason = runtime
        .run(&cli.prompt, &mut session, sender, cancel)
        .await?;
    printer.await?;
    Ok(reason)
}
