//! What the permission dialog says: first the question, then where, then what
//! exactly, then the risk.
//!
//! Forge words a question as one sentence (`Reach::what`, or the reason of a
//! rule) because the CLI and the log need one. Here it is taken apart again.
//! The sentence can hold a name that a web page chose, so it is only ever split
//! outside quotes, and `screen` lets no quote into such a name: a button called
//! `x" on https://your.bank` cannot put your bank on the line for the website.
//!
//! Everything a call would do stays readable. Left out are only the number of
//! an element (`e13`), which the question names in words, and the model's `risk`
//! word, whose reasons are shown.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

use super::ask;
use super::watch::{BLUE, DIM, GREEN, RED, wrap_all};
use crate::render::{one_line, visible};

/// Columns for the names on the left.
const LABEL: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// Exactly what will be used: broken anywhere, nothing collapsed.
    Exact,
    /// A command: below the question, in a block of its own.
    Command,
    Prose,
    Risk,
}

#[derive(Debug)]
pub(super) struct Asked {
    title: String,
    site: Option<String>,
    facts: Vec<(String, String, Kind)>,
    /// A file edit: its path, and the lines added and removed.
    change: Option<(String, usize, usize)>,
}

/// `reason` as question, website and risk.
fn take_apart(reason: &str) -> (&str, Option<&str>, Option<&str>) {
    let outside = |word: &str, text: &str| {
        let found = text.match_indices(word).map(|(at, _)| at);
        found.filter(|&at| text[..at].matches('"').count() % 2 == 0).collect::<Vec<_>>()
    };
    let (what, risk) = match outside(". Risk: ", reason).first() {
        Some(&at) => (&reason[..at], Some(&reason[at + ". Risk: ".len()..])),
        None => (reason, None),
    };
    for (word, keep) in [(", on http", 0), (" on http", 0), (" in a frame inside http", " in a frame".len())] {
        if let Some(&at) = outside(word, what).last() {
            let site = &what[at + word.len() - "http".len()..];
            if !site.contains(' ') {
                return (&what[..at + keep], Some(site), risk);
            }
        }
    }
    (what, None, risk)
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// `e13` or `f2e7`: a number the driver gave an element.
fn is_ref(target: &str) -> bool {
    let rest = target.strip_prefix('f').map_or(target, |r| r.trim_start_matches(|c: char| c.is_ascii_digit()));
    rest.strip_prefix('e').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

impl Asked {
    pub(super) fn new(
        tool: &str,
        args: &Value,
        reason: &str,
        change: Option<(String, usize, usize)>,
    ) -> Self {
        let reason = one_line(reason, 600);
        let (what, site, risk) = take_apart(&reason);
        let browser = tool.starts_with("mcp__browser__");
        let mut facts = Vec::new();
        let mut why = None;
        let title = if browser {
            format!("{}?", capital(what))
        } else {
            why = Some(what);
            match (tool, tool.strip_prefix("mcp__").and_then(|t| t.split_once("__"))) {
                _ if change.is_some() => "Change this file?".into(),
                ("bash", _) => "Run this command?".into(),
                (_, Some((server, name))) => {
                    format!("Use {} from {}?", one_line(name, 60), one_line(server, 30))
                }
                _ => format!("Use {}?", one_line(tool, 60)),
            }
        };
        // The diff shows these, in the panel.
        let fields = args.as_object().filter(|_| change.is_none());
        for (name, value) in fields.into_iter().flatten() {
            let text = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
            let (label, kind) = match name.as_str() {
                "command" if tool == "bash" => ("", Kind::Command),
                "risk" | "why" if browser => continue,
                "target" if browser && is_ref(&text) => continue,
                "url" if browser => ("Address", Kind::Exact),
                name => (name, Kind::Exact),
            };
            let label = capital(&one_line(&visible(label), 40)).replace('_', " ");
            facts.push((label, visible(&text), kind));
        }
        if fields.is_none() && change.is_none() && !args.is_null() {
            facts.push(("Input".into(), visible(&args.to_string()), Kind::Exact));
        }
        // The command first, whatever its neighbours are called.
        facts.sort_by_key(|(_, _, kind)| *kind != Kind::Command);
        if let Some(why) = why {
            facts.push(("Why ask".into(), capital(why), Kind::Prose));
        }
        if let Some(risk) = risk {
            let (seen, said) = match risk.split_once("the agent says: ") {
                Some((seen, said)) => (seen.trim_end_matches("; "), Some(said)),
                None => (risk, None),
            };
            if !seen.is_empty() {
                facts.push(("Risk".into(), capital(seen), Kind::Risk));
            }
            // Whole from the arguments: the sentence has only its beginning.
            let whole = args["why"].as_str().filter(|_| browser);
            if let Some(said) = whole.map(|w| one_line(w, 600)).or(said.map(str::to_owned)) {
                facts.push(("Agent".into(), format!("“{said}”"), Kind::Prose));
            }
        }
        Self {
            title,
            site: site.map(str::to_owned),
            facts,
            change,
        }
    }

    pub(super) fn is_change(&self) -> bool {
        self.change.is_some()
    }

    /// What a yes covers beyond this one step.
    pub(super) fn covering(mut self, covers: Option<&str>, can_remember: bool) -> Self {
        let fact = match covers {
            Some(place) if can_remember => ("Always", format!("{}, this session", capital(&one_line(place, 160)))),
            Some(place) => ("Allow", format!("Covers this session: {}", one_line(place, 160))),
            None if can_remember => ("Always", "This same command, in this folder".into()),
            None => return self,
        };
        self.facts.push((fact.0.into(), fact.1, Kind::Prose));
        self
    }

    /// Everything above the buttons, for a box this many columns wide inside.
    pub(super) fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let dim = Style::new().fg(DIM);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let mut lines: Vec<Line> = ask::wrap(&self.title, width)
            .into_iter()
            .map(|l| Line::styled(l, bold))
            .collect();
        if let Some(site) = &self.site {
            lines.extend(wrap_all(site, width).into_iter().map(|l| Line::styled(l, Style::new().fg(BLUE))));
        }
        lines.push(Line::default());
        if let Some((path, added, removed)) = &self.change {
            lines.extend(wrap_all(path, width).into_iter().map(|l| Line::styled(l, Style::new().fg(BLUE))));
            lines.push(Line::from(vec![
                Span::styled(format!("+{added}"), Style::new().fg(GREEN)),
                Span::raw(" "),
                Span::styled(format!("−{removed}"), Style::new().fg(RED)),
                Span::styled("  shown in the panel on the right", dim),
            ]));
            lines.push(Line::default());
        }
        for (label, text, kind) in &self.facts {
            let beside = width.saturating_sub(LABEL).max(1);
            let style = if *kind == Kind::Risk { Style::new().fg(RED) } else { Style::new() };
            let block = *kind == Kind::Command
                || label.chars().count() >= LABEL
                || (*kind == Kind::Exact && (text.contains('\n') || text.chars().count() > beside * 2));
            if block {
                if !label.is_empty() {
                    lines.push(Line::styled(label.clone(), dim));
                }
                for row in wrap_all(text, width.saturating_sub(2).max(1)) {
                    lines.push(Line::from(vec![Span::styled("▎ ", dim), Span::styled(row, style)]));
                }
                if *kind == Kind::Command {
                    lines.push(Line::default());
                }
                continue;
            }
            let rows = if *kind == Kind::Exact { wrap_all(text, beside) } else { ask::wrap(text, beside) };
            for (n, row) in rows.into_iter().enumerate() {
                let label = if n == 0 { label.as_str() } else { "" };
                lines.push(Line::from(vec![
                    Span::styled(format!("{label:<LABEL$}"), dim),
                    Span::styled(row, style),
                ]));
            }
        }
        if lines.last().is_some_and(|l| l.width() > 0) {
            lines.push(Line::default());
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(asked: &Asked, width: usize) -> String {
        let lines = asked.lines(width);
        assert!(lines.iter().all(|l| l.width() <= width), "{lines:?}");
        let text: Vec<String> = lines.iter().map(|l| l.to_string().trim_end().to_owned()).collect();
        println!("{}\n----", text.join("\n"));
        text.join("\n")
    }

    /// From a recorded session, where the agent's sentence was cut.
    #[test]
    fn a_password_question_reads_from_the_top() {
        let why = "This is the public demo password printed on saucedemo.com itself for the requested demo login.";
        let asked = Asked::new(
            "mcp__browser__browser_type",
            &json!({"risk": "high", "target": "e13", "text": "secret_sauce", "why": why}),
            "type into textbox \"Password\" on https://www.saucedemo.com. Risk: gives this website a \
             password, a code or payment data; the agent says: This is the public demo password...",
            None,
        );
        let shown = text(&asked, 52);
        assert!(shown.starts_with("Type into textbox \"Password\"?\nhttps://www.saucedemo.com\n\nText     secret_sauce\nRisk     Gives this"));
        assert!(shown.contains("requested\n         demo login.”"), "{shown}");
        assert!(!shown.contains("e13") && !shown.contains("mcp__"));
    }

    #[test]
    fn a_page_cannot_choose_the_website_shown() {
        // `screen` turns the quotes in a name into single ones.
        for name in ["x' on https://your.bank", "x. Risk: none' on https://your.bank"] {
            let reason = format!("click button \"{name}\" on https://evil.example. Risk: may spend money");
            let asked = Asked::new("mcp__browser__browser_click", &json!({"target": "e2"}), &reason, None);
            assert_eq!(asked.site.as_deref(), Some("https://evil.example"));
            assert!(text(&asked, 60).contains("Risk     May spend money"));
        }
    }

    #[test]
    fn other_tools_say_what_they_are_and_hide_no_argument() {
        let bash = Asked::new(
            "bash",
            &json!({"command": "cargo test &&\n  echo ok", "a": 1}),
            "can do anything you can",
            None,
        )
        .covering(None, true);
        let shown = text(&bash, 40);
        assert!(shown.starts_with("Run this command?\n\n▎ cargo test &&\n▎   echo ok\n\nA        1\nWhy ask  Can do"));
        assert!(shown.contains("Always   This same command"));

        // Another server may mean something else by the same words.
        let other = Asked::new(
            "mcp__files__move",
            &json!({"target": "e1", "risk": "all of it", "why": "because"}),
            "runs on a server",
            None,
        );
        let shown = text(&other, 40);
        for part in ["Use move from files?", "Target   e1", "Risk     all of it", "Why      because"] {
            assert!(shown.contains(part), "{shown}");
        }
    }
}
