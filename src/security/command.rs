//! What a shell command would do, judged from its text (ARCHITECTURE.md
//! section 10), so that only what cannot be undone, or leaves this machine, is
//! asked about.
//!
//! This catches accidents. It is **not a boundary**: `python x.py`, `make` or
//! a package's install script can do anything, and their text looks harmless.
//! Only a sandbox closes that (checkpoint 5). Codex pairs a judge like this
//! one with an OS sandbox; until we have one, `plan` mode, which runs no
//! commands at all, is the only mode that holds against a hostile command.
//!
//! So the list is of what is dangerous, and everything else runs. The other
//! way round (a list of what is safe, ask for the rest) misses less and asks
//! far more. Two things fail closed all the same: text that cannot be split
//! into commands, and a command whose name is only known when it runs.
//!
//! NAIVE: the splitter knows quotes, substitutions, pipes, redirections and
//! here-documents, not all of the shell's grammar (production uses a real
//! parser, such as tree-sitter's bash). Overwriting a file with `>`, `mv` or
//! `cp` is not asked about, just as `write_file` is not.

use std::path::Path;

use super::paths::is_secret;
use crate::tools::tool::ToolRisk;

/// How dangerous one command is, and why, in words for the person who is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Judgement {
    pub risk: ToolRisk,
    pub why: Option<&'static str>,
}

/// `bash -c "bash -c ..."` deeper than this is not followed.
const MAX_DEPTH: usize = 4;

type Found = Option<(ToolRisk, &'static str)>;

const UNREADABLE: Found = Some((
    ToolRisk::RemoteEffect,
    "cannot tell from the text what this runs",
));
const SENDS: Found = Some((
    ToolRisk::RemoteEffect,
    "reaches outside this machine, so it may not be possible to take back",
));

const fn destroys(why: &'static str) -> Found {
    Some((ToolRisk::Destructive, why))
}

/// Judge a whole command line. Never `ReadOnly`: a command only *looks* read
/// only, which is not enough to let it run in plan mode.
pub fn judge(text: &str) -> Judgement {
    match judge_text(text, 0) {
        Some((risk, why)) => Judgement {
            risk,
            why: Some(why),
        },
        None => Judgement {
            risk: ToolRisk::WorkspaceWrite,
            why: None,
        },
    }
}

/// The more serious of two findings; the first, when they are equal.
fn worse(a: Found, b: Found) -> Found {
    let rank = |f: &Found| match f {
        None => 0,
        Some((ToolRisk::Destructive, _)) => 2,
        Some(_) => 1,
    };
    if rank(&b) > rank(&a) { b } else { a }
}

fn when(yes: bool, found: Found) -> Found {
    if yes { found } else { None }
}

fn judge_text(text: &str, depth: usize) -> Found {
    if depth > MAX_DEPTH {
        return UNREADABLE;
    }
    let Some(script) = split(text) else {
        return UNREADABLE;
    };
    let mut found = None;
    // After `cd ..` or `cd /`, `target` is no longer this workspace's.
    let mut moved = false;
    let mut shell = false;
    for command in &script.commands {
        for target in &command.writes {
            if is_device(target) {
                found = worse(found, destroys("writes straight to a device"));
            }
            if is_protected(target) {
                found = worse(found, PROTECTED);
            }
        }
        if command.reads.iter().any(|path| names_secret(path)) {
            found = worse(found, SECRET);
        }
        // `ForEach-Object { Remove-Item $_ }`: a block holds a command too.
        for words in command.words.split(|w| w == "{") {
            let context = Context {
                text,
                moved,
                piped: command.piped,
                depth,
            };
            found = worse(found, judge_words(words, &context));
            let name = words.first().map(|w| program(w)).unwrap_or_default();
            shell |= SHELLS.contains(&name.as_str());
            if ["cd", "chdir", "pushd", "popd", "set-location", "sl"].contains(&name.as_str()) {
                moved |= words.get(1).is_none_or(|to| !stays_below(to));
            }
        }
    }
    // Text fed to a command matters when a shell may be what reads it.
    if shell {
        for body in &script.bodies {
            found = worse(found, judge_text(body, depth + 1));
        }
    }
    found
}

const SECRET: Found = Some((
    ToolRisk::RemoteEffect,
    "names a file that usually holds secrets, and what it prints goes to the model",
));
const PROTECTED: Found = Some((
    ToolRisk::RemoteEffect,
    "touches a folder forge protects: .git, .forge-agent or .agents/skills",
));

struct Context<'a> {
    /// The whole text, for what a pipe carries between two commands.
    text: &'a str,
    moved: bool,
    piped: bool,
    depth: usize,
}

