//! `forge doctor`: seven checks, one line each, exit 1 on any failure.
//!
//! The checks are the ones the ticket lists: the config file parses; the
//! state directory exists with owner-only permissions; the server socket
//! (running, not running, or stale); the stored credentials and the
//! selected provider; provider reachability (a cheap `GET {base}/models`,
//! skipped with a clear "skipped" when there is no key); the terminal
//! (TERM, COLORTERM, tty, mouse, OSC 52); and the installed version against
//! the latest release (reusing `update`'s lookup and comparison).
//!
//! Each check prints `name: pass|warn|fail - one line of detail`. Warnings
//! never fail the run. The two network-touching lookups sit behind the
//! small `Net` trait so tests inject results; every check's
//! pass/warn/fail mapping is a pure `assess_*` function with unit tests.

use std::io::IsTerminal as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use forge::config_cmd;
use forge::providers::catalog::find;
use forge::providers::credentials::{Credentials, Resolved, resolve_key};
use forge::providers::selection::Selection;

/// A check's verdict. `Warn` prints and never fails the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    Warn,
    Fail,
}

impl Status {
    fn word(self) -> &'static str {
        match self {
            Status::Pass => "pass",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }
}

/// One check's result: its name and one line of detail.
pub struct Check {
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
}

fn check(name: &'static str, status: Status, detail: impl Into<String>) -> Check {
    // Details come from file contents and env; a stray newline would break
    // the one-check-one-line contract, so flatten them.
    Check {
        name,
        status,
        detail: detail.into().replace('\n', " "),
    }
}

/// The config file: it parses (warnings for unknown keys stay warnings),
/// or the error already names the file, line and key.
pub fn assess_config(result: &Result<Vec<String>, String>, path: &Path, exists: bool) -> Check {
    match result {
        Err(error) => check("config", Status::Fail, error.clone()),
        Ok(warnings) if warnings.is_empty() => {
            if exists {
                check("config", Status::Pass, format!("{} parses", path.display()))
            } else {
                check(
                    "config",
                    Status::Pass,
                    format!("no {}, using defaults", path.display()),
                )
            }
        }
        Ok(warnings) => check(
            "config",
            Status::Warn,
            format!(
                "{} parses with {} warning(s): {}",
                path.display(),
                warnings.len(),
                warnings[0]
            ),
        ),
    }
}

/// The state directory: it exists, is a directory, and nobody else can
/// read it (the credentials file's only protection is these permissions).
pub fn assess_state_dir(present: bool, is_dir: bool, mode: Option<u32>, path: &Path) -> Check {
    if !present {
        return check(
            "state-dir",
            Status::Fail,
            format!("{} is missing (created on first run)", path.display()),
        );
    }
    if !is_dir {
        return check(
            "state-dir",
            Status::Fail,
            format!("{} is not a directory", path.display()),
        );
    }
    match mode {
        Some(mode) if mode & 0o077 == 0 => check(
            "state-dir",
            Status::Pass,
            format!("{} exists with mode {:o}", path.display(), mode & 0o777),
        ),
        Some(mode) => check(
            "state-dir",
            Status::Fail,
            format!(
                "{} has mode {:o}, want 700 (readable by others). Run: chmod 700 {}",
                path.display(),
                mode & 0o777,
                path.display()
            ),
        ),
        None => check(
            "state-dir",
            Status::Fail,
            format!("cannot read permissions of {}", path.display()),
        ),
    }
}

/// What the socket file says: a live server answers a connect; no file
/// means no server; a file nobody answers means a crash left it behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketState {
    Running,
    NotRunning,
    Stale,
    Error(String),
}

