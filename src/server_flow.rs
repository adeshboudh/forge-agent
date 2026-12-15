//! `forge "prompt"`, `ps`, `attach` and `cancel` against the per-user server
//! (ticket #4). The loop runs as a task inside the server; this only renders
//! events and answers approvals (boundaries 1 and 2).

use std::collections::HashSet;
use std::io::{IsTerminal, stdin};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use forge::agent::events::{ApprovalChoice, Event, EventPayload, StopReason};
use forge::security::permissions::{ApprovalRequest, Approver};
use forge::server::Client;
use forge::session::SessionError;
use forge::session::list::Listed;
use forge::session::state::{SessionState, Summary};

use crate::approval::Terminal;
use crate::render::{Renderer, session_table};

const POLL: Duration = Duration::from_millis(100);

fn state_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(Path::new(&home).join(".forge-agent"))
}

use std::path::Path;

/// Follow a server-hosted run to its end, rendering events. Approvals are
/// asked on the terminal when there is one; without one a headless run
/// refuses (like the old foreground `Terminal` approver) while `attach`
/// waits without answering (like the old piped `attach`).
async fn follow(
    client: &Client,
    session: &str,
) -> Result<(StopReason, Vec<Event>), Box<dyn std::error::Error>> {
    let mut renderer = Renderer::stdout();
    let mut decided: HashSet<String> = HashSet::new();
    let mut offset = 0u64;
    let mut first = true;
    let mut all = Vec::new();
    loop {
        let (mut batch, done) = client
            .subscribe(session, offset)
            .await
            .map_err(|e| e.to_string())?;
        offset += batch.len() as u64;
        if first {
            first = false;
            crate::attach::keep_latest_run(&mut batch);
            // `keep_latest_run` may have dropped earlier runs; the offset
            // still counts everything seen so the next poll is new events.
        }
        decided.extend(batch.iter().filter_map(|e| match &e.payload {
            EventPayload::ApprovalDecision { id, .. } => Some(id.clone()),
            _ => None,
        }));
        let mut reason = None;
        for event in &batch {
            if let Some(end) = show(event, &decided, &mut renderer, client, session).await? {
                reason = Some(end);
            }
            all.push(event.clone());
        }
        if let Some(reason) = reason {
            return Ok((reason, all));
        }
        if done {
            // The run ended without a `run.end` in this batch (a crash that
            // never recorded one, or a race with the live map leaving). The
            // files say how it ended.
            return Err(format!("session {session} ended without reporting why").into());
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Render one event, answering approvals. `Some` when it ends the run.
async fn show(
    event: &Event,
    decided: &HashSet<String>,
    renderer: &mut Renderer<std::io::Stdout>,
    client: &Client,
    session: &str,
) -> Result<Option<StopReason>, Box<dyn std::error::Error>> {
    match &event.payload {
        // The default model's data terms, stated on every run like before.
        EventPayload::RunStart { model, .. } if model.ends_with("-contributor") => {
            renderer.render(event);
            eprintln!(
                "forge: {model} lets Meta train on your prompts, files and replies. \
                 Use a model without -contributor to opt out."
            );
            Ok(None)
        }
        EventPayload::ApprovalRequired {
            id,
            tool,
            args,
            reason,
        } if !decided.contains(id) => {
            if !stdin().is_terminal() {
                // Headless without a person: refuse, like `Terminal` does.
                // `attach` without a terminal never reaches here (it waits).
                eprintln!("  refused: no terminal to ask on");
                client
                    .approve_session(session, id, false)
                    .await
                    .map_err(|e| e.to_string())?;
                return Ok(None);
            }
            renderer.render(event);
            let choice = Terminal
                .ask(ApprovalRequest {
                    id: id.clone(),
                    tool: tool.clone(),
                    args: args.clone(),
                    reason: reason.clone(),
                })
                .await;
            client
                .approve_session(session, id, choice == ApprovalChoice::Allow)
                .await
                .map_err(|e| e.to_string())?;
            Ok(None)
        }
        EventPayload::ApprovalRequired { .. } => Ok(None),
        EventPayload::RunEnd { reason } => {
            renderer.render(event);
            Ok(Some(*reason))
        }
        _ => {
            renderer.render(event);
            Ok(None)
        }
    }
}

/// `attach` with no terminal: print the question and wait, never answer.
async fn show_attach(
    event: &Event,
    decided: &HashSet<String>,
    renderer: &mut Renderer<std::io::Stdout>,
) -> Result<Option<StopReason>, Box<dyn std::error::Error>> {
    match &event.payload {
        EventPayload::ApprovalRequired { id, .. } if !decided.contains(id) => {
            renderer.render(event);
            eprintln!("waiting for approval. Attach from a terminal to answer it.");
            Ok(None)
        }
        EventPayload::ApprovalRequired { .. } => Ok(None),
        EventPayload::RunEnd { reason } => {
            renderer.render(event);
            Ok(Some(*reason))
        }
        _ => {
            renderer.render(event);
            Ok(None)
        }
    }
}

/// `forge "prompt"` served by the server: start it, print the id the old way,
/// and follow it to its end.
pub async fn headless(
    prompt: &str,
    resume: Option<String>,
    model: Option<String>,
    mode: &str,
    context_window: Option<u64>,
) -> Result<StopReason, Box<dyn std::error::Error>> {
    let dir = state_dir()?;
    forge::server::ensure_running(&dir)
        .await
        .map_err(|e| e.to_string())?;
    let client = Client::new(&dir);
    let cwd = std::env::current_dir()?.display().to_string();
    let base_url = std::env::var("FORGE_BASE_URL").ok();
    let session = client
        .start_session(forge::server_sessions::StartParams {
            prompt: prompt.into(),
            resume,
            model,
            mode: Some(mode.into()),
            context_window,
            cwd,
            base_url,
            // Headless runs have no space: the loop keeps the file tools and
            // no pane tools (ticket #7).
            space: None,
        })
        .await
        .map_err(|e| e.to_string())?;
    eprintln!("session: {session}");
    // Ctrl-C stops the server run the way it stopped a local one.
    {
        let client = client.clone();
        let session = session.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = client.cancel_session(&session).await;
            }
        });
    }
    let (reason, _) = follow(&client, &session).await?;
    Ok(reason)
}