const SHELLS: [&str; 9] = [
    "bash",
    "sh",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "powershell",
    "pwsh",
    "cmd",
];

/// Words that come before a command without being one.
const KEYWORDS: [&str; 10] = [
    "if", "then", "elif", "else", "do", "while", "until", "!", "}", "&",
];

/// Commands that run the command after them, and their options that take a
/// value (which would otherwise be mistaken for that command).
const WRAPPERS: [(&str, &[&str]); 16] = [
    ("time", &[]),
    ("nohup", &[]),
    ("command", &[]),
    ("builtin", &[]),
    ("exec", &["-a"]),
    ("env", &["-u", "-C", "-S"]),
    ("nice", &["-n"]),
    ("ionice", &["-c", "-n"]),
    ("setsid", &[]),
    ("stdbuf", &["-i", "-o", "-e"]),
    ("timeout", &["-s", "-k"]),
    ("xargs", &["-n", "-I", "-P", "-L", "-d", "-s", "-a", "-E"]),
    ("npx", &["-p", "--package"]),
    ("bunx", &[]),
    ("uvx", &["--from", "--with"]),
    ("watch", &["-n"]),
];

/// The program these words start and its arguments, without what stands before it.
fn peel(words: &[String]) -> Option<(String, &[String])> {
    let mut words = words;
    loop {
        let first = words.first()?;
        if KEYWORDS.contains(&first.as_str()) || is_assignment(first) {
            words = &words[1..];
            continue;
        }
        let name = program(first);
        let Some((_, valued)) = WRAPPERS.iter().find(|(wrapper, _)| *wrapper == name) else {
            break;
        };
        words = &words[1..];
        while let Some(option) = words.first().filter(|w| w.starts_with('-')) {
            let skip = if valued.contains(&option.as_str()) {
                2
            } else {
                1
            };
            words = &words[skip.min(words.len())..];
        }
        // `timeout 5s cargo test`.
        if name == "timeout" && !words.is_empty() {
            words = &words[1..];
        }
    }
    Some((program(words.first()?), &words[1..]))
}

/// Every program this text starts, as far as the text shows it.
pub fn programs(text: &str) -> Vec<(String, Vec<String>)> {
    fn collect(text: &str, depth: usize, found: &mut Vec<(String, Vec<String>)>) {
        let Some(script) = split(text).filter(|_| depth <= MAX_DEPTH) else {
            return;
        };
        for command in &script.commands {
            for words in command.words.split(|w| w == "{") {
                let Some((name, args)) = peel(words) else {
                    continue;
                };
                if name == "eval" {
                    collect(&args.join(" "), depth + 1, found);
                } else if SHELLS.contains(&name.as_str()) {
                    if let Some(at) = inline(args) {
                        collect(&args[at + 1..].join(" "), depth + 1, found);
                    }
                }
                found.push((name, args.to_vec()));
            }
        }
    }
    let mut found = Vec::new();
    collect(text, 0, &mut found);
    found
}

const ADMIN: [&str; 6] = ["sudo", "doas", "su", "runas", "pkexec", "gsudo"];

/// Whether this asks for administrator rights, which forge leaves to the person.
pub fn is_admin(text: &str) -> bool {
    programs(text).iter().any(|(name, _)| ADMIN.contains(&name.as_str()))
}

fn judge_words(words: &[String], context: &Context) -> Found {
    let (name, args) = peel(words)?;
    // `$tool --flag`, or PowerShell's `$x = command`.
    if name.contains('$') {
        return match args.first().map(String::as_str) {
            Some("=") => judge_words(&args[1..], context),
            _ => UNREADABLE,
        };
    }
    worse(
        judge_paths(&name, args),
        judge_program(&name, args, context),
    )
}

