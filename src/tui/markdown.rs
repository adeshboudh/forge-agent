//! How the agent's final message is drawn: paragraphs, bullet and numbered
//! lists, headings, quotes, code blocks, shell commands, and file pointers.
//!
//! Two steps, because a code fence spans lines and everything else does not:
//!
//! 1. `classify` walks the message once, line by line, and says what kind of
//!    line each is (`Md`). The kind is kept on the transcript row, so
//!    drawing a row later needs nothing from the rows around it.
//! 2. `lines` draws one such line at a given width: word-wrapped for prose
//!    (with a hanging indent under a bullet), cut hard for code.
//!
//! Python anchor: this is `markdown-it` / `rich.markdown` cut down to the
//! dozen things a model's reply actually uses.
//!
//! Where it comes from: Claude Code and opencode both render the model's text
//! as markdown. I have not read their renderers (they sit on a markdown parser
//! and a syntax highlighter); this is built from what the replies look like.
//!
//! NAIVE, on purpose:
//! - Line-based, not a parser. No tables, no nested blocks (a code fence
//!   inside a quote), no setext headings (`===` under a title), no links
//!   `[text](url)` (shown as written), no *italics*. A reply using those still
//!   reads, as plain text, which is why a guess is not made for them.
//! - No syntax colours in code; a block is one colour on a raised ground. A
//!   highlighter (tree-sitter, syntect) is the real thing and a dependency.
//! - A "command" is what is inside a shell fence (`bash`, `sh`, `zsh`, …).
//!   A command in a sentence without backticks is not guessed at (see
//!   `inline_spans`); in backticks it is code.
//! - A file pointer is a word with a known extension, `path/to/file.rs` or
//!   `file.rs:42`. It is drawn as a link but is not clickable yet; that waits
//!   for a place to open it.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::watch::{AMBER, BLUE, DIM, FAINT, GREEN, RAISED};

/// What kind of line a message line is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Md {
    #[default]
    Text,
    /// `#` to `######`, by depth.
    Heading(u8),
    /// A list item's first line: how deep it is nested, and its marker
    /// (`•`, or `3.` for a numbered one).
    Item { level: usize, marker: String },
    Quote,
    /// The top of a code block, with its language (maybe empty). The line's
    /// text is empty.
    CodeTop(String),
    /// A line inside a code block. `shell`: the block holds commands.
    Code { shell: bool },
    Rule,
}

const SHELLS: [&str; 8] = [
    "bash",
    "sh",
    "shell",
    "zsh",
    "fish",
    "console",
    "cmd",
    "powershell",
];

/// Extensions that make a word a file pointer. A short list, so that `e.g.`
/// and `1.5` are not.
const FILE_EXTENSIONS: [&str; 30] = [
    "rs", "md", "toml", "json", "jsonl", "lock", "txt", "py", "js", "ts", "tsx", "jsx", "html",
    "css", "scss", "sh", "yml", "yaml", "go", "c", "h", "cpp", "hpp", "java", "kt", "rb", "sql",
    "xml", "ini", "log",
];

