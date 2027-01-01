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
//! - Line-based, not a parser. No nested blocks (a code fence
//!   inside a quote), no setext headings (`===` under a title), no *italics*. A
//!   reply using those still reads, as plain text, which is why a guess is not
//!   made for them.
//! - No syntax colours in code; a block is one colour on a raised ground. A
//!   highlighter (tree-sitter, syntect) is the real thing and a dependency.
//! - A "command" is what is inside a shell fence (`bash`, `sh`, `zsh`, …).
//!   A command in a sentence without backticks is not guessed at (see
//!   `inline_spans`); in backticks it is code.
//! - A file pointer is a word with a known extension, `path/to/file.rs` or
//!   `file.rs:42`. Whether the file exists is only looked up on a click.
//! - Links inside a code block are not found.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::links;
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
    /// A row of a table, its text as written. Every row knows the widths of all
    /// columns, so that it can be drawn without the rows around it.
    Row { head: bool, columns: Vec<Column> },
    /// The line under a table's header.
    RowRule { columns: Vec<Column> },
}

/// A table's column: the widest cell in it, and whether it is right-aligned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    width: usize,
    right: bool,
}

/// The cells between two columns.
const GAP: usize = 3;
/// A column is never drawn narrower than this; a table that would have to be is
/// shown as it was written.
const MIN_COLUMN: usize = 4;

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
const FILE_EXTENSIONS: [&str; 45] = [
    "rs", "md", "toml", "json", "jsonl", "lock", "txt", "py", "js", "ts", "tsx", "jsx", "html",
    "css", "scss", "sh", "yml", "yaml", "go", "c", "h", "cpp", "hpp", "java", "kt", "rb", "sql",
    "xml", "ini", "log", "mjs", "cjs", "csv", "svg", "cfg", "conf", "php", "swift", "vue", "svelte", "cs",
    "patch", "diff", "jinja", "lua",
];

/// Say what kind of line each line of `text` is, with its markers taken off
/// (`## Title` is `Heading(2)` and `Title`). Code fences become a `CodeTop`
/// line and the lines inside; the closing fence is dropped. A fence never
/// closed runs to the end, which is what a reply cut short looks like.
pub fn classify(text: &str) -> Vec<(Md, String)> {
    let mut out = Vec::new();
    // Inside a fence: is it a shell block.
    let mut fence: Option<bool> = None;
    let all: Vec<&str> = text.split('\n').map(|line| line.trim_end_matches('\r')).collect();
    let mut at = 0;
    while let Some(&line) = all.get(at) {
        if fence.is_none()
            && let Some((rows, used)) = table(&all[at..])
        {
            out.extend(rows);
            at += used;
            continue;
        }
        at += 1;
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

/// The table that `lines` starts with, and how many lines it has: a row, a row
/// of dashes with as many cells, and every row after that.
fn table(lines: &[&str]) -> Option<(Vec<(Md, String)>, usize)> {
    let (head, rule) = (lines.first()?, lines.get(1)?);
    if !head.contains('|') || !rule.contains('-') {
        return None;
    }
    let marks = cells(rule);
    let dashes = |mark: &String| {
        let inner = mark.strip_prefix(':').unwrap_or(mark);
        let inner = inner.strip_suffix(':').unwrap_or(inner);
        !inner.is_empty() && inner.chars().all(|c| c == '-')
    };
    if marks.len() != cells(head).len() || !marks.iter().all(dashes) {
        return None;
    }
    let body = lines[2..].iter().take_while(|line| line.contains('|')).count();
    let rows = || std::iter::once(head).chain(&lines[2..2 + body]);
    let mut columns: Vec<Column> =
        marks.iter().map(|m| Column { width: 1, right: m.ends_with(':') && !m.starts_with(':') }).collect();
    for row in rows() {
        for (column, cell) in columns.iter_mut().zip(cells(row)) {
            let drawn = wrapped(&cell, usize::MAX, Style::new(), Vec::new(), 0);
            column.width = column.width.max(drawn.iter().map(|line| cell_width(line)).max().unwrap_or(0));
        }
    }
    let mut out: Vec<(Md, String)> = rows()
        .enumerate()
        .map(|(n, row)| (Md::Row { head: n == 0, columns: columns.clone() }, row.trim().to_owned()))
        .collect();
    out.insert(1, (Md::RowRule { columns }, String::new()));
    Some((out, 2 + body))
}

/// The cells of a table's row. A `|` in backticks or after a `\` is text.
fn cells(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let mut out = vec![String::new()];
    let mut code = false;
    let mut chars = row.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' if chars.peek().is_some_and(|next| next.1 == '|') => {
                chars.next();
                out.last_mut().unwrap().push('|');
                continue;
            }
            // One that is never closed is a letter like any other.
            '`' => code = !code && row[at + 1..].contains('`'),
            '|' if !code => {
                out.push(String::new());
                continue;
            }
            _ => {}
        }
        out.last_mut().unwrap().push(c);
    }
    // The `|` at the end closes the last cell and starts none.
    if out.len() > 1 && out.last().is_some_and(|cell| cell.trim().is_empty()) {
        out.pop();
    }
    out.iter().map(|cell| cell.trim().to_owned()).collect()
}