/// Secrets and protected folders named in the arguments. The file tools refuse
/// these outright; a command only asks, because a person may well want it.
fn judge_paths(name: &str, args: &[String]) -> Found {
    // These show that a file is there, not what is in it.
    const NAMES_ONLY: [&str; 10] = [
        "ls", "test", "[", "[[", "stat", "echo", "printf", "find", "fd", "basename",
    ];
    /// The first argument is a pattern, not a file.
    const SEARCH: [&str; 11] = [
        "grep",
        "egrep",
        "fgrep",
        "rg",
        "ag",
        "sed",
        "awk",
        "jq",
        "git-grep",
        "select-string",
        "findstr",
    ];
    /// These do not write, so a protected folder may be named.
    const READERS: [&str; 12] = [
        "cat", "head", "tail", "less", "more", "wc", "diff", "cd", "git", "du", "tree", "file",
    ];
    let search = SEARCH.contains(&name);
    let pattern = args.iter().position(|a| !a.starts_with('-'));
    let files = args
        .iter()
        .enumerate()
        .filter(|(i, _)| !(search && Some(*i) == pattern))
        .map(|(_, arg)| arg);
    let mut found = None;
    for file in files {
        if !NAMES_ONLY.contains(&name) && names_secret(file) {
            found = worse(found, SECRET);
        }
        let edits = has(args, 'i', "--in-place") && name == "sed";
        let reads = NAMES_ONLY.contains(&name) || READERS.contains(&name) || (search && !edits);
        if !reads && is_protected(file) {
            found = worse(found, PROTECTED);
        }
    }
    found
}

