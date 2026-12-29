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
//!
//! Forge writes to the file in one case: the person answered "always"
//! (`allow`). Everything else in it is kept, though the keys may change order.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use super::allow::AllowedCommand;
use super::commands::CommandRules;
use super::confine::ConfineSettings;
use crate::platform::{create_private_dir, private_file};

/// Under the user's home, beside `mcp.json`.
pub const FILE: &str = ".forge-agent/permissions.json";
const MAX_FILE: u64 = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Permissions {
    pub commands: CommandRules,
    /// Allowed for good, in every folder: `Allowed` picks out one folder's.
    pub allow: Vec<AllowedCommand>,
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
    #[serde(default)]
    allow: Vec<AllowedCommand>,
    confine: Option<ConfineSettings>,
}

/// One wording for every file that must not be ignored when broken.
pub(crate) fn broken(name: &str, why: &str) -> String {
    format!("~/{name}: {why}. Fix or remove it: forge does not run with settings it cannot use")
}

/// A settings file under `home`, or `None` when there is none.
pub(crate) fn read(home: &Path, name: &str) -> Result<Option<String>, String> {
    let file = match File::open(home.join(name)) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(broken(name, &format!("cannot open it ({e})"))),
    };
    let mut text = String::new();
    file.take(MAX_FILE + 1)
        .read_to_string(&mut text)
        .map_err(|e| broken(name, &format!("cannot read it ({e})")))?;
    if text.len() as u64 > MAX_FILE {
        return Err(broken(name, &format!("larger than {MAX_FILE} bytes")));
    }
    Ok(Some(text.trim_start_matches('\u{feff}').to_owned()))
}

/// No file is no limits. A file that cannot be used is an error.
pub fn load(home: &Path) -> Result<Permissions, String> {
    let Some(text) = read(home, FILE)? else {
        return Ok(Permissions::default());
    };
    parse(&text)
}

fn parse(text: &str) -> Result<Permissions, String> {
    let broken = |why: String| broken(FILE, &why);
    let shape: Shape = serde_json::from_str(text).map_err(|e| broken(e.to_string()))?;
    Ok(Permissions {
        commands: CommandRules::new(&shape.bash.deny, &shape.bash.ask).map_err(broken)?,
        allow: shape.bash.allow,
        confine: shape.bash.confine,
    })
}

/// How long to wait for another session that is saving.
const LOCK_TRIES: u32 = 100;
const LOCK_WAIT: Duration = Duration::from_millis(20);

/// Add one always-allowed command to the file, making it if there is none. A
/// file that is broken is left as it is.
///
/// Read, change and replace happen under a lock, or two sessions saving at once
/// would lose one of the two. The lock is a file of its own, because the
/// settings file itself is replaced.
pub(super) fn add_allowed(home: &Path, new: AllowedCommand) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("~/{FILE}: cannot save it ({e})");
    let path = home.join(FILE);
    let dir = path.parent().expect("FILE is inside a folder");
    create_private_dir(dir).map_err(failed)?;
    let lock = private_file(OpenOptions::new().create(true).append(true))
        .open(dir.join("permissions.lock"))
        .map_err(failed)?;
    let mut tries = 0;
    while lock.try_lock().is_err() {
        tries += 1;
        if tries == LOCK_TRIES {
            return Err(format!("~/{FILE}: another session is saving it"));
        }
        std::thread::sleep(LOCK_WAIT);
    }

    let mut all = match read(home, FILE)? {
        Some(text) => {
            if parse(&text)?.allow.contains(&new) {
                return Ok(());
            }
            serde_json::from_str(&text).map_err(|e| broken(FILE, &e.to_string()))?
        }
        None => json!({}),
    };
    // `parse` has checked these shapes, so indexing cannot meet another type.
    let list = &mut all["bash"]["allow"];
    if list.is_null() {
        *list = json!([]);
    }
    if let Value::Array(list) = list {
        list.push(serde_json::to_value(new).map_err(|e| e.to_string())?);
    }
    let text = format!("{all:#}\n");
    // Or the next start would refuse the file this made.
    if text.len() as u64 > MAX_FILE {
        return Err(format!("~/{FILE}: it would be larger than {MAX_FILE} bytes"));
    }

    // Written beside it and moved over it, so a crash leaves the old file or
    // the new one. A link (settings kept in another folder) stays a link.
    let target = path.canonicalize().unwrap_or(path);
    let new_file = target.with_extension("json.new");
    let _ = fs::remove_file(&new_file);
    let mut file = private_file(OpenOptions::new().create_new(true).write(true))
        .open(&new_file)
        .map_err(failed)?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&new_file, &target))
        .map_err(|e| {
            let _ = fs::remove_file(&new_file);
            failed(e)
        })
}
