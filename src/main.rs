//! The `forge` binary. It reads configuration, wires the parts together and
//! renders events. No agent logic here (ARCHITECTURE.md section 16).

mod approval;
mod render;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, ValueEnum};
use forge::agent::events::StopReason;
use forge::agent::instructions;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::openai_compatible::{META_DEFAULT_MODEL, OpenAiCompatible};
use forge::security::permissions::PermissionMode;
use forge::session::store::JsonlSession;
use forge::tools::edit_file::EditFile;
use forge::tools::find_files::FindFiles;
use forge::tools::grep::Grep;
use forge::tools::list_directory::ListDirectory;
use forge::tools::read_file::ReadFile;
use forge::tools::registry::ToolRegistry;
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

    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is not set")?);
    // NAIVE: unique enough for one user. Resume will need ids worth typing.
    let id = format!(
        "{}-{}",
        jiff::Timestamp::now().as_millisecond(),
        std::process::id()
    );
    let mut session = JsonlSession::create(&home.join(".forge-agent/sessions"), &id)?;

    let instructions = instructions::load(&workspace);
    let mut config = RunConfig::new(model, workspace);
    config.instructions = instructions;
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
        while let Some(event) = events.recv().await {
            render::render(&event);
        }
    });
    let reason = runtime
        .run(&cli.prompt, &mut session, sender, cancel)
        .await?;
    printer.await?;
    Ok(reason)
}
