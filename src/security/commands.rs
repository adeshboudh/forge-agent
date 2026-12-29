//! The person's own rules for `bash` commands: refuse these, ask about those
//! (docs/notes/hooks.md, step 1). Read from `~/.forge-agent/permissions.json`:
//!
//! ```json
//! { "bash": { "deny": ["git push --force"], "ask": ["rm -rf", "git push"] } }
//! ```
//!
//! NOT A SECURITY BOUNDARY. A rule reads the command's text, and text can hide
//! what it does: `$(echo cm0gLXJm | base64 -d)`, a script written a moment
//! earlier, `python -c`. Rules stop honest accidents, which are most of them.
//! `confine` limits what a command can reach whatever its text says.
//!
//! - **Rules only tighten.** `tighten` can turn allow into ask and either into
//!   deny, never the reverse. What the person always allows is not a rule: it
//!   is an exact command, kept in `allow`.
//! - The file itself, and what happens when it is broken: `settings`.
//!
//! Matching follows Claude Code's documented behaviour in two ways: a rule is
//! tried on every part of a compound command, nested ones included, and
//! wrappers such as `timeout` are looked through. It differs in one: theirs is
//! a pattern over the text, so `Bash(git push --force *)` misses `git push
//! origin --force`. Ours is a program and words that must all be present, in
//! any order. That catches more, and sometimes too much: `git push` also
//! matches `git stash push`. For a rule that can only tighten, that is the
//! better mistake.

use super::permissions::PermissionDecision;

/// Commands inside commands inside commands. Deeper than anyone writes.
const MAX_DEPTH: u8 = 8;

/// Words that run the command after them, and shell words that come before
/// one. Behind any of these a rule may match at a later word.
const WRAPPERS: [&str; 31] = [
    "sudo", "doas", "env", "command", "builtin", "exec", "eval", "nohup", "nice", "ionice", "time",
    "timeout", "stdbuf", "setsid", "xargs", "parallel", "watch", "flock", "find", "fd", "busybox",
    "if", "then", "else", "elif", "do", "while", "until", "!", "{", "coproc",
];
/// Programs that take a whole command line as one argument.
const SHELLS: [&str; 8] = ["bash", "sh", "zsh", "dash", "ksh", "fish", "eval", "watch"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    /// As written, for messages.
    text: String,
    words: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandRules {
    deny: Vec<Rule>,
    ask: Vec<Rule>,
}

impl CommandRules {
    pub fn new(deny: &[String], ask: &[String]) -> Result<Self, String> {
        let rules = |list: &[String], name: &str| -> Result<Vec<Rule>, String> {
            list.iter()
                .map(|text| {
                    let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
                    if words.is_empty() {
                        return Err(format!("bash.{name} has an empty rule"));
                    }
                    Ok(Rule {
                        text: words.join(" "),
                        words,
                    })
                })
                .collect()
        };
        Ok(Self {
            deny: rules(deny, "deny")?,
            ask: rules(ask, "ask")?,
        })
    }

    /// What the mode decided, made stricter if a rule matches `command`.
    pub fn tighten(&self, decision: PermissionDecision, command: &str) -> PermissionDecision {
        if matches!(decision, PermissionDecision::Deny { .. })
            || (self.deny.is_empty() && self.ask.is_empty())
        {
            return decision;
        }
        let parts = simple_commands(command);
        if let Some(rule) = hit(&self.deny, &parts) {
            return PermissionDecision::Deny {
                reason: format!(
                    "the user's rule \"{rule}\" forbids this command. Do not look for another \
                     way to run it; say what you needed it for"
                ),
            };
        }
        if let Some(rule) = hit(&self.ask, &parts) {
            return PermissionDecision::Ask {
                reason: format!("matches your rule \"{rule}\""),
            };
        }
        decision
    }

    /// The first `ask` rule that matches one of these commands.
    pub(super) fn asks_about(&self, parts: &[Vec<String>]) -> Option<&str> {
        hit(&self.ask, parts)
    }
}

fn hit<'a>(rules: &'a [Rule], parts: &[Vec<String>]) -> Option<&'a str> {
    rules
        .iter()
        .find(|rule| parts.iter().any(|part| rule.matches(part)))
        .map(|rule| rule.text.as_str())
}

impl Rule {
    fn matches(&self, command: &[String]) -> bool {
        // `A=1 B=2 git push`: assignments come before the program.
        let start = command
            .iter()
            .position(|w| !is_assignment(w))
            .unwrap_or(command.len());
        let command = &command[start..];
        let Some(first) = command.first() else {
            return false;
        };
        let tries = if WRAPPERS.contains(&base(first)) {
            command.len()
        } else {
            1
        };
        (0..tries).any(|at| {
            glob(&self.words[0], base(&command[at]))
                && self.words[1..]
                    .iter()
                    .all(|want| has_word(want, &command[at + 1..]))
        })
    }
}

/// `/usr/bin/rm` is `rm`.
pub(super) fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// `-rf`, but not `--force` and not `-9`.
fn short_flags(word: &str) -> Option<&str> {
    word.strip_prefix('-')
        .filter(|f| !f.is_empty() && f.chars().all(|c| c.is_ascii_alphabetic()))
}

