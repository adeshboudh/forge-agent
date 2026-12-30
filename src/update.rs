//! `forge update`: replace this binary with the latest release. And the daily
//! check that lets the screen say there is one (`check`, `available`).
//!
//! It does not download anything itself. It runs the same installer a new user
//! runs (`scripts/install.sh`, or `scripts/install.ps1` on Windows), which
//! already knows the platform, checks the sha256 and swaps the file by rename.
//! That script is compiled into this binary, so an update never fetches code to
//! execute: it fetches only the release archive, whose checksum the script
//! checks. A running `forge.exe` cannot be overwritten on Windows but can be
//! renamed, which is what the PowerShell installer does.
//!
//! NAIVE: the checksum sits beside the tarball, so it catches a corrupted
//! download, not a compromised release. Production updaters verify a signature
//! (minisign, cosign) against a key shipped inside the binary. Not done yet.

use std::path::Path;
use std::process::ExitCode;
#[cfg(unix)]
use std::process::Stdio;
use std::time::Duration;

use forge::private_file::write_atomic;
use forge::providers::pricing::now_secs;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(unix)]
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[cfg(unix)]
const INSTALLER: &str = include_str!("../scripts/install.sh");
#[cfg(windows)]
const INSTALLER: &str = include_str!("../scripts/install.ps1");
const LATEST: &str = "https://api.github.com/repos/adeshboudh/forge-agent/releases/latest";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const USAGE: u8 = 2;
/// What the last check found, in the forge folder.
const SEEN: &str = "update-check.json";
const CHECK_EVERY_SECS: u64 = 24 * 60 * 60;

#[derive(Serialize, Deserialize)]
struct Seen {
    checked_at: u64,
    latest: String,
}

/// Where to ask which release is newest, or `None` not to ask and to say
/// nothing: the person turned it off, or this is a development build, which
/// `forge update` would not replace. A development build with an address set
/// does ask, so that this can be tried and tested.
fn check_url() -> Option<String> {
    match std::env::var("FORGE_UPDATE_URL") {
        Ok(url) => (url != "off").then_some(url),
        Err(_) => {
            let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
            let built_here = exe.components().any(|c| c.as_os_str() == "target");
            (!built_here).then(|| LATEST.to_owned())
        }
    }
}

/// Ask, at most once a day, which release is newest, and note it in `dir`.
///
/// Every failure is silent: being offline is not worth a message, and the next
/// start tries again. Production tools split on what comes next. Claude Code
/// installs the update itself; npm and gh only say there is one (from general
/// knowledge, not looked up). Forge says so and leaves it to the person,
/// because its releases are not signed yet (see the top of this file).
pub async fn check(dir: &Path) {
    let Some(url) = check_url() else { return };
    let now = now_secs();
    if seen(dir).is_some_and(|s| now.saturating_sub(s.checked_at) < CHECK_EVERY_SECS) {
        return;
    }
    if let Ok(latest) = latest_tag(&url).await
        && let Ok(bytes) = serde_json::to_vec(&Seen {
            checked_at: now,
            latest,
        })
    {
        let _ = write_atomic(dir, SEEN, &bytes);
    }
}

/// The version to update to, as `1.2.3`, if the last check found a newer one.
/// Reads one small file and never the network.
pub fn available(dir: &Path) -> Option<String> {
    check_url()?;
    newer_than(CURRENT, dir)
}

fn seen(dir: &Path) -> Option<Seen> {
    serde_json::from_slice(&std::fs::read(dir.join(SEEN)).ok()?).ok()
}

/// Compared on every read, so the notice goes away by itself after an update.
/// Built from the parsed numbers: the tag is text from the network, and it is
/// about to be drawn on a terminal.
fn newer_than(current: &str, dir: &Path) -> Option<String> {
    let latest = seen(dir)?.latest;
    is_newer(&latest, current).then_some(())?;
    let [major, minor, patch] = parse(&latest)?;
    Some(format!("{major}.{minor}.{patch}"))
}

