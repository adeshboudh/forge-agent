//! The questions screen: what `ask_user` puts in front of the person.
//!
//! Several questions at once, one tab each, with options that carry a line of
//! explanation, a box for an answer of their own, and a last tab that shows
//! everything before it is sent. It owns no session and sends nothing itself:
//! `on_key` says what the screen wants (`Next`), and the app does it. The
//! answers leave as an ordinary message from the person (see
//! `forge::tools::ask_user`), so nothing here can reach the model any other way.
//!
//! NAIVE: the answer box only appends and deletes at the end (no cursor
//! inside the text), and a dismissed screen is not reopened, the person just
//! types their answer as a normal message. A real text field comes with the
//! other input boxes, if they get one.

use forge::tools::ask_user::{Answer, AskQuestion, answers_text};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

const AMBER: Color = Color::Rgb(0xf0, 0xa0, 0x4b);
const DIM: Color = Color::Rgb(0x9a, 0x8e, 0x80);
const RED: Color = Color::Rgb(0xe0, 0x6c, 0x5a);
/// Text is wrapped to this many columns, inside the overlay's 100.
const WIDTH: usize = 92;
const MAX_OTHER: usize = 2_000;

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Stay,
    /// Leave without answering.
    Close,
    /// The message that answers them.
    Send(String),
}

pub struct Form {
    questions: Vec<AskQuestion>,
    picked: Vec<Vec<bool>>,
    other: Vec<String>,
    /// `questions.len()` is the review tab.
    tab: usize,
    /// An option, or one past the last: the answer box.
    row: usize,
    notice: Option<String>,
}

impl Form {
    pub fn new(questions: Vec<AskQuestion>) -> Self {
        Self {
            picked: questions
                .iter()
                .map(|q| vec![false; q.options.len()])
                .collect(),
            other: vec![String::new(); questions.len()],
            questions,
            tab: 0,
            row: 0,
            notice: None,
        }
    }

    fn review(&self) -> bool {
        self.tab == self.questions.len()
    }

    fn other_row(&self) -> usize {
        self.questions[self.tab].options.len()
    }

    /// The last row of every question: not an answer but a way out, to talk it
    /// through with the agent in the input box. Closes the form like Esc.
    fn chat_row(&self) -> usize {
        self.other_row() + 1
    }

    fn answered(&self, i: usize) -> bool {
        self.picked[i].iter().any(|p| *p) || !self.other[i].trim().is_empty()
    }

    fn answers(&self) -> Vec<Answer> {
        (0..self.questions.len())
            .map(|i| Answer {
                picked: (0..self.picked[i].len())
                    .filter(|&j| self.picked[i][j])
                    .collect(),
                other: self.other[i].clone(),
            })
            .collect()
    }

    fn go(&mut self, tab: usize) {
        self.tab = tab;
        self.row = 0;
        self.notice = None;
    }

    /// A pasted answer goes in the box, on one line.
    pub fn paste(&mut self, text: &str) {
        if self.review() {
            return;
        }
        for c in text
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
        {
            if !c.is_control() {
                self.type_char(c);
            }
        }
    }

    fn type_char(&mut self, c: char) {
        let i = self.tab;
        if self.other[i].chars().count() >= MAX_OTHER {
            return;
        }
        self.row = self.other_row();
        // One answer: their own words replace a pick. Several: both stand.
        if !self.questions[i].multi_select {
            self.picked[i].iter_mut().for_each(|p| *p = false);
        }
        self.other[i].push(c);
    }