/// Say what kind of line each line of `text` is, with its markers taken off
/// (`## Title` is `Heading(2)` and `Title`). Code fences become a `CodeTop`
/// line and the lines inside; the closing fence is dropped. A fence never
/// closed runs to the end, which is what a reply cut short looks like.
pub fn classify(text: &str) -> Vec<(Md, String)> {
    let mut out = Vec::new();
    // Inside a fence: is it a shell block.
    let mut fence: Option<bool> = None;
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        let t = line.trim_start();
        if let Some(shell) = fence {
            if t.starts_with("```") {
                fence = None;
            } else {
                out.push((Md::Code { shell }, line.to_owned()));
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("```") {
            let lang = rest.trim().trim_end_matches('`').to_lowercase();
            fence = Some(SHELLS.contains(&lang.as_str()));
            out.push((Md::CodeTop(lang), String::new()));
            continue;
        }
        out.push(classify_line(line));
    }
    out
}

fn classify_line(line: &str) -> (Md, String) {
    let t = line.trim_start();
    let indent = line.len() - t.len();
    let hashes = t.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
        return (Md::Heading(hashes as u8), t[hashes..].trim().to_owned());
    }
    if t.len() >= 3 && ["-", "*", "_"].iter().any(|r| t.chars().all(|c| r.starts_with(c))) {
        return (Md::Rule, String::new());
    }
    if let Some(rest) = t.strip_prefix("> ") {
        return (Md::Quote, rest.to_owned());
    }
    for bullet in ["- ", "* ", "+ ", "• "] {
        if let Some(rest) = t.strip_prefix(bullet) {
            let item = Md::Item {
                level: indent / 2,
                marker: "•".into(),
            };
            return (item, rest.to_owned());
        }
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits)
        && (t[digits..].starts_with(". ") || t[digits..].starts_with(") "))
    {
        let item = Md::Item {
            level: indent / 2,
            marker: format!("{}.", &t[..digits]),
        };
        return (item, t[digits + 2..].to_owned());
    }
    // Prose keeps its text as it is, but its indent is the list's business.
    (Md::Text, t.to_owned())
}

/// Draw one classified line in `width` cells. More than one line when it
/// wraps; always at least one.
pub fn lines(block: &Md, text: &str, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    match block {
        Md::Text => wrapped(text, width, Style::new(), Vec::new(), 0),
        Md::Heading(depth) => {
            let style = match depth {
                1 => Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
                2 => Style::new().add_modifier(Modifier::BOLD),
                _ => Style::new().fg(DIM).add_modifier(Modifier::BOLD),
            };
            wrapped(text, width, style, Vec::new(), 0)
        }
        Md::Item { level, marker } => {
            let indent = (level * 2).min(width / 2);
            let lead = format!("{}{marker} ", " ".repeat(indent));
            let hang = lead.chars().count();
            let first = vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(format!("{marker} "), Style::new().fg(AMBER)),
            ];
            wrapped(text, width, Style::new(), first, hang)
        }
        Md::Quote => {
            let first = vec![Span::styled("▎ ", Style::new().fg(FAINT))];
            wrapped(text, width, Style::new().fg(DIM), first, 2)
        }
        Md::Rule => vec![Line::styled(
            "─".repeat(width.min(40)),
            Style::new().fg(FAINT),
        )],
        Md::CodeTop(lang) => vec![code_row(
            vec![Span::styled(format!("  {lang}"), code_style().fg(FAINT))],
            width,
        )],
        Md::Code { shell } => code_lines(text, *shell, width),
    }
}

fn code_style() -> Style {
    Style::new().bg(RAISED).fg(Color::Rgb(0xe8, 0xe0, 0xd4))
}

/// A row of a code block: the spans, padded to the full width with the
/// block's ground, so the block reads as a block.
fn code_row(mut spans: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    spans.push(Span::styled(
        " ".repeat(width.saturating_sub(used)),
        Style::new().bg(RAISED),
    ));
    Line::from(spans)
}

/// Code is never reflowed: a long line is cut at the width and goes on
/// below, indented the same. A shell line gets a `$ ` (not one the model
/// wrote already), and a `#` comment line is dim.
fn code_lines(text: &str, shell: bool, width: usize) -> Vec<Line<'static>> {
    let text = text.replace('\t', "    ");
    let comment = shell && text.trim_start().starts_with('#');
    let command = shell && !comment && !text.trim().is_empty();
    let body = text.strip_prefix("$ ").unwrap_or(&text);
    let lead = if command { "$ " } else { "  " };
    let room = width.saturating_sub(2).max(1);
    let chars: Vec<char> = body.chars().collect();
    let chunks: Vec<String> = if chars.is_empty() {
        vec![String::new()]
    } else {
        chars.chunks(room).map(|c| c.iter().collect()).collect()
    };
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let mark = if i == 0 { lead } else { "  " };
            let mark_style = if command && i == 0 {
                code_style().fg(GREEN)
            } else {
                code_style()
            };
            let body_style = if comment {
                code_style().fg(FAINT)
            } else {
                code_style()
            };
            code_row(
                vec![
                    Span::styled(mark.to_owned(), mark_style),
                    Span::styled(chunk, body_style),
                ],
                width,
            )
        })
        .collect()
}