/// The widths of the columns on a screen of `width` cells: the widest gives way
/// first. `None` if there is no room for the table at all.
fn fitted(columns: &[Column], width: usize) -> Option<Vec<usize>> {
    let room = width.checked_sub(GAP * columns.len().saturating_sub(1))?;
    let mut widths: Vec<usize> = columns.iter().map(|c| c.width).collect();
    let mut over = widths.iter().sum::<usize>().saturating_sub(room);
    while over > 0 {
        let widest = widths.iter_mut().max().filter(|w| **w > MIN_COLUMN)?;
        *widest -= 1;
        over -= 1;
    }
    Some(widths)
}

fn cell_width(line: &[Piece]) -> usize {
    line.iter().map(|piece| piece.span.width()).sum()
}

/// A row of a table, as tall as its tallest cell.
fn table_row(text: &str, head: bool, columns: &[Column], widths: &[usize]) -> Vec<Vec<Piece>> {
    let style = if head { Style::new().add_modifier(Modifier::BOLD) } else { Style::new() };
    let mut texts = cells(text);
    // A row may have fewer cells than the header, or more, which do not count.
    texts.resize(columns.len(), String::new());
    let drawn: Vec<Vec<Vec<Piece>>> =
        texts.iter().zip(widths).map(|(cell, &w)| wrapped(cell, w, style, Vec::new(), 0)).collect();
    let height = drawn.iter().map(Vec::len).max().unwrap_or(1);
    let line = |n: usize| {
        let mut out: Vec<Piece> = Vec::new();
        for (i, cell) in drawn.iter().enumerate() {
            let pieces = cell.get(n).cloned().unwrap_or_default();
            let pad = widths[i].saturating_sub(cell_width(&pieces));
            let (before, after) = if columns[i].right { (pad, 0) } else { (0, pad) };
            out.push(Span::raw(" ".repeat(before)).into());
            out.extend(pieces);
            if i + 1 < drawn.len() {
                out.push(Span::raw(" ".repeat(after + GAP)).into());
            }
        }
        out
    };
    (0..height).map(line).collect()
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

/// A link in a drawn line: its cells, `to` excluded, and what it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub from: u16,
    pub to: u16,
    pub target: String,
}

/// Draw one classified line in `width` cells. More than one line when it
/// wraps; always at least one.
pub fn lines(block: &Md, text: &str, width: usize) -> Vec<Line<'static>> {
    drawn(block, text, width).into_iter().map(|line| spans(line).into()).collect()
}

/// The links in each of those lines.
pub fn links(block: &Md, text: &str, width: usize) -> Vec<Vec<Link>> {
    let in_line = |line: Vec<Piece>| {
        let mut out: Vec<Link> = Vec::new();
        let mut x = 0;
        for piece in line {
            let from = x;
            x += piece.span.width() as u16;
            let Some(target) = piece.to else { continue };
            match out.last_mut() {
                // The space between two words of one link.
                Some(last) if last.target == target && from <= last.to + 1 => last.to = x,
                _ => out.push(Link { from, to: x, target }),
            }
        }
        out
    };
    drawn(block, text, width).into_iter().map(in_line).collect()
}

/// Some text in one style, and what it opens if it is (part of) a link.
#[derive(Clone)]
struct Piece {
    span: Span<'static>,
    to: Option<String>,
}

impl From<Span<'static>> for Piece {
    fn from(span: Span<'static>) -> Self {
        Self { span, to: None }
    }
}