fn judge_program(name: &str, args: &[String], context: &Context) -> Found {
    let operands: Vec<&str> = operands(args);
    let first = operands.first().copied().unwrap_or_default();
    match name {
        _ if ADMIN.contains(&name) => destroys("runs with administrator rights"),
        "rm" | "del" | "erase" | "unlink" | "remove-item" | "ri" => {
            if !context.moved && !operands.is_empty() && operands.iter().all(|o| is_rebuildable(o))
            {
                None
            } else {
                destroys("deletes files for good")
            }
        }
        // Alone, these only remove an empty folder.
        "rmdir" | "rd" => {
            let all = args.iter().any(|a| a.eq_ignore_ascii_case("/s"))
                || has(args, 'r', "-recurse")
                || has(args, 'R', "-Recurse");
            when(all, destroys("deletes a folder for good"))
        }
        "shred" | "srm" | "clear-content" | "truncate" => destroys("erases what is in a file"),
        "dd" => when(
            args.iter()
                .any(|a| a.starts_with("of=") && a != "of=/dev/null"),
            destroys("writes over a disk or a file"),
        ),
        "wipefs" | "fdisk" | "sfdisk" | "parted" | "diskpart" | "format" | "format-volume"
        | "clear-disk" => destroys("changes a disk"),
        _ if name.starts_with("mkfs") => destroys("changes a disk"),
        "shutdown" | "reboot" | "halt" | "poweroff" | "restart-computer" | "stop-computer" => {
            destroys("stops this machine")
        }
        "kill" | "pkill" | "killall" | "taskkill" | "stop-process" => {
            destroys("stops programs, which can lose unsaved work")
        }
        "chmod" | "chown" | "chgrp" => when(
            has(args, 'R', "--recursive"),
            destroys("changes permissions in bulk, and the old ones are not kept"),
        ),
        "crontab" => when(
            has(args, 'r', "--remove"),
            destroys("deletes every cron job"),
        ),
        "dropdb" => destroys("deletes a database"),
        "psql" | "mysql" | "mariadb" | "sqlite3" | "duckdb" | "mongo" | "mongosh" | "redis-cli"
        | "sqlcmd" | "clickhouse-client" => deletes_rows(context.text),
        "git" => judge_git(args),
        "gh" => judge_gh(args, &operands),
        "find" | "fd" | "fdfind" => {
            if args.iter().any(|a| a == "-delete") {
                return destroys("deletes files for good");
            }
            const RUNS: [&str; 8] = [
                "-exec",
                "-execdir",
                "-ok",
                "-okdir",
                "-x",
                "-X",
                "--exec",
                "--exec-batch",
            ];
            args.iter()
                .enumerate()
                .filter(|(_, a)| RUNS.contains(&a.as_str()))
                .fold(None, |found, (i, _)| {
                    worse(found, judge_words(&args[i + 1..], context))
                })
        }
        "eval" | "iex" | "invoke-expression" => judge_text(&args.join(" "), context.depth + 1),
        _ if SHELLS.contains(&name) => judge_shell(args, context),
        "curl" | "wget" | "iwr" | "irm" | "invoke-webrequest" | "invoke-restmethod" => {
            judge_fetch(args)
        }
        "ssh" | "scp" | "sftp" | "ftp" | "nc" | "ncat" | "netcat" | "telnet" | "rclone"
        | "s3cmd" | "mail" | "sendmail" => SENDS,
        "rsync" => {
            if args
                .iter()
                .any(|a| a.starts_with("--delete") || a == "--remove-source-files")
            {
                destroys("deletes files that are not in the source")
            } else if operands
                .iter()
                .any(|o| o.find(':').is_some_and(|at| at > 1))
            {
                SENDS
            } else {
                None
            }
        }
        "npm" | "pnpm" | "yarn" | "bun" | "cargo" | "uv" | "poetry" | "pipenv" | "mise" | "gem"
        | "twine" | "make" | "just" => {
            // `uv run rm x` runs `rm`; `npm run deploy` runs a script.
            let runs = ["run", "run-script", "exec", "x", "dlx"].contains(&first);
            let task = if runs {
                operands.get(1).copied().unwrap_or_default()
            } else {
                first
            };
            let sends = ["publish", "deploy"].iter().any(|w| task.contains(w))
                || (["yank", "upload", "push"].contains(&task) && name != "make");
            let inner = args
                .iter()
                .position(|a| a == first)
                .filter(|_| runs)
                .and_then(|at| {
                    let rest = &args[at + 1..];
                    let rest = &rest[rest.iter().take_while(|a| a.starts_with('-')).count()..];
                    judge_words(rest, context)
                });
            worse(inner, when(sends, SENDS))
        }
        "docker" | "podman" | "docker-compose" => {
            let down = operands.contains(&"down") && has(args, 'v', "--volumes");
            if down || ["rm", "rmi", "prune"].iter().any(|w| operands.contains(w)) {
                destroys("deletes containers, images or volumes")
            } else if ["push", "login"].contains(&first) {
                SENDS
            } else {
                None
            }
        }
        "kubectl" | "helm" | "oc" => match first {
            "get" | "describe" | "logs" | "explain" | "top" | "version" | "config" | "diff"
            | "template" | "lint" | "list" | "status" | "" => None,
            "delete" | "uninstall" | "drain" => destroys("deletes from a cluster"),
            _ => SENDS,
        },
        "terraform" | "tofu" | "pulumi" => match first {
            "destroy" => destroys("destroys infrastructure"),
            _ if args.iter().any(|a| a.trim_start_matches('-') == "destroy") => {
                destroys("destroys infrastructure")
            }
            "apply" | "up" | "import" | "state" => SENDS,
            _ => None,
        },
        "aws" | "gcloud" | "az" | "gsutil" => {
            let any = |starts: &[&str]| {
                operands
                    .iter()
                    .any(|o| starts.iter().any(|s| o.starts_with(s)))
            };
            if any(&["delete", "terminate", "destroy"]) || any(&["rm", "rb"]) {
                destroys("deletes from a cloud account")
            } else if operands.is_empty() || any(&["describe", "list", "get-", "ls"]) {
                None
            } else {
                SENDS
            }
        }
        "vercel" | "netlify" | "fly" | "flyctl" | "heroku" | "wrangler" | "firebase"
        | "railway" => match first {
            "dev" | "build" | "logs" | "list" | "ls" | "status" | "whoami" | "types" => None,
            _ => SENDS,
        },
        _ => None,
    }
}

/// Where a shell's option is that says "the command follows".
fn inline(args: &[String]) -> Option<usize> {
    // `-c`, `-lc`, PowerShell's `-Command`, `cmd /c`.
    args.iter().position(|a| {
        let a = a.to_ascii_lowercase();
        a == "/c"
            || a == "/k"
            || a == "-command"
            || (a.starts_with('-') && !a.starts_with("--") && a.len() < 5 && a.ends_with('c'))
    })
}