pub async fn update() -> ExitCode {
    let exe = match std::env::current_exe().and_then(|path| path.canonicalize()) {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("forge: cannot tell where forge is installed: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(why) = managed_elsewhere(&exe) {
        eprintln!("forge: {why}");
        return ExitCode::from(USAGE);
    }
    let Some(dir) = exe.parent() else {
        eprintln!("forge: {} has no directory to install into", exe.display());
        return ExitCode::FAILURE;
    };

    // "off" stops the daily check, not a person who asks.
    let url = std::env::var("FORGE_UPDATE_URL")
        .ok()
        .filter(|url| url != "off")
        .unwrap_or_else(|| LATEST.into());
    let tag = match latest_tag(&url).await {
        Ok(tag) => tag,
        Err(error) => {
            eprintln!("forge: could not check for updates: {error}");
            return ExitCode::FAILURE;
        }
    };
    if !is_newer(&tag, CURRENT) {
        println!("forge {CURRENT} is up to date (latest release is {tag}).");
        return ExitCode::SUCCESS;
    }
    println!("updating forge {CURRENT} -> {tag}");
    match install(&tag, dir).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!("forge: the update failed; the installed forge was not changed.");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("forge: cannot run the installer: {error}");
            ExitCode::FAILURE
        }
    }
}

/// A forge that something else installed or built is not ours to overwrite:
/// cargo would keep believing its own copy is current, and a development build
/// is about to be rebuilt anyway.
fn managed_elsewhere(exe: &Path) -> Option<&'static str> {
    let has = |name: &str| exe.components().any(|c| c.as_os_str() == name);
    if has(".cargo") {
        Some(
            "this forge was installed with cargo. Update it with: \
             cargo install --git https://github.com/adeshboudh/forge-agent --force",
        )
    } else if has("Cellar") || has(".linuxbrew") {
        // Homebrew keeps each version in <prefix>/Cellar/<formula>/<version>/ and
        // links it into bin; `current_exe` + canonicalize lands in the Cellar.
        Some("this forge was installed with Homebrew. Update it with: brew upgrade forge-agent")
    } else if has("node_modules") {
        // npm and bun both lay a global package out under a node_modules
        // folder; the binary sits in forge-agent-<os>-<cpu>/bin/. Replacing it
        // here would leave the package manager's record out of date, and the
        // next `npm install` would undo it.
        Some(
            "this forge was installed with npm or bun. Update it with: \
             npm install -g forge-agent@latest (or: bun add -g forge-agent@latest)",
        )
    } else if has("target") {
        Some("this is a development build. Rebuild it with cargo instead.")
    } else if in_scoop(exe) {
        Some("this forge was installed with Scoop. Update it with: scoop update forge-agent")
    } else {
        None
    }
}

/// Scoop keeps each version in `<root>/apps/<app>/<version>/`, and `current`
/// there is a link that canonicalize follows. The root can be any folder
/// (`$env:SCOOP`), so this looks at the shape and not for the word "scoop". The
/// version is part of the shape so that a person's own `apps/forge-agent/bin`
/// still updates.
fn in_scoop(exe: &Path) -> bool {
    let mut above = exe
        .ancestors()
        .skip(1)
        .map(|dir| dir.file_name().and_then(|name| name.to_str()).unwrap_or(""));
    above.next().is_some_and(|name| parse(name).is_some())
        && above.next() == Some("forge-agent")
        && above.next() == Some("apps")
}

/// The newest release's tag. `FORGE_UPDATE_URL` replaces the address so tests
/// need no network.
async fn latest_tag(url: &str) -> Result<String, String> {
    // Building a client loads certificates, which blocks (see `pricing`).
    let client = tokio::task::spawn_blocking(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            // GitHub rejects requests with no User-Agent. Generic on purpose.
            .user_agent("forge-agent")
            .build()
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let response = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("the release server answered {}", response.status()));
    }
    let body: Value = response.json().await.map_err(|e| e.to_string())?;
    body["tag_name"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "the reply names no release".into())
}

/// Run the embedded installer for `tag` into `dir`. `Ok(true)` means it
/// succeeded.
async fn install(tag: &str, dir: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    let mut command = {
        let mut command = Command::new("sh");
        command.arg("-s");
        command
    };
    // Windows PowerShell does not read a script from stdin as one unit: it runs
    // it a line at a time, which breaks an `else` on its own line. So the script
    // goes on the command line, encoded, and nothing is written to disk.
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-EncodedCommand"]);
        command.arg(encoded_command(INSTALLER));
        command
    };
    command
        .env("FORGE_VERSION", tag)
        .env("FORGE_INSTALL_DIR", plain(dir));
    // Unix reads the script from stdin; Windows has it on the command line.
    #[cfg(unix)]
    let mut child = command.stdin(Stdio::piped()).spawn()?;
    #[cfg(windows)]
    let mut child = command.spawn()?;
    #[cfg(unix)]
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(INSTALLER.as_bytes()).await?;
    }
    Ok(child.wait().await?.success())
}