/// One piece of a wrapped line: a space, or a word, which may be several
/// styled spans (`file.rs` and the `.` after it) that must not be split.
enum Tok {
    Space,
    Word(Vec<Span<'static>>),
}

fn word_width(word: &[Span]) -> usize {
    word.iter().map(|s| s.content.chars().count()).sum()
}

/// Word-wrap `text` (with its inline styling) into `width` cells. `first`
/// starts the first line and `hang` spaces start every later one, which is
/// how a bullet's second line sits under its first word.
fn wrapped(
    text: &str,
    width: usize,
    base: Style,
    first: Vec<Span<'static>>,
    hang: usize,
) -> Vec<Line<'static>> {
    let lead_width = word_width(&first);
    let avail = width.saturating_sub(lead_width.max(hang)).max(1);
    let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    let mut cur_w = 0;
    let mut space = false;
    for tok in tokens(text, base) {
        match tok {
            Tok::Space => space = cur_w > 0,
            Tok::Word(word) => {
                let w = word_width(&word);
                // A word wider than a whole line is cut, as chat text was.
                if w > avail {
                    for chunk in cut(word, avail) {
                        if cur_w > 0 {
                            lines.push(std::mem::take(&mut cur));
                        }
                        cur_w = word_width(&chunk);
                        cur = chunk;
                    }
                    space = false;
                    continue;
                }
                let need = w + usize::from(space);
                if cur_w > 0 && cur_w + need > avail {
                    lines.push(std::mem::take(&mut cur));
                    cur_w = 0;
                    space = false;
                }
                if space && cur_w > 0 {
                    cur.push(Span::styled(" ", base));
                    cur_w += 1;
                }
                cur.extend(word);
                cur_w += w;
                space = false;
            }
        }
    }
    lines.push(cur);
    lines
        .into_iter()
        .enumerate()
        .map(|(i, spans)| {
            let mut all = if i == 0 {
                first.clone()
            } else {
                vec![Span::raw(" ".repeat(hang))]
            };
            all.extend(spans);
            Line::from(all)
        })
        .collect()
}

/// A word cut into pieces of at most `n` cells, keeping each span's style.
fn cut(word: Vec<Span<'static>>, n: usize) -> Vec<Vec<Span<'static>>> {
    let mut out: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut w = 0;
    for span in word {
        let mut rest = span.content.to_string();
        while !rest.is_empty() {
            if w == n {
                out.push(Vec::new());
                w = 0;
            }
            let take: String = rest.chars().take(n - w).collect();
            rest = rest.chars().skip(take.chars().count()).collect();
            w += take.chars().count();
            out.last_mut().unwrap().push(Span::styled(take, span.style));
        }
    }
    out
}

/// Split into spaces and words, with the inline styling decided: `code`
/// spans, **bold**, `--flags`, and file pointers.
fn tokens(text: &str, base: Style) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut word: Vec<Span<'static>> = Vec::new();
    let flush = |word: &mut Vec<Span<'static>>, toks: &mut Vec<Tok>| {
        if !word.is_empty() {
            toks.push(Tok::Word(std::mem::take(word)));
        }
    };
    for (kind, seg) in segments(text) {
        // Alternate runs of spaces and of other characters.
        let mut run = String::new();
        let mut in_space = false;
        let chars: Vec<char> = seg.chars().chain(std::iter::once('\0')).collect();
        for (i, c) in chars.iter().enumerate() {
            let end = i == chars.len() - 1;
            let is_space = !end && c.is_whitespace();
            if end || is_space != in_space {
                if !run.is_empty() {
                    if in_space {
                        flush(&mut word, &mut toks);
                        toks.push(Tok::Space);
                    } else {
                        word.extend(style_run(&run, kind, base));
                    }
                    run.clear();
                }
                in_space = is_space;
            }
            if !end {
                run.push(*c);
            }
        }
    }
    flush(&mut word, &mut toks);
    toks
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Plain,
    Code,
    Bold,
}

