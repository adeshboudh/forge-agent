//! What a Ctrl+click on the agent's words opens: a web page in the browser, a
//! file in the text editor. Which words are links is decided in `markdown`.
//!
//! The model wrote the target, so it is not trusted:
//! - Only `http` and `https` addresses go to the browser.
//! - A file goes to the program for *plain text*, whatever its name says. The
//!   usual "open this" would run a `.desktop` file and show an `.html` one as a
//!   page.
//! - Nothing goes through a shell.
//!
//! NAIVE: the editor is not told the line of `main.rs:42`. There is no common way
//! to say it, and the default editor is known only as "the program for text".
//! An editor's own integration, as the one of VS Code, does better.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use forge::platform;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Web(String),
    File { path: PathBuf, line: Option<u32> },
}

pub fn is_web(text: &str) -> bool {
    let rest = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://"));
    rest.is_some_and(|r| r.starts_with(|c: char| c.is_alphanumeric() || c == '[')) && !text.contains(char::is_control)
}

/// Where a web address really leads: in `https://github.com@evil.test/x` that is
/// `evil.test`.
pub fn host(address: &str) -> Option<&str> {
    let rest = address.split_once("://")?.1;
    let place = rest.split(['/', '?', '#', '\\']).next()?;
    Some(place.rsplit('@').next().unwrap_or(place))
}

/// `src/main.rs:42`, `:42:7`, `:10-20` and `#L42`: the path and the first line.
pub fn split_line(text: &str) -> (&str, Option<u32>) {
    if let Some((path, line)) = text.rsplit_once("#L") {
        let digits = line.split(|c: char| !c.is_ascii_digit()).next().unwrap_or("");
        return (path, digits.parse().ok());
    }
    let mut path = text;
    let mut line = None;
    for _ in 0..2 {
        let Some((before, last)) = path.rsplit_once(':') else { break };
        if last.is_empty() || !last.chars().all(|c| c.is_ascii_digit() || c == '-') {
            break;
        }
        line = last.split('-').next().and_then(|n| n.parse().ok());
        path = before;
    }
    (path, line)
}

/// Entries of the project to look at for a file named without its folder. This
/// runs while the screen waits.
const MOST_ENTRIES: usize = 50_000;

/// What `text` points at, seen from `cwd`, or why nothing can be opened.
pub fn find(text: &str, cwd: &Path) -> Result<Target, String> {
    if is_web(text) {
        return Ok(Target::Web(text.to_owned()));
    }
    let (name, line) = split_line(text.strip_prefix("file://").unwrap_or(text));
    let path = cwd.join(at_home(name));
    let path = if path.exists() { path } else { search(name, cwd)? };
    if !path.is_file() {
        return Err(format!("{name} is not a file"));
    }
    let mut start = Vec::new();
    let read = std::fs::File::open(&path).and_then(|f| f.take(8192).read_to_end(&mut start));
    read.map_err(|e| format!("cannot read {name}: {e}"))?;
    if start.contains(&0) {
        return Err(format!("{name} is not a text file"));
    }
    // Absolute, so that no name can look like an option.
    let path = platform::plain(&path.canonicalize().map_err(|e| format!("cannot find {name}: {e}"))?);
    Ok(Target::File { path, line })
}

pub fn at_home(name: &str) -> PathBuf {
    match (name.strip_prefix("~/"), platform::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => name.into(),
    }
}

/// Agents write `draft.rs` for `src/tui/draft.rs`. Right if there is only one.
fn search(name: &str, cwd: &Path) -> Result<PathBuf, String> {
    let wanted = Path::new(name);
    let entries = forge::tools::walk::walk(cwd).take(MOST_ENTRIES).flatten();
    let mut found = entries.map(|e| e.into_path()).filter(|p| p.ends_with(wanted) && p.is_file());
    let first = found.next().filter(|_| !wanted.is_absolute());
    let first = first.ok_or_else(|| format!("there is no file {name}"))?;
    match found.next() {
        None => Ok(first),
        Some(second) => {
            let short = |p: &Path| platform::slashed(p.strip_prefix(cwd).unwrap_or(p));
            Err(format!("more than one file is called {name}: {}, {}", short(&first), short(&second)))
        }
    }
}