/// `forge --detach "prompt"`: start it on the server and print the id.
pub async fn detach(
    prompt: &str,
    resume: Option<String>,
    model: Option<String>,
    mode: &str,
    context_window: Option<u64>,
) -> Result<String, Box<dyn std::error::Error>> {
    let dir = state_dir()?;
    forge::server::ensure_running(&dir)
        .await
        .map_err(|e| e.to_string())?;
    let client = Client::new(&dir);
    let cwd = std::env::current_dir()?.display().to_string();
    let base_url = std::env::var("FORGE_BASE_URL").ok();
    let session = client
        .start_session(forge::server_sessions::StartParams {
            prompt: prompt.into(),
            resume,
            model,
            mode: Some(mode.into()),
            context_window,
            cwd,
            base_url,
            space: None,
        })
        .await
        .map_err(|e| e.to_string())?;
    println!("{session}");
    eprintln!("forge: running in the background. Watch it with: forge attach {session}");
    Ok(session)
}

fn listed_from_server(info: &forge::server_sessions::SessionInfo) -> Listed {
    let modified = UNIX_EPOCH + Duration::from_secs(info.modified);
    let summary = match info.state.as_str() {
        "running" => summary_state(SessionState::Running, info),
        "waiting_approval" => summary_state(SessionState::WaitingApproval, info),
        "completed" => summary_state(SessionState::Completed, info),
        "cancelled" => summary_state(SessionState::Cancelled, info),
        "failed" => summary_state(SessionState::Failed, info),
        "interrupted" => summary_state(SessionState::Interrupted, info),
        _ => Err(SessionError(format!("unreadable session {}", info.id))),
    };
    Listed {
        id: info.id.clone(),
        modified,
        summary,
    }
}

fn summary_state(
    state: SessionState,
    info: &forge::server_sessions::SessionInfo,
) -> Result<Summary, SessionError> {
    Ok(Summary {
        state,
        cwd: info.cwd.clone(),
        prompt: info.prompt.clone(),
        model: None,
        turn: 0,
        context_window: None,
        context_tokens: None,
        recent: Vec::new(),
    })
}

