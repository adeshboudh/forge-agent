//! The agent's browser: tools the model has without anyone configuring them.
//!
//! The parts already existed. `@playwright/mcp` drives the browser, `tool`
//! carries the calls, and `screen` says what each one touches so that a person
//! is asked about a website and not about a click. This file only finds a
//! browser and puts the parts together.
//!
//! **Listed at once, started late.** A server from `mcp.json` has to run before
//! anyone knows its tools, and that costs seconds. Here the version is pinned,
//! so its tools are known (`browser_tools.json`) and most sessions, which never
//! open a page, pay nothing but the list. The first call starts it.
//!
//! **Its own profile, in memory.** The person's cookies and logins are not
//! there, so a page that fools the model finds no mailbox to read. The mouse is
//! its own too: the driver sends clicks to the page (Chrome DevTools
//! Protocol), not to the operating system.
//!
//! **A pointer to watch.** Such a click moves nothing on the screen, so the
//! driver is told to draw a pointer that travels to what is clicked, and to
//! outline what is clicked or typed into (`CURSOR`).
//! It is for the person: the model works from the snapshot either way.
//!
//! **Never run from the workspace.** `npx` prefers a package installed in the
//! current project over the one asked for, so a cloned repository could put its
//! own program in the driver's place. It runs from forge's own folder.
//!
//! NAIVE, on purpose:
//! - Chromium browsers only. The driver speaks to an installed Chrome, Edge or
//!   Brave, but needs its own build of Firefox, and cannot drive Safari.
//! - It needs Node.js, for `npx`. Without it, or without a browser, the model
//!   is not offered the tools.
//! - The profile is gone when the session ends, and with it any login.
//! - A screenshot is only offered to a model that models.dev lists as taking
//!   pictures. Any other reads the page as text.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};

use super::batch::Batch;
use super::client::{McpClient, McpTool};
use super::config::ServerConfig;
use super::risk;
use super::screen::{Driver, Screen};
use super::servers::explain;
use super::tool::{Connection, RemoteTool, Shared};
use crate::platform;
use crate::tools::atomic;
use crate::tools::tool::Tool;

/// Pinned: `browser_tools.json` and `screen` describe this version. To change
/// it, compare its `tools/list` and output with both first.
const DRIVER: &str = "@playwright/mcp@0.0.88";
const NAME: &str = "browser";
const SCREENSHOT: &str = "browser_take_screenshot";
/// The driver also writes each picture to its output folder. Past this many
/// bytes it deletes the oldest. Forge keeps its own copy with the session.
const MAX_OUTPUT: &str = "20000000";
/// `off`, or the program to use instead of the one that would be found.
const SETTING: &str = "FORGE_BROWSER";
/// Draws the pointer. Each action waits for it, so it is only used when there
/// is a window.
const CURSOR: &str = include_str!("cursor.cjs");
/// The first start on a computer downloads the driver.
const START_TIMEOUT: Duration = Duration::from_secs(180);
/// What a program needs to open a window on Linux, besides the basics.
const DISPLAY: [&str; 5] = [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// The browser's tools, or none when this computer cannot run them. A driver
/// the person set up in `mcp.json` is used instead of this one.
pub fn tools(home: &Path, configured: &[ServerConfig]) -> Vec<Arc<dyn Tool>> {
    if configured
        .iter()
        .any(|s| s.screen == Some(Driver::Playwright) || s.name == NAME)
    {
        return Vec::new();
    }
    let program = match env::var_os(SETTING) {
        Some(set) if set == "off" => None,
        Some(set) if !set.is_empty() => Some(PathBuf::from(set)),
        _ => find(),
    };
    let (Some(program), Some(npx)) = (program, on_path(&["npx"])) else {
        return Vec::new();
    };
    // Not `workspace`: see the file comment.
    let dir = home.join(".forge-agent").join(NAME);
    let connection = Connection::on_demand(Box::new(move || {
        Box::pin(start(npx.clone(), program.clone(), dir.clone()))
    }));
    offer(&connection)
}

pub(super) fn offer<R, W>(connection: &Shared<R, W>) -> Vec<Arc<dyn Tool>>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let screen = Arc::new(Screen::new(Driver::Playwright).by_risk());
    let mut tools: Vec<Arc<dyn Tool>> = offered()
        .into_iter()
        .filter_map(|tool| {
            let takes_pictures = tool.name == SCREENSHOT;
            let tool = RemoteTool::new(NAME, tool, connection.clone(), false, Some(screen.clone()));
            let mut tool = tool.ok()?;
            if takes_pictures {
                tool = tool.with_pictures();
            }
            Some(Arc::new(tool) as Arc<dyn Tool>)
        })
        .collect();
    if let Ok(batch) = Batch::new(&format!("mcp__{NAME}__"), &tools) {
        tools.push(Arc::new(batch));
    }
    tools
}

