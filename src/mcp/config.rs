//! Which MCP servers to start: `~/.forge-agent/mcp.json`, and nothing else.
//!
//! USER FILE ONLY, on purpose. An entry names a program to run, so a project
//! file would let a cloned repository run a command on your machine the next
//! time you open it. `providers/selection.rs` and `plugins.rs` make the same
//! call for the same reason (a repository must not choose where your code
//! goes, nor bring plugins). Production tools that do read a project file
//! (Claude Code's `.mcp.json`, from its docs, not its source) ask the user to
//! approve each server first. We have no such prompt yet, so we have no
//! project file.
//!
//! The shape follows the `mcpServers` convention other tools use:
//!
//! ```json
//! { "mcpServers": { "fs": { "command": "npx", "args": ["-y", "server"], "env": {"K": "v"} } } }
//! ```
//!
//! `tools` is an optional allowlist of the server's own tool names. Absent
//! means every tool the server offers; `[]` means none. A tool not on the list
//! is never registered, so the model is not told it exists and a call to it is
//! an unknown tool, not a refused one. The person writes this list; a server
//! has no say in it.
//!
//! `readOnly` is an optional list of tool names the *person* vouches only read:
//! those register as `ReadOnly` instead of `RemoteEffect`, so they stop asking
//! in work mode and run in plan mode. It only ever lowers a tool to read-only.
//! The server's own `readOnlyHint` is never used (the spec calls annotations
//! untrusted). Vouching is a claim about *effects*, not about *inputs*: a tool
//! that fetches a URL the model chose can still carry data out in that URL.
//!
//! `passEnv` is an optional list of variable *names* to hand on from forge's own
//! environment, such as `["GITHUB_TOKEN"]`. A server otherwise gets only basics
//! like `PATH` and `HOME` (`client::INHERITED`), so your provider keys are not
//! given to every program listed here. `env` sets a value; `passEnv` keeps a
//! secret out of this file.
//!
//! `screen` names a browser or desktop driver forge knows: `"playwright"` or
//! `"cua"`. Its calls are then judged by what they touch (`screen`), and
//! `readOnly` is ignored: it vouches for a name, and there the effect depends on
//! the arguments.
//!
//! One bad entry is reported and skipped; it does not stop the others.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use super::screen::Driver;

/// Under the user's home, beside `plugins.json`.
pub const FILE: &str = ".forge-agent/mcp.json";
const MAX_FILE: u64 = 64 * 1024;
const MAX_SERVERS: usize = 20;
/// Server names become part of a tool name (`mcp__<server>__<tool>`), so they
/// stay short and cannot contain `_`, which would make `__` ambiguous.
const MAX_NAME: usize = 24;

#[derive(Debug, Clone, PartialEq)]
pub struct ServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Names of our own variables the server may have besides the basics.
    pub pass_env: Vec<String>,
    /// `None` is "all of them". Names are the server's, before our `mcp__` prefix.
    pub tools: Option<Vec<String>>,
    /// Tools the person says only read. Names are the server's own.
    pub read_only: Vec<String>,
    /// The person says this server is a browser or desktop driver forge knows.
    pub screen: Option<Driver>,
}