/// `forge ps`. The server answers when it runs; otherwise the files do, so
/// listing never needs a model or a server.
pub async fn ps() -> ExitCode {
    let dir = match state_dir() {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("forge: {error}");
            return ExitCode::FAILURE;
        }
    };
    let listed: Vec<Listed> = if forge::server::is_running(&dir).await {
        let client = Client::new(&dir);
        match client.list_sessions().await {
            Ok(infos) => infos.iter().map(listed_from_server).collect(),
            Err(error) => {
                eprintln!("forge: {error}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let sessions = dir.join("sessions");
        match forge::session::list::list(&sessions) {
            Ok(listed) => listed,
            Err(error) => {
                eprintln!("forge: {error}");
                return ExitCode::FAILURE;
            }
        }
    };
    print!("{}", session_table(&listed, SystemTime::now()));
    ExitCode::SUCCESS
}

/// `forge attach`: follow a server session, falling back to the old
/// file-following viewer for sessions the server never hosted (old workers,
/// finished runs that predate it).
pub async fn attach(id: &str) -> Result<StopReason, Box<dyn std::error::Error>> {
    let dir = state_dir()?;
    if forge::server::is_running(&dir).await {
        let client = Client::new(&dir);
        // Live on the server: the server owns approvals. Otherwise the run,
        // if it is still going, belongs to an old worker, and only the old
        // file viewer (with the old socket) can answer it.
        let live = client
            .list_sessions()
            .await
            .map(|infos| infos.iter().find(|s| s.id == id).is_some_and(|s| s.live))
            .unwrap_or(false);
        if !live {
            // Finished sessions replay from the same files either way, but a
            // session that is still running without the server must be an old
            // worker: follow it the old way. `done` looks past earlier runs.
            let replayable = client
                .subscribe(id, 0)
                .await
                .map(|(_, done)| done)
                .unwrap_or(false);
            if !replayable {
                return crate::attach::attach(&dir.join("sessions"), id).await;
            }
        }
        let mut renderer = Renderer::stdout();
        let mut decided: HashSet<String> = HashSet::new();
        let mut offset = 0u64;
        let mut first = true;
        loop {
            let (mut batch, done) = client
                .subscribe(id, offset)
                .await
                .map_err(|e| e.to_string())?;
            offset += batch.len() as u64;
            if first {
                first = false;
                crate::attach::keep_latest_run(&mut batch);
            }
            decided.extend(batch.iter().filter_map(|e| match &e.payload {
                EventPayload::ApprovalDecision { id, .. } => Some(id.clone()),
                _ => None,
            }));
            for event in &batch {
                if let EventPayload::ApprovalRequired {
                    id: call_id,
                    tool,
                    args,
                    reason,
                } = &event.payload
                    && !decided.contains(call_id)
                {
                    if !stdin().is_terminal() {
                        show_attach(event, &decided, &mut renderer).await?;
                        continue;
                    }
                    renderer.render(event);
                    let choice = Terminal
                        .ask(ApprovalRequest {
                            id: call_id.clone(),
                            tool: tool.clone(),
                            args: args.clone(),
                            reason: reason.clone(),
                        })
                        .await;
                    client
                        .approve_session(id, call_id, choice == ApprovalChoice::Allow)
                        .await
                        .map_err(|e| e.to_string())?;
                    continue;
                }
                if let Some(reason) = show_attach(event, &decided, &mut renderer).await? {
                    return Ok(reason);
                }
            }
            if done {
                return Err(format!("session {id} ended without reporting why").into());
            }
            tokio::time::sleep(POLL).await;
        }
    }
    crate::attach::attach(&dir.join("sessions"), id).await
}

/// `forge cancel`: the server first, the old per-session socket after.
pub async fn cancel(id: &str) -> Result<(), String> {
    let dir = state_dir()?;
    if forge::server::is_running(&dir).await {
        let client = Client::new(&dir);
        match client.cancel_session(id).await {
            Ok(()) => return Ok(()),
            Err(error) if error.to_string().contains("not running") => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let sessions = dir.join("sessions");
    forge::session::control::send(&sessions, id, &forge::session::control::Request::Cancel)
        .await
        .map_err(|e| e.to_string())
}