fn spans(line: Vec<Piece>) -> Vec<Span<'static>> {
    line.into_iter().map(|piece| piece.span).collect()
}

fn drawn(block: &Md, text: &str, width: usize) -> Vec<Vec<Piece>> {
    let width = width.max(1);
    let plain = |line: Line<'static>| line.spans.into_iter().map(Piece::from).collect::<Vec<_>>();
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
        Md::Rule => vec![vec![Span::styled("─".repeat(width.min(40)), Style::new().fg(FAINT)).into()]],
        Md::CodeTop(lang) => vec![plain(code_row(
            vec![Span::styled(format!("  {lang}"), code_style().fg(FAINT))],
            width,
        ))],
        Md::Row { head, columns } => match fitted(columns, width) {
            Some(widths) => table_row(text, *head, columns, &widths),
            None => wrapped(text, width, Style::new(), Vec::new(), 0),
        },
        Md::RowRule { columns } => {
            let widths = fitted(columns, width).unwrap_or_default();
            let wide = widths.iter().sum::<usize>() + GAP * widths.len().saturating_sub(1);
            vec![vec![Span::styled("─".repeat(wide), Style::new().fg(FAINT)).into()]]
        }
        Md::Code { shell } => code_lines(text, *shell, width).into_iter().map(plain).collect(),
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
    Space(Piece),
    Word(Vec<Piece>),
}

fn word_width(word: &[Piece]) -> usize {
    word.iter().map(|p| p.span.content.chars().count()).sum()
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
) -> Vec<Vec<Piece>> {
    let first: Vec<Piece> = first.into_iter().map(Piece::from).collect();
    let lead_width = word_width(&first);
    let avail = width.saturating_sub(lead_width.max(hang)).max(1);
    let mut lines: Vec<Vec<Piece>> = Vec::new();
    let mut cur: Vec<Piece> = Vec::new();
    let mut cur_w = 0;
    let mut space: Option<Piece> = None;
    for tok in tokens(text, base) {
        match tok {
            Tok::Space(piece) => space = Some(piece).filter(|_| cur_w > 0),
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
                    space = None;
                    continue;
                }
                let need = w + usize::from(space.is_some());
                if cur_w > 0 && cur_w + need > avail {
                    lines.push(std::mem::take(&mut cur));
                    cur_w = 0;
                    space = None;
                }
                if let Some(space) = space.take() {
                    cur.push(space);
                    cur_w += 1;
                }
                cur.extend(word);
                cur_w += w;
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
                vec![Span::raw(" ".repeat(hang)).into()]
            };
            all.extend(spans);
            all
        })
        .collect()
}

/// A word cut into pieces of at most `n` cells, keeping each span's style.
fn cut(word: Vec<Piece>, n: usize) -> Vec<Vec<Piece>> {
    let mut out: Vec<Vec<Piece>> = vec![Vec::new()];
    let mut w = 0;
    for Piece { span, to } in word {
        let mut rest = span.content.to_string();
        while !rest.is_empty() {
            if w == n {
                out.push(Vec::new());
                w = 0;
            }
            let take: String = rest.chars().take(n - w).collect();
            rest = rest.chars().skip(take.chars().count()).collect();
            w += take.chars().count();
            out.last_mut().unwrap().push(Piece { span: Span::styled(take, span.style), to: to.clone() });
        }
    }
    out
}