fn judge_shell(args: &[String], context: &Context) -> Found {
    if let Some(at) = inline(args) {
        return judge_text(&args[at + 1..].join(" "), context.depth + 1);
    }
    if args
        .iter()
        .any(|a| a.to_ascii_lowercase().starts_with("-enc"))
    {
        return UNREADABLE;
    }
    match operands(args).first() {
        // `bash <(curl ...)`, `sh $script`.
        Some(script) if script.contains('$') => UNREADABLE,
        Some(_) => None,
        // `curl ... | sh`: whatever comes down the pipe is run.
        None if context.piped => UNREADABLE,
        None => None,
    }
}

fn judge_git(args: &[String]) -> Found {
    // `git -C dir -c key=value push`: options before the subcommand.
    let mut args = args;
    while let Some(option) = args.first().filter(|a| a.starts_with('-')) {
        let valued = ["-C", "-c", "--git-dir", "--work-tree", "--namespace"];
        let skip = if valued.contains(&option.as_str()) {
            2
        } else {
            1
        };
        args = &args[skip.min(args.len())..];
    }
    let (sub, args) = args.split_first()?;
    let operands = operands(args);
    let first = operands.first().copied().unwrap_or_default();
    let flag = |long: &str| args.iter().any(|a| a == long);
    let force = has(args, 'f', "--force");
    let discards = destroys("throws away changes that are not committed");
    let loses = destroys("removes commits or stashes that git may not be able to bring back");
    match sub.as_str() {
        "reset" => when(flag("--hard") || flag("--merge"), discards),
        "clean" => when(!has(args, 'n', "--dry-run"), discards),
        "restore" => when(
            !has(args, 'S', "--staged") || has(args, 'W', "--worktree"),
            discards,
        ),
        "switch" => when(force || flag("--discard-changes"), discards),
        // `git checkout x` is a branch or a file. A dot in the name says file:
        // wrong for a branch called `v1.2`, and then the cost is a question.
        "checkout" => when(
            force
                || flag("--")
                || (!has(args, 'b', "--orphan")
                    && !has(args, 'B', "--track")
                    && (operands.len() > 1 || first.contains('.'))),
            discards,
        ),
        "rm" => when(force, discards),
        "worktree" => when(first == "remove" && force, discards),
        "stash" => when(["drop", "clear"].contains(&first), loses),
        "branch" => when(
            has(args, 'D', "-D") || (has(args, 'd', "--delete") && force),
            loses,
        ),
        "reflog" => when(["expire", "delete"].contains(&first), loses),
        "gc" => when(args.iter().any(|a| a.starts_with("--prune")), loses),
        "update-ref" => when(has(args, 'd', "--delete"), loses),
        "prune" | "filter-branch" | "filter-repo" => loses,
        "push" => {
            let rewrites = force
                || args.iter().any(|a| a.starts_with("--force"))
                || flag("--mirror")
                || flag("--prune")
                || has(args, 'd', "--delete")
                || operands
                    .iter()
                    .skip(1)
                    .any(|o| o.starts_with('+') || o.starts_with(':'));
            if rewrites {
                destroys("rewrites or deletes what is on the remote")
            } else {
                SENDS
            }
        }
        "send-email" => SENDS,
        _ => None,
    }
}

fn judge_gh(args: &[String], operands: &[&str]) -> Found {
    let verb = operands.get(1).copied().unwrap_or_default();
    if operands.first() == Some(&"api") {
        let method = value_of(args, "-X", "--method").map(str::to_ascii_uppercase);
        let body = ["-f", "-F", "--field", "--raw-field", "--input"];
        return match method.as_deref() {
            Some("DELETE") => destroys("deletes from GitHub"),
            Some("GET") => None,
            Some(_) => SENDS,
            None if args.iter().any(|a| body.contains(&a.as_str())) => SENDS,
            None => None,
        };
    }
    match verb {
        "" | "view" | "list" | "status" | "diff" | "checks" | "watch" | "download" | "checkout"
        | "clone" => None,
        "delete" => destroys("deletes from GitHub"),
        _ if operands.first() == Some(&"search") => None,
        _ => SENDS,
    }
}

