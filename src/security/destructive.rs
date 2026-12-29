//! Which `bash` commands destroy something, so that every mode but bypass asks
//! first (docs/superpowers/specs/2026-12-29-permission-modes-design.md).
//!
//! A tool declares one risk for all its calls, and `bash` can be anything from
//! `ls` to `mkfs`. So the dispatcher asks here, and raises the call's risk to
//! `ToolRisk::Destructive`; the permission table does the rest.
//!
//! NAIVE, and NOT A SECURITY BOUNDARY: a fixed list that reads text. It does not
//! see a delete inside `python -c`, in a script written a moment earlier or in
//! encoded text, nor `> file` over an existing one, nor PowerShell's words for
//! any of this. Claude Code has a second model judge each command instead,
//! which catches more and costs a request, a wait and answers that vary. One
//! could replace `reason` without anything else changing. What a command can
//! *reach* is limited by `confine`, whatever its text says.
//!
//! When in doubt a word is on the list: a needless question costs a key press.

use std::sync::OnceLock;

use super::commands::{CommandRules, base, simple_commands};

/// Written like the person's own rules: a program, and words that must all be
/// there in any order.
const LIST: [&str; 40] = [
    // Every `rm`, not only `rm -r`: `forge undo` does not store ignored files,
    // so `rm .env` cannot be taken back.
    "rm",
    "unlink",
    "shred",
    "truncate",
    "find -delete",
    // Work that is not committed, or commits nothing points to any more.
    "git clean",
    "git reset --hard",
    "git restore",
    "git checkout --",
    "git checkout .",
    "git checkout -f",
    "git checkout --force",
    "git switch -f",
    "git switch --force",
    "git switch --discard-changes",
    "git branch -D",
    "git branch --delete --force",
    "git stash drop",
    "git stash clear",
    // What others have.
    "git push -f",
    "git push --force*",
    "git push -d",
    "git push --delete",
    "git push --mirror",
    "git push --prune",
    "git push +*",
    "git push :*",
    "dd",
    "mkfs*",
    "wipefs",
    "terraform destroy",
    "kubectl delete",
    "docker system prune",
    "docker volume rm",
    "docker volume prune",
    // The same three by the names people also run them under.
    "tofu destroy",
    "podman system prune",
    "podman volume rm",
    "podman volume prune",
    "docker compose down -v",
];

/// Programs that take SQL.
const DATABASES: [&str; 4] = ["psql", "mysql", "mariadb", "sqlite3"];

/// Forge's own folder, in the home folder and in a project: rules, sessions,
/// the undo store. A model must not change its own limits unseen.
const OWN: &str = ".forge-agent";

fn list() -> &'static CommandRules {
    static RULES: OnceLock<CommandRules> = OnceLock::new();
    RULES.get_or_init(|| {
        CommandRules::new(&[], &LIST.map(str::to_owned)).expect("the list above is valid")
    })
}

/// Why `command` needs a person's yes, or `None`.
pub fn reason(command: &str) -> Option<String> {
    let parts = simple_commands(command);
    if let Some(rule) = list().asks_about(&parts) {
        return Some(format!("destructive ({rule})"));
    }
    if let Some(statement) = statement(&parts) {
        return Some(format!("destructive ({statement})"));
    }
    parts
        .iter()
        .flatten()
        .any(|word| word.contains(OWN))
        .then(|| format!("touches forge's own files ({OWN})"))
}

/// SQL that deletes, anywhere in a script that runs a database program. The
/// whole script is read, because the statement may come from a pipe or a
/// here-document.
fn statement(parts: &[Vec<String>]) -> Option<&'static str> {
    if !parts.iter().flatten().any(|w| DATABASES.contains(&base(w))) {
        return None;
    }
    let mut before = String::new();
    for part in parts.iter().flatten() {
        for word in part
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
        {
            let word = word.to_ascii_lowercase();
            match word.as_str() {
                "drop" => return Some("DROP"),
                "truncate" => return Some("TRUNCATE"),
                "from" if before == "delete" => return Some("DELETE FROM"),
                _ => before = word,
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_destroys_something_is_found() {
        for command in [
            "rm .env",
            "rm -rf build",
            "cd x && sudo rm y",
            "ls | xargs rm",
            "find . -exec rm {} +",
            "find . -name x -delete",
            "bash -c 'rm x'",
            "echo $(rm x)",
            "unlink x",
            "shred -u x",
            "truncate -s 0 log",
            "git clean -fdx",
            "git -C repo reset --hard HEAD~1",
            "git restore .",
            "git checkout -- src/a.rs",
            "git checkout .",
            "git branch -D old",
            "git stash drop",
            "git stash clear",
            "git push -f",
            "git push origin main --force",
            "git push --force-with-lease=main origin main",
            "git push origin +main",
            "git push origin :old",
            "git push origin --delete old",
            "git push --mirror",
            "dd if=/dev/zero of=disk.img",
            "mkfs.ext4 /dev/sda1",
            "wipefs -a /dev/sda",
            "psql -c 'drop table users'",
            "psql shop -c \"DELETE\n FROM users\"",
            "echo 'TRUNCATE users;' | mysql shop",
            "sqlite3 a.db <<EOF\nDROP TABLE t;\nEOF",
            "terraform destroy -auto-approve",
            "kubectl delete pod x",
            "docker system prune -af",
            "docker volume rm data",
        ] {
            let why = reason(command).unwrap_or_default();
            assert!(why.starts_with("destructive ("), "{command}: {why:?}");
        }
    }

    #[test]
    fn its_neighbours_are_not() {
        for command in [
            "ls -la",
            "cargo test",
            "cargo rm-cache",
            "docker run --rm alpine",
            "npm run clean",
            "git status",
            "git push origin main",
            "git push -u origin main",
            "git reset --soft HEAD~1",
            "git checkout main",
            "git checkout -b new",
            "git branch -d merged",
            "git stash",
            "git commit -m 'drop the rm flag'",
            "psql -c 'select * from users'",
            "echo 'drop table users'",
            "kubectl get pods",
            "find . -name rmdir.rs",
        ] {
            assert_eq!(reason(command), None, "{command}");
        }
    }

    #[test]
    fn forges_own_folder_is_not_the_models_to_touch() {
        for command in [
            "echo '{}' > ~/.forge-agent/permissions.json",
            "sed -i s/deny/x/ \"$HOME/.forge-agent/permissions.json\"",
            "cd ~/.forge-agent",
        ] {
            let why = reason(command).unwrap_or_default();
            assert!(why.contains(OWN), "{command}: {why:?}");
        }
        assert_eq!(reason("cd ~/Projects/forge-agent && ls"), None);
    }
}