/// What `powershell -EncodedCommand` takes: the script as UTF-16LE, in base64.
#[cfg(windows)]
fn encoded_command(script: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `canonicalize` on Windows gives `\\?\C:\...`, which scripts and some Windows
/// tools do not accept. Drop the prefix; the rest is the same path.
fn plain(path: &Path) -> std::path::PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => std::path::PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// `x.y.z`, with an optional leading `v` and a `-suffix` ignored.
fn parse(version: &str) -> Option<[u64; 3]> {
    let core = version.trim_start_matches('v').split('-').next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let found = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(found)
}

/// Strictly newer. A tag that cannot be read is never newer: better to do
/// nothing than to "update" to something unknown.
fn is_newer(latest: &str, current: &str) -> bool {
    match (parse(latest), parse(current)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_release_is_told_until_it_is_installed_and_only_as_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let found = |latest: &str| {
            let seen = Seen {
                checked_at: 1,
                latest: latest.into(),
            };
            std::fs::write(dir.path().join(SEEN), serde_json::to_vec(&seen).unwrap()).unwrap();
        };
        assert_eq!(newer_than("0.2.1", dir.path()), None, "never checked");
        found("v0.3.0");
        assert_eq!(newer_than("0.2.1", dir.path()).as_deref(), Some("0.3.0"));
        assert_eq!(newer_than("0.3.0", dir.path()), None, "installed since");
        found("v0.3.0-\x1b[2Jevil");
        assert_eq!(newer_than("0.2.1", dir.path()).as_deref(), Some("0.3.0"));
        found("nightly");
        assert_eq!(newer_than("0.2.1", dir.path()), None);
        std::fs::write(dir.path().join(SEEN), "{ broken").unwrap();
        assert_eq!(newer_than("0.2.1", dir.path()), None);
    }

    #[test]
    fn only_a_strictly_newer_version_is_an_update() {
        assert!(is_newer("v0.1.1", "0.1.0"));
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("v1.0.0", "0.99.99"));
        // Numbers, not text: 10 is more than 9.
        assert!(is_newer("v0.1.10", "0.1.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        // A user running something newer than the latest release is not downgraded.
        assert!(!is_newer("v0.1.0", "0.2.0"));
    }

    #[test]
    fn a_tag_that_cannot_be_read_is_never_an_update() {
        for tag in ["latest", "v1", "v1.2", "v1.2.3.4", "v1.x.3", ""] {
            assert!(!is_newer(tag, "0.1.0"), "{tag}");
        }
        assert!(is_newer("v0.2.0-rc1", "0.1.0"));
    }

    #[test]
    fn package_managers_and_development_builds_are_left_alone() {
        let note = |p: &str| managed_elsewhere(Path::new(p));
        assert!(
            note("/home/a/.cargo/bin/forge")
                .unwrap()
                .contains("cargo install")
        );
        assert!(note("/work/forge-agent/target/debug/forge").is_some());
        assert!(
            note("/opt/homebrew/Cellar/forge-agent/0.2.0/bin/forge")
                .unwrap()
                .contains("brew upgrade forge-agent")
        );
        for npm in [
            "/usr/lib/node_modules/forge-agent-linux-x64/bin/forge",
            "/home/a/.bun/install/global/node_modules/forge-agent-darwin-arm64/bin/forge",
        ] {
            assert!(note(npm).unwrap().contains("npm install -g forge-agent"), "{npm}");
        }
        // The second is a root the person chose, with no "scoop" in it.
        for scoop in [
            "C:/Users/a/scoop/apps/forge-agent/0.3.0/forge.exe",
            "D:/tools/apps/forge-agent/0.3.0-rc.1/forge.exe",
        ] {
            assert!(
                note(scoop).unwrap().contains("scoop update forge-agent"),
                "{scoop}"
            );
        }
        assert_eq!(note("/home/a/apps/forge-agent/bin/forge"), None);
        assert_eq!(note("D:/apps/other/0.3.0/forge.exe"), None);
        assert_eq!(note("/home/a/.local/bin/forge"), None);
        assert_eq!(note("/usr/local/bin/forge"), None);
    }
}