pub fn assess_socket(state: &SocketState, path: &Path) -> Check {
    match state {
        SocketState::Running => check(
            "server",
            Status::Pass,
            format!("listening on {}", path.display()),
        ),
        SocketState::NotRunning => check(
            "server",
            Status::Warn,
            format!("not running (no socket at {})", path.display()),
        ),
        SocketState::Stale => check(
            "server",
            Status::Fail,
            format!(
                "stale socket at {} with nobody listening (remove it or run: forge server start)",
                path.display()
            ),
        ),
        SocketState::Error(error) => check(
            "server",
            Status::Fail,
            format!("{}: {error}", path.display()),
        ),
    }
}

/// Which provider and key a run would use, resolved without the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredState {
    /// A local provider that needs no key.
    NoKeyNeeded { provider: String },
    /// The key comes from the environment.
    KeyFromEnv { provider: String, var: String },
    /// The key comes from the credentials file.
    Stored { provider: String },
    /// A key is needed and there is none.
    Missing { provider: String, var: String },
    /// A settings file is damaged or unreadable.
    Broken(String),
    /// The selected provider is not one this forge knows.
    UnknownProvider(String),
}

pub fn assess_credentials(state: &CredState) -> Check {
    match state {
        CredState::NoKeyNeeded { provider } => check(
            "credentials",
            Status::Pass,
            format!("provider {provider} needs no key (local)"),
        ),
        CredState::KeyFromEnv { provider, var } => check(
            "credentials",
            Status::Pass,
            format!("provider {provider}, key from {var}"),
        ),
        CredState::Stored { provider } => check(
            "credentials",
            Status::Pass,
            format!("provider {provider}, stored key"),
        ),
        CredState::Missing { provider, var } => check(
            "credentials",
            Status::Fail,
            format!(
                "no key for {provider}: set {var}, or run forge with no prompt and use /connect"
            ),
        ),
        CredState::Broken(error) => check("credentials", Status::Fail, error.clone()),
        CredState::UnknownProvider(id) => check(
            "credentials",
            Status::Fail,
            format!("the selected provider {id:?} is not one this forge knows; run /connect again"),
        ),
    }
}

/// The outcome of the cheap reachability probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReachOutcome {
    /// No key, so nothing to probe with.
    Skipped(String),
    /// The HTTP status the base URL answered.
    Answered(u16),
    /// The request never got an answer.
    Failed(String),
}

pub fn assess_reachability(outcome: &ReachOutcome, url: &str) -> Check {
    match outcome {
        ReachOutcome::Skipped(reason) => {
            check("reachability", Status::Warn, format!("skipped ({reason})"))
        }
        ReachOutcome::Answered(status) if (200..300).contains(status) => check(
            "reachability",
            Status::Pass,
            format!("GET {url}/models -> {status}"),
        ),
        ReachOutcome::Answered(401) | ReachOutcome::Answered(403) => check(
            "reachability",
            Status::Fail,
            format!("GET {url}/models -> {} (check the key)", answered(outcome)),
        ),
        ReachOutcome::Answered(_) => check(
            "reachability",
            Status::Fail,
            format!(
                "GET {url}/models -> {} (the provider is unhappy)",
                answered(outcome)
            ),
        ),
        ReachOutcome::Failed(error) => check(
            "reachability",
            Status::Fail,
            format!("cannot reach {url}: {error}"),
        ),
    }
}

fn answered(outcome: &ReachOutcome) -> u16 {
    match outcome {
        ReachOutcome::Answered(status) => *status,
        _ => 0,
    }
}

