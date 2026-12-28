//! `~/.forge-agent/permissions.json`: the person's own limits on `bash`.
//!
//! ```json
//! { "bash": { "deny": ["sudo"], "ask": ["rm -rf"], "confine": { "network": false } } }
//! ```
//!
//! - **The user's file only**, never the project's: a repository must not
//!   decide what is limited on your machine. Same rule as `mcp.json`.
//! - **A broken file stops the run.** `mcp.json` warns and carries on, because
//!   a missing server only costs a feature. A missing deny rule costs the
//!   protection someone believes they have, so this fails closed.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;

use serde::Deserialize;

use super::commands::CommandRules;
use super::confine::ConfineSettings;

/// Under the user's home, beside `mcp.json`.
pub const FILE: &str = ".forge-agent/permissions.json";
const MAX_FILE: u64 = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Permissions {
    pub commands: CommandRules,
    /// `None`: commands are not confined.
    pub confine: Option<ConfineSettings>,
}

/// A misspelt key ("denny") must be an error, not a rule that never fires.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shape {
    #[serde(default)]
    bash: BashShape,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct BashShape {
    #[serde(default)]
    deny: Vec<String>,
    #[serde(default)]
    ask: Vec<String>,
    confine: Option<ConfineSettings>,
}

/// No file is no limits. A file that cannot be used is an error.
pub fn load(home: &Path) -> Result<Permissions, String> {
    let broken = |why: String| {
        format!("~/{FILE}: {why}. Fix or remove it: forge does not run with limits it cannot read")
    };
    let file = match File::open(home.join(FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Permissions::default()),
        Err(e) => return Err(broken(format!("cannot open it ({e})"))),
    };
    let mut text = String::new();
    file.take(MAX_FILE + 1)
        .read_to_string(&mut text)
        .map_err(|e| broken(format!("cannot read it ({e})")))?;
    if text.len() as u64 > MAX_FILE {
        return Err(broken(format!("larger than {MAX_FILE} bytes")));
    }
    let shape: Shape = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| broken(e.to_string()))?;
    Ok(Permissions {
        commands: CommandRules::new(&shape.bash.deny, &shape.bash.ask).map_err(broken)?,
        confine: shape.bash.confine,
    })
}