/// The program that opens `target`, and its arguments.
fn program(target: &Target) -> Result<(&'static str, Vec<OsString>), String> {
    let what: OsString = match target {
        Target::Web(address) => address.into(),
        Target::File { path, .. } => path.into(),
    };
    let is_file = matches!(target, Target::File { .. });
    if cfg!(target_os = "macos") {
        // `-t`: in the default text editor.
        return Ok(("open", if is_file { vec!["-t".into(), what] } else { vec![what] }));
    }
    if cfg!(windows) {
        return Ok(if is_file {
            // NAIVE: not the editor the person may have chosen.
            ("notepad.exe", vec![what])
        } else {
            ("rundll32.exe", vec!["url.dll,FileProtocolHandler".into(), what])
        });
    }
    let has = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if !has("WAYLAND_DISPLAY") && !has("DISPLAY") {
        return Err("there is no desktop here to open it on".into());
    }
    if !is_file {
        return Ok(("xdg-open", vec![what]));
    }
    let query = Command::new("xdg-mime").args(["query", "default", "text/plain"]).stdin(Stdio::null()).output();
    let editor = query.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default();
    if editor.is_empty() {
        return Err("no default text editor is set (xdg-mime default <name>.desktop text/plain)".into());
    }
    Ok(("gtk-launch", vec![editor.into(), what]))
}

/// Open it beside forge. Blocks for as long as the program it starts does, which
/// for some browsers is until they are closed.
pub fn open(target: &Target) -> Result<(), String> {
    let (name, args) = program(target)?;
    let mut command = Command::new(name);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // Not in our group, so that closing forge's terminal does not close it.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{name} could not open it ({status})")),
        Err(error) => Err(format!("cannot start {name}: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_is_found_from_the_project_and_only_text_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src/a")).unwrap();
        for (name, text) in [("src/a/one.rs", "x"), ("src/two.rs", "x"), ("src/a/two.rs", "x"), ("pic.log", "\0")] {
            std::fs::write(root.join(name), text).unwrap();
        }
        let file = |name: &str, line| Ok(Target::File { path: platform::plain(&root.join(name)), line });
        assert_eq!(find("src/a/one.rs:42", &root), file("src/a/one.rs", Some(42)));
        assert_eq!(find("src/two.rs:4:7", &root), file("src/two.rs", Some(4)));
        assert_eq!(find("src/two.rs#L9-L12", &root), file("src/two.rs", Some(9)));
        assert_eq!(find("one.rs:10-20", &root), file("src/a/one.rs", Some(10)), "its folder left out");
        let why = |text| find(text, &root).unwrap_err();
        assert!(why("a/../nowhere.rs").contains("no file"));
        assert!(why("pic.log").contains("not a text file"));
        assert!(why("src").contains("not a file"));
        std::fs::remove_file(root.join("src/two.rs")).unwrap();
        std::fs::write(root.join("two.rs"), "x").unwrap();
        assert_eq!(find("two.rs", &root), file("two.rs", None), "the exact path first");
        std::fs::remove_file(root.join("two.rs")).unwrap();
        std::fs::write(root.join("src/two.rs"), "x").unwrap();
        assert!(why("two.rs").contains("more than one"));
    }

    #[test]
    fn only_web_addresses_are_web_and_their_host_is_the_real_one() {
        assert!(is_web("https://a.test/x") && is_web("http://localhost:3000"));
        for not in ["javascript:alert(1)", "file:///etc/passwd", "https://", "ssh://a.test", "https://a\u{1b}b"] {
            assert!(!is_web(not), "{not}");
        }
        assert_eq!(host("https://github.com@evil.test/x"), Some("evil.test"));
        assert_eq!(host("http://localhost:3000?a=b@c"), Some("localhost:3000"));
    }
}