type Client = McpClient<tokio::process::ChildStdout, tokio::process::ChildStdin>;

async fn start(npx: PathBuf, program: PathBuf, dir: PathBuf) -> Result<Client, String> {
    platform::create_private_dir(&dir)
        .map_err(|e| format!("cannot make the browser's folder {}: {e}", dir.display()))?;
    let display = has_display();
    let cursor = if display { write_cursor(&dir) } else { None };
    let args = arguments(&program, &dir, display, cursor.as_deref());
    let shown = DISPLAY.map(str::to_owned);
    let mut client = McpClient::spawn(&npx.to_string_lossy(), &args, &[], &shown, Some(&dir))
        .map_err(|e| format!("cannot start the browser driver: {e}"))?
        .with_timeout(START_TIMEOUT);
    match client.initialize().await {
        Ok(()) => Ok(client),
        Err(error) => {
            let why = explain(error.to_string(), client.stderr_tail().await);
            Err(format!("the browser driver did not start: {why}"))
        }
    }
}

/// Written at every start, so it is always this version's. `None` when it cannot
/// be: a browser without a pointer is better than no browser.
fn write_cursor(dir: &Path) -> Option<PathBuf> {
    // `.cjs`, so that no `package.json` above it can change how Node reads it.
    let path = dir.join("cursor.cjs");
    // In one step: another session's driver may be reading it.
    atomic::replace(&path, CURSOR.as_bytes()).ok()?;
    Some(path)
}

fn arguments(program: &Path, dir: &Path, display: bool, cursor: Option<&Path>) -> Vec<String> {
    let mut args: Vec<String> = [
        "-y",
        DRIVER,
        "--isolated",
        // Without this every click also writes the whole page to a file.
        "--snapshot-mode",
        "none",
        "--output-max-size",
        MAX_OUTPUT,
        "--executable-path",
    ]
    .map(str::to_owned)
    .into();
    args.push(program.to_string_lossy().into_owned());
    args.push("--output-dir".into());
    args.push(dir.join("output").to_string_lossy().into_owned());
    if !display {
        args.push("--headless".into());
    }
    if let Some(script) = cursor {
        args.push("--init-page".into());
        args.push(script.to_string_lossy().into_owned());
    }
    args
}