/// `curl` and its like: a download is fine, sending something asks, unless it
/// goes to this machine (trying out a local server).
fn judge_fetch(args: &[String]) -> Found {
    const LONG: [&str; 9] = [
        "--data",
        "--form",
        "--upload-file",
        "--json",
        "--post-data",
        "--post-file",
        "--body",
        "-body",
        "-infile",
    ];
    let body = args.iter().any(|a| {
        let lower = a.to_ascii_lowercase();
        LONG.iter().any(|l| lower.starts_with(l))
            || (a.starts_with('-')
                && (a[1..].starts_with(['d', 'F', 'T'])
                    || ['d', 'F', 'T'].iter().any(|c| has_short(a, *c))))
    });
    let method = value_of(args, "-X", "--request")
        .or_else(|| value_of(args, "-Method", "--method"))
        .is_some_and(|m| !["GET", "HEAD"].contains(&m.to_ascii_uppercase().as_str()));
    if !(body || method) {
        return None;
    }
    let mut hosts = args.iter().filter_map(|a| {
        let rest = match a.split_once("://") {
            Some((_, rest)) => rest,
            None if a.starts_with("localhost") || a.starts_with("127.0.0.1") => a,
            None => return None,
        };
        rest.split(['/', '?', '#']).next()
    });
    let local = |host: &str| {
        // Everything but the port: `localhost@evil.com` is not local.
        let name = host
            .rsplit_once(':')
            .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
            .map_or(host, |(name, _)| name);
        ["localhost", "127.0.0.1", "0.0.0.0", "[::1]"].contains(&name)
    };
    match hosts.next() {
        Some(host) if local(host) && hosts.all(local) => None,
        _ => SENDS,
    }
}

/// Statements that remove data, anywhere in the text: the SQL may be an
/// argument, or come down a pipe or a here-document.
fn deletes_rows(text: &str) -> Found {
    let text = text.to_ascii_lowercase();
    let deletes = [
        "drop ",
        "truncate ",
        "delete from",
        "flushall",
        "flushdb",
        "dropdatabase",
        ".drop(",
        ".deletemany(",
    ]
    .iter()
    .any(|s| text.contains(s));
    when(deletes, destroys("deletes data from a database"))
}

/// The program a word names: `/usr/bin/rm`, `RM.EXE` and `rm` are the same.
fn program(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let name = name.to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_owned()
}

/// `NAME=value` before a command.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn operands(args: &[String]) -> Vec<&str> {
    let mut only = false;
    args.iter()
        .filter(|a| {
            let ends = !only && *a == "--";
            let keep = only || !a.starts_with('-');
            only |= ends;
            keep && !ends
        })
        .map(String::as_str)
        .collect()
}

/// `f` in `-f` or in a cluster such as `-fd`.
fn has_short(arg: &str, short: char) -> bool {
    arg.strip_prefix('-').is_some_and(|rest| {
        rest.chars().all(|c| c.is_ascii_alphabetic()) && rest.len() < 6 && rest.contains(short)
    })
}

fn has(args: &[String], short: char, long: &str) -> bool {
    args.iter()
        .take_while(|a| *a != "--")
        .any(|a| a == long || has_short(a, short))
}

/// The value of an option, written `-X POST`, `-XPOST` or `--request=POST`.
fn value_of<'a>(args: &'a [String], short: &str, long: &str) -> Option<&'a str> {
    args.iter().enumerate().find_map(|(i, a)| {
        if a.eq_ignore_ascii_case(long) || a == short {
            return args.get(i + 1).map(String::as_str);
        }
        a.strip_prefix(long)
            .and_then(|rest| rest.strip_prefix('='))
            .or_else(|| a.strip_prefix(short))
    })
}

/// A relative path that cannot climb out, as far as the text shows.
fn stays_below(path: &str) -> bool {
    !(path.starts_with(['/', '\\', '-']) || path.contains("..") || path.contains(['$', '~', ':']))
}

/// Output that a build, a test run or an install makes again. Only names that
/// are never used for sources: `build/` is not here, because it sometimes is.
fn is_rebuildable(path: &str) -> bool {
    const OUTPUT: [&str; 16] = [
        "target",
        "node_modules",
        "dist",
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
        ".next",
        ".nuxt",
        ".turbo",
        ".parcel-cache",
        ".svelte-kit",
        ".tox",
        ".nyc_output",
        "htmlcov",
        "coverage",
    ];
    stays_below(path) && path.split(['/', '\\']).any(|part| OUTPUT.contains(&part))
}