    fn choose(&mut self, option: usize) {
        let i = self.tab;
        if self.questions[i].multi_select {
            self.picked[i][option] = !self.picked[i][option];
        } else {
            self.picked[i].iter_mut().for_each(|p| *p = false);
            self.picked[i][option] = true;
            self.other[i].clear();
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Next {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let tabs = self.questions.len() + 1;
        match key.code {
            KeyCode::Esc => return Next::Close,
            KeyCode::Char('c') if ctrl => return Next::Close,
            KeyCode::Tab | KeyCode::Right => self.go((self.tab + 1) % tabs),
            KeyCode::BackTab | KeyCode::Left => self.go((self.tab + tabs - 1) % tabs),
            _ if self.review() => {
                if key.code == KeyCode::Enter {
                    return self.send();
                }
            }
            KeyCode::Up => self.row = (self.row + self.chat_row()) % (self.chat_row() + 1),
            KeyCode::Down => self.row = (self.row + 1) % (self.chat_row() + 1),
            KeyCode::Enter if self.row == self.chat_row() => return Next::Close,
            KeyCode::Enter if self.row < self.other_row() => {
                self.choose(self.row);
                if !self.questions[self.tab].multi_select {
                    self.go(self.tab + 1);
                }
            }
            KeyCode::Enter => self.go(self.tab + 1),
            KeyCode::Char(' ') if self.row < self.other_row() => self.choose(self.row),
            KeyCode::Char(' ') if self.row == self.chat_row() => {}
            KeyCode::Backspace => {
                self.other[self.tab].pop();
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.type_char(c);
            }
            _ => {}
        }
        Next::Stay
    }

    /// Sent only when every question has an answer; otherwise the screen goes
    /// to the first one that has none, so nothing is sent half-answered by
    /// accident.
    fn send(&mut self) -> Next {
        match (0..self.questions.len()).find(|&i| !self.answered(i)) {
            Some(first) => {
                self.go(first);
                self.notice = Some("this one still needs an answer".into());
                Next::Stay
            }
            None => Next::Send(answers_text(&self.questions, &self.answers())),
        }
    }

    /// How many rows the form takes at this width. The same for every tab of
    /// one batch (the tallest sets it), so switching tabs never moves the
    /// input box above it, and the footer stays on the last row.
    pub fn height(&self, width: usize) -> u16 {
        let tallest = (0..=self.questions.len())
            .map(|tab| self.tab_lines(tab, usize::MAX, width).0.len())
            .max()
            .unwrap_or(0);
        // The tab bar and the body. Keys and notices are not drawn here: the
        // keys are in the screen's footer (`keys`), a notice in its usual place.
        (tallest + 1) as u16
    }

    /// The form as lines of exactly `height(width)` rows, and the row to keep
    /// on screen when there is less room than that.
    pub fn lines(&self, width: usize) -> (Vec<Line<'static>>, usize) {
        let (body, focus) = self.tab_lines(self.tab, self.row, width);
        let total = self.height(width) as usize;
        let mut lines = vec![self.tab_bar()];
        lines.extend(body);
        // Pad to the tallest tab, so the box above never moves.
        while lines.len() < total {
            lines.push(Line::raw(""));
        }
        (lines, focus.map_or(0, |f| f + 1))
    }

    /// What the last key left to say (an unanswered question), once.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    fn tab_bar(&self) -> Line<'static> {
        let dim = Style::new().fg(DIM);
        let mut tabs = Vec::new();
        for (i, q) in self.questions.iter().enumerate() {
            let mark = if self.answered(i) { " ✓" } else { "" };
            let style = if i == self.tab {
                Style::new().fg(AMBER).add_modifier(Modifier::BOLD)
            } else {
                dim
            };
            tabs.push(Span::styled(
                format!(" {}{mark} ", clean(&q.header, 12)),
                style,
            ));
        }
        let style = if self.review() {
            Style::new().fg(AMBER).add_modifier(Modifier::BOLD)
        } else {
            dim
        };
        tabs.push(Span::styled(" Review ", style));
        Line::from(tabs)
    }

    /// One tab's body, with `row` as the focused row, and where that row is.
    /// Takes the tab as an argument so `height` can measure the others.
    fn tab_lines(
        &self,
        tab: usize,
        row: usize,
        width: usize,
    ) -> (Vec<Line<'static>>, Option<usize>) {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let dim = Style::new().fg(DIM);
        let wide = width.saturating_sub(4).clamp(20, WIDTH);
        let mut lines = Vec::new();
        let mut focus = None;
        if tab == self.questions.len() {
            let answers = self.answers();
            for (i, q) in self.questions.iter().enumerate() {
                if self.answered(i) {
                    let said = answers_text(std::slice::from_ref(q), &answers[i..=i]);
                    let said = said.lines().nth(1).unwrap_or("").to_owned();
                    for part in wrap(&clean(&said, 1_000), wide) {
                        lines.push(Line::raw(part));
                    }
                } else {
                    let text = format!("- {}: not answered", clean(&q.header, 12));
                    lines.push(Line::styled(text, Style::new().fg(RED)));
                }
            }
            return (lines, None);
        }
        let q = &self.questions[tab];
        for part in wrap(&clean(&q.question, 300), wide) {
            lines.push(Line::styled(part, bold));
        }
        for (j, o) in q.options.iter().enumerate() {
            let on = self.picked[tab][j];
            let mark = match (q.multi_select, on) {
                (true, true) => "[x]",
                (true, false) => "[ ]",
                (false, true) => "(•)",
                (false, false) => "( )",
            };
            let here = row == j;
            if here {
                focus = Some(lines.len());
            }
            let style = if here {
                Style::new().fg(AMBER).add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            let arrow = if here { "›" } else { " " };
            lines.push(Line::styled(
                format!("{arrow} {mark} {}", clean(&o.label, 60)),
                style,
            ));
            for part in wrap(&clean(&o.description, 200), wide.saturating_sub(6).max(10)) {
                lines.push(Line::styled(format!("      {part}"), dim));
            }
        }
        let here = row == q.options.len();
        if here {
            focus = Some(lines.len());
        }
        let text = &self.other[tab];
        let arrow = if here { "›" } else { " " };
        let shown = if text.is_empty() && !here {
            Span::styled("none of these: type your own answer", dim)
        } else {
            let cursor = if here { "▏" } else { "" };
            Span::styled(
                format!("{}{cursor}", clean(text, MAX_OTHER)),
                Style::new().fg(AMBER),
            )
        };
        lines.push(Line::from(vec![
            Span::raw(format!("{arrow} Other: ")),
            shown,
        ]));
        let here = row == q.options.len() + 1;
        if here {
            focus = Some(lines.len());
        }
        let style = if here {
            Style::new().fg(AMBER).add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        let arrow = if here { "›" } else { " " };
        lines.push(Line::styled(format!("{arrow} Chat with agent"), style));
        (lines, focus)
    }
}

/// Text from the model, made safe to draw: one line, no control characters.
fn clean(text: &str, max: usize) -> String {
    crate::render::one_line(text, max)
}

/// Greedy word wrap by characters. A word longer than the line is cut.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word = word.to_owned();
        while word.chars().count() > width {
            let head: String = word.chars().take(width).collect();
            word = word.chars().skip(width).collect();
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            out.push(head);
        }
        let joined = line.chars().count() + usize::from(!line.is_empty()) + word.chars().count();
        if joined > width && !line.is_empty() {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge::tools::ask_user::AskOption;

    fn q(header: &str, labels: &[&str], multi: bool) -> AskQuestion {
        AskQuestion {
            header: header.into(),
            question: format!("Which {header}?"),
            options: labels
                .iter()
                .map(|l| AskOption {
                    label: (*l).into(),
                    description: format!("what {l} means"),
                })
                .collect(),
            multi_select: multi,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(form: &mut Form, text: &str) {
        for c in text.chars() {
            form.on_key(key(KeyCode::Char(c)));
        }
    }

    fn two() -> Form {
        Form::new(vec![
            q("Size", &["Small", "Big"], false),
            q("Gates", &["Design", "Plan", "Final"], true),
        ])
    }

    #[test]
    fn enter_picks_one_and_moves_to_the_next_question() {
        let mut f = two();
        f.on_key(key(KeyCode::Down));
        assert_eq!(f.on_key(key(KeyCode::Enter)), Next::Stay);
        assert_eq!(f.tab, 1, "moved on");
        assert!(f.answered(0) && !f.answered(1));
        assert_eq!(f.answers()[0].picked, [1]);
    }

    #[test]
    fn several_can_be_marked_with_space_and_enter_only_moves_on() {
        let mut f = two();
        f.on_key(key(KeyCode::Tab));
        f.on_key(key(KeyCode::Char(' ')));
        f.on_key(key(KeyCode::Down));
        f.on_key(key(KeyCode::Down));
        f.on_key(key(KeyCode::Char(' ')));
        assert_eq!(f.answers()[1].picked, [0, 2]);
        f.on_key(key(KeyCode::Char(' ')));
        assert_eq!(f.answers()[1].picked, [0], "Space again unmarks");
    }

    #[test]
    fn typing_your_own_answer_replaces_a_pick_for_one_answer_but_not_for_several() {
        let mut f = two();
        f.on_key(key(KeyCode::Char(' ')));
        type_text(&mut f, "tiny");
        assert_eq!(
            (f.answers()[0].picked.len(), f.answers()[0].other.as_str()),
            (0, "tiny")
        );
        f.on_key(key(KeyCode::Backspace));
        assert_eq!(f.answers()[0].other, "tin");

        f.on_key(key(KeyCode::Tab));
        f.on_key(key(KeyCode::Char(' ')));
        type_text(&mut f, "more");
        assert_eq!(f.answers()[1].picked, [0]);
        assert_eq!(f.answers()[1].other, "more");
    }

    #[test]
    fn review_does_not_send_half_answered_and_sends_the_message_when_complete() {
        let mut f = two();
        f.on_key(key(KeyCode::Enter)); // Size: Small, on to Gates
        f.go(2);
        assert_eq!(f.on_key(key(KeyCode::Enter)), Next::Stay);
        assert_eq!(f.tab, 1, "sent back to the first unanswered one");
        assert!(f.notice.is_some());

        f.on_key(key(KeyCode::Char(' ')));
        f.go(2);
        assert_eq!(
            f.on_key(key(KeyCode::Enter)),
            Next::Send("My answers:\n- Size: Small\n- Gates: Design".into())
        );
    }

    #[test]
    fn escape_and_ctrl_c_leave_without_sending() {
        assert_eq!(two().on_key(key(KeyCode::Esc)), Next::Close);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(two().on_key(ctrl_c), Next::Close);
    }

    #[test]
    fn a_paste_goes_in_the_box_on_one_line_and_never_sends() {
        let mut f = two();
        f.paste("my own\nanswer\u{1b}[31m");
        assert_eq!(f.answers()[0].other, "my own answer[31m");
        assert_eq!(f.on_key(key(KeyCode::Enter)), Next::Stay);
    }

    fn shown(f: &Form, width: usize) -> String {
        f.lines(width)
            .0
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_form_shows_tabs_with_ticks_options_with_their_lines_and_the_box() {
        let mut f = two();
        let text = shown(&f, 100);
        assert!(
            text.contains("Size") && text.contains("Gates") && text.contains("Review"),
            "{text}"
        );
        assert!(
            !text.contains("(•)") && text.contains("( ) Small"),
            "{text}"
        );
        assert!(
            text.contains("what Small means") && text.contains("Other"),
            "{text}"
        );
        f.on_key(key(KeyCode::Enter));
        f.go(0);
        let text = shown(&f, 100);
        assert!(
            text.contains("Size ✓") && text.contains("(•) Small"),
            "{text}"
        );
        f.go(2);
        assert!(
            shown(&f, 100).contains("Gates: not answered"),
            "{}",
            shown(&f, 100)
        );
    }

    #[test]
    fn every_tab_of_a_batch_takes_the_same_rows() {
        let mut f = two();
        let height = f.height(100) as usize;
        for tab in 0..=2 {
            f.go(tab);
            assert_eq!(f.lines(100).0.len(), height, "tab {tab}");
        }
        // Typing, a notice or a pick never changes it either.
        f.go(0);
        type_text(&mut f, "own words");
        f.go(2);
        f.on_key(key(KeyCode::Enter));
        assert_eq!(f.lines(100).0.len(), height);
    }

    #[test]
    fn a_notice_goes_to_the_app_and_draws_no_row_of_its_own() {
        let mut f = two();
        f.go(2);
        let before = f.lines(100).0.len();
        f.on_key(key(KeyCode::Enter));
        assert_eq!(
            f.take_notice().as_deref(),
            Some("this one still needs an answer")
        );
        assert_eq!(f.take_notice(), None);
        assert_eq!(f.lines(100).0.len(), before);
    }

    #[test]
    fn the_last_row_of_every_question_is_chat_with_agent_and_it_closes_the_form() {
        let mut f = two();
        assert!(
            shown(&f, 100).trim_end().ends_with("Chat with agent")
                || shown(&f, 100).contains("Chat with agent")
        );
        // Past the Other row, one more, and Enter leaves without an answer.
        for _ in 0..f.chat_row() {
            assert!(matches!(f.on_key(key(KeyCode::Down)), Next::Stay));
        }
        assert!(shown(&f, 100).contains("› Chat with agent"));
        assert!(matches!(f.on_key(key(KeyCode::Enter)), Next::Close));
        assert!(!f.answered(0), "nothing was picked by leaving");
        // Down from it wraps to the first option; Up from the first goes to it.
        f.on_key(key(KeyCode::Down));
        assert_eq!(f.row, 0);
        f.on_key(key(KeyCode::Up));
        assert_eq!(f.row, f.chat_row());
    }

    #[test]
    fn no_row_explains_what_the_marks_or_the_footer_already_say() {
        let mut f = two();
        for tab in 0..=2 {
            f.go(tab);
            let text = shown(&f, 100);
            assert!(!text.contains("pick any number"), "{text}");
            assert!(!text.contains("sends these"), "{text}");
        }
    }

    #[test]
    fn a_narrower_screen_wraps_more_and_the_height_follows_the_width() {
        let f = two();
        assert!(f.height(40) >= f.height(100));
        assert_eq!(f.lines(40).0.len(), f.height(40) as usize);
    }

    #[test]
    fn model_text_cannot_put_control_codes_on_the_screen() {
        let mut bad = q("Size", &["A\u{1b}[2Jb", "B"], false);
        bad.question = "Which?\u{1b}[2J".into();
        let f = Form::new(vec![bad]);
        assert!(!shown(&f, 100).contains('\u{1b}'));
    }

    #[test]
    fn wrapping_cuts_a_long_word_and_keeps_short_ones_whole() {
        assert_eq!(wrap("aa bb cc", 5), ["aa bb", "cc"]);
        assert_eq!(wrap("abcdefgh", 3), ["abc", "def", "gh"]);
        assert!(wrap("", 10).is_empty());
    }
}