/// Cut a line at its backticks and `**`: what is inside is `Code` or `Bold`.
/// An opener with no closer is plain text, so a stray backtick shows as one.
fn segments(text: &str) -> Vec<(Kind, String)> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let (open, kind) = if rest.starts_with('`') {
            ("`", Kind::Code)
        } else if rest.starts_with("**") {
            ("**", Kind::Bold)
        } else {
            let c = rest.chars().next().unwrap();
            plain.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        };
        let after = &rest[open.len()..];
        match after.find(open) {
            Some(end) if end > 0 => {
                if !plain.is_empty() {
                    out.push((Kind::Plain, std::mem::take(&mut plain)));
                }
                out.push((kind, after[..end].to_owned()));
                rest = &after[end + open.len()..];
            }
            _ => {
                plain.push_str(open);
                rest = after;
            }
        }
    }
    if !plain.is_empty() {
        out.push((Kind::Plain, plain));
    }
    out
}

fn link_style() -> Style {
    Style::new().fg(BLUE).add_modifier(Modifier::UNDERLINED)
}

/// Style one unbroken run of characters. A file pointer is a link wherever it
/// is (in backticks or not); other code is blue; `--flag` is amber.
fn style_run(run: &str, kind: Kind, base: Style) -> Vec<Span<'static>> {
    let body = match kind {
        Kind::Bold => base.add_modifier(Modifier::BOLD),
        _ => base,
    };
    // Sentence punctuation after a pointer is not part of it.
    let core_end = run
        .trim_end_matches(['.', ',', ';', ')', '"', '\'', '!', '?'])
        .len();
    let (core, tail) = run.split_at(core_end);
    if file_pointer(core) {
        let mut spans = vec![Span::styled(core.to_owned(), link_style())];
        if !tail.is_empty() {
            spans.push(Span::styled(tail.to_owned(), body));
        }
        return spans;
    }
    let style = match kind {
        Kind::Code => base.fg(BLUE),
        Kind::Plain if is_flag(run) => base.fg(AMBER),
        _ => body,
    };
    vec![Span::styled(run.to_owned(), style)]
}

fn is_flag(word: &str) -> bool {
    word.starts_with('-') && word.chars().nth(1).is_some_and(|c| c == '-' || c.is_alphabetic())
}