/// `.env` as an argument, or inside one: `--file=.env`, `-d @.env`,
/// `HEAD:.env`. A word with a space in it is a message, not a path.
fn names_secret(word: &str) -> bool {
    !word.contains(char::is_whitespace)
        && word.split(['=', ':', '@', ',']).any(|part| {
            // Alone, "credentials" is more often a word than a file.
            part != "credentials" && is_secret(Path::new(&part.replace('\\', "/")))
        })
}

fn is_protected(word: &str) -> bool {
    let parts: Vec<String> = word
        .split(['/', '\\', '='])
        .map(str::to_ascii_lowercase)
        .collect();
    parts.iter().any(|p| p == ".git" || p == ".forge-agent")
        || parts
            .windows(2)
            .any(|pair| pair[0] == ".agents" && pair[1] == "skills")
}

fn is_device(path: &str) -> bool {
    const SAFE: [&str; 5] = ["null", "stdout", "stderr", "tty", "fd"];
    path.strip_prefix("/dev/")
        .is_some_and(|rest| !SAFE.contains(&rest.split('/').next().unwrap_or(rest)))
}

/// One command: its words with the quotes taken off, and its redirections.
#[derive(Default)]
struct Simple {
    words: Vec<String>,
    writes: Vec<String>,
    reads: Vec<String>,
    /// Its input is the output of the command before it.
    piped: bool,
}

#[derive(Default)]
struct Script {
    commands: Vec<Simple>,
    /// Here-documents and here-strings: text a command is fed.
    bodies: Vec<String>,
}

/// What the next word is, after a redirection sign.
enum Pending {
    Write,
    Read,
    Body,
}

/// An unfinished command put aside while the splitter is inside `$(...)`,
/// backticks or `(...)`.
struct Outer {
    simple: Simple,
    word: Option<String>,
    pending: Option<Pending>,
    quoted: bool,
    /// The character that ends the inner part.
    until: char,
    /// The inner part's output becomes part of the outer word.
    substitutes: bool,
}

#[derive(Default)]
struct Splitter {
    script: Script,
    simple: Simple,
    /// `None` between words. `Some("")` is an empty word, as in `""`.
    word: Option<String>,
    pending: Option<Pending>,
    outer: Vec<Outer>,
}

impl Splitter {
    fn push(&mut self, c: char) {
        self.word.get_or_insert_default().push(c);
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else {
            return;
        };
        match self.pending.take() {
            Some(Pending::Write) => self.simple.writes.push(word),
            Some(Pending::Read) => self.simple.reads.push(word),
            Some(Pending::Body) => self.script.bodies.push(word),
            None => self.simple.words.push(word),
        }
    }

    fn end_command(&mut self) {
        self.end_word();
        self.pending = None;
        self.script.commands.push(std::mem::take(&mut self.simple));
    }

    fn enter(&mut self, until: char, substitutes: bool, quoted: bool) {
        self.outer.push(Outer {
            simple: std::mem::take(&mut self.simple),
            word: self.word.take(),
            pending: self.pending.take(),
            quoted,
            until,
            substitutes,
        });
    }

    /// End the innermost part, and whether that returns into a quoted string.
    fn leave(&mut self) -> bool {
        self.end_command();
        let Some(outer) = self.outer.pop() else {
            return false;
        };
        self.simple = outer.simple;
        self.word = outer.word;
        self.pending = outer.pending;
        if outer.substitutes {
            // What it prints is not known: a `$` marks the word as such.
            self.push('$');
        }
        outer.quoted
    }

    fn inside(&self, until: char) -> bool {
        self.outer.last().is_some_and(|o| o.until == until)
    }
}