fn has_word(want: &str, args: &[String]) -> bool {
    let plain = args.iter().any(|arg| {
        glob(want, arg)
            // `--force` also means `--force=yes`.
            || (want.starts_with("--")
                && arg.split_once('=').is_some_and(|(name, _)| glob(want, name)))
    });
    // `-rf`, `-fr` and `-r -f` are one thing. Up to three letters: a longer
    // one is a word, such as `find`'s `-delete`.
    plain
        || short_flags(want).is_some_and(|letters| {
            letters.len() <= 3
                && letters.chars().all(|letter| {
                    args.iter()
                        .filter_map(|a| short_flags(a))
                        .any(|flags| flags.contains(letter))
                })
        })
}

/// `*` stands for any run of characters; everything else is literal.
fn glob(pattern: &str, text: &str) -> bool {
    let Some((head, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(text) = text.strip_prefix(head) else {
        return false;
    };
    rest.is_empty()
        || text
            .char_indices()
            .map(|(i, _)| i)
            .chain([text.len()])
            .any(|i| glob(rest, &text[i..]))
}

/// Every simple command in a script, as words with the quotes removed.
pub(super) fn simple_commands(script: &str) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    split(script, 0, &mut found);
    found
}

/// Just enough of the shell's grammar to find where commands start.
///
/// NAIVE: not a parser. Variables are not expanded, aliases are unknown, and a
/// here-document's body is read as if it were commands. When quotes do not
/// balance the script is read again without them, so a stray apostrophe cannot
/// hide what follows it. Claude Code and Codex use a real grammar.
fn split(script: &str, depth: u8, found: &mut Vec<Vec<String>>) {
    if depth > MAX_DEPTH {
        return;
    }
    fn end_word(word: &mut Option<String>, words: &mut Vec<String>) {
        words.extend(word.take());
    }
    let c: Vec<char> = script.chars().collect();
    let first_new = found.len();
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    let mut unbalanced = false;
    let mut i = 0;
    while i < c.len() {
        let next = c.get(i + 1).copied();
        match c[i] {
            '\\' if next == Some('\n') => i += 1,
            '\\' if !quoted || matches!(next, Some('"' | '\\' | '$' | '`')) => {
                word.get_or_insert_default().extend(next);
                i += 1;
            }
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            '\'' if !quoted => {
                let word = word.get_or_insert_default();
                i += 1;
                while i < c.len() && c[i] != '\'' {
                    word.push(c[i]);
                    i += 1;
                }
                unbalanced |= i >= c.len();
            }
            // Both run inside double quotes too.
            '`' => {
                let end = (i + 1..c.len()).find(|&j| c[j] == '`').unwrap_or(c.len());
                split(&c[i + 1..end].iter().collect::<String>(), depth + 1, found);
                word.get_or_insert_default();
                i = end;
            }
            '$' if next == Some('(') => {
                let end = closing_paren(&c, i + 2);
                split(&c[i + 2..end].iter().collect::<String>(), depth + 1, found);
                word.get_or_insert_default();
                i = end;
            }
            other if quoted => word.get_or_insert_default().push(other),
            '#' if word.is_none() => {
                while i + 1 < c.len() && c[i + 1] != '\n' {
                    i += 1;
                }
            }
            // `2>&1` and `&>file` are redirections, not the end of a command.
            '&' if next == Some('>') || (i > 0 && matches!(c[i - 1], '>' | '<')) => {
                end_word(&mut word, &mut words);
            }
            ';' | '|' | '&' | '\n' | '(' | ')' => {
                end_word(&mut word, &mut words);
                if !words.is_empty() {
                    found.push(std::mem::take(&mut words));
                }
            }
            '<' | '>' => end_word(&mut word, &mut words),
            space if space.is_whitespace() => end_word(&mut word, &mut words),
            other => word.get_or_insert_default().push(other),
        }
        i += 1;
    }
    end_word(&mut word, &mut words);
    if !words.is_empty() {
        found.push(words);
    }
    if quoted || unbalanced {
        split(&script.replace(['\'', '"'], " "), depth + 1, found);
    }

    // `bash -c "git push --force"`: the argument is itself a script.
    let scripts: Vec<String> = found[first_new..]
        .iter()
        .filter_map(|words| {
            let shell = words.iter().position(|w| SHELLS.contains(&base(w)))?;
            Some(words[shell + 1..].to_vec())
        })
        .flatten()
        .filter(|word| word.contains(char::is_whitespace) || word.contains(';'))
        .collect();
    for script in scripts {
        split(&script, depth + 1, found);
    }
}

/// Index of the `)` that closes a `$(` opened just before `from`.
fn closing_paren(c: &[char], from: usize) -> usize {
    let mut open = 1;
    for (i, ch) in c.iter().enumerate().skip(from) {
        match ch {
            '(' => open += 1,
            ')' => open -= 1,
            _ => {}
        }
        if open == 0 {
            return i;
        }
    }
    c.len()
}