/// `src/tui/draft.rs`, `Cargo.toml`, `main.rs:42`, `lib.rs:10-20`: a word made
/// of path characters whose extension is a known one, with an optional line.
fn file_pointer(word: &str) -> bool {
    let path = match word.rsplit_once(':') {
        Some((p, l)) if !l.is_empty() && l.chars().all(|c| c.is_ascii_digit() || c == '-') => p,
        _ => word,
    };
    let Some((stem, ext)) = path.rsplit_once('.') else {
        return false;
    };
    FILE_EXTENSIONS.contains(&ext)
        && stem.chars().any(char::is_alphanumeric)
        && path
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    fn drawn(text: &str, width: usize) -> Vec<String> {
        let mut out = Vec::new();
        for (block, line) in classify(text) {
            out.extend(plain(&lines(&block, &line, width)));
        }
        out
    }

    #[test]
    fn each_kind_of_line_is_told_apart_and_its_markers_taken_off() {
        let got = classify(
            "# Title\ntext\n- one\n  - nested\n2. two\n> said\n---\n```rust\nlet x = 1;\n```\nafter",
        );
        let kinds: Vec<&Md> = got.iter().map(|(b, _)| b).collect();
        assert_eq!(kinds[0], &Md::Heading(1));
        assert_eq!(got[0].1, "Title");
        assert_eq!(kinds[1], &Md::Text);
        assert_eq!(
            kinds[2],
            &Md::Item { level: 0, marker: "•".into() }
        );
        assert_eq!(
            kinds[3],
            &Md::Item { level: 1, marker: "•".into() }
        );
        assert_eq!(
            kinds[4],
            &Md::Item { level: 0, marker: "2.".into() }
        );
        assert_eq!(got[4].1, "two");
        assert_eq!(kinds[5], &Md::Quote);
        assert_eq!(kinds[6], &Md::Rule);
        assert_eq!(kinds[7], &Md::CodeTop("rust".into()));
        assert_eq!(kinds[8], &Md::Code { shell: false });
        // The closing fence is gone, and the text after it is prose again.
        assert_eq!(kinds[9], &Md::Text);
        assert_eq!(got[9].1, "after");
    }

    #[test]
    fn a_bullet_wraps_under_its_first_word_and_prose_wraps_at_word_breaks() {
        let got = drawn("- one two three four five six", 14);
        assert_eq!(got, vec!["• one two", "  three four", "  five six"]);
        let got = drawn("alpha beta gamma delta", 11);
        assert_eq!(got, vec!["alpha beta", "gamma delta"]);
        // A word longer than the line is cut, and nothing is lost.
        let got = drawn("abcdefghij", 4);
        assert_eq!(got, vec!["abcd", "efgh", "ij"]);
    }

    #[test]
    fn a_shell_block_shows_each_command_with_a_prompt_and_is_never_reflowed() {
        let got = drawn("```bash\n# build\n$ cargo build --release\ncargo test\n```", 24);
        assert_eq!(got[0].trim_end(), "  bash");
        assert_eq!(got[1].trim_end(), "  # build");
        // The model's own `$ ` is not doubled.
        assert_eq!(got[2].trim_end(), "$ cargo build --release");
        assert_eq!(got[3].trim_end(), "$ cargo test");
        // Every row is the full width, so the block is a block.
        assert!(got.iter().all(|l| l.chars().count() == 24), "{got:?}");
        // A long command continues below, not wrapped at a space.
        let long = drawn("```sh\nabcdefghijklmnopqrstuvwxyz0123\n```", 12);
        assert_eq!(long[1].trim_end(), "$ abcdefghij");
        assert_eq!(long[2].trim_end(), "  klmnopqrst");
    }

    #[test]
    fn code_spans_flags_bold_and_file_pointers_each_get_their_own_style() {
        let line = lines(
            &Md::Text,
            "run `cargo test` with --quiet, see **src/tui/draft.rs:85**.",
            80,
        )
        .remove(0);
        let style_of = |text: &str| {
            line.spans
                .iter()
                .find(|s| s.content == text)
                .unwrap_or_else(|| panic!("{text}: {:?}", line.spans))
                .style
        };
        assert_eq!(style_of("cargo").fg, Some(BLUE));
        assert_eq!(style_of("test").fg, Some(BLUE));
        assert_eq!(style_of("--quiet,").fg, Some(AMBER));
        // A pointer is a link even in bold, and its closing `.` is not.
        let link = style_of("src/tui/draft.rs:85");
        assert_eq!(link.fg, Some(BLUE));
        assert!(link.add_modifier.contains(Modifier::UNDERLINED));
        assert!(!style_of(".").add_modifier.contains(Modifier::UNDERLINED));
        // Not a pointer: a version, an abbreviation, a sentence's last word.
        for not in ["1.5", "e.g.", "and/or", "Done."] {
            assert!(!file_pointer(not.trim_end_matches('.')), "{not}");
        }
        for yes in ["main.rs", "a/b/c.toml", "lib.rs:10-20", "~/x.md"] {
            assert!(file_pointer(yes), "{yes}");
        }
    }

    #[test]
    fn a_stray_backtick_or_unclosed_fence_is_shown_not_swallowed() {
        assert_eq!(drawn("a ` b", 20), vec!["a ` b"]);
        let got = drawn("```\nstill code", 20);
        assert_eq!(got.len(), 2);
        assert!(got[1].starts_with("  still code"));
    }
}
