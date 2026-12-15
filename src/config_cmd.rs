//! Shared config-file rules (ticket #12): what `forge config check`,
//! `forge doctor` and `forge server reload-config` all validate.
//!
//! The file is `~/.forge-agent/config.toml` with a `[keys]` table read by
//! `crate::workspace_keys` (which owns that table's parsing and its
//! file:line errors; nothing here duplicates it). Other tickets add
//! `mouse_capture` (#9) and `[agents]` (#10) in parallel, so the ONE list of
//! known top-level keys and sections lives here, where extending it is one
//! line. Unknown top-level keys and sections are WARNINGS carrying the key
//! name, never errors, so those tickets' keys keep working before and after
//! they land.
//!
//! NAIVE: line-based scanning, one `name = value` per line, no multi-line
//! strings or nested tables. The `[keys]` table is single-line too (see
//! `workspace_keys`), so nothing valid today is rejected; richer TOML waits
//! for a real parser when a ticket needs one.

use std::fs;
use std::path::{Path, PathBuf};

/// Top-level sections forge knows. `keys` is ticket #6's table; `agents` is
/// ticket #10's table, accepted before it lands so its keys never break
/// `check`.
pub const KNOWN_SECTIONS: &[&str] = &["keys", "agents"];
/// Bare top-level keys forge knows. `mouse_capture` is ticket #9's switch,
/// accepted before it lands for the same reason.
pub const KNOWN_TOP_KEYS: &[&str] = &["mouse_capture"];
/// The file name under the state directory (`~/.forge-agent`).
pub const CONFIG_FILE: &str = "config.toml";

/// The config file inside `dir` (`~/.forge-agent`).
pub fn config_path(dir: &Path) -> PathBuf {
    dir.join(CONFIG_FILE)
}

/// Validate the config in `dir`. `Ok(warnings)` means it parses: empty when
/// clean, one entry per unknown key, section or soft value problem (each
/// names the file, line and key). `Err(message)` names the file, line and
/// key of an invalid entry.
pub fn check(dir: &Path) -> Result<Vec<String>, String> {
    let path = config_path(dir);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let mut warnings = Vec::new();
    let mut section: Option<String> = None;
    for (index, raw) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = crate::workspace_keys::strip_comment(raw);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') || line.len() < 3 {
                return Err(format!(
                    "{}:{line_no}: bad section {line:?}: want [section]",
                    path.display()
                ));
            }
            let name = line[1..line.len() - 1].trim().to_owned();
            if name.is_empty() {
                return Err(format!(
                    "{}:{line_no}: bad section {line:?}: want [section]",
                    path.display()
                ));
            }
            if !KNOWN_SECTIONS.contains(&name.as_str()) {
                warnings.push(format!(
                    "{}:{line_no}: unknown section [{name}]",
                    path.display()
                ));
            }
            section = Some(name);
            continue;
        }
        let Some((raw_name, raw_value)) = split_once(line) else {
            return Err(format!(
                "{}:{line_no}: bad line {line:?}: want name = value",
                path.display()
            ));
        };
        let key = unquote(raw_name.trim());
        if key.is_empty() {
            return Err(format!(
                "{}:{line_no}: bad line {line:?}: want name = value",
                path.display()
            ));
        }
        match section.as_deref() {
            // The `[keys]` table is the loader's to judge (its file:line
            // errors); here it is always accepted structurally.
            Some("keys") => {}
            // Ticket #10 owns this table's schema; accept anything shaped
            // like `name = value` now, validate when it lands.
            Some("agents") => {}
            // An unknown section already warned once on its header; one
            // warning per line would only add noise.
            Some(_) => {}
            // A bare key. Unknown ones warn (forward compatibility, so a
            // newer ticket's key never breaks this check); the one known
            // switch warns instead of failing on a bad value, because
            // ticket #9 owns its final shape.
            None => {
                if !KNOWN_TOP_KEYS.contains(&key.as_str()) {
                    warnings.push(format!("{}:{line_no}: unknown key {key:?}", path.display()));
                } else if key == "mouse_capture" {
                    let value = raw_value.trim().to_ascii_lowercase();
                    if value != "true" && value != "false" {
                        warnings.push(format!(
                            "{}:{line_no}: bad value for {key:?}: want true or false",
                            path.display()
                        ));
                    }
                }
            }
        }
    }
    // The `[keys]` table's own rules (action names, key names, duplicates)
    // with file:line errors; anything outside that table is skipped there.
    crate::workspace_keys::load_keymap(dir)?;
    Ok(warnings)
}