/// The terminal: TERM names the terminal (missing or `dumb` fails),
/// everything else only warns. Mouse support cannot be probed, only
/// guessed from TERM; OSC 52 cannot be probed at all, and inside tmux the
/// answer is always "unknown, tmux needs set-clipboard on".
pub fn assess_terminal(
    term: Option<&str>,
    colorterm: Option<&str>,
    is_tty: bool,
    in_tmux: bool,
) -> Check {
    let term = term.unwrap_or("");
    if term.is_empty() {
        return check(
            "terminal",
            Status::Fail,
            "TERM is not set (forge cannot tell what this terminal supports)",
        );
    }
    if term == "dumb" {
        return check(
            "terminal",
            Status::Fail,
            "TERM=dumb (no colours, no full-screen panes)",
        );
    }
    let mut warn = Vec::new();
    let colors = match colorterm {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ => {
            warn.push("no COLORTERM, colours may be limited".to_owned());
            "none".to_owned()
        }
    };
    let stdout = if is_tty {
        "tty".to_owned()
    } else {
        warn.push("stdout is not a terminal".to_owned());
        "pipe".to_owned()
    };
    // A guess, not a probe: these families speak the mouse sequences the
    // workspace TUI sends.
    let mouse = if is_tty
        && [
            "xterm",
            "screen",
            "tmux",
            "alacritty",
            "kitty",
            "foot",
            "wezterm",
            "ghostty",
            "rxvt",
        ]
        .iter()
        .any(|family| term.contains(family))
    {
        "likely".to_owned()
    } else {
        warn.push("mouse support is unlikely here".to_owned());
        "unlikely".to_owned()
    };
    let clipboard = if in_tmux {
        warn.push("tmux may block clipboard writes".to_owned());
        "unknown, tmux needs set-clipboard on".to_owned()
    } else if is_tty {
        "likely supported".to_owned()
    } else {
        "unknown (not a terminal)".to_owned()
    };
    let detail = format!(
        "TERM={term} COLORTERM={colors} stdout={stdout} mouse={mouse} clipboard={clipboard}"
    );
    if warn.is_empty() {
        check("terminal", Status::Pass, detail)
    } else {
        check(
            "terminal",
            Status::Warn,
            format!("{detail} ({})", warn.join("; ")),
        )
    }
}

/// The installed version against the latest release. A failed lookup only
/// warns: an offline machine is not a broken forge.
pub fn assess_version(current: &str, latest: &Result<String, String>) -> Check {
    match latest {
        Err(error) => check(
            "version",
            Status::Warn,
            format!("could not check for updates: {error}"),
        ),
        Ok(tag) if super::update::is_newer(tag, current) => check(
            "version",
            Status::Warn,
            format!("update available: {current} -> {tag} (run: forge update)"),
        ),
        Ok(tag) => check(
            "version",
            Status::Pass,
            format!("forge {current} is up to date (latest is {tag})"),
        ),
    }
}

/// The two network-touching lookups, so tests can inject results.
pub trait Net {
    /// A cheap authenticated request to the provider's base URL: the HTTP
    /// status, or why there was none.
    async fn probe(&self, url: &str, key: Option<&str>) -> Result<u16, String>;
    /// The newest release tag, reusing `update`'s endpoint.
    async fn latest(&self) -> Result<String, String>;
}

/// The real network.
pub struct LiveNet;

impl Net for LiveNet {
    async fn probe(&self, url: &str, key: Option<&str>) -> Result<u16, String> {
        let target = format!("{url}/models");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("forge-agent")
            .build()
            .map_err(|e| e.to_string())?;
        let mut request = client.get(&target);
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        Ok(response.status().as_u16())
    }

    async fn latest(&self) -> Result<String, String> {
        super::update::latest_tag().await
    }
}

