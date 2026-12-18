//! `forge tui`: type a task, watch the agent do it, answer its questions.
//!
//! It starts the agent the same way `forge --detach` does (a worker process)
//! and then watches that session: it is a viewer and a remote control, never
//! the agent. It reads the session's log and, when asked, sends an approval or
//! a cancel over the control socket. Closing it changes nothing about the run
//! (the CLI is not the agent, ARCHITECTURE.md section 16); `forge attach <id>`
//! or `forge tui --session <id>` picks it up again.
//!
//! The fleet list and the CPU/RAM bar were deleted when the workspace
//! experiment was parked: one screen, one agent. `forge ps` still lists
//! sessions as text.
//!
//! The loop is blocking, not async: the work is reading files and waiting for
//! a key, and `event::poll` already waits with a timeout. The one async call,
//! sending a request to a session, goes through the runtime's `Handle`; that
//! is why `run` must be called from `spawn_blocking`, not from the runtime's
//! own thread (which `block_on` would deadlock).

mod accounts;
mod changes;
mod commands;
mod config;
mod draft;
mod metrics;
mod status;
mod watch;
mod workspace;

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use forge::session::control::{Reply, Request, ask, send};
use forge::session::state::session_state;
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use ratatui::layout::{Alignment, Constraint, Layout, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use tokio::runtime::Handle;

use commands::{Cmd, Command};
use draft::Draft;
use metrics::{Reading, Sampler};
use status::{Level, Note};
use watch::{Action, Watch};

/// How often the session list, the session's state and the load are re-read.
/// NAIVE: `list` reads every log in full each time. A session index, or
/// watching the files for changes, replaces this when the list gets long.
/// Two presses of Ctrl+C (or Ctrl+K) count as one request when this close.
const CHORD_WINDOW: Duration = Duration::from_secs(3);
/// The most rows of message the start box grows to.
const INPUT_ROWS: usize = 8;
const REFRESH: Duration = Duration::from_secs(1);
/// How often a watched session's log is followed. Matches `forge attach`.
const FOLLOW: Duration = Duration::from_millis(100);
/// A session that does not answer must not freeze the screen.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
/// How often a watched session is asked for its terminals' output. A poll
/// and not a held-open stream: see docs/notes/pty-pane.md.
const TERMS: Duration = Duration::from_millis(250);
/// A question this slow is a session in trouble; a short wait keeps the keys
/// responsive, and a failure backs the polling off.
const ASK_TIMEOUT: Duration = Duration::from_millis(500);
const TERMS_BACKOFF: Duration = Duration::from_secs(2);

/// `init` switches to the alternate screen and raw mode, and installs a panic
/// hook that undoes both, so a crash does not leave the shell unusable.
///
/// What to show first: an existing session (`session`), a new one for
/// `prompt`, or an empty input line. `worker_args` are the model, mode and
/// other options a new session is started with, minus the prompt. Returns the
/// id of the session that was on screen last, so the caller can say how to
/// get back to it.
pub fn run(
    sessions: &Path,
    runtime: Handle,
    worker_args: Vec<String>,
    session: Option<String>,
    prompt: Option<String>,
) -> io::Result<Option<String>> {
    let mut app = App::new(sessions, runtime, worker_args);
    // Opened before the terminal is taken over, so an error prints normally.
    if let Some(id) = session {
        app.open(&id).map_err(io::Error::other)?;
    } else if let Some(prompt) = prompt {
        app.start(prompt).map_err(io::Error::other)?;
    }
    let mut terminal = ratatui::init();
    // Without this a pasted line break arrives as an Enter keypress and sends
    // the message half-pasted. With it the terminal wraps a paste in markers
    // and it comes as one `Event::Paste`.
    let _ = ratatui::crossterm::execute!(io::stdout(), EnableBracketedPaste);
    let result = event_loop(&mut terminal, &mut app);
    let _ = ratatui::crossterm::execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result.map(|()| app.last)
}

enum Screen {
    /// The first screen: one line to say what the agent should do.
    Start {
        draft: Draft,
        notice: Option<String>,
    },
    Watch(Box<Watch>),
}

#[derive(PartialEq, Eq, Debug)]
enum Flow {
    Continue,
    Quit,
}

struct App {
    sessions: PathBuf,
    runtime: Handle,
    /// What a new session's worker is started with, minus the prompt.
    worker_args: Vec<String>,
    screen: Screen,
    /// The session most recently on screen, for the hint printed on exit.
    last: Option<String>,
    reading: Reading,
    /// The last few CPU percentages, for the footer sparkline.
    cpu_history: Vec<u8>,
    /// The directory the agent will work in, by name, for the start screen.
    /// Where forge was started, `~/…` style, for the opening banner.
    cwd_path: String,
    /// When Esc was last pressed on the start screen.
    start_esc: Option<Instant>,
    /// When Ctrl+C / Ctrl+K was last pressed once. The second press within
    /// `CHORD_WINDOW` is the real one; the first only warns.
    quit_armed: Option<Instant>,
    kill_armed: Option<Instant>,
    /// Branch and directory for the start screen's header, read on the
    /// refresh timer. `None` when turned off in /config.
    start_place: Option<workspace::Place>,
    /// What the start screen says is in use: the chosen model, read from the
    /// selection file when the readings refresh, not on every frame.
    start_model: Option<String>,
    sampler: Sampler,
    next_refresh: Instant,
    next_terms: Instant,
    /// Which row of the `/` popup is highlighted.
    cmd_sel: usize,
    /// How the current notice looks: green for done, red for failed.
    level: Level,
    /// For animation: frames come from how long the TUI has been up.
    started: Instant,
    accounts: accounts::Accounts,
    /// A full-screen-ish list on top of everything (`/help`, `/sessions`).
    overlay: Option<Overlay>,
}

enum Overlay {
    Help,
    /// (id, one line about it); Enter opens the highlighted one.
    Sessions {
        items: Vec<(String, String)>,
        sel: usize,
    },
    /// `/connect` and `/model`; may hold a key, so nothing here is `Debug`.
    Account(Box<accounts::Flow>),
    /// `/config`.
    Config(Box<config::Config>),
}

impl App {
    fn new(sessions: &Path, runtime: Handle, worker_args: Vec<String>) -> Self {
        Self {
            sessions: sessions.to_owned(),
            runtime: runtime.clone(),
            worker_args,
            screen: Screen::Start {
                draft: Draft::default(),
                notice: None,
            },
            last: None,
            reading: Reading::default(),
            cpu_history: Vec::new(),
            start_place: None,
            start_esc: None,
            quit_armed: None,
            kill_armed: None,
            cwd_path: std::env::current_dir()
                .ok()
                .map(|d| workspace::tidy(&d, forge::platform::home_dir().as_deref()))
                .unwrap_or_else(|| "?".into()),
            start_model: chosen_model(sessions.parent().unwrap_or(sessions)),
            sampler: Sampler::default(),
            next_refresh: Instant::now(),
            next_terms: Instant::now(),
            cmd_sel: 0,
            level: Level::Info,
            started: Instant::now(),
            // `sessions` is `<forge dir>/sessions`; keys and the chosen model
            // live next to it.
            accounts: accounts::Accounts {
                dir: sessions.parent().unwrap_or(sessions).to_owned(),
                env: std::sync::Arc::new(|name| std::env::var(name).ok()),
                net: std::sync::Arc::new(accounts::LiveNet),
                runtime: runtime.clone(),
            },
            overlay: None,
        }
    }

    fn draft(&self) -> &str {
        match &self.screen {
            Screen::Start { draft, .. } => draft.raw(),
            Screen::Watch(watch) => watch.draft_text(),
        }
    }

    fn set_draft(&mut self, text: String) {
        match &mut self.screen {
            Screen::Start { draft, .. } => draft.set(text),
            Screen::Watch(watch) => watch.set_draft(text),
        }
    }

    /// An error unless said otherwise.
    fn notify(&mut self, text: String) {
        self.notify_with(text, Level::Bad);
    }

    fn notify_with(&mut self, text: String, level: Level) {
        self.level = level;
        match &mut self.screen {
            Screen::Start { notice, .. } => *notice = Some(text),
            Screen::Watch(watch) => watch.notice = Some(text),
        }
    }

    /// The popup shows while a command is being typed. Not while a question
    /// is open (the dialog owns that spot, and a reason for denying may start
    /// with a slash) or while typing into a terminal.
    fn popup(&self) -> Option<Vec<&'static Command>> {
        let in_session = match &self.screen {
            Screen::Watch(w) if w.has_question() || w.typing_to_terminal() => return None,
            Screen::Watch(_) => true,
            Screen::Start { .. } => false,
        };
        commands::query(self.draft()).map(|q| commands::matching(q, in_session))
    }

    /// Watch an existing session.
    fn open(&mut self, id: &str) -> Result<(), String> {
        let watch = Watch::new(&self.sessions, id).map_err(|e| e.to_string())?;
        self.last = Some(id.to_owned());
        self.screen = Screen::Watch(Box::new(watch));
        Ok(())
    }

    /// Start the agent on `prompt` in its own process, then watch it.
    /// NAIVE: this blocks the screen until the worker's socket answers
    /// (normally well under a second, at most `detach`'s 15 s timeout). A
    /// "starting..." state with the wait on a task replaces it if that ever
    /// shows.
    fn start(&mut self, prompt: String) -> Result<(), String> {
        let id = crate::new_session_id();
        let args = self.worker_args.clone();
        self.runtime.block_on(crate::detach::start(
            &self.sessions,
            &id,
            &args,
            Some(&prompt),
        ))?;
        self.open(&id)
    }

    /// Everything that happens without a key: follow the log, and once a
    /// second re-read the list (or the watched session's state) and the load.
    fn tick(&mut self) {
        // A warning nobody answered goes away with the window it was about.
        let stale = |at: Option<Instant>| at.is_some_and(|at| at.elapsed() >= CHORD_WINDOW);
        if stale(self.quit_armed) || stale(self.kill_armed) {
            self.disarm();
        }
        if let Screen::Watch(watch) = &mut self.screen
            && let Err(error) = watch.poll()
        {
            watch.notice = Some(error.to_string());
            self.level = Level::Bad;
        }
        if let Some(Overlay::Account(_)) = &self.overlay
            && let Some(Overlay::Account(flow)) = self.overlay.take()
        {
            self.account_next(self.accounts.poll(*flow));
        }
        self.poll_terminals();
        if Instant::now() < self.next_refresh {
            return;
        }
        self.next_refresh = Instant::now() + REFRESH;
        self.reading = self.sampler.sample();
        if let Some(cpu) = self.reading.cpu_percent {
            if self.cpu_history.len() == metrics::HISTORY {
                self.cpu_history.remove(0);
            }
            self.cpu_history.push(cpu);
        }
        self.start_model = chosen_model(&self.accounts.dir);
        // Read again every second, not once: the agent can switch branches,
        // and a toggle in /config (or an edit of settings.json) applies live.
        let show =
            forge::providers::selection::Selection::in_dir(&self.accounts.dir).show_workspace();
        let home = forge::platform::home_dir();
        self.start_place = show
            .then(|| std::env::current_dir().ok())
            .flatten()
            .map(|cwd| workspace::place(&cwd, home.as_deref()));
        if let Screen::Watch(watch) = &mut self.screen {
            watch.spaced = forge::providers::selection::Selection::in_dir(&self.accounts.dir)
                .message_spacing();
            watch.state = session_state(&self.sessions, &watch.id).ok();
            watch.place = show
                .then(|| {
                    watch
                        .cwd()
                        .map(|c| workspace::place(Path::new(c), home.as_deref()))
                })
                .flatten();
        }
    }

    /// Ask the watched session for its terminals and what they printed. A
    /// failure keeps what is on screen (a session that has just ended still
    /// shows its last output) and tries again later, not at once.
    fn poll_terminals(&mut self) {
        let Screen::Watch(watch) = &mut self.screen else {
            return;
        };
        if Instant::now() < self.next_terms {
            return;
        }
        self.next_terms = Instant::now() + TERMS;
        let (sessions, runtime, id) = (&self.sessions, &self.runtime, watch.id.clone());
        let ask_one = |request: Request| {
            runtime.block_on(async {
                tokio::time::timeout(ASK_TIMEOUT, ask(sessions, &id, &request)).await
            })
        };
        match ask_one(Request::Terminals) {
            Ok(Ok(Reply::Terminals { list })) => watch.terminals_listed(list),
            _ => {
                self.next_terms = Instant::now() + TERMS_BACKOFF;
                return;
            }
        }
        for terminal in watch.terminal_ids() {
            match ask_one(Request::ReadTerminal { id: terminal }) {
                Ok(Ok(Reply::Read { read })) => watch.terminal_read(terminal, read),
                _ => {
                    self.next_terms = Instant::now() + TERMS_BACKOFF;
                    return;
                }
            }
        }
    }

    /// How long the loop may sleep waiting for a key.
    fn wait(&self) -> Duration {
        let until_refresh = self.next_refresh.saturating_duration_since(Instant::now());
        match self.screen {
            Screen::Start { .. } => until_refresh,
            Screen::Watch(_) => until_refresh.min(FOLLOW),
        }
    }

    fn draw(&self, frame: &mut Frame) {
        let [body, bar] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(frame.area());
        let found = self.popup();
        let popup = found.as_deref().map(|f| (f, self.cmd_sel));
        let keys: &[(&str, &str)] = match &self.screen {
            Screen::Start { draft, notice } => {
                self.draw_start(frame, body, draft, notice.as_deref(), popup);
                if popup.is_some() {
                    &[
                        ("↑↓", "pick"),
                        ("Tab", "complete"),
                        ("Enter", "run"),
                        ("Esc", "close"),
                    ]
                } else {
                    &[
                        ("Enter", "start"),
                        ("/", "commands"),
                        ("Esc Esc", "clear"),
                        ("Ctrl+C ×2", "quit"),
                        ("Ctrl+K ×2", "kill"),
                    ]
                }
            }
            Screen::Watch(watch) => {
                let look = watch::Look {
                    reading: &self.reading,
                    level: self.level,
                    // About 12 frames a second: fast enough to read as motion.
                    tick: (self.started.elapsed().as_millis() / 80) as u64,
                };
                watch::draw(frame, body, watch, &look, popup);
                if popup.is_some() {
                    &[
                        ("↑↓", "pick"),
                        ("Tab", "complete"),
                        ("Enter", "run"),
                        ("Esc", "close"),
                    ]
                } else if watch.typing_to_terminal() {
                    &[
                        ("Enter", "send line"),
                        ("Ctrl-C", "interrupt"),
                        ("Esc", "stop typing"),
                        ("F4", "cancel session"),
                    ]
                } else if watch.has_question() {
                    &[
                        ("Enter", "allow"),
                        ("Esc", "deny"),
                        ("Alt ↑↓", "pick file"),
                        ("F4", "cancel run"),
                        ("Ctrl+C ×2", "quit"),
                        ("Ctrl+K ×2", "kill"),
                    ]
                } else if watch.has_terminals() {
                    &[
                        ("Enter", "send"),
                        ("Tab", "next pty"),
                        ("F2", "zoom pty"),
                        ("F3", "type to pty"),
                        ("Esc", "interrupt"),
                        ("Ctrl+C ×2", "quit"),
                        ("Ctrl+K ×2", "kill"),
                    ]
                } else if watch.diff_open() {
                    &[
                        ("Enter", "send"),
                        ("Alt ↑↓", "pick file"),
                        ("Alt [ ]", "hunk"),
                        ("Alt ←→", "panel width"),
                        ("PgUp PgDn", "scroll diff"),
                        ("Esc", "close diff"),
                        ("Ctrl+C ×2", "quit"),
                        ("Ctrl+K ×2", "kill"),
                    ]
                } else if watch.has_changes() {
                    &[
                        ("Enter", "send"),
                        ("↑↓", "scroll"),
                        ("Alt ↑↓", "show diff"),
                        ("Esc", "interrupt"),
                        ("Ctrl+C ×2", "quit"),
                        ("Ctrl+K ×2", "kill"),
                    ]
                } else {
                    &[
                        ("Enter", "send"),
                        ("↑↓", "scroll"),
                        ("Esc", "interrupt"),
                        ("Esc Esc", "clear"),
                        ("Ctrl+C ×2", "quit"),
                        ("Ctrl+K ×2", "kill"),
                    ]
                }
            }
        };
        status::draw(
            frame,
            bar,
            keys,
            Some(status::Telemetry {
                reading: &self.reading,
                history: &self.cpu_history,
            }),
        );
        if let Some(overlay) = &self.overlay {
            draw_overlay(frame, body, overlay, &self.accounts);
        }
    }

    /// The start screen's header, as the watch screen's: the name, whether a
    /// model is chosen, and on the right where the agent will work.
    /// Only where the agent works, at the right edge, as on the watch screen.
    /// Whether a model is connected is said by the model line below, so there
    /// is nothing for a left side to say.
    fn draw_start_header(&self, frame: &mut Frame, area: Rect) {
        let dim = Style::new().fg(Color::Rgb(0x9a, 0x8e, 0x80));
        if let Some(place) = &self.start_place {
            let mut spans = Vec::new();
            if let Some(branch) = &place.branch {
                spans.push(Span::styled(
                    "git ",
                    Style::new().fg(Color::Rgb(0x7f, 0xb0, 0xd6)),
                ));
                spans.push(Span::raw(watch_clean(branch)));
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled("pwd ", dim));
            spans.push(Span::raw(watch_clean(&place.dir)));
            spans.push(Span::raw(" "));
            frame.render_widget(
                Paragraph::new(Line::from(spans)).alignment(Alignment::Right),
                area,
            );
        }
    }

    /// The start screen's input: a raised box with a header line (session,
    /// directory, how much is typed) over the prompt line, and a block cursor
    /// that is always drawn. Line breaks from a paste show as `↵`: the box is
    /// one row, so a long or multi-line prompt shows its end.
    ///
    /// NAIVE: one row, scrolled sideways, as before. The mock's box grows with
    /// the text; that needs wrapping, a taller layout and up/down keys.
    fn draw_prompt(&self, frame: &mut Frame, area: Rect, draft: &Draft) {
        let amber = Color::Rgb(0xf0, 0xa0, 0x4b);
        let dim = Style::new().fg(Color::Rgb(0x9a, 0x8e, 0x80));
        let ink = Color::Rgb(0xe8, 0xe0, 0xd4);
        let block = Block::bordered()
            .style(Style::new().bg(watch::RAISED))
            .border_style(Style::new().fg(amber));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let (head, line) = if inner.height >= 2 {
            (
                Some(Rect { height: 1, ..inner }),
                Rect {
                    y: inner.y + 1,
                    height: inner.height - 1,
                    ..inner
                },
            )
        } else {
            (None, inner)
        };
        if let Some(head) = head {
            let bar = Style::new().bg(Color::Rgb(0x24, 0x1f, 0x1b));
            let (count, lines) = draft.size();
            let size = if lines > 1 {
                format!("{count} chars · {lines} lines ")
            } else {
                format!("{count} chars ")
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(" session: ", dim),
                    Span::styled("new", Style::new().fg(ink)),
                ]))
                .style(bar),
                head,
            );
            frame.render_widget(
                Paragraph::new(Span::styled(size, dim)).alignment(Alignment::Right),
                head,
            );
        }
        let base = Style::new().bg(watch::RAISED);
        let mut rows = draft.lines(
            (line.width as usize).saturating_sub(3),
            INPUT_ROWS,
            base,
            Span::styled(" › ", base.fg(amber)),
        );
        if draft.is_empty()
            && let Some(first) = rows.first_mut()
        {
            first.spans.push(Span::styled(
                " what should the agent do?",
                Style::new()
                    .fg(Color::Rgb(0x6f, 0x65, 0x5a))
                    .bg(watch::RAISED),
            ));
        }
        frame.render_widget(Paragraph::new(rows), line);
    }

    /// The first screen: a title, one input line, and the machine's load on
    /// the right like every other screen.
    fn draw_start(
        &self,
        frame: &mut Frame,
        area: Rect,
        draft: &Draft,
        notice: Option<&str>,
        popup: Option<(&[&Command], usize)>,
    ) {
        let amber = Color::Rgb(0xf0, 0xa0, 0x4b);
        let dim = Style::new().fg(Color::Rgb(0x9a, 0x8e, 0x80));
        let area = if area.height >= 10 {
            let [bar, rest] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
            self.draw_start_header(frame, bar);
            rest
        } else {
            area
        };
        let side_w = if area.width >= 100 { 38 } else { 0 };
        // No sidebar to hold the figures: one line above the box, as on the
        // watch screen, so the start screen is never without them.
        let area = if side_w == 0 && area.height >= 8 {
            let [strip, rest] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
            frame.render_widget(
                Paragraph::new(watch::figures_line(
                    Some(self.start_model()),
                    "--",
                    "$0.0000",
                    &self.reading,
                    strip.width,
                )),
                strip,
            );
            rest
        } else {
            area
        };
        let [main, side] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(side_w)]).areas(area);
        // Laid out like the working screen: what is said at the top (the logo
        // and where we are, as Claude Code opens a chat), the input at the
        // bottom. NAIVE: this is still its own screen with no session behind
        // it; the first message starts one and the watch screen takes over.
        let hint_h = 1;
        // The box grows with what is typed, up to INPUT_ROWS, and has its
        // header line only where there is room for one.
        let tall = main.height >= 14;
        let typed = if tall {
            draft.height((main.width as usize).saturating_sub(5), INPUT_ROWS)
        } else {
            1
        } as u16;
        let input_h =
            (typed + if tall { 3 } else { 2 }).min(main.height.saturating_sub(hint_h + 4).max(3));
        let [top, _, input, hint] = Layout::vertical([
            Constraint::Length(5.min(main.height.saturating_sub(input_h + hint_h))),
            Constraint::Fill(1),
            Constraint::Length(input_h),
            Constraint::Length(hint_h),
        ])
        .areas(main);
        let width = main.width;
        let centred = |r: Rect| Rect {
            x: r.x,
            width: width.min(r.width),
            ..r
        };
        if top.height >= 4 {
            let rows = forge::brand::glyph();
            let spark = Style::new().fg(Color::Rgb(0xff, 0xb3, 0x47));
            let anvil = Style::new().fg(amber);
            let [art, text] =
                Layout::horizontal([Constraint::Length(9), Constraint::Min(0)]).areas(top);
            let lines: Vec<Line> = rows
                .iter()
                .enumerate()
                .map(|(i, r)| Line::styled(format!(" {r}"), if i == 0 { spark } else { anvil }))
                .collect();
            frame.render_widget(Paragraph::new(lines), art);
            // One row lower than the logo's top: the spark sits alone above
            // them, and the three lines read beside the anvil.
            let text = Rect {
                y: text.y + 1,
                height: text.height.saturating_sub(1),
                ..text
            };
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(vec![
                        Span::styled("forge", Style::new().fg(amber).add_modifier(Modifier::BOLD)),
                        Span::styled(format!(" v{}", env!("CARGO_PKG_VERSION")), dim),
                    ]),
                    Line::from(vec![
                        Span::styled("model ", dim),
                        Span::raw(self.start_model().to_owned()),
                    ]),
                    Line::from(Span::styled(self.cwd_path.clone(), dim)),
                ]),
                text,
            );
        }
        self.draw_prompt(frame, centred(input), draft);
        if let Some((found, selected)) = popup {
            commands::draw_popup(frame, main, centred(input), found, selected);
        }
        if let Some(notice) = notice {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    watch_clean(notice),
                    Style::new().fg(self.level.color()),
                )),
                centred(hint),
            );
        }
        if side_w > 0 {
            let cpu = self
                .reading
                .cpu_percent
                .map_or("--".to_owned(), |p| format!("{p}%"));
            let ram = self
                .reading
                .ram
                .map_or("--".to_owned(), metrics::format_ram);
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(vec![
                        Span::styled("model ", dim),
                        Span::raw(self.start_model().to_owned()),
                    ]),
                    // Nothing has run: there is no context in use and nothing spent.
                    Line::from(vec![Span::styled("ctx ", dim), Span::raw("--")]),
                    Line::from(vec![Span::styled("cost ", dim), Span::raw("$0.0000")]),
                    Line::from(vec![
                        Span::styled("cpu ", dim),
                        Span::raw(cpu),
                        Span::styled(" · ram ", dim),
                        Span::raw(ram),
                    ]),
                ])
                .block(
                    Block::new()
                        .borders(ratatui::widgets::Borders::LEFT)
                        .border_style(Style::new().fg(Color::Rgb(0x6f, 0x65, 0x5a)))
                        .padding(ratatui::widgets::Padding::horizontal(1)),
                ),
                side,
            );
        }
    }

    /// The model a new session will use, or how to get one.
    fn start_model(&self) -> &str {
        self.start_model
            .as_deref()
            .unwrap_or("not connected: /connect")
    }

    /// Leaving and killing take two presses, so a stray key cannot do either.
    /// Ctrl+C leaves; the agent keeps running in its own process. Ctrl+K
    /// stops it as well (the same request as `forge cancel`: the run ends, and
    /// the worker, which serves one run, exits) and then leaves. Any other key
    /// takes the warning back. Not while an account form is open: there Ctrl-C
    /// means "cancel this form" and the form handles it.
    fn on_key(&mut self, key: KeyEvent, screen: Size) -> Flow {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let in_form = matches!(self.overlay, Some(Overlay::Account(_)));
        let chord = |armed: &mut Option<Instant>| {
            let again = armed.is_some_and(|at| at.elapsed() < CHORD_WINDOW);
            *armed = (!again).then(Instant::now);
            again
        };
        if ctrl && !in_form && key.code == KeyCode::Char('c') {
            self.kill_armed = None;
            if chord(&mut self.quit_armed) {
                return Flow::Quit;
            }
            self.notify_with(
                "Ctrl+C again to quit · the agent keeps running".into(),
                Level::Info,
            );
            return Flow::Continue;
        }
        if ctrl && !in_form && key.code == KeyCode::Char('k') {
            self.quit_armed = None;
            if chord(&mut self.kill_armed) {
                // Nothing to stop on the start screen, or when it already
                // finished: leaving is all that is left to do.
                if let Screen::Watch(watch) = &self.screen
                    && !watch.over()
                {
                    let _ = self.send(Request::Cancel);
                }
                return Flow::Quit;
            }
            self.notify_with("Ctrl+K again to stop the agent and quit".into(), Level::Bad);
            return Flow::Continue;
        }
        self.disarm();
        self.on_key_inner(key, screen)
    }

    /// Take a pending Ctrl+C / Ctrl+K warning back, and its notice with it.
    fn disarm(&mut self) {
        if self.quit_armed.take().is_some() | self.kill_armed.take().is_some() {
            match &mut self.screen {
                Screen::Start { notice, .. } => *notice = None,
                Screen::Watch(watch) => watch.notice = None,
            }
        }
    }

    fn on_key_inner(&mut self, key: KeyEvent, screen: Size) -> Flow {
        if self.overlay.is_some() {
            return self.on_overlay_key(key);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // Ctrl+P is opencode's palette key; here it just types the slash.
        if ctrl && key.code == KeyCode::Char('p') && self.draft().is_empty() {
            self.set_draft("/".into());
            self.cmd_sel = 0;
            return Flow::Continue;
        }
        if let Some(found) = self.popup() {
            let before = self.draft().to_owned();
            match key.code {
                KeyCode::Up if !found.is_empty() => {
                    self.cmd_sel = (self.cmd_sel + found.len() - 1) % found.len();
                    return Flow::Continue;
                }
                KeyCode::Down if !found.is_empty() => {
                    self.cmd_sel = (self.cmd_sel + 1) % found.len();
                    return Flow::Continue;
                }
                KeyCode::Tab => {
                    if let Some(c) = found.get(self.cmd_sel) {
                        self.set_draft(format!("/{}", c.name));
                    }
                    return Flow::Continue;
                }
                KeyCode::Esc => {
                    self.set_draft(String::new());
                    return Flow::Continue;
                }
                KeyCode::Enter => {
                    let Some(c) = found.get(self.cmd_sel) else {
                        self.notify(format!("unknown command {} (// sends a slash)", before));
                        return Flow::Continue;
                    };
                    self.set_draft(String::new());
                    self.cmd_sel = 0;
                    return self.run_command(c.cmd);
                }
                _ => {}
            }
            let flow = self.on_screen_key(key, screen);
            if self.draft() != before {
                self.cmd_sel = 0;
            }
            return flow;
        }
        self.on_screen_key(key, screen)
    }

    /// A paste, delivered whole. Never a command and never an Enter: a line
    /// break inside it is part of the text.
    fn on_paste(&mut self, text: &str) {
        match &mut self.overlay {
            // A key being pasted at the connect prompt: typed in one character
            // at a time, as before pasting was told apart from typing.
            Some(Overlay::Account(_)) => {
                for c in text.chars().filter(|c| !c.is_control()) {
                    self.on_key(
                        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                        Size::default(),
                    );
                }
                return;
            }
            Some(_) => return,
            None => {}
        }
        let before = self.draft().to_owned();
        match &mut self.screen {
            Screen::Start { draft, notice } => {
                draft.paste(&crate::render::paste_text(text));
                *notice = None;
            }
            Screen::Watch(watch) => watch.paste(text),
        }
        if self.draft() != before {
            self.cmd_sel = 0;
        }
    }

    fn on_screen_key(&mut self, key: KeyEvent, screen: Size) -> Flow {
        let action = match &mut self.screen {
            Screen::Start { .. } => return self.on_start_key(key),
            Screen::Watch(watch) => watch.on_key(key, screen),
        };
        match action {
            Action::None => {}
            // With no list to go back to, leaving the watch pane leaves forge.
            // The session keeps running.
            Action::Back => return Flow::Quit,
            Action::Cancel => {
                let result = self.send(Request::Cancel);
                self.note(result.map(|()| "cancel sent".to_owned()));
            }
            Action::Deny { id, reason } => {
                // Reason first: the loop reads its queue when the denial lets
                // it move on, so a reason sent after could miss that turn.
                let mut result = self.say(reason.clone());
                if result.is_ok() {
                    if let Screen::Watch(watch) = &mut self.screen {
                        watch.said(reason);
                    }
                    result = self.send(Request::Approve {
                        id: id.clone(),
                        allow: false,
                    });
                    if let (Ok(()), Screen::Watch(watch)) = (&result, &mut self.screen) {
                        watch.answered(&id);
                    }
                }
                self.note(result.map(|()| String::new()));
            }
            Action::Type { id, text } => {
                let result = self.type_into(id, text);
                if let (Ok(()), Screen::Watch(watch)) = (&result, &mut self.screen) {
                    watch.typed();
                }
                self.note(result.map(|()| String::new()));
            }
            Action::Say { text } => {
                let result = self.say(text.clone());
                if let (Ok(()), Screen::Watch(watch)) = (&result, &mut self.screen) {
                    watch.said(text);
                }
                self.note(result.map(|()| String::new()));
            }
            Action::Answer { id, allow } => {
                let result = self.send(Request::Approve {
                    id: id.clone(),
                    allow,
                });
                if let (Ok(()), Screen::Watch(watch)) = (&result, &mut self.screen) {
                    watch.answered(&id);
                }
                self.note(result.map(|()| String::new()));
            }
        }
        Flow::Continue
    }

    fn run_command(&mut self, cmd: Cmd) -> Flow {
        match cmd {
            Cmd::Exit => return Flow::Quit,
            Cmd::Help => self.overlay = Some(Overlay::Help),
            Cmd::Config => {
                self.overlay = Some(Overlay::Config(Box::new(config::Config::open(
                    &config::search_dirs(),
                    &forge::agents::profile::in_forge_dir(&self.accounts.dir),
                    &self.accounts.dir,
                ))));
            }
            Cmd::Connect => {
                self.overlay = Some(Overlay::Account(Box::new(self.accounts.connect())));
            }
            Cmd::Model => match self.accounts.model() {
                Ok(flow) => self.overlay = Some(Overlay::Account(Box::new(flow))),
                Err(why) => self.notify(why),
            },
            Cmd::New => {
                self.screen = Screen::Start {
                    draft: Draft::default(),
                    notice: None,
                };
            }
            Cmd::Cancel => {
                let result = self.send(Request::Cancel);
                self.note(result.map(|()| "cancel sent".to_owned()));
            }
            Cmd::Diff => {
                if let Screen::Watch(watch) = &mut self.screen
                    && !watch.show_diff()
                {
                    watch.notice = Some("the agent has not changed any file yet".into());
                    self.level = Level::Info;
                }
            }
            Cmd::Sessions => match forge::session::list::list(&self.sessions) {
                Ok(list) if list.is_empty() => {
                    self.notify_with("no sessions yet".into(), Level::Info)
                }
                Ok(list) => {
                    let items = list
                        .into_iter()
                        .map(|l| {
                            let line = match &l.summary {
                                Ok(s) => format!(
                                    "{:<17} {}",
                                    s.state.label(),
                                    crate::render::one_line(s.prompt.as_deref().unwrap_or(""), 80)
                                ),
                                Err(_) => "unreadable log".to_owned(),
                            };
                            (l.id, line)
                        })
                        .collect();
                    self.overlay = Some(Overlay::Sessions { items, sel: 0 });
                }
                Err(error) => self.notify(error.to_string()),
            },
        }
        Flow::Continue
    }

    fn account_next(&mut self, next: accounts::Next) {
        match next {
            accounts::Next::Open(flow) => self.overlay = Some(Overlay::Account(Box::new(flow))),
            accounts::Next::Close(note) => {
                self.overlay = None;
                if let Some(Note { text, level }) = note {
                    self.notify_with(text, level);
                }
            }
        }
    }

    fn on_overlay_key(&mut self, key: KeyEvent) -> Flow {
        // A key being typed must not be able to quit by accident, and Ctrl-C
        // there means "cancel this", which the flow handles itself.
        if let Some(Overlay::Account(_)) = &self.overlay {
            let Some(Overlay::Account(flow)) = self.overlay.take() else {
                return Flow::Continue;
            };
            self.account_next(self.accounts.on_key(*flow, key));
            return Flow::Continue;
        }
        if let Some(Overlay::Config(config)) = &mut self.overlay {
            if let config::Next::Close = config.on_key(key) {
                self.overlay = None;
            }
            return Flow::Continue;
        }
        let Some(Overlay::Sessions { items, sel }) = &mut self.overlay else {
            // Help: any key closes it.
            self.overlay = None;
            return Flow::Continue;
        };
        match key.code {
            KeyCode::Up => *sel = (*sel + items.len() - 1) % items.len(),
            KeyCode::Down => *sel = (*sel + 1) % items.len(),
            KeyCode::Enter => {
                let id = items[*sel].0.clone();
                self.overlay = None;
                if let Err(error) = self.open(&id) {
                    self.notify(error);
                }
            }
            KeyCode::Esc => self.overlay = None,
            _ => {}
        }
        Flow::Continue
    }

    fn on_start_key(&mut self, key: KeyEvent) -> Flow {
        // Esc on this screen has nothing to interrupt, so it is only half of a
        // double-Esc, which clears the line. Leaving is Ctrl-C.
        let double = key.code == KeyCode::Esc
            && self
                .start_esc
                .is_some_and(|before| before.elapsed() < watch::DOUBLE_ESC);
        if key.code == KeyCode::Esc {
            self.start_esc = Some(Instant::now());
        }
        let Screen::Start { draft, notice } = &mut self.screen else {
            return Flow::Continue;
        };
        match key.code {
            KeyCode::Esc if double => {
                draft.clear();
                // Used up: a third Esc is the first of the next pair.
                self.start_esc = None;
            }
            KeyCode::Esc => {}
            // A line break in the message, not a send (see `Watch::on_key`).
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                draft.newline();
            }
            KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                draft.newline();
            }
            KeyCode::Char(c) => draft.push(c),
            KeyCode::Backspace => {
                draft.pop();
            }
            KeyCode::Enter if !draft.expanded().trim().is_empty() => {
                // The pasted blocks go in whole; their labels are only the
                // box's way of showing them.
                let prompt = draft.expanded().trim().to_owned();
                // A failed start (no key, say) keeps the text so it can be
                // fixed and sent again.
                if let Err(error) = self.start(prompt)
                    && let Screen::Start { notice, .. } = &mut self.screen
                {
                    *notice = Some(error);
                }
                return Flow::Continue;
            }
            _ => {}
        }
        *notice = None;
        Flow::Continue
    }

    /// The control socket client is async; this thread is not. `block_on` is
    /// allowed here because `run` is on a blocking thread, not a runtime one.
    fn send(&self, request: Request) -> Result<(), String> {
        let Screen::Watch(watch) = &self.screen else {
            return Err("no session open".into());
        };
        // Built inside the async block: `timeout` needs a runtime to exist
        // when it is created, not only when it is polled.
        let sending = async {
            tokio::time::timeout(SEND_TIMEOUT, send(&self.sessions, &watch.id, &request)).await
        };
        match self.runtime.block_on(sending) {
            Ok(result) => result.map_err(|e| e.to_string()),
            Err(_) => Err("the session did not answer".into()),
        }
    }

    /// Queue a message and wait until the session has it, so whatever is sent
    /// next cannot be handled before it.
    fn say(&self, text: String) -> Result<(), String> {
        let Screen::Watch(watch) = &self.screen else {
            return Err("no session open".into());
        };
        // A worker serves one run and exits when the model gives its final
        // answer, so there is no socket to say it to. The log is the session
        // (boundary 4): start a new worker on the same log, with this message
        // as its task. Same id, same history, a new run. Claude Code resumes
        // from its transcript the same way; Codex and pi keep the process.
        // It must be started from the session's own directory: the worker
        // refuses otherwise, and its reason shows in the notice.
        if watch.over() {
            let mut args = self.worker_args.clone();
            args.extend(["--resume".into(), watch.id.clone()]);
            return self.runtime.block_on(crate::detach::start(
                &self.sessions,
                &watch.id,
                &args,
                Some(&text),
            ));
        }
        let request = Request::Say { text };
        let asking = async {
            tokio::time::timeout(SEND_TIMEOUT, ask(&self.sessions, &watch.id, &request)).await
        };
        match self.runtime.block_on(asking) {
            Ok(Ok(Reply::Said)) => Ok(()),
            Ok(Ok(_)) => Err("the session answered something unexpected".into()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("the session did not answer".into()),
        }
    }

    /// Type into a terminal and wait until it has been written, so the next
    /// line cannot overtake this one.
    fn type_into(&self, id: u32, text: String) -> Result<(), String> {
        let Screen::Watch(watch) = &self.screen else {
            return Err("no session open".into());
        };
        let request = Request::Type { id, text };
        let asking = async {
            tokio::time::timeout(SEND_TIMEOUT, ask(&self.sessions, &watch.id, &request)).await
        };
        match self.runtime.block_on(asking) {
            Ok(Ok(Reply::Typed { error: None })) => Ok(()),
            Ok(Ok(Reply::Typed {
                error: Some(reason),
            })) => Err(reason),
            Ok(Ok(_)) => Err("the session answered something unexpected".into()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("the session did not answer".into()),
        }
    }

    fn note(&mut self, result: Result<String, String>) {
        self.level = if result.is_ok() {
            Level::Info
        } else {
            Level::Bad
        };
        if let Screen::Watch(watch) = &mut self.screen {
            watch.notice = Some(result.unwrap_or_else(|error| error)).filter(|n| !n.is_empty());
        }
    }
}

fn draw_overlay(frame: &mut Frame, area: Rect, overlay: &Overlay, accounts: &accounts::Accounts) {
    let amber = Color::Rgb(0xf0, 0xa0, 0x4b);
    let dim = Style::new().fg(Color::Rgb(0x9a, 0x8e, 0x80));
    let (title, lines, selected): (String, Vec<Line>, Option<usize>) = match overlay {
        Overlay::Account(flow) => accounts::view(flow, accounts),
        Overlay::Config(config) => config.view(),
        Overlay::Help => {
            let mut lines: Vec<Line> = commands::ALL
                .iter()
                .map(|c| {
                    Line::from(vec![
                        Span::styled(format!("/{:<10}", c.name), Style::new().fg(amber)),
                        Span::styled(c.help, dim),
                    ])
                })
                .collect();
            lines.push(Line::raw(""));
            for (k, what) in [
                ("Enter", "send; with a question open, allow"),
                (
                    "Esc",
                    "stop: deny a question, close the diff, or interrupt the run",
                ),
                ("Esc Esc", "clear what you typed"),
                ("Ctrl-C Ctrl-C", "quit (the agent keeps running)"),
                ("Ctrl-K Ctrl-K", "stop the agent and quit"),
                ("Ctrl-P", "open the command list"),
                ("Alt ↑↓", "pick a changed file, Alt [ ] its hunks"),
                ("Alt ←→", "make the side panel wider / narrower"),
                ("F4", "cancel the run (same as Esc)"),
                ("//", "start a message with a slash"),
            ] {
                lines.push(Line::from(vec![
                    Span::styled(format!("{k:<10}"), Style::new().fg(amber)),
                    Span::styled(what, dim),
                ]));
            }
            (" help · any key closes ".to_owned(), lines, None)
        }
        Overlay::Sessions { items, sel } => (
            " sessions · ↑↓ pick · Enter open · Esc close ".to_owned(),
            items
                .iter()
                .enumerate()
                .map(|(i, (id, line))| {
                    let style = if i == *sel {
                        Style::new().add_modifier(Modifier::REVERSED)
                    } else {
                        Style::new()
                    };
                    Line::styled(format!(" {id}  {line}"), style)
                })
                .collect(),
            Some(*sel),
        ),
    };
    let height = (lines.len() as u16 + 2).min(area.height);
    let width = area.width.min(100);
    let rect = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    // Keep the highlighted row on screen in a long list.
    let skip = selected.map_or(0, |s| s.saturating_sub(height.saturating_sub(3) as usize));
    let shown: Vec<Line> = lines.into_iter().skip(skip).collect();
    frame.render_widget(ratatui::widgets::Clear, rect);
    frame.render_widget(
        Paragraph::new(shown).block(
            Block::bordered()
                .title(title)
                .border_style(Style::new().fg(amber)),
        ),
        rect,
    );
}

/// Text that came from a person or a worker, made safe for the screen.
fn watch_clean(text: &str) -> String {
    crate::render::one_line(text, 200)
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<()> {
    loop {
        app.tick();
        terminal.draw(|frame| app.draw(frame))?;
        // Wakes on a key, a resize, or when something is due.
        if event::poll(app.wait())? {
            match event::read()? {
                Event::Key(key)
                    if key.kind == KeyEventKind::Press
                        && app.on_key(key, terminal.size()?) == Flow::Quit =>
                {
                    return Ok(());
                }
                Event::Paste(text) => app.on_paste(&text),
                _ => {}
            }
        }
    }
}

/// A screen as plain text, one string per row, for tests to look at.
/// The model chosen with `/connect` or `/model`, if any.
fn chosen_model(dir: &Path) -> Option<String> {
    forge::providers::selection::Selection::in_dir(dir)
        .selected()
        .ok()
        .flatten()
        .map(|s| s.model)
}

#[cfg(test)]
pub(crate) fn text(buffer: &ratatui::buffer::Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge::agent::events::{ApprovalChoice, Event as LogEvent, EventPayload};
    use forge::security::permissions::{ApprovalRequest, Approver};
    use forge::session::control::serve;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    const SCREEN: Size = Size {
        width: 100,
        height: 30,
    };

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    fn render(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(SCREEN.width, SCREEN.height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        text(terminal.backend().buffer())
    }

    /// A session log that is waiting on one approval, written like the real one.
    fn waiting_log(dir: &Path, id: &str) {
        let line = |seq, payload| {
            serde_json::to_string(&LogEvent {
                seq,
                ts: "2026-12-14T10:00:00Z".into(),
                turn: 1,
                payload,
            })
            .unwrap()
        };
        let text = [
            line(
                0,
                EventPayload::RunStart {
                    input: "build it".into(),
                    cwd: "/w".into(),
                    provider: "p".into(),
                    model: "m".into(),
                    context_window: None,
                    mode: None,
                },
            ),
            line(
                1,
                EventPayload::UserMessage {
                    text: "build it".into(),
                },
            ),
            line(
                2,
                EventPayload::ApprovalRequired {
                    id: "call-1".into(),
                    tool: "bash".into(),
                    args: json!({"command": "make"}),
                    reason: "runs a command".into(),
                },
            ),
        ]
        .join("\n");
        std::fs::write(dir.join(format!("{id}.jsonl")), text + "\n").unwrap();
    }

    /// Enter ignores a question's first instant; tests act as a slow person.
    fn age_questions(app: &mut App) {
        let Screen::Watch(w) = &mut app.screen else {
            panic!("not watching")
        };
        w.age_questions_for_test();
    }

    fn watching(dir: &Path, rt: &tokio::runtime::Runtime) -> App {
        waiting_log(dir, "s1");
        let mut app = App::new(dir, rt.handle().clone(), Vec::new());
        app.open("s1").unwrap();
        app.tick();
        app
    }

    fn render_at(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        text(terminal.backend().buffer())
    }

    /// An app on its start screen whose forge dir has `model` chosen.
    fn fresh_with_model(dir: &Path, rt: &tokio::runtime::Runtime, model: Option<&str>) -> App {
        if let Some(model) = model {
            forge::providers::selection::Selection::in_dir(dir)
                .select("meta", model)
                .unwrap();
        }
        App::new(&dir.join("sessions"), rt.handle().clone(), Vec::new())
    }

    #[test]
    fn a_fresh_start_screen_already_shows_the_model_and_the_machine() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let app = fresh_with_model(dir.path(), &rt, Some("muse-spark-1.3"));
        // Wide: in the sidebar. Narrow: on one line above the box.
        for (w, h) in [(120, 30), (80, 30)] {
            let shown = render_at(&app, w, h);
            for want in ["muse-spark-1.3", "ctx ", "cost $0.0000", "cpu ", "ram "] {
                assert!(
                    shown.contains(want),
                    "{want:?} missing at {w}x{h}:\n{shown}"
                );
            }
            assert!(shown.contains("what should the agent do?"), "{shown}");
        }
    }

    #[test]
    fn the_start_screen_opens_like_a_chat_logo_at_the_top_and_the_input_at_the_bottom() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let app = fresh_with_model(dir.path(), &rt, Some("m"));
        let shown = render_at(&app, 120, 30);
        println!("{shown}");
        let row_of = |needle: &str| {
            shown
                .lines()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle:?} missing:\n{shown}"))
        };
        // The logo and who we are on top; the prompt well below, near the foot.
        let glyph = forge::brand::glyph();
        let anvil = row_of(glyph[1].trim());
        let prompt = row_of("what should the agent do?");
        assert!(anvil <= 4, "the logo is at the top: row {anvil}");
        assert!(prompt >= 30 - 8, "the input is at the bottom: row {prompt}");
        for row in glyph {
            assert!(
                shown.contains(row.trim_end().trim_start()),
                "{row:?}:\n{shown}"
            );
        }
        assert!(
            shown.contains(&format!("forge v{}", env!("CARGO_PKG_VERSION"))),
            "{shown}"
        );
        // The old centred title and block-letter name are gone.
        assert!(!shown.contains("███████╗"), "{shown}");
        // Short screens still have the prompt.
        assert!(render_at(&app, 120, 10).contains("what should the agent do?"));
    }

    /// What is drawn on the row holding `needle`, as text, plus the background
    /// of the cell right after the text there (the block cursor).
    fn cell_after(app: &App, width: u16, height: u16, needle: &str) -> Option<Color> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height).find_map(|y| {
            let row: Vec<&str> = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
            let text = row.concat();
            let at = text.find(needle)? + needle.len();
            let x = row
                .iter()
                .scan(0, |n, s| {
                    let b = *n;
                    *n += s.len();
                    Some(b)
                })
                .position(|b| b == at)?;
            Some(buffer[(x as u16, y)].bg)
        })
    }

    #[test]
    fn the_start_input_is_a_raised_box_with_a_header_line_and_an_always_drawn_block_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        let shown = render_at(&app, 120, 30);
        assert!(shown.contains("session: new"), "{shown}");
        assert!(
            !shown.contains("cwd:"),
            "the header has the directory: {shown}"
        );
        assert!(shown.contains("0 chars"), "{shown}");
        // Empty or not, the cursor is a lit cell right after the text.
        let cursor = Some(Color::Rgb(0xe8, 0xe0, 0xd4));
        assert_eq!(cell_after(&app, 120, 30, "› "), cursor);
        type_str(&mut app, "fix --qx now");
        let shown = render_at(&app, 120, 30);
        assert!(
            shown.contains("12 chars") && shown.contains("› fix --qx now"),
            "{shown}"
        );
        assert_eq!(cell_after(&app, 120, 30, "› fix --qx now"), cursor);
        // Too short for the header line: the box shrinks, the prompt stays.
        let tiny = render_at(&app, 120, 12);
        assert!(
            !tiny.contains("session: new") && tiny.contains("› fix --qx now"),
            "{tiny}"
        );
    }

    #[test]
    fn a_pasted_line_break_is_text_and_never_sends() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        app.on_paste("first line\r\nsecond line\nthird");
        // Still on the start screen, nothing started, the breaks are in the draft.
        assert!(matches!(app.screen, Screen::Start { .. }));
        assert_eq!(app.draft(), "first line\nsecond line\nthird");
        let shown = render_at(&app, 120, 30);
        // The box shows each line on a row of its own.
        let row = |needle: &str| {
            shown
                .lines()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle:?}:\n{shown}"))
        };
        assert_eq!(row("second line"), row("first line") + 1, "{shown}");
        assert_eq!(row("third"), row("first line") + 2, "{shown}");
        assert!(shown.contains("3 lines"), "{shown}");
    }

    #[test]
    fn alt_enter_and_ctrl_j_add_a_line_where_enter_sends_and_the_box_grows() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        type_str(&mut app, "one");
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), SCREEN);
        type_str(&mut app, "two");
        app.on_key(ctrl('j'), SCREEN);
        type_str(&mut app, "three");
        assert!(
            matches!(app.screen, Screen::Start { .. }),
            "nothing was sent"
        );
        assert_eq!(app.draft(), "one\ntwo\nthree");
        let shown = render_at(&app, 120, 30);
        let at = |t: &str| shown.lines().position(|l| l.contains(t)).unwrap();
        assert_eq!(
            (at("two"), at("three")),
            (at("one") + 1, at("one") + 2),
            "{shown}"
        );
        // One row more of box per extra line: its top edge moved up by two.
        let top_edge = |shown: &str| shown.lines().position(|l| l.starts_with('┌')).unwrap();
        let single = render_at(&fresh_with_model(dir.path(), &rt, Some("m")), 120, 30);
        assert_eq!(top_edge(&shown), top_edge(&single) - 2, "{shown}");
    }

    #[test]
    fn a_big_paste_is_a_label_on_the_start_screen_and_the_text_is_still_all_there() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        let big = (1..=30)
            .map(|n| format!("row {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        type_str(&mut app, "see ");
        app.on_paste(&big);
        let shown = render_at(&app, 120, 30);
        assert!(shown.contains("see [Pasted text #1 +29 lines]"), "{shown}");
        assert!(!shown.contains("row 15"), "the body is not drawn: {shown}");
        assert_eq!(
            app.draft().chars().filter(|c| *c == '\n').count(),
            0,
            "raw has a marker, not the lines"
        );
        // One backspace takes the label off.
        app.on_key(press(KeyCode::Backspace), SCREEN);
        assert_eq!(app.draft(), "see ");
    }

    #[test]
    fn a_paste_into_a_watched_session_fills_the_message_and_cannot_answer_a_question() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = watching(dir.path(), &rt);
        // waiting_log has a question open. A break in a paste must not be the
        // Enter that allows it.
        app.on_paste("run it\nplease");
        let Screen::Watch(w) = &app.screen else {
            panic!()
        };
        assert!(w.has_question());
        assert_eq!(w.draft_text(), "run it\nplease");
    }

    #[test]
    fn a_pasted_key_goes_into_the_connect_prompt_not_the_draft() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let net = FakeNet {
            models: vec!["gpt-a".into()],
            reject: false,
            fits: true,
        };
        let mut app = account_app(&rt, dir.path(), net);
        type_str(&mut app, "/connect");
        app.on_key(press(KeyCode::Enter), SCREEN);
        app.on_key(press(KeyCode::Down), SCREEN);
        app.on_key(press(KeyCode::Enter), SCREEN);
        app.on_paste(&format!("{SECRET}\n"));
        let shown = render(&app);
        assert!(!shown.contains(SECRET) && shown.contains("••••"), "{shown}");
        assert!(app.draft().is_empty());
        // The break did not submit it: still asking.
        assert!(matches!(app.overlay, Some(Overlay::Account(_))));
    }

    #[test]
    fn the_start_header_is_only_where_the_agent_will_work_and_the_model_line_says_if_connected() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        app.start_place = Some(workspace::Place {
            branch: Some("feat/x".into()),
            dir: "~/p/forge".into(),
        });
        let shown = render_at(&app, 120, 30);
        let top = shown.lines().next().unwrap();
        assert!(
            top.trim_end().ends_with("git feat/x  pwd ~/p/forge"),
            "{top}"
        );
        // Nothing on the left: no name, no "tui", no state word.
        assert!(top.trim_start().starts_with("git"), "{top}");
        assert!(!top.contains("tui") && !top.contains("ready"), "{top}");
        // The logo starts right under the header; its three info lines start
        // one row lower, beside the anvil, with the spark alone above them.
        let rows: Vec<&str> = shown.lines().collect();
        let left = |i: usize| rows[i].split('│').next().unwrap().to_owned();
        assert!(
            left(1).contains('✦') && !left(1).contains("forge"),
            "{shown}"
        );
        assert!(
            left(2).contains("██████▙")
                && left(2).contains(&format!("forge v{}", env!("CARGO_PKG_VERSION"))),
            "{shown}"
        );
        assert!(
            left(3).contains("model m") && left(4).contains('~'),
            "{shown}"
        );
        // Not connected is said on the model line, where the model would be.
        let other = tempfile::tempdir().unwrap();
        let bare = fresh_with_model(other.path(), &rt, None);
        assert!(render_at(&bare, 120, 30).contains("model not connected: /connect"));
    }

    #[test]
    fn the_refresh_reads_the_toggle_from_settings_so_config_applies_live() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        app.tick();
        assert!(app.start_place.is_some(), "on unless turned off");
        let store = forge::providers::selection::Selection::in_dir(dir.path());
        store.set_show_workspace(false).unwrap();
        app.next_refresh = Instant::now();
        app.tick();
        assert!(app.start_place.is_none());
    }

    #[test]
    fn with_no_model_chosen_the_start_screen_says_how_to_get_one() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let app = fresh_with_model(dir.path(), &rt, None);
        let shown = render_at(&app, 120, 30);
        assert!(shown.contains("not connected: /connect"), "{shown}");
    }

    #[test]
    fn it_opens_on_an_input_line_and_typing_fills_it() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        for c in "fix it".chars() {
            app.on_key(press(KeyCode::Char(c)), SCREEN);
        }
        app.on_key(press(KeyCode::Backspace), SCREEN);
        let shown = render(&app);
        println!("{shown}");
        // Typed text replaces the placeholder.
        assert!(!shown.contains("what should the agent do?"), "{shown}");
        assert!(shown.contains("› fix i"), "{shown}");
        assert!(shown.contains(" Enter  start"));
    }

    #[test]
    fn a_task_that_cannot_start_keeps_the_text_and_says_why() {
        // Not a forge binary and no sessions dir: starting fails, whatever the
        // reason; the text must survive so it can be sent again.
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(
            &dir.path().join("sessions"),
            rt.handle().clone(),
            vec!["--no-such-flag".into()],
        );
        for c in "hello".chars() {
            app.on_key(press(KeyCode::Char(c)), SCREEN);
        }
        assert_eq!(app.on_key(press(KeyCode::Enter), SCREEN), Flow::Continue);
        let Screen::Start { draft, notice } = &app.screen else {
            panic!("should still be on the start screen");
        };
        assert_eq!(draft, "hello");
        assert!(notice.is_some(), "the failure is shown");
    }

    #[test]
    fn opening_a_session_watches_it_and_esc_leaves_it_running() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = watching(dir.path(), &rt);
        let shown = render(&app);
        println!("{shown}");
        assert!(shown.contains("session s1"));
        assert!(shown.contains("› build it"), "{shown}");
        assert!(shown.contains("bash wants to run: runs a command"));
        assert!(shown.contains("make"), "the dialog shows the command");

        // Ctrl-C twice leaves, and the session lives on without this screen.
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.on_key(ctrl_c, SCREEN), Flow::Continue);
        assert_eq!(app.on_key(ctrl_c, SCREEN), Flow::Quit);
        assert_eq!(app.last.as_deref(), Some("s1"));
    }

    #[test]
    fn enter_sends_an_allow_that_the_waiting_session_receives() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let (_server, approver) = rt
            .block_on(async { serve(dir.path(), "s1", CancellationToken::new()) })
            .unwrap();
        let waiting = rt.spawn(async move {
            approver
                .ask(ApprovalRequest {
                    id: "call-1".into(),
                    tool: "bash".into(),
                    args: json!({"command": "make"}),
                    reason: "runs a command".into(),
                })
                .await
        });
        let mut app = watching(dir.path(), &rt);

        age_questions(&mut app);
        app.on_key(press(KeyCode::Enter), SCREEN);

        assert_eq!(rt.block_on(waiting).unwrap(), ApprovalChoice::Allow);
        let Screen::Watch(watch) = &app.screen else {
            panic!("left the watch")
        };
        assert!(watch.notice.is_none(), "{:?}", watch.notice);
        assert!(!render(&app).contains("wants to run"), "the dialog closed");
    }

    #[test]
    fn a_typed_message_reaches_the_session_and_shows_as_queued() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let (server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", CancellationToken::new()) })
            .unwrap();
        let mut app = watching(dir.path(), &rt);
        for key in "hello".chars() {
            app.on_key(press(KeyCode::Char(key)), SCREEN);
        }
        app.on_key(press(KeyCode::Enter), SCREEN);

        let inbox = server.inbox();
        let mut got = Vec::new();
        for _ in 0..200 {
            got = inbox.drain();
            if !got.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(got, ["hello"]);
        assert!(render(&app).contains("1 queued"), "{}", render(&app));
    }

    #[test]
    fn denying_with_a_reason_queues_the_reason_before_the_denial_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let (server, approver) = rt
            .block_on(async { serve(dir.path(), "s1", CancellationToken::new()) })
            .unwrap();
        let waiting = rt.spawn(async move {
            approver
                .ask(ApprovalRequest {
                    id: "call-1".into(),
                    tool: "bash".into(),
                    args: json!({"command": "make"}),
                    reason: "runs a command".into(),
                })
                .await
        });
        let mut app = watching(dir.path(), &rt);
        for key in "use ninja".chars() {
            app.on_key(press(KeyCode::Char(key)), SCREEN);
        }
        app.on_key(press(KeyCode::Enter), SCREEN);

        assert_eq!(rt.block_on(waiting).unwrap(), ApprovalChoice::Deny);
        // The moment the denial is seen, the reason is already queued: the loop
        // reads its queue right after the denial, so the order is the point.
        assert_eq!(server.inbox().drain(), ["use ninja"]);
        let Screen::Watch(watch) = &app.screen else {
            panic!("left the watch")
        };
        assert!(!watch.has_question(), "the dialog closed");
    }

    struct Printing;

    impl forge::session::terminals::Terminals for Printing {
        fn list(&self) -> Vec<forge::session::terminals::TerminalInfo> {
            vec![forge::session::terminals::TerminalInfo {
                id: 1,
                command: "make release".into(),
                running: true,
            }]
        }
        fn read(&self, _: u32) -> Option<forge::session::terminals::TerminalRead> {
            Some(forge::session::terminals::TerminalRead {
                screen: "compiling".into(),
                running: true,
                exit: None,
                log_trouble: None,
            })
        }
    }

    #[test]
    fn the_session_terminals_show_up_in_the_pane_and_are_read_from_where_they_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let (server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", CancellationToken::new()) })
            .unwrap();
        server.offer_terminals(std::sync::Arc::new(Printing));
        let mut app = watching(dir.path(), &rt);
        app.next_terms = Instant::now();
        app.tick();
        let shown = render(&app);
        assert!(shown.contains("pty 1 · running · make release"), "{shown}");
        assert!(shown.contains("compiling"), "{shown}");

        // The second poll asks from offset 10 and gets nothing more, so the
        // text is not duplicated.
        app.next_terms = Instant::now();
        app.tick();
        assert_eq!(render(&app).matches("compiling").count(), 1);
    }

    #[test]
    fn a_session_that_does_not_answer_leaves_the_pane_alone_and_backs_off() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        // No server: connecting is refused at once.
        let mut app = watching(dir.path(), &rt);
        let before = render(&app);
        app.next_terms = Instant::now();
        app.tick();
        assert!(app.next_terms > Instant::now() + Duration::from_secs(1));
        assert_eq!(render(&app), before);
    }

    /// A terminal that remembers what a person typed to it.
    #[derive(Default)]
    struct Typing(std::sync::Mutex<Vec<(u32, String)>>);

    impl forge::session::terminals::Terminals for Typing {
        fn list(&self) -> Vec<forge::session::terminals::TerminalInfo> {
            vec![forge::session::terminals::TerminalInfo {
                id: 1,
                command: "python".into(),
                running: true,
            }]
        }
        fn read(&self, _: u32) -> Option<forge::session::terminals::TerminalRead> {
            Some(forge::session::terminals::TerminalRead {
                screen: String::new(),
                running: true,
                exit: None,
                log_trouble: None,
            })
        }
        fn write(&self, id: u32, text: &str) -> Result<(), String> {
            self.0.lock().unwrap().push((id, text.to_owned()));
            Ok(())
        }
    }

    fn type_line(app: &mut App, line: &str) {
        for c in line.chars() {
            app.on_key(press(KeyCode::Char(c)), SCREEN);
        }
        app.on_key(press(KeyCode::Enter), SCREEN);
    }

    #[test]
    fn a_line_typed_in_the_pane_reaches_the_terminal_in_order_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let (server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", CancellationToken::new()) })
            .unwrap();
        let typing = std::sync::Arc::new(Typing::default());
        server.offer_terminals(typing.clone());
        let mut app = watching(dir.path(), &rt);
        // The strip has to be there before it can be typed to.
        app.next_terms = Instant::now();
        app.tick();
        app.on_key(press(KeyCode::F(3)), SCREEN);
        type_line(&mut app, "x = 1");
        type_line(&mut app, "print(x)");

        // Each request is answered after the write, so by now both are in.
        assert_eq!(
            *typing.0.lock().unwrap(),
            [(1, "x = 1\n".to_owned()), (1, "print(x)\n".to_owned())]
        );
        let Screen::Watch(watch) = &app.screen else {
            panic!("left the watch")
        };
        assert!(watch.notice.is_none(), "{:?}", watch.notice);
        assert!(!render(&app).contains("print(x)"), "the line cleared");
    }

    #[test]
    fn a_terminal_that_cannot_be_typed_to_keeps_the_line_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let (server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", CancellationToken::new()) })
            .unwrap();
        // `Printing` can only be watched.
        server.offer_terminals(std::sync::Arc::new(Printing));
        let mut app = watching(dir.path(), &rt);
        app.next_terms = Instant::now();
        app.tick();
        app.on_key(press(KeyCode::F(3)), SCREEN);
        type_line(&mut app, "important");
        let Screen::Watch(watch) = &app.screen else {
            panic!("left the watch")
        };
        assert!(
            watch
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("cannot be typed to")),
            "{:?}",
            watch.notice
        );
        assert!(render(&app).contains("important"), "the line is kept");
    }

    #[test]
    fn a_message_the_session_refuses_stays_in_the_draft() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        // No server: nobody is listening on the socket.
        let mut app = watching(dir.path(), &rt);
        for key in "hello".chars() {
            app.on_key(press(KeyCode::Char(key)), SCREEN);
        }
        app.on_key(press(KeyCode::Enter), SCREEN);
        let Screen::Watch(watch) = &app.screen else {
            panic!("left the watch")
        };
        assert!(
            watch
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("not running"))
        );
        assert_eq!(watch.draft_text(), "hello");
    }

    #[test]
    fn esc_sends_a_deny() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let (_server, approver) = rt
            .block_on(async { serve(dir.path(), "s1", CancellationToken::new()) })
            .unwrap();
        let waiting = rt.spawn(async move {
            approver
                .ask(ApprovalRequest {
                    id: "call-1".into(),
                    tool: "bash".into(),
                    args: json!({}),
                    reason: "r".into(),
                })
                .await
        });
        let mut app = watching(dir.path(), &rt);
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert_eq!(rt.block_on(waiting).unwrap(), ApprovalChoice::Deny);
    }

    #[test]
    fn f4_cancels_the_session_and_leaving_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let cancel = CancellationToken::new();
        let (_server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", cancel.clone()) })
            .unwrap();
        let mut app = watching(dir.path(), &rt);

        app.on_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            SCREEN,
        );
        std::thread::sleep(Duration::from_millis(100));
        assert!(!cancel.is_cancelled(), "leaving must not stop the session");

        let mut app = watching(dir.path(), &rt);
        app.on_key(press(KeyCode::F(4)), SCREEN);
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), cancel.cancelled())
                .await
                .expect("the cancel never arrived");
        });
    }

    #[test]
    fn an_answer_that_cannot_be_delivered_keeps_the_question_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        // No socket: the session is not running.
        let mut app = watching(dir.path(), &rt);
        age_questions(&mut app);
        app.on_key(press(KeyCode::Enter), SCREEN);
        let shown = render(&app);
        assert!(shown.contains("is not running"), "{shown}");
        assert!(
            shown.contains("wants to run"),
            "the question must stay open"
        );
    }

    #[test]
    fn ctrl_c_quits_from_the_start_screen_esc_does_not_and_q_is_just_a_letter() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        // Esc has nothing to interrupt here: it never quits.
        assert_eq!(app.on_key(press(KeyCode::Esc), SCREEN), Flow::Continue);
        assert_eq!(
            app.on_key(press(KeyCode::Char('q')), SCREEN),
            Flow::Continue
        );
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(
            app.on_key(ctrl_c, SCREEN),
            Flow::Continue,
            "the first warns"
        );
        assert_eq!(app.on_key(ctrl_c, SCREEN), Flow::Quit);
    }

    #[test]
    fn the_command_popup_has_room_between_name_and_help_and_a_full_width_highlight() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        type_str(&mut app, "/");
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let row_of = |needle: &str| {
            (0..30u16)
                .find(|&y| {
                    (0..120u16)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        .contains(needle)
                })
                .unwrap()
        };
        let text = |y: u16| -> String { (0..120u16).map(|x| buffer[(x, y)].symbol()).collect() };
        // The first command is picked. Name to description is at least the
        // longest name plus a gap of six.
        let picked = row_of("/config");
        let line = text(picked);
        let gap = line.find("settings:").unwrap() - line.find("/config").unwrap();
        assert!(gap >= "sessions".len() + 6, "{gap}: {line}");
        // Its highlight runs the whole popup: reversed from the first cell to
        // the last, not only under the text. The next row is not.
        let reversed = |x: u16, y: u16| {
            buffer[(x, y)]
                .modifier
                .contains(ratatui::style::Modifier::REVERSED)
        };
        let start = line.find(" /config").unwrap();
        let start = line[..start].chars().count() as u16;
        let width = 70u16.min(120 - 2);
        assert!(reversed(start, picked) && reversed(start + width - 1, picked));
        assert!(!reversed(start + width - 1, picked + 1));
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn the_first_ctrl_c_only_warns_and_any_other_key_or_time_takes_it_back() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        assert_eq!(app.on_key(ctrl('c'), SCREEN), Flow::Continue);
        let shown = render(&app);
        assert!(shown.contains("Ctrl+C again to quit"), "{shown}");
        // Another key between the two: the next Ctrl+C is a first again.
        assert_eq!(
            app.on_key(press(KeyCode::Char('x')), SCREEN),
            Flow::Continue
        );
        assert!(!render(&app).contains("Ctrl+C again"), "the warning left");
        assert_eq!(app.on_key(ctrl('c'), SCREEN), Flow::Continue);
        // Too slow: the window has passed, so this is a first press too.
        app.quit_armed = Instant::now().checked_sub(CHORD_WINDOW * 2);
        assert_eq!(app.on_key(ctrl('c'), SCREEN), Flow::Continue);
        // Ctrl+C then Ctrl+K are two different first presses, not a pair.
        assert_eq!(app.on_key(ctrl('k'), SCREEN), Flow::Continue);
        assert_eq!(app.on_key(ctrl('c'), SCREEN), Flow::Continue);
        // And time alone clears the notice.
        app.kill_armed = Instant::now().checked_sub(CHORD_WINDOW * 2);
        app.quit_armed = app.kill_armed;
        app.tick();
        assert!(!render(&app).contains("again"), "{}", render(&app));
    }

    #[test]
    fn ctrl_k_twice_stops_the_agent_and_leaves_and_once_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let cancel = CancellationToken::new();
        let (_server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", cancel.clone()) })
            .unwrap();
        let mut app = watching(dir.path(), &rt);
        assert_eq!(app.on_key(ctrl('k'), SCREEN), Flow::Continue);
        assert!(render(&app).contains("Ctrl+K again to stop the agent"));
        assert!(!cancel.is_cancelled(), "one press stops nothing");
        assert_eq!(app.on_key(ctrl('k'), SCREEN), Flow::Quit);
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), cancel.cancelled())
                .await
                .expect("the stop never arrived");
        });
    }

    #[test]
    fn ctrl_k_on_the_start_screen_just_leaves_and_an_open_account_form_keeps_ctrl_c() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        assert_eq!(app.on_key(ctrl('k'), SCREEN), Flow::Continue);
        assert_eq!(app.on_key(ctrl('k'), SCREEN), Flow::Quit);
    }

    #[test]
    fn a_double_esc_clears_the_start_line_and_two_slow_ones_do_not() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        type_str(&mut app, "half a thought");
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert_eq!(app.draft(), "half a thought", "one Esc keeps the text");
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert_eq!(app.draft(), "", "the second, right away, clears it");
        // A pause between them: each is a first one.
        type_str(&mut app, "again");
        app.on_key(press(KeyCode::Esc), SCREEN);
        app.start_esc = Instant::now().checked_sub(Duration::from_secs(2));
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert_eq!(app.draft(), "again");
    }

    #[test]
    fn opening_a_session_whose_log_does_not_exist_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = App::new(dir.path(), rt.handle().clone(), Vec::new());
        assert!(app.open("nope").is_err());
        assert!(matches!(app.screen, Screen::Start { .. }));
    }

    fn type_str(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_key(press(KeyCode::Char(c)), SCREEN);
        }
    }

    #[test]
    fn a_slash_opens_the_command_list_and_enter_runs_the_highlighted_one() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        type_str(&mut app, "/");
        let shown = render(&app);
        // Without a session only the commands that make sense are listed.
        assert!(
            shown.contains("/exit") && shown.contains("/help"),
            "{shown}"
        );
        assert!(!shown.contains("/cancel"), "{shown}");
        type_str(&mut app, "he");
        assert_eq!(app.on_key(press(KeyCode::Enter), SCREEN), Flow::Continue);
        assert!(matches!(app.overlay, Some(Overlay::Help)));
        assert!(app.draft().is_empty(), "the command text is consumed");
        assert!(render(&app).contains("any key closes"));
        app.on_key(press(KeyCode::Char('x')), SCREEN);
        assert!(app.overlay.is_none());
    }

    #[test]
    fn config_is_a_command_that_opens_the_settings_screen_and_esc_closes_it() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        type_str(&mut app, "/config");
        assert_eq!(app.on_key(press(KeyCode::Enter), SCREEN), Flow::Continue);
        assert!(matches!(app.overlay, Some(Overlay::Config(_))));
        let shown = render(&app);
        assert!(
            shown.contains("settings") && shown.contains("Integrations") && shown.contains("Codex"),
            "{shown}"
        );
        assert_eq!(app.on_key(press(KeyCode::Esc), SCREEN), Flow::Continue);
        assert!(app.overlay.is_none());
    }

    #[test]
    fn exit_leaves_and_tab_completes_and_esc_closes_the_list() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        type_str(&mut app, "/qu");
        app.on_key(press(KeyCode::Tab), SCREEN);
        assert_eq!(app.draft(), "/exit", "the alias completes to the command");
        assert_eq!(app.on_key(press(KeyCode::Enter), SCREEN), Flow::Quit);

        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        type_str(&mut app, "/he");
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert!(app.draft().is_empty() && app.popup().is_none());
    }

    #[test]
    fn a_slash_line_is_never_a_task_or_a_message() {
        // Boundary 3: an unknown command is a notice, not text for the model.
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(
            &dir.path().join("s"),
            rt.handle().clone(),
            vec!["--bad".into()],
        );
        type_str(&mut app, "/nonsense");
        app.on_key(press(KeyCode::Enter), SCREEN);
        let Screen::Start { draft, notice } = &app.screen else {
            panic!("left the start screen")
        };
        assert_eq!(draft, "/nonsense");
        assert!(
            notice
                .as_deref()
                .is_some_and(|n| n.contains("unknown command"))
        );
    }

    #[test]
    fn two_slashes_send_a_message_that_starts_with_a_slash() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let (server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", CancellationToken::new()) })
            .unwrap();
        // No question open, so the message goes through Say.
        let log = dir.path().join("s2.jsonl");
        let _ = log;
        let mut app = watching(dir.path(), &rt);
        let Screen::Watch(w) = &mut app.screen else {
            panic!()
        };
        w.age_questions_for_test();
        // Answer the question out of the way: deny it.
        app.on_key(press(KeyCode::Esc), SCREEN);
        type_str(&mut app, "//etc is odd");
        assert!(app.popup().is_none());
        app.on_key(press(KeyCode::Enter), SCREEN);
        let mut got = Vec::new();
        for _ in 0..200 {
            got = server.inbox().drain();
            if !got.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(got, ["//etc is odd"]);
    }

    #[test]
    fn the_list_stays_out_of_the_way_of_an_open_question() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = watching(dir.path(), &rt);
        type_str(&mut app, "/why not");
        assert!(app.popup().is_none(), "a reason may start with a slash");
        let mut app = watching(dir.path(), &rt);
        type_str(&mut app, "/x");
        assert!(!render(&app).contains("commands"), "{}", render(&app));
    }

    #[test]
    fn sessions_lists_them_and_enter_switches() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        waiting_log(dir.path(), "other");
        let mut app = watching(dir.path(), &rt);
        // Clear the question so the popup can show.
        let Screen::Watch(w) = &mut app.screen else {
            panic!()
        };
        w.close_questions_for_test();
        type_str(&mut app, "/sessions");
        app.on_key(press(KeyCode::Enter), SCREEN);
        let shown = render(&app);
        assert!(shown.contains("other") && shown.contains("s1"), "{shown}");
        app.on_key(press(KeyCode::Down), SCREEN);
        app.on_key(press(KeyCode::Enter), SCREEN);
        assert!(app.overlay.is_none());
        let Screen::Watch(w) = &app.screen else {
            panic!()
        };
        assert!(w.id == "s1" || w.id == "other");
        assert_eq!(app.last.as_deref(), Some(w.id.as_str()));
    }

    #[test]
    fn new_goes_back_to_the_start_screen_and_leaves_the_session_alone() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let cancel = CancellationToken::new();
        let (_server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", cancel.clone()) })
            .unwrap();
        let mut app = watching(dir.path(), &rt);
        let Screen::Watch(w) = &mut app.screen else {
            panic!()
        };
        w.close_questions_for_test();
        type_str(&mut app, "/new");
        app.on_key(press(KeyCode::Enter), SCREEN);
        assert!(matches!(app.screen, Screen::Start { .. }));
        assert!(!cancel.is_cancelled());
    }

    /// Answers without a network: the models it lists, and whether they fit.
    struct FakeNet {
        models: Vec<String>,
        reject: bool,
        fits: bool,
    }

    impl accounts::Net for FakeNet {
        fn models(
            &self,
            _: &'static forge::providers::catalog::ProviderInfo,
            _: String,
            _: Option<String>,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<Vec<String>, forge::providers::provider::ProviderError>,
                    > + Send,
            >,
        > {
            let (models, reject) = (self.models.clone(), self.reject);
            Box::pin(async move {
                if reject {
                    Err(forge::providers::provider::ProviderError::Auth("no".into()))
                } else {
                    Ok(models)
                }
            })
        }

        fn verdict(
            &self,
            _: &'static forge::providers::catalog::ProviderInfo,
            _: String,
            _: Option<String>,
            model: String,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = forge::providers::qualify::Verdict> + Send>,
        > {
            use forge::providers::qualify::{Check, Status, Verdict};
            let fits = self.fits;
            Box::pin(async move {
                Verdict {
                    model,
                    checks: vec![Check {
                        name: "tool call",
                        required: true,
                        status: if fits {
                            Status::Pass
                        } else {
                            Status::Fail("ignored the tool".into())
                        },
                    }],
                }
            })
        }
    }

    fn account_app(rt: &tokio::runtime::Runtime, home: &Path, net: FakeNet) -> App {
        std::fs::create_dir_all(home).unwrap();
        let mut app = App::new(&home.join("sessions"), rt.handle().clone(), Vec::new());
        app.accounts.net = std::sync::Arc::new(net);
        app.accounts.env = std::sync::Arc::new(test_env);
        app
    }

    /// Keys stay in memory in tests: never the real keychain.
    fn test_env(name: &str) -> Option<String> {
        (name == "FORGE_SECRET_STORE").then(|| "memory".to_owned())
    }

    /// Tick until the overlay stops saying it is working.
    fn settle(app: &mut App) {
        for _ in 0..200 {
            app.tick();
            let busy = matches!(&app.overlay, Some(Overlay::Account(f)) if matches!(**f, accounts::Flow::Working { .. }));
            if !busy {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("still working");
    }

    const SECRET: &str = "sk-test-0123456789abcdef";

    #[test]
    fn the_picker_hides_non_text_models_and_says_so_but_an_exact_id_still_works() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let net = FakeNet {
            models: ["gpt-a", "dall-e-3", "whisper-1", "gpt-b"]
                .map(String::from)
                .into(),
            reject: false,
            fits: true,
        };
        let mut app = account_app(&rt, dir.path(), net);
        type_str(&mut app, "/connect");
        app.on_key(press(KeyCode::Enter), SCREEN);
        app.on_key(press(KeyCode::Down), SCREEN);
        app.on_key(press(KeyCode::Enter), SCREEN);
        type_str(&mut app, SECRET);
        app.on_key(press(KeyCode::Enter), SCREEN);
        settle(&mut app);
        let shown = render(&app);
        println!("{shown}");
        assert!(
            shown.contains("gpt-a") && shown.contains("gpt-b"),
            "{shown}"
        );
        assert!(
            !shown.contains("dall-e-3") && !shown.contains("whisper-1"),
            "{shown}"
        );
        assert!(
            shown.contains("2 image, speech or embedding models hidden"),
            "{shown}"
        );

        // An exact id typed is used, and still goes through the probe.
        type_str(&mut app, "whisper-1");
        app.on_key(press(KeyCode::Enter), SCREEN);
        settle(&mut app);
        let sel = forge::providers::selection::Selection::in_dir(dir.path())
            .selected()
            .unwrap()
            .unwrap();
        assert_eq!(sel.model, "whisper-1");
    }

    #[test]
    fn connect_picks_a_provider_asks_the_key_hidden_and_saves_only_a_working_model() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let net = FakeNet {
            models: vec!["gpt-a".into(), "gpt-b".into()],
            reject: false,
            fits: true,
        };
        let mut app = account_app(&rt, dir.path(), net);
        type_str(&mut app, "/connect");
        app.on_key(press(KeyCode::Enter), SCREEN);
        let shown = render(&app);
        assert!(
            shown.contains("OpenRouter") && shown.contains("Ollama"),
            "{shown}"
        );

        // openai is second in the catalog.
        app.on_key(press(KeyCode::Down), SCREEN);
        app.on_key(press(KeyCode::Enter), SCREEN);
        type_str(&mut app, SECRET);
        let shown = render(&app);
        assert!(
            !shown.contains(SECRET),
            "the key must not be drawn: {shown}"
        );
        assert!(shown.contains("••••"), "{shown}");
        // Boundary: it went into the overlay, not the draft that would be a task.
        assert!(app.draft().is_empty());
        app.on_key(press(KeyCode::Enter), SCREEN);
        assert!(
            !dir.path().join("credentials.json").exists(),
            "nothing is saved before the model passes"
        );
        settle(&mut app);
        assert!(render(&app).contains("gpt-b"));

        app.on_key(press(KeyCode::Down), SCREEN);
        app.on_key(press(KeyCode::Enter), SCREEN);
        settle(&mut app);

        assert!(app.overlay.is_none());
        let sel = forge::providers::selection::Selection::in_dir(dir.path())
            .selected()
            .unwrap()
            .unwrap();
        assert_eq!(
            (sel.provider.as_str(), sel.model.as_str()),
            ("openai", "gpt-b")
        );
        let stored = forge::providers::vault::Vault::open(dir.path(), &test_env)
            .get("openai")
            .unwrap()
            .unwrap();
        assert_eq!(stored.expose(), SECRET);
        let Screen::Start { notice, .. } = &app.screen else {
            panic!()
        };
        assert!(notice.as_deref().is_some_and(|n| n.contains("gpt-b")));
        assert_eq!(
            app.level,
            Level::Good,
            "a working connect is not drawn as an error"
        );
    }

    #[test]
    fn a_rejected_key_goes_back_to_the_key_step_and_saves_nothing() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let net = FakeNet {
            models: vec![],
            reject: true,
            fits: true,
        };
        let mut app = account_app(&rt, dir.path(), net);
        type_str(&mut app, "/connect");
        app.on_key(press(KeyCode::Enter), SCREEN);
        app.on_key(press(KeyCode::Enter), SCREEN);
        type_str(&mut app, SECRET);
        app.on_key(press(KeyCode::Enter), SCREEN);
        settle(&mut app);
        let shown = render(&app);
        assert!(shown.contains("rejected that key"), "{shown}");
        assert!(!shown.contains(SECRET));
        assert!(!dir.path().join("credentials.json").exists());
    }

    #[test]
    fn a_model_that_fails_its_test_is_kept_only_by_a_deliberate_u() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let net = FakeNet {
            models: vec!["weak".into()],
            reject: false,
            fits: false,
        };
        let mut app = account_app(&rt, dir.path(), net);
        type_str(&mut app, "/connect");
        app.on_key(press(KeyCode::Enter), SCREEN);
        app.on_key(press(KeyCode::Down), SCREEN);
        app.on_key(press(KeyCode::Enter), SCREEN);
        type_str(&mut app, SECRET);
        app.on_key(press(KeyCode::Enter), SCREEN);
        settle(&mut app);
        app.on_key(press(KeyCode::Enter), SCREEN);
        settle(&mut app);
        let shown = render(&app);
        assert!(
            shown.contains("FAIL") && shown.contains("ignored the tool"),
            "{shown}"
        );
        // A stray Enter keeps nothing.
        app.on_key(press(KeyCode::Enter), SCREEN);
        assert!(
            forge::providers::selection::Selection::in_dir(dir.path())
                .selected()
                .unwrap()
                .is_none()
        );
        app.on_key(press(KeyCode::Char('u')), SCREEN);
        assert_eq!(
            forge::providers::selection::Selection::in_dir(dir.path())
                .selected()
                .unwrap()
                .unwrap()
                .model,
            "weak"
        );
    }

    #[test]
    fn model_needs_a_connected_provider_then_lists_its_models_and_never_copies_an_env_key() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let net = FakeNet {
            models: vec!["m1".into(), "m2".into()],
            reject: false,
            fits: true,
        };
        let mut app = account_app(&rt, dir.path(), net);
        type_str(&mut app, "/model");
        app.on_key(press(KeyCode::Enter), SCREEN);
        let Screen::Start { notice, .. } = &app.screen else {
            panic!()
        };
        assert!(notice.as_deref().is_some_and(|n| n.contains("/connect")));

        // Connected through an environment key: used, never stored.
        forge::providers::selection::Selection::in_dir(dir.path())
            .select("openai", "m1")
            .unwrap();
        app.accounts.env = std::sync::Arc::new(|name| match name {
            "OPENAI_API_KEY" => Some("sk-from-env-0123456789".to_owned()),
            _ => test_env(name),
        });
        type_str(&mut app, "/model");
        app.on_key(press(KeyCode::Enter), SCREEN);
        settle(&mut app);
        assert!(render(&app).contains("m2"));
        type_str(&mut app, "m2");
        app.on_key(press(KeyCode::Enter), SCREEN);
        settle(&mut app);
        assert!(app.overlay.is_none());
        assert_eq!(
            forge::providers::selection::Selection::in_dir(dir.path())
                .selected()
                .unwrap()
                .unwrap()
                .model,
            "m2"
        );
        assert!(
            !dir.path().join("credentials.json").exists(),
            "an environment key is not copied to disk"
        );
    }

    #[test]
    fn the_model_list_shows_each_models_price_when_the_list_has_one() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let net = FakeNet {
            models: vec!["priced".into(), "mystery".into()],
            reject: false,
            fits: true,
        };
        let mut app = account_app(&rt, dir.path(), net);
        let mut book = forge::providers::pricing::PriceBook::default();
        book.insert(
            "openai",
            "priced",
            forge::providers::pricing::Price {
                input: 2.0,
                output: 10.0,
                cache_read: None,
            },
        );
        book.save(dir.path()).unwrap();
        forge::providers::selection::Selection::in_dir(dir.path())
            .select("openai", "priced")
            .unwrap();
        app.accounts.env = std::sync::Arc::new(|n| match n {
            "OPENAI_API_KEY" => Some("sk-env-0123456789ab".to_owned()),
            _ => test_env(n),
        });
        type_str(&mut app, "/model");
        app.on_key(press(KeyCode::Enter), SCREEN);
        settle(&mut app);
        let shown = render(&app);
        assert!(shown.contains("$2 in / $10 out per 1M"), "{shown}");
        // No price is shown as nothing, never as free.
        let mystery = shown.lines().find(|l| l.contains("mystery")).unwrap();
        assert!(
            !mystery.contains('$') && !mystery.contains("free"),
            "{mystery}"
        );
    }
}