/// Split into spaces and words, with the inline styling decided: `code`
/// spans, **bold**, `--flags`, and file pointers.
fn tokens(text: &str, base: Style) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut word: Vec<Piece> = Vec::new();
    let flush = |word: &mut Vec<Piece>, toks: &mut Vec<Tok>| {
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
                        // Inside a link's words it is part of the link.
                        toks.push(Tok::Space(match &kind {
                            Kind::Link(to) => Piece { span: Span::styled(" ", link_style()), to: Some(to.clone()) },
                            _ => Span::styled(" ", base).into(),
                        }));
                    } else {
                        word.extend(style_run(&run, &kind, base));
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

#[derive(Clone, PartialEq)]
enum Kind {
    Plain,
    Code,
    Bold,
    /// `[text](target)`.
    Link(String),
}

/// Cut a line at its backticks and `**`: what is inside is `Code` or `Bold`.
/// An opener with no closer is plain text, so a stray backtick shows as one.
fn segments(text: &str) -> Vec<(Kind, String)> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some((words, target, after)) = link(rest) {
            if !plain.is_empty() {
                out.push((Kind::Plain, std::mem::take(&mut plain)));
            }
            // Where it leads, unless the words are that already: the model may
            // repeat a link from a page that lies about it.
            let host = links::host(target).filter(|_| links::is_web(target));
            let host = host.filter(|h| !(links::is_web(&words) && links::host(&words) == Some(h)));
            out.push((Kind::Link(target.to_owned()), words));
            if let Some(host) = host {
                out.push((Kind::Plain, format!(" ({host})")));
            }
            rest = after;
            continue;
        }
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

/// `[words](target)` at the start of `text`: the words without their own marks,
/// the target, and what comes after. Only for what a click can open.
fn link(text: &str) -> Option<(String, &str, &str)> {
    let (words, rest) = text.strip_prefix('[')?.split_once("](")?;
    if words.trim().is_empty() || words.contains(['[', ']']) {
        return None;
    }
    // An address may have brackets of its own.
    let mut depth = 1;
    let end = rest.find(|c| {
        depth += i32::from(c == '(') - i32::from(c == ')');
        depth == 0
    })?;
    let (inside, after) = (rest[..end].trim(), &rest[end + 1..]);
    let target = match inside.strip_prefix('<').and_then(|t| t.strip_suffix('>')) {
        Some(target) => target,
        // After a space: the title.
        None => inside.split_whitespace().next()?,
    };
    let (path, _) = links::split_line(target.strip_prefix("file://").unwrap_or(target));
    let opens = links::is_web(target) || !path.is_empty() && !path.starts_with('#') && !path.contains(':');
    (opens && !target.contains(char::is_control)).then(|| (words.replace(['`', '*'], ""), target, after))
}

fn link_style() -> Style {
    Style::new().fg(BLUE).add_modifier(Modifier::UNDERLINED)
}

/// Style one unbroken run of characters. A file pointer is a link wherever it
/// is (in backticks or not); other code is blue; `--flag` is amber.
fn style_run(run: &str, kind: &Kind, base: Style) -> Vec<Piece> {
    if let Kind::Link(target) = kind {
        return vec![Piece { span: Span::styled(run.to_owned(), link_style()), to: Some(target.clone()) }];
    }
    let body = match kind {
        Kind::Bold => base.add_modifier(Modifier::BOLD),
        _ => base,
    };
    // Sentence punctuation after a pointer is not part of it.
    let (lead, rest) = run.split_at(run.len() - run.trim_start_matches(['(', '"', '\'', '<', '[']).len());
    let mut core = rest;
    loop {
        let shorter = core.trim_end_matches(['.', ',', ';', ':', '"', '\'', '!', '?', '>', ']', '*']);
        // A `)` that was opened inside an address belongs to it.
        let closes = shorter.ends_with(')') && shorter.matches(')').count() > shorter.matches('(').count();
        let shorter = if closes { &shorter[..shorter.len() - 1] } else { shorter };
        if shorter.len() == core.len() {
            break;
        }
        core = shorter;
    }
    if file_pointer(core) || links::is_web(core) {
        let plain = |text: &str| (!text.is_empty()).then(|| Span::styled(text.to_owned(), body).into());
        let link = Piece { span: Span::styled(core.to_owned(), link_style()), to: Some(core.to_owned()) };
        let tail = plain(&rest[core.len()..]);
        return plain(lead).into_iter().chain([link]).chain(tail).collect();
    }
    let style = match kind {
        Kind::Code => base.fg(BLUE),
        Kind::Plain if is_flag(run) => base.fg(AMBER),
        _ => body,
    };
    vec![Span::styled(run.to_owned(), style).into()]
}

fn is_flag(word: &str) -> bool {
    word.starts_with('-') && word.chars().nth(1).is_some_and(|c| c == '-' || c.is_alphabetic())
}

/// `src/tui/draft.rs`, `Cargo.toml`, `main.rs:42`, `lib.rs:10-20`: a word made
/// of path characters whose extension is a known one, with an optional line.
fn file_pointer(word: &str) -> bool {
    let (path, _) = links::split_line(word);
    let Some((stem, ext)) = path.rsplit_once('.') else {
        return false;
    };
    FILE_EXTENSIONS.contains(&ext)
        && stem.chars().any(char::is_alphanumeric)
        && path
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~' | '@' | '+'))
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
    fn links_are_where_they_are_drawn_and_say_where_they_lead() {
        let at = |text: &str, width: usize| -> Vec<(String, String)> {
            let (block, text) = classify(text).remove(0);
            let drawn = plain(&lines(&block, &text, width));
            let links = links(&block, &text, width);
            assert_eq!(drawn.len(), links.len());
            let cells = |line: &str, l: &Link| {
                line.chars().skip(l.from as usize).take((l.to - l.from) as usize).collect::<String>()
            };
            let all = drawn.iter().zip(&links);
            all.flat_map(|(d, l)| l.iter().map(|l| (cells(d, l), l.target.clone()))).collect()
        };
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(
            at("- see (`src/main.rs:42`), or https://a.test/x_(y).", 80),
            [pair("src/main.rs:42", "src/main.rs:42"), pair("https://a.test/x_(y)", "https://a.test/x_(y)")]
        );
        assert_eq!(at("[the `big` guide](https://a.test/g \"T\") is", 80), [pair("the big guide", "https://a.test/g")]);
        assert_eq!(at("[here](<my notes/a b>)", 80), [pair("here", "my notes/a b")]);
        // Cut over two lines, each part opens all of it.
        let long = "https://a.test/0123456789";
        assert_eq!(at(long, 15), [pair("https://a.test/", long), pair("0123456789", long)]);
        for not in ["[x](javascript:alert(1))", "[x](#top)", "[ ] (todo)", "arr[0](x", "https://"] {
            assert!(at(not, 80).is_empty(), "{not}");
        }
        // The words cannot hide the host.
        assert_eq!(drawn("[https://good.test](https://evil.test/a)!", 80), ["https://good.test (evil.test)!"]);
        assert_eq!(drawn("[https://a.test/b](https://a.test/b)", 80), ["https://a.test/b"]);
    }

    #[test]
    fn a_table_has_straight_columns_and_wraps_its_cells_when_there_is_no_room() {
        let text = "before\n| File | Lines |\n|:-----|------:|\n| `src/a.rs` | 12 |\n| a \\| `b|c` | 3 | extra |\n| short |\n\nafter";
        let got: Vec<String> = drawn(text, 60).iter().map(|l| l.trim_end().to_owned()).collect();
        assert_eq!(
            got,
            [
                "before",
                "File       Lines",
                "────────────────",
                "src/a.rs      12",
                "a | b|c        3",
                "short",
                "",
                "after",
            ]
        );
        let narrow = drawn("| Name | What it does |\n|---|---|\n| a | one two three four |", 18);
        assert!(narrow.len() > 3 && narrow.iter().all(|l| l.chars().count() <= 18), "{narrow:?}");
        // The links stay where they are drawn.
        let (block, row) = classify("| x | y |\n|---|---|\n| ab | see src/a.rs |").remove(2);
        assert_eq!(links(&block, &row, 40)[0], [Link { from: 9, to: 17, target: "src/a.rs".into() }]);
        // No table: no dashes under it, other numbers of cells, or inside code.
        for not in ["a | b\nc | d", "a | b\n---", "```\n| a |\n|---|\n```"] {
            assert!(classify(not).iter().all(|(b, _)| !matches!(b, Md::Row { .. })), "{not}");
        }
        // No room for even the narrowest columns: as it was written.
        assert!(drawn("| a | b | c |\n|---|---|---|\n| aaaaaa | bbbbbb | cccccc |", 10).concat().contains('|'));
    }

    #[test]
    fn the_words_of_a_link_are_underlined_without_gaps() {
        let line = lines(&Md::Text, "see [the big guide](https://a.test) now", 80).remove(0);
        let under: String = line.spans.iter().filter(|s| s.style.add_modifier.contains(Modifier::UNDERLINED)).map(|s| s.content.as_ref()).collect();
        assert_eq!(under, "the big guide");
    }

    #[test]
    fn a_stray_backtick_or_unclosed_fence_is_shown_not_swallowed() {
        assert_eq!(drawn("a ` b", 20), vec!["a ` b"]);
        let got = drawn("```\nstill code", 20);
        assert_eq!(got.len(), 2);
        assert!(got[1].starts_with("  still code"));
    }
}