/// Run every check against the real machine and home directory.
pub async fn collect<N: Net>(net: &N) -> Vec<Check> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let dir = home
        .as_deref()
        .map(|home| home.join(".forge-agent"))
        .unwrap_or_else(|| PathBuf::from(".forge-agent"));

    let config_file = config_cmd::config_path(&dir);
    let config_exists = config_file.exists();
    let parsed = config_cmd::check(&dir);
    let config = assess_config(&parsed, &config_file, config_exists);

    let (present, is_dir, mode) = match std::fs::metadata(&dir) {
        Ok(meta) => (true, meta.is_dir(), Some(meta.permissions().mode() & 0o777)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (false, false, None),
        Err(_) => (true, false, None),
    };
    let state_dir = assess_state_dir(present, is_dir, mode, &dir);

    let socket_file = dir.join("server.sock");
    let socket = assess_socket(&socket_state(&socket_file), &socket_file);

    let creds = cred_state(&dir);
    let credentials = assess_credentials(&creds);

    // Reachability needs the provider's URL and, when one is needed, its
    // key. The key value never reaches any detail string.
    let reachability = match (&creds, endpoint_and_key(&dir, &creds)) {
        (CredState::Broken(_), _) | (CredState::UnknownProvider(_), _) => assess_reachability(
            &ReachOutcome::Skipped("credentials are unusable".into()),
            "the provider",
        ),
        (CredState::Missing { provider, .. }, _) => assess_reachability(
            &ReachOutcome::Skipped(format!("no key for {provider}")),
            "the provider",
        ),
        (_, Some((url, key))) => {
            let outcome = match net.probe(&url, key.as_deref()).await {
                Ok(status) => ReachOutcome::Answered(status),
                Err(error) => ReachOutcome::Failed(error),
            };
            assess_reachability(&outcome, &url)
        }
        (_, None) => assess_reachability(
            &ReachOutcome::Skipped("no provider selected".into()),
            "the provider",
        ),
    };

    let terminal = assess_terminal(
        std::env::var("TERM").ok().as_deref(),
        std::env::var("COLORTERM").ok().as_deref(),
        std::io::stdout().is_terminal(),
        std::env::var_os("TMUX").is_some(),
    );

    let version = assess_version(super::update::CURRENT, &net.latest().await);

    // The order here is the order printed: config first (everything else
    // reads it), version last (it phones home).
    vec![
        config,
        state_dir,
        socket,
        credentials,
        reachability,
        terminal,
        version,
    ]
}