/// A complete commented default config: every known setting shown with what
/// it does, everything commented out, so this text redirected into
/// `config.toml` parses as empty (defaults). `forge config check` accepts
/// its own output.
pub fn default_config() -> String {
    let mut out = String::from(
        "# forge's config file: ~/.forge-agent/config.toml\n\
         #\n\
         # A commented default: every known setting is shown with its\n\
         # default, all commented out, so this file as printed parses as\n\
         # empty (defaults). Uncomment a line to change it.\n\
         # `forge config check` validates this file.\n\
         #\n\
         # Top-level switches:\n\
         #   mouse_capture (default true): the workspace TUI captures the\n\
         #   mouse (click, drag, wheel). false leaves it to the terminal.\n\
         #   Owned by ticket #9; unknown here until it lands.\n\
         #mouse_capture = true\n\
         #\n\
         # [keys]: one prefix plus one key per action (ticket #6). The names\n\
         # are dotted; quote them. Defaults shown; uncomment to rebind.\n\
         #\n\
         # [keys]\n",
    );
    let map = crate::workspace_keys::Keymap::defaults();
    out.push_str(&format!(
        "#prefix = {:?}\n",
        crate::workspace_keys::format_key(&map.prefix)
    ));
    for action in crate::workspace_keys::Action::all() {
        let key = map
            .bindings
            .iter()
            .find(|b| b.action == *action)
            .map(|b| crate::workspace_keys::format_key(&b.key))
            .unwrap_or_default();
        out.push_str(&format!("#{:?} = {:?}\n", action.name(), key));
    }
    out.push_str(
        "#\n\
         # [agents]: which program each agent pane runs (ticket #10).\n\
         # Uncomment to pin a command; unknown until that ticket lands.\n\
         #\n\
         # [agents]\n\
         #claude = \"claude\"\n\
         #codex = \"codex\"\n\
         #opencode = \"opencode\"\n\
         #pi = \"pi\"\n",
    );
    out
}