#[derive(Deserialize)]
struct Entry {
    screen: Option<Driver>,
    tools: Option<Vec<String>>,
    #[serde(default, rename = "readOnly")]
    read_only: Vec<String>,
    #[serde(default, rename = "passEnv")]
    pass_env: Vec<String>,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Loaded {
    pub servers: Vec<ServerConfig>,
    /// For the person, one line each. Never contains an `env` value.
    pub warnings: Vec<String>,
}

pub fn is_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// A missing file is not a problem: most people have no MCP servers.
pub fn load(home: &Path) -> Loaded {
    let path = home.join(FILE);
    let mut out = Loaded::default();
    let Ok(file) = fs::File::open(&path) else {
        return out;
    };
    // One byte over the limit tells us the file is too big without reading it all.
    let mut text = String::new();
    if let Err(error) = file.take(MAX_FILE + 1).read_to_string(&mut text) {
        out.warnings
            .push(format!("{FILE}: cannot read it ({error})"));
        return out;
    }
    if text.len() as u64 > MAX_FILE {
        out.warnings
            .push(format!("{FILE}: larger than {MAX_FILE} bytes, ignored"));
        return out;
    }
    let root: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            out.warnings
                .push(format!("{FILE}: not valid JSON ({error})"));
            return out;
        }
    };
    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        out.warnings
            .push(format!("{FILE}: no \"mcpServers\" object, nothing started"));
        return out;
    };
    // `serde_json::Map` is ordered by key here, so the tool list the model sees
    // does not change between runs (the prompt prefix is cached).
    for (name, value) in servers {
        if !is_server_name(name) {
            out.warnings.push(format!(
                "{FILE}: server \"{name}\" skipped: a name is 1-{MAX_NAME} letters, digits or '-'"
            ));
            continue;
        }
        match serde_json::from_value::<Entry>(value.clone()) {
            Ok(entry) if !entry.command.trim().is_empty() => {
                if out.servers.len() == MAX_SERVERS {
                    out.warnings.push(format!(
                        "{FILE}: more than {MAX_SERVERS} servers, the rest are ignored"
                    ));
                    break;
                }
                out.servers.push(ServerConfig {
                    name: name.clone(),
                    command: entry.command,
                    args: entry.args,
                    env: entry.env.into_iter().collect(),
                    tools: entry.tools,
                    read_only: entry.read_only,
                    pass_env: entry.pass_env,
                    screen: entry.screen,
                });
            }
            Ok(_) => out
                .warnings
                .push(format!("{FILE}: server \"{name}\" skipped: empty command")),
            Err(error) => out
                .warnings
                .push(format!("{FILE}: server \"{name}\" skipped: {error}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home_with(json: &str) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join(".forge-agent")).unwrap();
        fs::write(home.path().join(FILE), json).unwrap();
        home
    }

    #[test]
    fn no_file_is_no_servers_and_no_warning() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(load(home.path()), Loaded::default());
    }

    #[test]
    fn a_good_entry_loads_with_args_and_env() {
        let home = home_with(
            r#"{"mcpServers":{"fs":{"command":"npx","args":["-y","x"],"env":{"K":"v"}}}}"#,
        );
        let loaded = load(home.path());
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            loaded.servers,
            [ServerConfig {
                name: "fs".into(),
                command: "npx".into(),
                args: vec!["-y".into(), "x".into()],
                env: vec![("K".into(), "v".into())],
                tools: None,
                read_only: vec![],
                pass_env: vec![],
                screen: None,
            }]
        );
    }

    #[test]
    fn pass_env_names_load() {
        let home = home_with(r#"{"mcpServers":{"gh":{"command":"x","passEnv":["GITHUB_TOKEN"]}}}"#);
        let loaded = load(home.path());
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(loaded.servers[0].pass_env, ["GITHUB_TOKEN"]);
    }

    #[test]
    fn one_bad_entry_does_not_stop_the_others() {
        let home = home_with(
            r#"{"mcpServers":{"a_b":{"command":"x"},"nocmd":{"args":[]},"blank":{"command":" "},"ok":{"command":"x"}}}"#,
        );
        let loaded = load(home.path());
        let names: Vec<_> = loaded.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["ok"]);
        assert_eq!(loaded.warnings.len(), 3, "{:?}", loaded.warnings);
    }

    #[test]
    fn a_warning_never_repeats_an_env_value() {
        let home = home_with(r#"{"mcpServers":{"bad":{"command":5,"env":{"TOKEN":"s3cret"}}}}"#);
        let loaded = load(home.path());
        assert_eq!(loaded.warnings.len(), 1);
        assert!(
            !loaded.warnings[0].contains("s3cret"),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn a_tools_list_is_kept_and_an_empty_one_is_not_the_same_as_none() {
        let home = home_with(
            r#"{"mcpServers":{"a":{"command":"x","tools":["one","two"]},"b":{"command":"x","tools":[]},"c":{"command":"x"}}}"#,
        );
        let loaded = load(home.path());
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let tools: Vec<_> = loaded.servers.iter().map(|s| s.tools.clone()).collect();
        assert_eq!(
            tools,
            [Some(vec!["one".into(), "two".into()]), Some(vec![]), None]
        );
    }

    #[test]
    fn a_tools_value_that_is_not_a_list_of_names_skips_that_server() {
        let home = home_with(r#"{"mcpServers":{"a":{"command":"x","tools":"browser_click"}}}"#);
        let loaded = load(home.path());
        assert!(loaded.servers.is_empty());
        assert_eq!(loaded.warnings.len(), 1);
    }

    #[test]
    fn read_only_names_load_and_a_non_list_skips_the_server() {
        let home = home_with(
            r#"{"mcpServers":{"a":{"command":"x","readOnly":["snap"]},"b":{"command":"x","readOnly":"snap"}}}"#,
        );
        let loaded = load(home.path());
        assert_eq!(loaded.servers.len(), 1);
        assert_eq!(loaded.servers[0].read_only, ["snap"]);
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    }

    #[test]
    fn broken_json_is_one_warning() {
        let loaded = load(home_with("{ nope").path());
        assert!(loaded.servers.is_empty());
        assert_eq!(loaded.warnings.len(), 1);
    }
}