/// Print one line per check; fail the run when any check fails.
pub async fn doctor() -> ExitCode {
    let checks = collect(&LiveNet).await;
    let mut failed = false;
    for check in &checks {
        println!("{}: {} - {}", check.name, check.status.word(), check.detail);
        if check.status == Status::Fail {
            failed = true;
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Connect to the socket: success means running, no file means not
/// running, a file nobody answers means a stale leftover.
fn socket_state(path: &Path) -> SocketState {
    match std::os::unix::net::UnixStream::connect(path) {
        Ok(_) => SocketState::Running,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if std::fs::symlink_metadata(path).is_ok() {
                SocketState::Stale
            } else {
                SocketState::NotRunning
            }
        }
        Err(e)
            if e.kind() == std::io::ErrorKind::ConnectionRefused
                || e.kind() == std::io::ErrorKind::ConnectionReset =>
        {
            SocketState::Stale
        }
        Err(error) => SocketState::Error(error.to_string()),
    }
}

/// Which provider and key this machine would use: the selected provider,
/// else Meta (the default before `/connect` ever ran).
fn cred_state(dir: &Path) -> CredState {
    let selected = match Selection::in_dir(dir).selected() {
        Ok(selected) => selected,
        Err(error) => return CredState::Broken(error.to_string()),
    };
    let id = selected.as_ref().map_or("meta", |s| s.provider.as_str());
    let Some(provider) = find(id) else {
        return CredState::UnknownProvider(id.to_owned());
    };
    match resolve_key(
        provider,
        |name| std::env::var(name).ok(),
        &Credentials::in_dir(dir),
    ) {
        Ok(Resolved::NoKeyNeeded) => CredState::NoKeyNeeded {
            provider: provider.id.to_owned(),
        },
        Ok(Resolved::Key(_, source)) => match source {
            forge::providers::credentials::KeySource::Env(var) => CredState::KeyFromEnv {
                provider: provider.id.to_owned(),
                var: var.to_owned(),
            },
            forge::providers::credentials::KeySource::Stored => CredState::Stored {
                provider: provider.id.to_owned(),
            },
        },
        Ok(Resolved::Missing) => CredState::Missing {
            provider: provider.id.to_owned(),
            var: provider
                .key_env
                .unwrap_or("the provider's key variable")
                .to_owned(),
        },
        Err(error) => CredState::Broken(error.to_string()),
    }
}

/// The base URL to probe and, when one is needed, the key to probe with.
/// `None` means no provider is selectable at all.
fn endpoint_and_key(dir: &Path, state: &CredState) -> Option<(String, Option<String>)> {
    let id = match state {
        CredState::NoKeyNeeded { provider }
        | CredState::KeyFromEnv { provider, .. }
        | CredState::Stored { provider }
        | CredState::Missing { provider, .. } => provider.clone(),
        CredState::Broken(_) | CredState::UnknownProvider(_) => return None,
    };
    let provider = find(&id)?;
    let url = provider.endpoint(|name| std::env::var(name).ok());
    let key = match resolve_key(
        provider,
        |name| std::env::var(name).ok(),
        &Credentials::in_dir(dir),
    ) {
        Ok(Resolved::Key(secret, _)) => Some(secret.expose().to_owned()),
        _ => None,
    };
    Some((url, key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct FakeNet {
        probe: Result<u16, String>,
        latest: Result<String, String>,
    }

    impl Net for FakeNet {
        async fn probe(&self, _url: &str, _key: Option<&str>) -> Result<u16, String> {
            self.probe.clone()
        }

        async fn latest(&self) -> Result<String, String> {
            self.latest.clone()
        }
    }

    #[test]
    fn config_names_the_failure_and_warns_on_unknowns() {
        let path = PathBuf::from("/home/a/.forge-agent/config.toml");
        let fail = assess_config(
            &Err(format!("{}:2: bad key for {:?}", path.display(), "nope")),
            &path,
            true,
        );
        assert_eq!(fail.status, Status::Fail);
        assert!(fail.detail.contains(":2:"), "{}", fail.detail);

        let warn = assess_config(
            &Ok(vec![format!(
                "{}:3: unknown key {:?}",
                path.display(),
                "frobnicate"
            )]),
            &path,
            true,
        );
        assert_eq!(warn.status, Status::Warn);
        assert!(warn.detail.contains("frobnicate"), "{}", warn.detail);

        let pass = assess_config(&Ok(vec![]), &path, true);
        assert_eq!(pass.status, Status::Pass);

        let missing = assess_config(&Ok(vec![]), &path, false);
        assert_eq!(missing.status, Status::Pass);
        assert!(missing.detail.contains("defaults"), "{}", missing.detail);
    }

    #[test]
    fn state_dir_fails_when_missing_or_readable_by_others() {
        let path = PathBuf::from("/home/a/.forge-agent");
        assert_eq!(
            assess_state_dir(false, false, None, &path).status,
            Status::Fail
        );
        assert_eq!(
            assess_state_dir(true, true, Some(0o700), &path).status,
            Status::Pass
        );
        let fail = assess_state_dir(true, true, Some(0o755), &path);
        assert_eq!(fail.status, Status::Fail);
        assert!(fail.detail.contains("755"), "{}", fail.detail);
        assert!(fail.detail.contains("chmod 700"), "{}", fail.detail);
    }

    #[test]
    fn socket_running_passes_and_stale_fails() {
        let path = PathBuf::from("/home/a/.forge-agent/server.sock");
        assert_eq!(
            assess_socket(&SocketState::Running, &path).status,
            Status::Pass
        );
        assert_eq!(
            assess_socket(&SocketState::NotRunning, &path).status,
            Status::Warn
        );
        let stale = assess_socket(&SocketState::Stale, &path);
        assert_eq!(stale.status, Status::Fail);
        assert!(stale.detail.contains("stale"), "{}", stale.detail);
    }

    #[test]
    fn credentials_pass_with_a_key_and_fail_without() {
        let pass = assess_credentials(&CredState::KeyFromEnv {
            provider: "meta".into(),
            var: "MODEL_API_KEY".into(),
        });
        assert_eq!(pass.status, Status::Pass);
        assert!(pass.detail.contains("MODEL_API_KEY"), "{}", pass.detail);

        let missing = assess_credentials(&CredState::Missing {
            provider: "openai".into(),
            var: "OPENAI_API_KEY".into(),
        });
        assert_eq!(missing.status, Status::Fail);
        assert!(
            missing.detail.contains("OPENAI_API_KEY"),
            "{}",
            missing.detail
        );

        assert_eq!(
            assess_credentials(&CredState::UnknownProvider("nope".into())).status,
            Status::Fail
        );
    }

    #[test]
    fn reachability_skips_without_a_key_and_fails_on_401() {
        let skipped = assess_reachability(
            &ReachOutcome::Skipped("no key for meta".into()),
            "https://x/v1",
        );
        assert_eq!(skipped.status, Status::Warn);
        assert!(skipped.detail.contains("skipped"), "{}", skipped.detail);

        let ok = assess_reachability(&ReachOutcome::Answered(200), "https://x/v1");
        assert_eq!(ok.status, Status::Pass);

        let denied = assess_reachability(&ReachOutcome::Answered(401), "https://x/v1");
        assert_eq!(denied.status, Status::Fail);
        assert!(denied.detail.contains("401"), "{}", denied.detail);

        let down = assess_reachability(
            &ReachOutcome::Failed("connection refused".into()),
            "https://x/v1",
        );
        assert_eq!(down.status, Status::Fail);
    }

    #[test]
    fn terminal_fails_on_dumb_and_warns_in_tmux_or_a_pipe() {
        assert_eq!(
            assess_terminal(None, None, true, false).status,
            Status::Fail
        );
        assert_eq!(
            assess_terminal(Some("dumb"), None, true, false).status,
            Status::Fail
        );
        let tmux = assess_terminal(Some("xterm-256color"), Some("truecolor"), true, true);
        assert_eq!(tmux.status, Status::Warn);
        assert!(
            tmux.detail.contains("unknown, tmux needs set-clipboard on"),
            "{}",
            tmux.detail
        );
        let pipe = assess_terminal(Some("xterm-256color"), Some("truecolor"), false, false);
        assert_eq!(pipe.status, Status::Warn);
        let good = assess_terminal(Some("xterm-256color"), Some("truecolor"), true, false);
        assert_eq!(good.status, Status::Pass);
    }

    #[test]
    fn version_warns_on_newer_or_unreachable_and_passes_when_current() {
        assert_eq!(
            assess_version("0.1.1", &Ok("v0.2.0".into())).status,
            Status::Warn
        );
        assert_eq!(
            assess_version("0.1.1", &Ok("v0.1.1".into())).status,
            Status::Pass
        );
        assert_eq!(
            assess_version("0.1.1", &Err("offline".into())).status,
            Status::Warn
        );
    }

    /// The point of the `Net` trait: injected results drive the same
    /// assessors the live run prints.
    #[tokio::test]
    async fn injected_network_results_drive_the_checks() {
        let fake = FakeNet {
            probe: Ok(200),
            latest: Ok("v99.0.0".into()),
        };
        let status = fake.probe("https://x/v1", Some("k")).await.unwrap();
        assert_eq!(
            assess_reachability(&ReachOutcome::Answered(status), "https://x/v1").status,
            Status::Pass
        );
        let tag = fake.latest().await.unwrap();
        assert_eq!(assess_version("0.1.1", &Ok(tag)).status, Status::Warn);

        let failing = FakeNet {
            probe: Err("connection refused".into()),
            latest: Err("offline".into()),
        };
        let error = failing.probe("https://x/v1", Some("k")).await.unwrap_err();
        assert_eq!(
            assess_reachability(&ReachOutcome::Failed(error), "https://x/v1").status,
            Status::Fail
        );
        let error = failing.latest().await.unwrap_err();
        assert_eq!(assess_version("0.1.1", &Err(error)).status, Status::Warn);
    }
}
