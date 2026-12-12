//! The `forge` binary. It parses input and renders events; no agent logic here
//! (ARCHITECTURE.md section 16).

use std::process::ExitCode;

use clap::Parser;

/// An educational coding-agent harness.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// What the agent should do.
    prompt: Option<String>,
}

fn main() -> ExitCode {
    // Diagnostics go to stderr so stdout stays clean for agent output.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    tracing::debug!(prompt = ?cli.prompt, "parsed arguments");

    eprintln!("forge: no provider adapter exists yet, so there is nothing to run.");
    ExitCode::from(2)
}