/// Remove the `[keys]` section from the config in `dir`, keeping everything
/// else byte-identical. Backs the file up first as a timestamped copy next
/// to it (`config.toml.<millis>.bak`). `Ok(None)` means there was no file,
/// so nothing to do; `Ok(Some(backup))` names the backup written.
pub fn reset_keys(dir: &Path) -> Result<Option<PathBuf>, String> {
    let path = config_path(dir);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    // Milliseconds collide only if two resets run in the same millisecond;
    // the copy (not a rename) keeps the original's mode untouched, and the
    // backup is what a crash mid-rewrite recovers from.
    let stamp = jiff::Timestamp::now().as_millisecond();
    let backup = dir.join(format!("{CONFIG_FILE}.{stamp}.bak"));
    fs::copy(&path, &backup).map_err(|e| format!("cannot back up {}: {e}", path.display()))?;
    let mut kept = Vec::new();
    let mut in_keys = false;
    for raw in text.lines() {
        let stripped = crate::workspace_keys::strip_comment(raw);
        let trimmed = stripped.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() >= 2 {
            in_keys = trimmed[1..trimmed.len() - 1].trim() == "keys";
            if in_keys {
                continue;
            }
        }
        if in_keys {
            continue;
        }
        kept.push(raw);
    }
    let mut body = kept.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    // Plain write on purpose: the file exists already so its mode stays,
    // and the backup above is the recovery.
    fs::write(&path, body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(Some(backup))
}

fn split_once(line: &str) -> Option<(&str, &str)> {
    let at = line.find('=')?;
    Some((&line[..at], &line[at + 1..]))
}

/// Strip one pair of matching double or single quotes (TOML basic and
/// literal strings); anything else is a bare name.
fn unquote(name: &str) -> String {
    if name.len() >= 2
        && ((name.starts_with('"') && name.ends_with('"'))
            || (name.starts_with('\'') && name.ends_with('\'')))
    {
        name[1..name.len() - 1].to_owned()
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, body: &str) -> PathBuf {
        let path = config_path(dir);
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn missing_file_is_valid_and_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(check(dir.path()).unwrap(), Vec::<String>::new());
        assert!(reset_keys(dir.path()).unwrap().is_none());
    }

    #[test]
    fn valid_keys_pass_and_unknown_top_level_warns() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "[keys]\n\"tab.new\" = \"z\"\nmouse_capture = false\n",
        );
        // A bare key after a section belongs to that section here; put the
        // top-level key first to exercise the top-level path.
        write(
            dir.path(),
            "mouse_capture = false\n[keys]\n\"tab.new\" = \"z\"\n",
        );
        let warnings = check(dir.path()).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn parallel_tickets_keys_warn_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "mouse_capture = false\nfrobnicate = 1\n[agents]\nclaude = \"claude\"\n[zzz]\nq = 1\n",
        );
        let warnings = check(dir.path()).unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings.iter().any(|w| w.contains("frobnicate")),
            "{warnings:?}"
        );
        assert!(warnings.iter().any(|w| w.contains("[zzz]")), "{warnings:?}");
    }

    #[test]
    fn bad_value_for_a_known_switch_is_an_error_naming_file_line_and_key() {
        // A known key with a value that cannot work is an error, not a warning:
        // the TUI would refuse to start on it (ticket #9's loader), so
        // `config check` must say so too. Only unknown keys merely warn.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "mouse_capture = maybe\n");
        let error = check(dir.path()).unwrap_err();
        assert!(error.contains("config.toml:1"), "{error}");
        assert!(error.contains("mouse_capture"), "{error}");
    }

    #[test]
    fn malformed_lines_name_the_file_line_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "mouse_capture = false\n[oops\n");
        let error = check(dir.path()).unwrap_err();
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains(":2:"), "{error}");

        write(dir.path(), "just words no equals\n");
        let error = check(dir.path()).unwrap_err();
        assert!(error.contains(":1:"), "{error}");
        assert!(error.contains("want name = value"), "{error}");
    }

    #[test]
    fn keys_table_errors_come_from_the_loader_with_file_and_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "[keys]\n\"nope\" = \"z\"\n");
        let error = check(dir.path()).unwrap_err();
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains(":2:"), "{error}");
        assert!(error.contains("nope"), "{error}");
    }

    #[test]
    fn default_output_is_commented_and_complete() {
        let text = default_config();
        for marker in ["[keys]", "prefix", "mouse_capture", "[agents]", "tab.new"] {
            assert!(text.contains(marker), "missing {marker}:\n{text}");
        }
        // Everything that sets a value is a comment, so the output parses
        // as empty (defaults) when redirected into the config file.
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            assert!(trimmed.starts_with('#'), "uncommented line: {line:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), &text);
        assert!(check(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn reset_keys_backs_up_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let before = "# mine\nmouse_capture = false\n[keys]\n\"tab.new\" = \"z\"\n[agents]\nclaude = \"claude\"\n";
        write(dir.path(), before);
        let backup = reset_keys(dir.path()).unwrap().expect("a backup");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), before);
        assert!(
            backup
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("config.toml."),
            "{backup:?}"
        );
        let after = std::fs::read_to_string(config_path(dir.path())).unwrap();
        assert!(!after.contains("[keys]"), "{after}");
        assert!(!after.contains("tab.new"), "{after}");
        assert!(after.contains("mouse_capture"), "{after}");
        assert!(after.contains("[agents]"), "{after}");
        // The result still parses.
        assert!(check(dir.path()).unwrap().is_empty());
    }
}