/// Split shell text into commands, those inside substitutions included. `None`
/// when a quote or a substitution is not closed.
fn split(text: &str) -> Option<Script> {
    let chars: Vec<char> = text.chars().collect();
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    let mut s = Splitter::default();
    let mut quoted = false;
    let mut heredocs: Vec<(String, bool)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        // The same inside and outside double quotes.
        match c {
            '$' if at(i) == '(' && at(i + 1) == '(' => {
                // Arithmetic: `<<` in it is a shift, not a here-document.
                let end = (i..chars.len()).find(|n| at(*n) == ')' && at(*n + 1) == ')')?;
                s.push('$');
                i = end + 2;
                continue;
            }
            '$' if at(i) == '(' => {
                i += 1;
                s.enter(')', true, quoted);
                quoted = false;
                continue;
            }
            '`' if s.inside('`') => {
                quoted = s.leave();
                continue;
            }
            '`' => {
                s.enter('`', true, quoted);
                quoted = false;
                continue;
            }
            '"' => {
                s.word.get_or_insert_default();
                quoted = !quoted;
                continue;
            }
            '\\' => {
                match at(i) {
                    '\n' => {}
                    next if quoted && !['"', '\\', '$', '`'].contains(&next) => {
                        s.push('\\');
                        continue;
                    }
                    '\0' => {}
                    next => s.push(next),
                }
                i += 1;
                continue;
            }
            _ if quoted => {
                s.push(c);
                continue;
            }
            _ => {}
        }
        match c {
            '\'' => {
                let end = (i..chars.len()).find(|n| chars[*n] == '\'')?;
                s.word.get_or_insert_default().extend(&chars[i..end]);
                i = end + 1;
            }
            '#' if s.word.is_none() => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '\n' => {
                s.end_command();
                for (delimiter, dashed) in heredocs.drain(..) {
                    let mut body = String::new();
                    while i < chars.len() {
                        let end = (i..chars.len())
                            .find(|n| chars[*n] == '\n')
                            .unwrap_or(chars.len());
                        let line: String = chars[i..end].iter().collect();
                        i = (end + 1).min(chars.len());
                        let line = line.trim_end_matches('\r');
                        let line = if dashed {
                            line.trim_start_matches('\t')
                        } else {
                            line
                        };
                        if line == delimiter {
                            break;
                        }
                        body.push_str(line);
                        body.push('\n');
                    }
                    s.script.bodies.push(body);
                }
            }
            _ if c.is_whitespace() => s.end_word(),
            ';' => s.end_command(),
            '&' if at(i) == '>' => s.end_word(), // `&> file`: the `>` is next.
            '&' | '|' => {
                s.end_command();
                if at(i) == c {
                    i += 1;
                } else if c == '|' {
                    if at(i) == '&' {
                        i += 1;
                    }
                    s.simple.piped = true;
                }
            }
            '(' => s.enter(')', false, false),
            ')' if s.inside(')') => quoted = s.leave(),
            // A pattern in `case`.
            ')' => s.end_command(),
            '<' | '>' if at(i) == '(' => {
                i += 1;
                s.enter(')', true, false);
            }
            '<' | '>' => {
                // `2>`: the number is part of the sign, not a word.
                if s.word
                    .as_ref()
                    .is_some_and(|w| w.chars().all(|c| c.is_ascii_digit()))
                {
                    s.word = None;
                }
                s.end_word();
                if at(i) == '&' && (at(i + 1).is_ascii_digit() || at(i + 1) == '-') {
                    i += 2; // `2>&1`
                } else if c == '>' {
                    while ['>', '|', '&'].contains(&at(i)) {
                        i += 1;
                    }
                    s.pending = Some(Pending::Write);
                } else if at(i) == '<' && at(i + 1) == '<' {
                    i += 2;
                    s.pending = Some(Pending::Body);
                } else if at(i) == '<' {
                    i += 1;
                    let dashed = at(i) == '-';
                    i += usize::from(dashed);
                    while at(i) == ' ' || at(i) == '\t' {
                        i += 1;
                    }
                    let mut delimiter = String::new();
                    while i < chars.len()
                        && !chars[i].is_whitespace()
                        && !";&|<>()".contains(chars[i])
                    {
                        if !['\'', '"', '\\'].contains(&chars[i]) {
                            delimiter.push(chars[i]);
                        }
                        i += 1;
                    }
                    heredocs.push((delimiter, dashed));
                } else {
                    s.pending = Some(Pending::Read);
                }
            }
            _ => s.push(c),
        }
    }
    s.end_command();
    (!quoted && s.outer.is_empty()).then_some(s.script)
}