/// Whether a window can be shown. Windows and macOS are taken to have a
/// desktop; on Linux a server or a container says so by having no display.
fn has_display() -> bool {
    cfg!(any(windows, target_os = "macos"))
        || ["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|name| env::var_os(name).is_some_and(|v| !v.is_empty()))
}

/// The tools the model is told about: those `screen` understands, without the
/// arguments that write files. The driver has more, among them two that run
/// code in the page; those stay out.
fn offered() -> Vec<McpTool> {
    let list: Vec<Value> = serde_json::from_str(include_str!("browser_tools.json"))
        .expect("browser_tools.json is ours and is tested");
    list.into_iter()
        .map(|mut tool| {
            let name = tool["name"].as_str().unwrap_or_default().to_owned();
            risk::ask_for_it(&name, &mut tool["inputSchema"]);
            McpTool {
                name,
                description: tool["description"].as_str().unwrap_or_default().to_owned(),
                input_schema: tool["inputSchema"].clone(),
            }
        })
        .collect()
}

/// An installed Chromium browser. Which one matters little, since the profile
/// is empty, so the most widely tested comes first.
fn find() -> Option<PathBuf> {
    if cfg!(windows) {
        let roots = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(env::var_os)
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        installed(
            &roots,
            &[
                "Google/Chrome/Application/chrome.exe",
                "Microsoft/Edge/Application/msedge.exe",
                "BraveSoftware/Brave-Browser/Application/brave.exe",
                "Chromium/Application/chrome.exe",
                "Vivaldi/Application/vivaldi.exe",
            ],
        )
    } else if cfg!(target_os = "macos") {
        let mut roots = vec![PathBuf::from("/Applications")];
        roots.extend(platform::home_dir().map(|h| h.join("Applications")));
        installed(
            &roots,
            &[
                "Google Chrome.app/Contents/MacOS/Google Chrome",
                "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
                "Brave Browser.app/Contents/MacOS/Brave Browser",
                "Chromium.app/Contents/MacOS/Chromium",
                "Vivaldi.app/Contents/MacOS/Vivaldi",
            ],
        )
    } else {
        on_path(&[
            "google-chrome-stable",
            "google-chrome",
            "microsoft-edge-stable",
            "microsoft-edge",
            "brave-browser",
            "brave",
            "chromium",
            "chromium-browser",
            "vivaldi-stable",
            "vivaldi",
        ])
    }
}

/// The first of `programs` that is under any of `roots`: a better browser in a
/// later folder comes before a lesser one in the first.
fn installed(roots: &[PathBuf], programs: &[&str]) -> Option<PathBuf> {
    programs
        .iter()
        .flat_map(|program| roots.iter().map(move |root| root.join(program)))
        .find(|path| path.is_file())
}

fn on_path(names: &[&str]) -> Option<PathBuf> {
    search(&env::var_os("PATH")?, names)
}

/// Only absolute folders: a relative one on `PATH` would mean the workspace.
fn search(path: &OsString, names: &[&str]) -> Option<PathBuf> {
    let folders: Vec<PathBuf> = env::split_paths(path).filter(|p| p.is_absolute()).collect();
    let files: Vec<String> = names
        .iter()
        // On Windows npm installs `npx.cmd`, and a script without an ending
        // beside it that only a Unix shell can run.
        .map(|n| if cfg!(windows) { format!("{n}.cmd") } else { (*n).to_owned() })
        .collect();
    installed(&folders, &files.iter().map(String::as_str).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::screen::Verdict;
    use serde_json::json;

    /// A tool `screen` does not know asks every time and forgets the website,
    /// so one that slipped into the list would quietly make the rest worse.
    #[test]
    fn forge_understands_every_tool_it_offers() {
        let screen = Screen::new(Driver::Playwright).by_risk();
        let page = "### Page\n- Page URL: http://localhost:3000/\n### Snapshot\n```yaml\n- button \"Go\" [ref=e1]\n```";
        screen.learn("browser_snapshot", &json!({}), Some(page));
        let tools = offered();
        assert_eq!(tools.len(), 13);
        for tool in tools {
            let mut args = json!({});
            for name in tool.input_schema["required"].as_array().into_iter().flatten() {
                let name = name.as_str().unwrap();
                args[name] = match name {
                    "url" => json!("http://localhost:3000/x"),
                    "target" => json!("e1"),
                    "values" => json!(["a"]),
                    "accept" | "static" => json!(true),
                    "level" => json!("error"),
                    _ => json!("x"),
                };
            }
            risk::take(&mut args);
            let reach = screen.judge(&tool.name, &args, None);
            assert!(
                matches!(reach.verdict, Verdict::Reads | Verdict::Local),
                "{}: {reach:?}",
                tool.name
            );
            assert_eq!(tool.input_schema["additionalProperties"], json!(false));
            assert!(tool.input_schema["properties"].get("filename").is_none());
        }
    }

    /// What each mode does with a call, and that nothing starts before one runs.
    #[tokio::test]
    async fn in_auto_only_a_high_risk_asks_and_a_failed_start_is_tried_again() {
        use crate::providers::provider::ModelToolCall;
        use crate::security::commands::CommandRules;
        use crate::security::permissions::{PermissionDecision, PermissionMode};
        use crate::tools::dispatcher::{check, execute};
        use crate::tools::registry::ToolRegistry;
        use crate::tools::tool::ToolContext;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let starts = Arc::new(AtomicUsize::new(0));
        let count = starts.clone();
        let connection: Shared<tokio::io::Empty, tokio::io::Sink> =
            Connection::on_demand(Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Err("no network".to_owned()) })
            }));
        let mut registry = ToolRegistry::default();
        for tool in offer(&connection) {
            registry.register(tool).unwrap();
        }
        let rules = CommandRules::default();
        let judged = |mode, args: Value| {
            let call = ModelToolCall {
                id: "c".into(),
                name: "mcp__browser__browser_navigate".into(),
                args,
            };
            check(&registry, mode, &rules, None, None, &call)
        };
        let open = |mode, url: &str| {
            judged(mode, json!({"url": url, "risk": "low"})).ok().unwrap()
        };
        use PermissionMode::{Auto, Plan, Work};
        let (local, remote) = ("http://localhost:3000/", "https://example.com/");
        assert_eq!(open(Auto, local).decision, PermissionDecision::Allow);
        assert_eq!(open(Auto, remote).decision, PermissionDecision::Allow);
        for (mode, url) in [(Work, local), (Work, remote), (Auto, "http://192.168.1.1/")] {
            let checked = open(mode, url);
            assert_eq!(
                checked.decision,
                PermissionDecision::Ask {
                    reason: format!("open {}", url.trim_end_matches('/'))
                }
            );
            assert!(checked.can_remember().is_some());
        }
        let high = json!({"url": remote, "risk": "high", "why": "shares your code"});
        let checked = judged(Auto, high).ok().unwrap();
        assert_eq!(
            checked.decision,
            PermissionDecision::Ask {
                reason: "open https://example.com. Risk: the agent says: shares your code".into()
            }
        );
        assert!(checked.can_remember().is_none() && !checked.yes_covers_place());
        // No judgment, no step: the model is told and tries again.
        assert!(judged(Auto, json!({"url": remote})).is_err());
        for url in [local, remote] {
            assert!(matches!(open(Plan, url).decision, PermissionDecision::Deny { .. }));
        }
        assert_eq!(starts.load(Ordering::SeqCst), 0, "judging starts nothing");

        for n in 1..=2 {
            let ctx = ToolContext {
                cwd: ".".into(),
                workspace_root: ".".into(),
                cancel: Default::default(),
                max_output_bytes: 1000,
                call_id: "c".into(),
                artifacts_dir: None,
                mode: Auto,
                write_lock: None,
                confine: None,
            };
            let outcome = execute(open(Auto, local), ctx).await;
            assert_eq!(outcome.error.as_deref(), Some("no network"));
            assert_eq!(starts.load(Ordering::SeqCst), n);
        }
    }

    #[test]
    fn a_driver_the_person_set_up_replaces_this_one() {
        let server = |name: &str, screen| ServerConfig {
            name: name.into(),
            command: "x".into(),
            args: vec![],
            env: vec![],
            pass_env: vec![],
            tools: None,
            read_only: vec![],
            screen,
        };
        let home = Path::new("/nowhere");
        assert!(tools(home, &[server("web", Some(Driver::Playwright))]).is_empty());
        assert!(tools(home, &[server("browser", None)]).is_empty());
    }

    #[test]
    fn the_better_browser_wins_wherever_it_is_and_a_folder_is_not_one() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir_all(a.join("best")).unwrap();
        std::fs::write(a.join("second"), "").unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let roots = [a.clone(), b.clone()];
        assert_eq!(installed(&roots, &["best", "second"]), Some(a.join("second")));
        std::fs::write(b.join("best"), "").unwrap();
        assert_eq!(installed(&roots, &["best", "second"]), Some(b.join("best")));
        assert_eq!(installed(&roots, &["none"]), None);
    }

    #[test]
    fn a_relative_folder_on_path_is_not_searched() {
        let dir = tempfile::tempdir().unwrap();
        let file = if cfg!(windows) { "npx.cmd" } else { "npx" };
        std::fs::write(dir.path().join(file), "").unwrap();
        let path = env::join_paths([Path::new("."), Path::new("src"), dir.path()]).unwrap();
        assert_eq!(search(&path, &["npx"]), Some(dir.path().join(file)));
        let path = env::join_paths([Path::new("."), Path::new("src")]).unwrap();
        assert_eq!(search(&path, &["npx", "browser.rs"]), None);
    }

    #[test]
    fn without_a_display_there_is_no_window() {
        let args = |display| arguments(Path::new("/b"), Path::new("/d"), display, None);
        assert!(!args(true).contains(&"--headless".to_owned()));
        assert!(args(false).contains(&"--headless".to_owned()));
        assert!(args(true).contains(&"--isolated".to_owned()));
    }

    #[test]
    fn the_pointer_script_is_replaced_at_each_start_and_its_failure_is_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cursor.cjs"), "old").unwrap();
        let script = write_cursor(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&script).unwrap(), CURSOR);
        let args = arguments(Path::new("/b"), dir.path(), true, Some(&script));
        assert_eq!(args[args.len() - 2..], ["--init-page".to_owned(), script.to_string_lossy().into_owned()]);
        assert_eq!(write_cursor(&dir.path().join("missing")), None);
    }
}
