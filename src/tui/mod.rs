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
mod ask;
mod plugins;
mod changes;
mod commands;
mod config;
mod draft;
mod graphics;
mod keymap;
mod markdown;
mod select;
mod skills;
mod metrics;
mod status;
mod subagents;
mod watch;
mod workspace;

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use forge::security::permissions::PermissionMode;
use forge::session::control::{Reply, Request, ask, send};
use forge::session::state::session_state;
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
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

/// `init` switches to the alternate screen and raw mode, and installs a panic
/// hook that undoes both, so a crash does not leave the shell unusable.
///
/// What to show first: an existing session (`session`), a new one for
/// `prompt`, or an empty input line. `worker_args` are the model, mode and
/// other options a new session is started with, minus the prompt. Returns the
/// id of the session that was on screen last, so the caller can say how to
/// get back to it.
/// The plugin forge offers on first run, where it comes from, and the file that records
/// that it was offered. The harness does not ship it; it is installed like any plugin.
const OFFERED_PLUGIN: &str = "quince";
const OFFERED_SOURCE: &str = "https://github.com/adeshboudh/quince";
const OFFER_MARKER: &str = "offered-quince";

pub fn run(
    sessions: &Path,
    runtime: Handle,
    worker_args: Vec<String>,
    session: Option<String>,
    prompt: Option<String>,
) -> io::Result<Option<String>> {
    let mut app = App::new(sessions, runtime, worker_args);
    let (session_is_none, prompt_is_none) = (session.is_none(), prompt.is_none());
    // Opened before the terminal is taken over, so an error prints normally.
    if let Some(id) = session {
        app.open(&id).map_err(io::Error::other)?;
    } else if let Some(prompt) = prompt {
        app.start(prompt).map_err(io::Error::other)?;
    }
    app.graphics = graphics::detect(|name| std::env::var(name).ok());
    if session_is_none && prompt_is_none {
        app.offer_plugin();
    }
    let mut terminal = ratatui::init();
    // Without this a pasted line break arrives as an Enter keypress and sends
    // the message half-pasted. With it the terminal wraps a paste in markers
    // and it comes as one `Event::Paste`.
    let _ = ratatui::crossterm::execute!(io::stdout(), EnableBracketedPaste);
    // Clicks. While this is on the terminal's own text selection needs Shift
    // held, which is the price of a clickable button; and the wheel, which a
    // terminal in the alternate screen turns into arrow keys, arrives here as
    // events instead (see `on_mouse`).
    let _ = ratatui::crossterm::execute!(io::stdout(), EnableMouseCapture);
    let result = event_loop(&mut terminal, &mut app);
    // Take the picture down before the screen is given back.
    app.logo_want.set(None);
    let _ = app.sync_graphics(terminal.backend_mut());
    let _ = ratatui::crossterm::execute!(io::stdout(), DisableMouseCapture);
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
    /// How far the person moved the side panel from its default width. Shared
    /// by the start screen and the screen a run opens.
    side_delta: i16,
    /// The sub-agents screen, drawn over the session while it is open.
    subs: Option<subagents::Subs>,
    /// Text being selected with the mouse on the chat screen, and what the
    /// last frame found under it (read from the cells, so it is set in `draw`).
    select: select::Select,
    /// The mouse went down in the input box, so a drag selects there.
    in_box: bool,
    picked: std::cell::RefCell<String>,
    /// The last text copied, so a test can see it. The clipboard itself is
    /// not touched under test.
    copied: Option<String>,
    /// Which key does what, and what was wrong with `keybindings.json`.
    keys: keymap::Keymap,
    key_problems: Vec<String>,
    /// The permission mode a new session, or a resumed one, starts in.
    mode: PermissionMode,
    /// The picture protocol this terminal speaks, if any. Found in `run`, so a
    /// test's screen is always the character version.
    graphics: Option<graphics::Protocol>,
    /// Where the logo image should be after this frame, set while drawing...
    logo_want: std::cell::Cell<Option<Rect>>,
    /// ...and where the terminal has it now.
    logo_shown: Option<Rect>,
    /// Branch and directory for the start screen's header, read on the
    /// refresh timer. `None` when turned off in /config.
    start_place: Option<workspace::Place>,
    /// A newer forge than this one, as `1.2.3`.
    newer: Option<String>,
    /// What the start screen says is in use: the chosen model, read from the
    /// selection file when the readings refresh, not on every frame.
    start_model: Option<String>,
    sampler: Sampler,
    next_refresh: Instant,
    /// Which row of the `/` popup is highlighted.
    cmd_sel: usize,
    /// How the current notice looks: green for done, red for failed.
    level: Level,
    /// For animation: frames come from how long the TUI has been up.
    started: Instant,
    accounts: accounts::Accounts,
    /// A full-screen-ish list on top of everything (`/help`, `/sessions`).
    overlay: Option<Overlay>,
    /// The call whose questions were already put on the screen, so a form the
    /// person closed does not come back on the next tick. `/questions` brings
    /// it back.
    ask_shown: Option<String>,
    /// Where `/skill` looks: the project folder and the user's home.
    skill_dirs: (PathBuf, Option<PathBuf>),
}

enum Overlay {
    Help,
    /// Every key with what it does, built from the keymap when opened.
    Keybindings {
        rows: Vec<(String, String)>,
        problems: Vec<String>,
        file: String,
    },
    /// (id, one line about it); Enter opens the highlighted one.
    Sessions {
        items: Vec<(String, String)>,
        sel: usize,
    },
    /// `/connect` and `/model`; may hold a key, so nothing here is `Debug`.
    Account(Box<accounts::Flow>),
    /// `/config`.
    Config(Box<config::Config>),
    /// `/plugins`.
    Plugins(Box<plugins::Plugins>),
    /// `/skills`.
    Skills(Box<skills::Skills>),
    /// `/undo`: what it would do, until the person says yes. `top` is the first
    /// row shown, for a list longer than the screen.
    Undo {
        pending: Box<forge::undo::Pending>,
        top: usize,
    },
    /// The questions the agent stopped on (`ask_user`).
    Ask(Box<ask::Form>),
}

impl App {
    fn new(sessions: &Path, runtime: Handle, worker_args: Vec<String>) -> Self {
        let (keys, key_problems) = keymap::Keymap::load(sessions.parent().unwrap_or(sessions));
        // The mode forge was started with is in the arguments it passes on.
        let mode = if worker_args.iter().any(|a| a == crate::SKIP) {
            PermissionMode::Bypass
        } else {
            worker_args
                .windows(2)
                .find(|w| w[0] == "--mode")
                .and_then(|w| PermissionMode::from_label(&w[1]))
                .unwrap_or_default()
        };
        Self {
            mode,
            graphics: None,
            logo_want: std::cell::Cell::new(None),
            logo_shown: None,
            keys,
            key_problems: key_problems.clone(),
            sessions: sessions.to_owned(),
            runtime: runtime.clone(),
            worker_args,
            screen: Screen::Start {
                draft: Draft::default(),
                // A bad keybindings.json is said once, where it is seen.
                notice: key_problems
                    .first()
                    .map(|p| format!("{p} (see /keybindings)")),
            },
            last: None,
            reading: Reading::default(),
            cpu_history: Vec::new(),
            start_place: None,
            newer: None,
            start_esc: None,
            quit_armed: None,
            kill_armed: None,
            side_delta: 0,
            subs: None,
            select: select::Select::default(),
            in_box: false,
            picked: std::cell::RefCell::new(String::new()),
            copied: None,
            cwd_path: std::env::current_dir()
                .ok()
                .map(|d| workspace::tidy(&d, forge::platform::home_dir().as_deref()))
                .unwrap_or_else(|| "?".into()),
            start_model: chosen_model(sessions.parent().unwrap_or(sessions)),
            sampler: Sampler::default(),
            next_refresh: Instant::now(),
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
            ask_shown: None,
            skill_dirs: (
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                forge::platform::home_dir(),
            ),
        }
    }

    fn draft(&self) -> &str {
        match &self.screen {
            Screen::Start { draft, .. } => draft.raw(),
            Screen::Watch(watch) => watch.draft_text(),
        }
    }

    fn draft_mut(&mut self) -> &mut Draft {
        match &mut self.screen {
            Screen::Start { draft, .. } => draft,
            Screen::Watch(watch) => watch.draft_mut(),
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
    /// with a slash).
    fn popup(&self) -> Option<Vec<&'static Command>> {
        let in_session = match &self.screen {
            Screen::Watch(w) if w.has_question() => return None,
            Screen::Watch(_) => true,
            Screen::Start { .. } => false,
        };
        commands::query(self.draft()).map(|q| commands::matching(q, in_session))
    }

    /// Watch an existing session.
    fn open(&mut self, id: &str) -> Result<(), String> {
        let mut watch = Watch::new(&self.sessions, id).map_err(|e| e.to_string())?;
        // Another session: the old one's workers are not this one's.
        self.subs = None;
        watch.side_delta = self.side_delta;
        watch.keys = self.keys.clone();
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
        let args = self.args_in(self.mode);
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
        if let Some(Overlay::Plugins(screen)) = &mut self.overlay {
            screen.tick();
        }
        if let Some(Overlay::Skills(screen)) = &mut self.overlay {
            screen.tick();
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
        self.open_questions(false);
        if let (Some(subs), Screen::Watch(watch)) = (&mut self.subs, &self.screen) {
            subs.refresh(watch);
        }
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
        // The check runs in the background, so its answer may come any second.
        self.newer = crate::update::available(&self.accounts.dir);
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

    /// How long the loop may sleep waiting for a key.
    fn wait(&self) -> Duration {
        let until_refresh = self.next_refresh.saturating_duration_since(Instant::now());
        match self.screen {
            Screen::Start { .. } => until_refresh,
            Screen::Watch(_) => until_refresh.min(FOLLOW),
        }
    }

    /// Bring the terminal's picture to where the last frame wanted it: nothing
    /// when it is already there. Written after the frame, because ratatui
    /// writes only the cells that changed and would never mention a picture.
    fn sync_graphics(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        let want = self.logo_want.get();
        let Some(protocol) = self.graphics else {
            return Ok(());
        };
        if want == self.logo_shown {
            return Ok(());
        }
        if self.logo_shown.is_some() {
            out.write_all(&graphics::clear(protocol))?;
        }
        if let Some(at) = want {
            out.write_all(&graphics::place(protocol, at.x, at.y, at.width, at.height))?;
        }
        self.logo_shown = want;
        out.flush()
    }

    fn draw(&self, frame: &mut Frame) {
        self.logo_want.set(None);
        let [body, bar] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(frame.area());
        let found = self.popup();
        let popup = found.as_deref().map(|f| (f, self.cmd_sel));
        let keys: Vec<(String, &str)> = match &self.screen {
            Screen::Start { draft, notice } => {
                self.draw_start(frame, body, draft, notice.as_deref(), popup);
                // The shortcuts are behind /keybindings, not on the screen.
                Vec::new()
            }
            Screen::Watch(watch) => {
                let look = watch::Look {
                    reading: &self.reading,
                    level: self.level,
                    // About 12 frames a second: fast enough to read as motion.
                    tick: (self.started.elapsed().as_millis() / 80) as u64,
                };
                let ask = match &self.overlay {
                    Some(Overlay::Ask(form)) => Some(&**form),
                    _ => None,
                };
                match &self.subs {
                    Some(subs) => {
                        subs.draw(frame, body, look.tick, watch.sidebar_width(body.width));
                        if let Some(area) = subs.transcript()
                            && self.select.is_active()
                        {
                            *self.picked.borrow_mut() =
                                self.select.paint(frame.buffer_mut(), area);
                        }
                    }
                    None => {
                        watch::draw(frame, body, watch, &look, popup, ask);
                        // After the screen, so the highlight is over its
                        // cells and the text is read from them.
                        if let Some(area) = watch.transcript.get()
                            && self.select.is_active()
                        {
                            *self.picked.borrow_mut() =
                                self.select.paint(frame.buffer_mut(), area);
                        }
                    }
                }
// The shortcuts are behind /keybindings, not on the screen.
                Vec::new()
            }
        };
        let keys: Vec<(&str, &str)> = keys.iter().map(|(k, w)| (k.as_str(), *w)).collect();
        status::draw(
            frame,
            bar,
            &keys,
            Some(status::Telemetry {
                reading: &self.reading,
                history: &self.cpu_history,
            }),
        );
        // The questions are drawn inside the watch screen, under the input.
        if let Some(overlay) = &self.overlay
            && !matches!(overlay, Overlay::Ask(_))
        {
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
    /// The input box, built like the working screen's (`watch::draw_input`):
    /// a raised block, a `› ` prompt, and a line of status on the top edge at
    /// the right. Here there is no run yet, so the status is "ready".
    fn draw_prompt(&self, frame: &mut Frame, area: Rect, draft: &Draft) {
        let dim = Style::new().fg(Color::Rgb(0x9a, 0x8e, 0x80));
        let surface = Style::new().bg(watch::RAISED);
        let mut status = vec![
            Span::styled("● ", Style::new().fg(Color::Rgb(0x8f, 0xbf, 0x7f))),
            Span::styled("ready", dim),
            Span::styled(" · new session", dim),
        ];
        if !draft.is_empty() {
            let (count, lines) = draft.size();
            status.push(Span::styled(
                if lines > 1 {
                    format!(" · {count} chars · {lines} lines")
                } else {
                    format!(" · {count} chars")
                },
                dim,
            ));
        }
        status.push(Span::raw(" "));
        status.insert(0, Span::raw(" "));
        let block = Block::bordered()
            .title(Line::from(status).right_aligned())
            .style(surface)
            .border_style(Style::new().fg(watch::mode_color(self.mode.label())));
        let inner = block.inner(area);
        let mut rows = draft.lines(
            (inner.width as usize).saturating_sub(2),
            INPUT_ROWS,
            surface,
            Span::styled("› ", surface.fg(Color::Rgb(0xf0, 0xa0, 0x4b))),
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
        draft.drawn_in(watch::text_area(inner));
        frame.render_widget(Paragraph::new(rows).block(block), area);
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
        // The same width the working screen gives its sidebar at rest.
        let side_w = watch::resting_sidebar(area.width, self.side_delta);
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
        // Nothing under the mode row: the working screen has nothing there, and
        // the box must not move when the first message switches to it. A
        // notice goes at the left of the mode row instead.
        let hint_h = 0;
        // The box grows with what is typed, up to INPUT_ROWS, as the working
        // screen's does.
        let typed = draft.height((main.width as usize).saturating_sub(4), INPUT_ROWS) as u16;
        let input_h = (typed + 2).min(main.height.saturating_sub(hint_h + 4).max(3));
        // A picture wants more room than the four-row glyph: twice the size,
        // 16 by 8 cells (a cell is about twice as tall as it is wide, so that
        // is a square). It asks for its height whether or not an overlay is
        // open, so the text does not jump when one opens.
        let room = main.height.saturating_sub(input_h + hint_h + 1);
        let big = self.graphics.is_some() && room >= graphics::LOGO_ROWS;
        let want_top = if big { graphics::LOGO_ROWS } else { 5 };
        let [top, _, input, mode_row] = Layout::vertical([
            Constraint::Length(want_top.min(room)),
            Constraint::Fill(1),
            Constraint::Length(input_h),
            Constraint::Length(1),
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
            let art_w = if big { graphics::LOGO_COLS + 2 } else { 9 };
            let [art, text] =
                Layout::horizontal([Constraint::Length(art_w), Constraint::Min(0)]).areas(top);
            // With a terminal that can draw a picture, the cells stay empty and
            // the picture goes over them (after the frame: `sync_graphics`).
            // Not under an overlay: it would show through the cleared cells.
            if big && self.overlay.is_none() {
                self.logo_want.set(Some(Rect {
                    x: art.x + 1,
                    width: graphics::LOGO_COLS,
                    height: graphics::LOGO_ROWS,
                    ..art
                }));
            } else {
                let lines: Vec<Line> = rows
                    .iter()
                    .enumerate()
                    .map(|(i, r)| Line::styled(format!(" {r}"), if i == 0 { spark } else { anvil }))
                    .collect();
                frame.render_widget(Paragraph::new(lines), art);
            }
            // One row lower than the logo's top: the spark sits alone above
            // them, and the three lines read beside the anvil.
            // With the big picture, in the middle of its height instead.
            let drop = if big { 3 } else { 1 };
            let text = Rect {
                y: text.y + drop,
                height: text.height.saturating_sub(drop),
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
                    // A line and not a pop-up: it must not stand between a
                    // person and the box they came to type in. "Quit", because
                    // typed here the command would go to the model.
                    Line::from(Span::styled(
                        self.newer.as_ref().map_or_else(String::new, |v| {
                            format!("v{v} is out · quit and run: forge update")
                        }),
                        Style::new().fg(Color::Rgb(0x8f, 0xbf, 0x7f)),
                    )),
                ]),
                text,
            );
        }
        self.draw_prompt(frame, centred(input), draft);
        // With a notice to show, the mode gives up its sentence so the notice
        // has the row's left side.
        let mode = if notice.is_some() {
            watch::mode_line_short(self.mode.label())
        } else {
            watch::mode_line(self.mode.label())
        };
        let mode_w = mode.width() as u16;
        let row = centred(mode_row);
        frame.render_widget(Paragraph::new(mode).alignment(Alignment::Right), row);
        if let Some((found, selected)) = popup {
            commands::draw_popup(frame, main, centred(input), found, selected);
        }
        if let Some(notice) = notice {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    watch_clean(notice),
                    Style::new().fg(self.level.color()),
                )),
                Rect {
                    width: row.width.saturating_sub(mode_w + 2),
                    ..row
                },
            );
        }
        if side_w > 0 {
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(vec![
                        Span::styled("model ", dim),
                        Span::raw(self.start_model().to_owned()),
                    ]),
                    // Nothing has run: there is no context in use and nothing spent.
                    Line::from(vec![Span::styled("ctx ", dim), Span::raw("--")]),
                    Line::from(vec![Span::styled("cost ", dim), Span::raw("$0.0000")]),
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

    /// The arguments for a worker, with this mode in place of the one forge
    /// was started with.
    fn args_in(&self, mode: PermissionMode) -> Vec<String> {
        let mut args = self.worker_args.clone();
        // This screen can show `ask_user`'s questions, so the worker may ask.
        if !args.iter().any(|a| a == "--ask-user") {
            args.push("--ask-user".to_owned());
        }
        // Started with the flag, it stays: `set_mode` never leaves it.
        if mode == PermissionMode::Bypass {
            return args;
        }
        match args.iter().position(|a| a == "--mode") {
            Some(at) if at + 1 < args.len() => args[at + 1] = mode.label().to_owned(),
            _ => args.extend(["--mode".to_owned(), mode.label().to_owned()]),
        }
        args
    }

    /// Switch mode: now for a session that is running, else for the next run.
    /// Never to or from bypass (see `PermissionMode::next`).
    fn set_mode(&mut self, label: &str) {
        let Some(mode) = PermissionMode::from_label(label) else {
            return;
        };
        // The next mode after bypass is bypass. Taken at its word, that key in
        // a bypass session somebody else started would put this screen, and the
        // next session it starts, in bypass too.
        if mode == PermissionMode::Bypass || self.mode == PermissionMode::Bypass {
            return;
        }
        match &mut self.screen {
            Screen::Start { .. } => self.mode = mode,
            Screen::Watch(watch) => {
                let running = !watch.over();
                watch.show_mode(label);
                self.mode = mode;
                if running {
                    let result = self.send(Request::SetMode {
                        mode: label.to_owned(),
                    });
                    if let Err(error) = result {
                        self.note(Err(error));
                    }
                }
            }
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
        // Typing, or any key, ends a selection: it is only for the mouse.
        self.select.clear();
        let in_form = matches!(self.overlay, Some(Overlay::Account(_) | Overlay::Ask(_)));
        // With text selected in the box, Ctrl+C copies it, as everywhere else.
        // It also drops the selection, so the next Ctrl+C is about leaving:
        // a selection can never keep someone from quitting.
        if self.overlay.is_none()
            && self.subs.is_none()
            && key.code == KeyCode::Char('c')
            && key.modifiers == KeyModifiers::CONTROL
            && let Some(text) = self.draft_mut().selected()
        {
            self.disarm();
            self.draft_mut().deselect();
            self.copy(text);
            return Flow::Continue;
        }
        let chord = |armed: &mut Option<Instant>| {
            let again = armed.is_some_and(|at| at.elapsed() < CHORD_WINDOW);
            *armed = (!again).then(Instant::now);
            again
        };
        if !in_form && self.keys.is(keymap::Bind::Quit, &key) {
            self.kill_armed = None;
            if chord(&mut self.quit_armed) {
                return Flow::Quit;
            }
            self.notify_with(
                format!(
                    "{} again to quit · the agent keeps running",
                    self.keys.label(keymap::Bind::Quit)
                ),
                Level::Info,
            );
            return Flow::Continue;
        }
        if !in_form && self.keys.is(keymap::Bind::Kill, &key) {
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
            self.notify_with(
                format!(
                    "{} again to stop the agent and quit",
                    self.keys.label(keymap::Bind::Kill)
                ),
                Level::Bad,
            );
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
        // The paste key: read the clipboard and paste it as the terminal's
        // own paste would have (a block when long, opened by a second press).
        if self.keys.is(keymap::Bind::Paste, &key) && self.subs.is_none() {
            // Under test the "clipboard" is the last thing copied.
            let text = if cfg!(test) {
                self.copied.clone()
            } else {
                select::from_clipboard()
            };
            match text {
                Some(text) => self.on_paste(&text),
                None => self.notify("nothing to paste (needs wl-paste, xclip or pbpaste)".into()),
            }
            return Flow::Continue;
        }
        // An Esc that closes one of these must not be the first half of a
        // double-Esc, or be followed by one that stops the agent.
        if (key.code == KeyCode::Esc || self.keys.is(keymap::Bind::Interrupt, &key))
            && (self.overlay.is_some() || self.subs.is_some() || self.popup().is_some())
            && let Screen::Watch(watch) = &mut self.screen
        {
            watch.esc_was_used();
        }
        if self.overlay.is_some() {
            return self.on_overlay_key(key);
        }
        // The sub-agents screen takes the keys while it is open: select a
        // worker, or leave. Ctrl+C and Ctrl+K were handled before this.
        if let Some(subs) = &mut self.subs {
            if matches!(subs.on_key(key), subagents::Next::Close) {
                self.subs = None;
            }
            return Flow::Continue;
        }
        // Ctrl+P is opencode's palette key; here it just types the slash.
        if self.keys.is(keymap::Bind::Palette, &key) && self.draft().is_empty() {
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
        // `/skill <name>` has a space in it, so the popup never sees it: Enter
        // on a finished one starts the skill (and is never sent as text).
        if key.code == KeyCode::Enter
            && key.modifiers.is_empty()
            && !matches!(&self.screen, Screen::Watch(w) if w.has_question())
            && let Some(name) = commands::skill_arg(self.draft())
        {
            return self.start_skill(name.to_owned());
        }
        // `/rename <name>` likewise: a name is a phrase, so it has spaces.
        if key.code == KeyCode::Enter
            && key.modifiers.is_empty()
            && !matches!(&self.screen, Screen::Watch(w) if w.has_question())
            && matches!(&self.screen, Screen::Watch(_))
            && let Some(name) = commands::rename_arg(self.draft())
        {
            return self.rename(name.to_owned());
        }
        self.on_screen_key(key, screen)
    }

    /// `/rename <name>`: record a name for the open session. The log is
    /// written by `session::name::rename`, which refuses while a worker holds
    /// it; the screen says so and keeps the draft, so it can be sent again.
    fn rename(&mut self, name: String) -> Flow {
        let Screen::Watch(watch) = &self.screen else {
            return Flow::Continue;
        };
        match forge::session::name::rename(&self.sessions, &watch.id, &name) {
            Ok(done) => {
                self.set_draft(String::new());
                self.notify_with(format!("named: {done}"), Level::Info);
            }
            Err(error) => self.notify(error.to_string()),
        }
        Flow::Continue
    }

    /// `/undo`: work out what it would do and ask. NAIVE: the screen waits while
    /// git compares the workspace, a few milliseconds here and longer in a very
    /// large one.
    fn ask_undo(&mut self) {
        let Screen::Watch(watch) = &self.screen else {
            return;
        };
        // `sessions` is `<home>/.forge-agent/sessions`.
        let Some(home) = self.sessions.ancestors().nth(2) else {
            return self.notify("no home folder, so there are no snapshots".into());
        };
        let opening = forge::undo::Pending::open(home, &self.sessions, &watch.id);
        match self.runtime.block_on(opening) {
            Ok(pending) => {
                self.overlay = Some(Overlay::Undo {
                    pending: Box::new(pending),
                    top: 0,
                });
            }
            Err(why) => self.notify(why),
        }
    }

    /// Only `y` undoes. Not Enter: the one that ran `/undo`, pressed twice,
    /// would delete files nobody had read the names of.
    fn on_undo_key(&mut self, key: KeyEvent) {
        let Some(Overlay::Undo { pending, top }) = &mut self.overlay else {
            return;
        };
        match key.code {
            KeyCode::Up => *top = top.saturating_sub(1),
            KeyCode::Down => *top = (*top + 1).min(undo_rows(&pending.plan).len() - 1),
            KeyCode::Esc | KeyCode::Char('n') => self.overlay = None,
            KeyCode::Char('y') => {
                let Some(Overlay::Undo { pending, .. }) = self.overlay.take() else {
                    return;
                };
                match self.runtime.block_on(pending.confirm()) {
                    Ok(done) => self.notify_with(
                        format!(
                            "undone: {} put back, {} deleted, {} left",
                            done.restore.len(),
                            done.remove.len(),
                            done.skipped.len()
                        ),
                        Level::Info,
                    ),
                    Err(why) => self.notify(why),
                }
            }
            _ => {}
        }
    }

    /// Put the agent's questions on the screen when it has stopped on some.
    /// Not over another overlay, and not again after the person closed them
    /// (unless `again`, which is `/questions`).
    fn open_questions(&mut self, again: bool) {
        // Not under another screen: the form is drawn in the watch screen, so
        // with the sub-agents screen up it would take the keys unseen.
        if self.overlay.is_some() || self.subs.is_some() {
            return;
        }
        let Screen::Watch(watch) = &self.screen else {
            return;
        };
        let Some((id, questions)) = watch.pending_ask() else {
            if again {
                self.notify_with("the agent has no open questions".into(), Level::Info);
            }
            return;
        };
        if !again && self.ask_shown.as_deref() == Some(id) {
            return;
        }
        let form = ask::Form::new(questions.to_vec());
        self.ask_shown = Some(id.to_owned());
        self.overlay = Some(Overlay::Ask(Box::new(form)));
    }

    fn notice_no_home(&mut self) {
        self.notify("no home folder, so there is nowhere skills could be installed".into());
    }

    /// `/skill <name>`: the skill's text goes in as the user's own message, to
    /// start a task from the start screen or to continue the open session.
    /// The model cannot do this for itself: `load_skill` refuses a user-only
    /// skill, so this is the only way in (and the transcript shows all of it).
    fn start_skill(&mut self, name: String) -> Flow {
        let (workspace, home) = self.skill_dirs.clone();
        let skills =
            forge::skills::with_builtin(forge::skills::discover(&workspace, home.as_deref()));
        let text = match forge::skills::start_message(&skills, &name, &workspace) {
            Ok(text) => text,
            Err(why) => {
                self.notify(why);
                return Flow::Continue;
            }
        };
        // A failure keeps the draft, so it can be sent again.
        if matches!(self.screen, Screen::Start { .. }) {
            if let Err(error) = self.start(text) {
                self.notify(error);
            }
        } else {
            match self.say(text) {
                Ok(()) => self.set_draft(String::new()),
                Err(error) => self.notify(error),
            }
        }
        Flow::Continue
    }

    /// A click on a button, or the wheel over the transcript. Only the left
    /// button, and only while nothing is covering the screen.
    fn on_mouse(&mut self, mouse: MouseEvent) {
        let (column, row) = (mouse.column, mouse.row);
        // The agent's questions leave the transcript in sight, and it may hold
        // what the answer depends on: it still scrolls. Every other overlay
        // covers it.
        if self.subs.is_none()
            && matches!(self.overlay, None | Some(Overlay::Ask(_)))
            && let Screen::Watch(watch) = &mut self.screen
        {
            let wheel = matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown);
            let jump = mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && watch.jump.get().is_some_and(|r| select::contains(r, (column, row)));
            if wheel || jump {
                // The rows move, and the selection is of cells: drop it.
                self.select.clear();
                if jump {
                    watch.jump_to_latest();
                } else {
                    watch.scroll_wheel(mouse.kind == MouseEventKind::ScrollUp);
                }
                return;
            }
        }
        if self.overlay.is_some() {
            return;
        }
        let area = match (&self.screen, &self.subs) {
            (_, Some(subs)) => subs.transcript(),
            (Screen::Watch(watch), None) => watch.transcript.get(),
            _ => None,
        };
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.select.clear();
                self.in_box = self.subs.is_none() && self.draft_mut().on_mouse(column, row, false);
                if self.in_box {
                    return;
                }
                if let Some(area) = area
                    && select::contains(area, (column, row))
                {
                    self.select.start((column, row));
                    self.picked.borrow_mut().clear();
                }
                if let Some(subs) = &mut self.subs {
                    if matches!(subs.on_click(column, row), subagents::Next::Close) {
                        self.subs = None;
                    }
                } else if let Screen::Watch(watch) = &self.screen
                    && let Some(r) = watch.button.get()
                    && column >= r.x
                    && column < r.x + r.width
                    && row >= r.y
                    && row < r.y + r.height
                {
                    self.subs = Some(subagents::Subs::open(&self.sessions, watch));
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.in_box => {
                self.draft_mut().on_mouse(column, row, true);
            }
            // Copied on release, like a selection in the transcript, and left
            // selected, so it can be typed over.
            MouseEventKind::Up(MouseButton::Left) if self.in_box => {
                self.in_box = false;
                if let Some(text) = self.draft_mut().selected() {
                    self.copy(text);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(area) = area {
                    self.select.drag((column, row), area);
                }
            }
            // Copy on release, as a terminal's own selection does on X11.
            MouseEventKind::Up(MouseButton::Left) => {
                if self.select.finish() {
                    let text = self.picked.borrow().clone();
                    self.copy(text);
                }
            }
            _ => {}
        }
    }

    /// Copy what the mouse selected, and say so (or say it was nothing).
    fn copy(&mut self, text: String) {
        if text.trim().is_empty() {
            return;
        }
        let note = if cfg!(test) {
            "the clipboard".to_owned()
        } else {
            select::to_clipboard(&text, &mut io::stdout()).to_owned()
        };
        let note = format!("copied {} characters to {note}", text.chars().count());
        match &mut self.subs {
            Some(subs) => subs.say(note),
            None => self.notify_with(note, Level::Info),
        }
        self.copied = Some(text);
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
            Some(Overlay::Ask(form)) => {
                form.paste(text);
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
            Screen::Start { .. } => return self.on_start_key(key, screen),
            Screen::Watch(watch) => watch.on_key(key, screen),
        };
        match action {
            Action::None => {}
            Action::SetMode { mode } => self.set_mode(&mode),
            Action::Undo => self.ask_undo(),
            Action::OpenSubagents => {
                if let Screen::Watch(watch) = &self.screen {
                    self.subs = Some(subagents::Subs::open(&self.sessions, watch));
                }
            }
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
                        always: false,
                    });
                    if let (Ok(()), Screen::Watch(watch)) = (&result, &mut self.screen) {
                        watch.answered(&id);
                    }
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
            Action::Answer { id, allow, always } => {
                let result = self.send(Request::Approve {
                    id: id.clone(),
                    allow,
                    always,
                });
                if let (Ok(()), Screen::Watch(watch)) = (&result, &mut self.screen) {
                    watch.answered(&id);
                }
                self.note(result.map(|()| String::new()));
            }
        }
        Flow::Continue
    }

    /// The first time the screen opens with no `quince` plugin, offer it: the install
    /// prompt with its address filled in. Asked once, ever: the marker is written before
    /// the offer is shown, so a no, an Esc or a failed clone is not asked again (the
    /// plugin stays one `/plugins` away). If the marker cannot be written, no offer is
    /// made, because an offer that cannot be remembered would repeat on every start.
    /// Nothing is installed here; the screen it opens does the looking and the asking.
    fn offer_plugin(&mut self) {
        let Some(home) = self.skill_dirs.1.clone() else { return };
        if forge::plugins::scan(&home).iter().any(|p| p.name == OFFERED_PLUGIN) {
            return;
        }
        let folder = home.join(".forge-agent");
        let marker = folder.join(OFFER_MARKER);
        if marker.exists()
            || std::fs::create_dir_all(&folder).is_err()
            || std::fs::write(&marker, "").is_err()
        {
            return;
        }
        self.overlay = Some(Overlay::Plugins(Box::new(plugins::Plugins::offer(&home, OFFERED_SOURCE))));
    }

    fn run_command(&mut self, cmd: Cmd) -> Flow {
        match cmd {
            Cmd::Exit => return Flow::Quit,
            Cmd::Help => self.overlay = Some(Overlay::Help),
            Cmd::Keybindings => {
                // The configurable keys come from the keymap; the plain ones
                // (typing, Enter, scrolling) are fixed and listed after them.
                let mut rows: Vec<(String, String)> = self
                    .keys
                    .rows()
                    .into_iter()
                    .map(|(k, what)| (k, what.to_owned()))
                    .collect();
                for (k, what) in [
                    ("Enter", "send; with a question open, allow"),
                    (
                        "↑ ↓",
                        "earlier / later message; ↓ again picks the sub-agents button",
                    ),
                    (
                        "← → · Home End · Ctrl+← →",
                        "move: letter · line · word. Ctrl+Backspace/Delete: a word",
                    ),
                    (
                        "Shift + a move, or drag",
                        "select; type to replace it, Ctrl+C copies it",
                    ),
                    (
                        "PgUp PgDn · wheel",
                        "scroll the transcript; Home End too when the box is empty",
                    ),
                    ("//", "start a message with a slash"),
                    ("↑ ↓ · Esc", "on /subagents: pick a worker · back"),
                    (
                        "← → · ↑ ↓ · Space · Enter · Esc",
                        "on the questions: tab · move · mark · pick or next · close",
                    ),
                    (
                        "↑ ↓ · Enter · d · u · i · m",
                        "on /plugins: pick · details · on/off · remove · install · market",
                    ),
                ] {
                    rows.push((k.to_owned(), what.to_owned()));
                }
                self.overlay = Some(Overlay::Keybindings {
                    rows,
                    problems: self.key_problems.clone(),
                    file: self.accounts.dir.join(keymap::FILE).display().to_string(),
                });
            }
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
            Cmd::Plugins => match self.skill_dirs.1.clone() {
                Some(home) => {
                    self.overlay = Some(Overlay::Plugins(Box::new(plugins::Plugins::open(&home))));
                }
                None => self.notify("no home folder, so there is nowhere plugins could be installed".into()),
            },
            Cmd::Skills => match self.skill_dirs.1.clone() {
                Some(home) => {
                    let cwd = self.skill_dirs.0.clone();
                    self.overlay = Some(Overlay::Skills(Box::new(skills::Skills::open(&home, &cwd))));
                }
                None => self.notice_no_home(),
            },
            Cmd::Questions => self.open_questions(true),
            // The header already says what it is called, so this is only the hint.
            Cmd::Rename => self.notify_with("type /rename <new name>".into(), Level::Info),
            Cmd::Skill => {
                let (workspace, home) = self.skill_dirs.clone();
                let skills = forge::skills::with_builtin(forge::skills::discover(
                    &workspace,
                    home.as_deref(),
                ));
                let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
                let list = if names.is_empty() {
                    "none found".into()
                } else {
                    names.join(", ")
                };
                self.notify_with(format!("type /skill <name>. Skills: {list}"), Level::Info);
            }
            Cmd::New => {
                self.subs = None;
                self.screen = Screen::Start {
                    draft: Draft::default(),
                    notice: None,
                };
            }
            Cmd::Subagents => {
                if let Screen::Watch(watch) = &self.screen {
                    self.subs = Some(subagents::Subs::open(&self.sessions, watch));
                }
            }
            Cmd::Undo => self.ask_undo(),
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
                                    crate::render::one_line(
                                        s.name.as_deref().or(s.prompt.as_deref()).unwrap_or(""),
                                        80
                                    )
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
        if let Some(Overlay::Ask(form)) = &mut self.overlay {
            // The button is on screen beside the questions, so its key works.
            if let Screen::Watch(watch) = &mut self.screen
                && watch.keys.is(keymap::Bind::Latest, &key)
            {
                watch.jump_to_latest();
                return Flow::Continue;
            }
            let next = form.on_key(key);
            if let Some(notice) = form.take_notice() {
                self.notify(notice);
            }
            match next {
                ask::Next::Stay => {}
                ask::Next::Close => self.overlay = None,
                // The form stays up if the session cannot take the answer, so
                // nothing the person wrote is lost to a failed send.
                ask::Next::Send(text) => match self.say(text) {
                    Ok(()) => self.overlay = None,
                    Err(error) => self.notify(error),
                },
            }
            return Flow::Continue;
        }
        if let Some(Overlay::Config(config)) = &mut self.overlay {
            if let config::Next::Close = config.on_key(key) {
                self.overlay = None;
            }
            return Flow::Continue;
        }
        if let Some(Overlay::Plugins(screen)) = &mut self.overlay {
            if screen.on_key(key) == plugins::Next::Close {
                self.overlay = None;
            }
            return Flow::Continue;
        }
        if let Some(Overlay::Skills(screen)) = &mut self.overlay {
            if screen.on_key(key) == skills::Next::Close {
                self.overlay = None;
            }
            return Flow::Continue;
        }
        if let Some(Overlay::Undo { .. }) = &self.overlay {
            self.on_undo_key(key);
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

    fn on_start_key(&mut self, key: KeyEvent, screen: Size) -> Flow {
        // Esc on this screen has nothing to interrupt, so it is only half of a
        // double-Esc, which clears the line. Leaving is Ctrl-C.
        let interrupt = self.keys.is(keymap::Bind::Interrupt, &key);
        let double = interrupt
            && self
                .start_esc
                .is_some_and(|before| before.elapsed() < watch::DOUBLE_ESC);
        self.start_esc = interrupt.then(Instant::now);
        for (bind, columns) in [
            (keymap::Bind::Wider, watch::SIDEBAR_STEP),
            (keymap::Bind::Narrower, -watch::SIDEBAR_STEP),
        ] {
            if self.keys.is(bind, &key) {
                self.side_delta = watch::resized_sidebar(screen.width, self.side_delta, columns);
                return Flow::Continue;
            }
        }
        if self.keys.is(keymap::Bind::Mode, &key) {
            let next = self.mode.next().label();
            self.set_mode(next);
            return Flow::Continue;
        }
        let newline = self.keys.is(keymap::Bind::Newline, &key);
        let clear = self.keys.is(keymap::Bind::Clear, &key);
        let Screen::Start { draft, notice } = &mut self.screen else {
            return Flow::Continue;
        };
        match key.code {
            _ if interrupt && double => {
                draft.clear();
                // Used up: a third press is the first of the next pair.
                self.start_esc = None;
            }
            _ if interrupt => {}
            _ if clear => draft.clear(),
            _ if draft.on_erase(&key) => {}
            // A line break in the message, not a send (see `Watch::on_key`).
            _ if newline => {
                draft.newline();
            }
            // A Ctrl or Alt chord is a command, never text, even one that is
            // bound to nothing (Ctrl+C after it was rebound).
            KeyCode::Char(_)
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) => {}
            KeyCode::Char(c) => draft.push(c),
            _ if draft.on_move(&key) => {}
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
            // The mode the log last named, which a key may have changed since.
            let mode = watch
                .mode()
                .and_then(PermissionMode::from_label)
                .unwrap_or(self.mode);
            let mut args = self.args_in(mode);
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
        Overlay::Plugins(screen) => screen.view(),
        Overlay::Skills(screen) => screen.view(),
        // Drawn by the watch screen, not as a box over it.
        Overlay::Ask(_) => return,
        Overlay::Undo { pending, top } => {
            let plan = &pending.plan;
            let lines = undo_rows(plan)
                .into_iter()
                .skip(*top)
                .map(|(what, name)| {
                    Line::from(vec![
                        Span::styled(format!(" {what:<9}"), Style::new().fg(amber)),
                        Span::raw(name),
                    ])
                })
                .collect();
            // The counts are up here, where a long list cannot push them away.
            (
                format!(
                    " undo: put back {}, delete {} · y do it · Esc close · ↑↓ scroll ",
                    plan.restore.len(),
                    plan.remove.len()
                ),
                lines,
                None,
            )
        }
        Overlay::Help => {
            let lines: Vec<Line> = commands::ALL
                .iter()
                .map(|c| {
                    Line::from(vec![
                        Span::styled(format!("/{:<10}", c.name), Style::new().fg(amber)),
                        Span::styled(c.help, dim),
                    ])
                })
                .collect();
            (
                " help · /keybindings lists the shortcuts · any key closes ".to_owned(),
                lines,
                None,
            )
        }
        Overlay::Keybindings {
            rows,
            problems,
            file,
        } => {
            let width = rows
                .iter()
                .map(|(k, _)| k.chars().count())
                .max()
                .unwrap_or(0)
                + 2;
            // Problems come first: this page does not scroll, so on a short
            // screen its end is cut off.
            let mut lines: Vec<Line> = problems
                .iter()
                .map(|problem| {
                    Line::styled(
                        crate::render::one_line(problem, 200),
                        Style::new().fg(Color::Rgb(0xe0, 0x6c, 0x5a)),
                    )
                })
                .collect();
            lines.extend(rows.iter().map(|(k, what)| {
                Line::from(vec![
                    Span::styled(format!("{k:<width$}"), Style::new().fg(amber)),
                    Span::styled(what.clone(), dim),
                ])
            }));
            // No blank line before it: the rows fill a 30-row screen exactly.
            lines.push(Line::styled(
                format!("Change them in {file} (read at start; restart to apply)"),
                dim,
            ));
            (" keybindings · any key closes ".to_owned(), lines, None)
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

/// What `/undo` lists, never empty. Deletions first: they matter most.
fn undo_rows(plan: &forge::undo::Plan) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    rows.extend(plan.remove.iter().map(|n| ("delete", watch_clean(n))));
    rows.extend(plan.restore.iter().map(|n| ("put back", watch_clean(n))));
    rows.extend(
        plan.skipped
            .iter()
            .map(|(n, why)| ("leave", format!("{} ({why})", watch_clean(n)))),
    );
    if rows.is_empty() {
        rows.push(("", "The last run left no change to a file.".to_owned()));
    }
    rows
}

/// Text that came from a person or a worker, made safe for the screen.
fn watch_clean(text: &str) -> String {
    crate::render::one_line(text, 200)
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<()> {
    loop {
        app.tick();
        terminal.draw(|frame| app.draw(frame))?;
        app.sync_graphics(terminal.backend_mut())?;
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
                Event::Mouse(mouse) => app.on_mouse(mouse),
                // A resize clears the screen, and with it perhaps the picture.
                Event::Resize(..) => app.logo_shown = None,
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
                    can_remember: false,
                    covers: None,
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
    fn the_box_and_the_mode_row_do_not_move_when_the_first_message_opens_the_watch_screen() {
        use forge::agent::events::EventPayload;
        use forge::session::EventLog;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        let rows = |app: &App, w: u16, h: u16| -> (usize, usize) {
            let t = render_at(app, w, h);
            let find = |s: &str| t.lines().position(|l| l.contains(s)).unwrap();
            let all: Vec<&str> = t.lines().collect();
            (
                find("▌"),
                all.iter().rposition(|l| l.contains('└')).unwrap(),
            )
        };
        let before = [(120, 30), (80, 24)].map(|(w, h)| rows(&app, w, h));
        let sessions = dir.path().join("sessions");
        {
            let mut log = forge::session::store::JsonlSession::create(&sessions, "p1").unwrap();
            log.append(
                0,
                EventPayload::RunStart {
                    input: "task".into(),
                    cwd: "/w".into(),
                    provider: "fake".into(),
                    model: "m".into(),
                    context_window: None,
                    mode: Some("work".into()),
                },
            )
            .unwrap();
        }
        app.open("p1").unwrap();
        app.tick();
        let after = [(120, 30), (80, 24)].map(|(w, h)| rows(&app, w, h));
        assert_eq!(before, after, "the box moved when the screen changed");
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
            // The load is in the footer (and the narrow strip), never in the sidebar.
            assert!(
                !shown.lines().any(|l| l.contains('│') && l.contains("cpu")),
                "{shown}"
            );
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
        // The status is on the box's top edge, at the right, like the working
        // screen's; there is no header row inside the box.
        let edge = shown
            .lines()
            .find(|l| l.contains("ready · new session"))
            .unwrap();
        assert!(edge.contains('┌') && edge.contains('┐'), "{edge}");
        assert!(edge.find("ready").unwrap() > edge.len() / 2, "{edge}");
        assert!(
            !shown.contains("cwd:"),
            "the header has the directory: {shown}"
        );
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
        // A short screen keeps the prompt.
        let tiny = render_at(&app, 120, 12);
        assert!(tiny.contains("› fix --qx now"), "{tiny}");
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
    fn a_newer_release_is_said_under_the_version_and_typing_does_not_clear_it() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        assert!(!render_at(&app, 100, 30).contains("is out"));
        app.newer = Some("9.8.7".into());
        app.on_key(press(KeyCode::Char('x')), SCREEN);
        for width in [60, 80, 100, 120] {
            let shown = render_at(&app, width, 30);
            assert!(
                shown.contains("v9.8.7 is out · quit and run: forge update"),
                "{shown}"
            );
        }
        println!("{}", render_at(&app, 100, 16));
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
        assert!(!shown.contains("/keys"), "{shown}");
        assert!(
            !shown.contains("Ctrl+C ×2"),
            "no key list in the footer: {shown}"
        );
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
        // The header: what it is called (its first message), then its id.
        assert!(shown.lines().next().unwrap().contains("build it  s1"), "{shown}");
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
                    can_remember: false,
                    covers: None,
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
                    can_remember: false,
                    covers: None,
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
                    can_remember: false,
                    covers: None,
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
    fn the_start_screen_resizes_its_panel_with_alt_shift_brackets_and_never_types_them() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        let width = |app: &App| watch::resting_sidebar(160, app.side_delta);
        let start = width(&app);
        let key = |code, mods| KeyEvent::new(code, mods);
        let both = KeyModifiers::ALT | KeyModifiers::SHIFT;
        let screen = Size {
            width: 160,
            height: 40,
        };
        app.on_key(key(KeyCode::Char('{'), KeyModifiers::ALT), screen);
        assert_eq!(width(&app), start + 4);
        app.on_key(key(KeyCode::Char(']'), both), screen);
        assert_eq!(width(&app), start);
        app.on_key(key(KeyCode::Right, KeyModifiers::ALT), screen);
        assert_eq!(width(&app), start - 4);
        assert!(app.draft().is_empty(), "no chord reaches the input box");
        // Any other Alt chord is not text either.
        app.on_key(key(KeyCode::Char('x'), KeyModifiers::ALT), screen);
        assert!(app.draft().is_empty());
    }

    #[test]
    fn keybindings_lists_the_shortcuts_and_help_lists_only_commands() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        app.run_command(Cmd::Keybindings);
        let shown = render_at(&app, 120, 30);
        for want in [
            "Ctrl+C",
            "Alt+Up",
            "Alt+Left / Alt+Shift+[",
            "Esc",
            "keybindings.json",
        ] {
            assert!(shown.contains(want), "{want}: {shown}");
        }
        app.overlay = None;
        app.run_command(Cmd::Help);
        let shown = render_at(&app, 120, 30);
        assert!(
            shown.contains("/keybindings") && !shown.contains("Alt+Up"),
            "{shown}"
        );
    }

    #[test]
    fn keybindings_json_rebinds_quit_and_the_old_key_stops_working() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("keybindings.json"),
            r#"{"quit": ["Ctrl+Q"], "sidebar_wider": "Alt+W"}"#,
        )
        .unwrap();
        let rt = runtime();
        let mut app = App::new(
            &dir.path().join("sessions"),
            rt.handle().clone(),
            Vec::new(),
        );
        let screen = Size {
            width: 160,
            height: 40,
        };
        let key = |c, m| KeyEvent::new(KeyCode::Char(c), m);
        // Ctrl+C no longer quits, however often it is pressed.
        for _ in 0..3 {
            assert_eq!(
                app.on_key(key('c', KeyModifiers::CONTROL), screen),
                Flow::Continue
            );
        }
        assert_eq!(
            app.on_key(key('q', KeyModifiers::CONTROL), screen),
            Flow::Continue,
            "the first press warns"
        );
        assert!(
            render_at(&app, 160, 30).contains("Ctrl+Q again to quit"),
            "the warning names the new key"
        );
        assert_eq!(
            app.on_key(key('q', KeyModifiers::CONTROL), screen),
            Flow::Quit
        );
        // The width key too.
        let before = watch::resting_sidebar(160, app.side_delta);
        app.on_key(key('w', KeyModifiers::ALT), screen);
        assert!(watch::resting_sidebar(160, app.side_delta) > before);
        app.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT), screen);
        assert!(app.draft().is_empty());
    }

    #[test]
    fn a_broken_keybindings_json_is_said_at_start_and_on_the_page() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keybindings.json"), r#"{"flap": "F9"}"#).unwrap();
        let rt = runtime();
        let mut app = App::new(
            &dir.path().join("sessions"),
            rt.handle().clone(),
            Vec::new(),
        );
        assert!(render_at(&app, 160, 30).contains("no action called"));
        app.run_command(Cmd::Keybindings);
        assert!(render_at(&app, 160, 30).contains("no action called"));
    }

    #[test]
    fn bypass_is_passed_on_and_no_key_enters_or_leaves_it() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let shift_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
        let start = |args: Vec<String>| App::new(dir.path(), rt.handle().clone(), args);

        let mut app = start(vec![crate::SKIP.into()]);
        app.on_key(shift_tab, SCREEN);
        assert_eq!(app.mode, PermissionMode::Bypass);
        assert_eq!(app.args_in(app.mode), [crate::SKIP, "--ask-user"]);

        // The key in a bypass session somebody else started.
        let mut app = start(vec!["--mode".into(), "work".into()]);
        app.set_mode("bypass");
        assert_eq!(app.mode, PermissionMode::Work);
        assert!(!app.args_in(app.mode).iter().any(|a| a == crate::SKIP));
    }

    #[test]
    fn shift_tab_cycles_the_mode_on_the_start_screen_and_the_next_session_gets_it() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = App::new(
            &dir.path().join("sessions"),
            rt.handle().clone(),
            vec!["--mode".into(), "work".into(), "--model".into(), "m".into()],
        );
        let screen = Size {
            width: 160,
            height: 40,
        };
        let back_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
        assert!(render_at(&app, 160, 30).contains("▌ work"));
        app.on_key(back_tab, screen);
        assert!(render_at(&app, 160, 30).contains("▌ auto"));
        app.on_key(back_tab, screen);
        app.on_key(back_tab, screen);
        assert_eq!(
            app.mode,
            PermissionMode::Work,
            "auto, plan, round to work"
        );
        // Only the mode is replaced; the rest of what forge was started with
        // stays. `--ask-user` is added: this screen can show the agent's questions.
        app.mode = PermissionMode::Plan;
        assert_eq!(
            app.args_in(app.mode),
            ["--mode", "plan", "--model", "m", "--ask-user"].map(String::from)
        );
        // Nothing was typed.
        assert!(app.draft().is_empty());
    }

    #[test]
    fn a_terminal_with_pictures_gets_the_logo_once_and_it_goes_when_the_start_screen_does() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        // Characters when the terminal cannot draw pictures.
        let plain = render_at(&app, 120, 30);
        assert!(plain.contains("██████▙"), "{plain}");
        assert!(app.logo_want.get().is_none());
        app.graphics = Some(graphics::Protocol::Kitty);
        let shown = render_at(&app, 120, 30);
        assert!(
            !shown.contains("██████▙") && shown.contains("forge v"),
            "the cells are left empty for the picture: {shown}"
        );
        let at = app.logo_want.get().expect("a place for the logo");
        assert_eq!((at.width, at.height), (16, 8), "twice the glyph's size");
        // First sync draws it; the second, with nothing moved, writes nothing.
        let mut sent = Vec::new();
        app.sync_graphics(&mut sent).unwrap();
        assert!(String::from_utf8_lossy(&sent).contains("a=T,f=100,i=7,c=16,r=8"));
        let mut again = Vec::new();
        app.sync_graphics(&mut again).unwrap();
        assert!(again.is_empty(), "no repeat while it has not moved");
        // A resize forgets it, so it is drawn again.
        app.logo_shown = None;
        let mut redraw = Vec::new();
        app.sync_graphics(&mut redraw).unwrap();
        assert!(!redraw.is_empty());
        // An overlay (here /keybindings) takes it down, so it cannot show
        // through; closing the overlay brings it back.
        app.run_command(Cmd::Keybindings);
        render_at(&app, 120, 30);
        assert!(app.logo_want.get().is_none());
        let mut gone = Vec::new();
        app.sync_graphics(&mut gone).unwrap();
        assert!(String::from_utf8_lossy(&gone).contains("a=d,d=i,i=7"));
        app.overlay = None;
        render_at(&app, 120, 30);
        assert!(app.logo_want.get().is_some());
    }

    #[test]
    fn dragging_over_the_chat_highlights_and_copies_the_text_and_a_key_clears_it() {
        use forge::agent::events::EventPayload;
        use forge::session::EventLog;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        let sessions = dir.path().join("sessions");
        {
            let mut log = forge::session::store::JsonlSession::create(&sessions, "p1").unwrap();
            log.append(
                0,
                EventPayload::RunStart {
                    input: "find the selectable sentence".into(),
                    cwd: "/w".into(),
                    provider: "fake".into(),
                    model: "m".into(),
                    context_window: None,
                    mode: Some("work".into()),
                },
            )
            .unwrap();
            log.append(
                1,
                EventPayload::UserMessage {
                    text: "find the selectable sentence".into(),
                },
            )
            .unwrap();
        }
        app.open("p1").unwrap();
        app.tick();
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        let mut frame = |app: &App| {
            terminal.draw(|f| app.draw(f)).unwrap();
            terminal.backend().buffer().clone()
        };
        let buf = frame(&app);
        let (row, col) = (1..30u16)
            // From row 1: row 0 is the header, which now holds the session's name
            // (its first message), and that holds this word too.
            .find_map(|y| {
                let line: String = (0..120u16).map(|x| buf[(x, y)].symbol().to_owned()).collect();
                // Cells, not bytes: glyphs before the text are wider in UTF-8.
                let at = line.find("selectable")?;
                Some((y, line[..at].chars().count() as u16))
            })
            .expect("the message is on screen");
        let mouse = |app: &mut App, kind, column| {
            app.on_mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE })
        };
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), col);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), col + 9);
        let buf = frame(&app);
        assert!(buf[(col, row)].modifier.contains(Modifier::REVERSED));
        assert!(!buf[(col + 10, row)].modifier.contains(Modifier::REVERSED));
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), col + 9);
        assert_eq!(app.copied.as_deref(), Some("selectable"));
        let Screen::Watch(watch) = &app.screen else { panic!() };
        assert!(watch.notice.as_deref().is_some_and(|n| n.contains("copied 10")));
        // A key ends it.
        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), Size::default());
        let buf = frame(&app);
        assert!(!buf[(col, row)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn text_in_the_input_box_is_selected_by_mouse_or_keys_and_ctrl_c_copies_before_it_quits() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        app.set_draft("find the needle here".into());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let (row, column) = (0..30u16)
            .find_map(|y| {
                let line: String = (0..100u16)
                    .map(|x| buf[(x, y)].symbol().to_owned())
                    .collect();
                let at = line.find("needle")?;
                Some((y, line[..at].chars().count() as u16))
            })
            .expect("the draft is on screen");
        let mouse = |app: &mut App, kind, column| {
            app.on_mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), column);
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            column + 6,
        );
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), column + 6);
        assert_eq!(app.copied.as_deref(), Some("needle"));
        // Still selected, so typing replaces it.
        let size = Size::new(100, 30);
        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), size);
        assert_eq!(app.draft(), "find the x here");
        // By keys: Ctrl+C copies, and does not count as a press to leave.
        app.on_key(KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT), size);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(matches!(app.on_key(ctrl_c, size), Flow::Continue));
        assert_eq!(app.copied.as_deref(), Some("find the x"));
        assert!(app.quit_armed.is_none());
        assert!(matches!(app.on_key(ctrl_c, size), Flow::Continue));
        assert!(app.quit_armed.is_some());
        assert!(matches!(app.on_key(ctrl_c, size), Flow::Quit));
    }

    #[test]
    fn text_can_be_selected_and_copied_on_the_subagents_screen_too() {
        use forge::agent::events::EventPayload;
        use forge::session::EventLog;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        let sessions = dir.path().join("sessions");
        let run = |input: &str| EventPayload::RunStart {
            input: input.into(),
            cwd: "/w".into(),
            provider: "fake".into(),
            model: "m".into(),
            context_window: None,
            mode: Some("plan".into()),
        };
        {
            let mut log = forge::session::store::JsonlSession::create(&sessions, "p1").unwrap();
            log.append(0, run("task")).unwrap();
            log.append(
                1,
                EventPayload::SubagentStart {
                    call_id: "c1".into(),
                    session: "p1-sub-1".into(),
                    profile: "explorer".into(),
                    brief: "look".into(),
                    files: Vec::new(),
                    locked: Vec::new(),
                },
            )
            .unwrap();
            let mut kid = forge::session::store::JsonlSession::create(&sessions, "p1-sub-1").unwrap();
            kid.append(0, run("brief")).unwrap();
            kid.append(
                1,
                EventPayload::UserMessage { text: "find the selectable sentence".into() },
            )
            .unwrap();
        }
        app.open("p1").unwrap();
        app.tick();
        let Screen::Watch(watch) = &app.screen else { panic!() };
        app.subs = Some(subagents::Subs::open(&app.sessions, watch));
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        let mut frame = |app: &App| {
            terminal.draw(|f| app.draw(f)).unwrap();
            terminal.backend().buffer().clone()
        };
        let buf = frame(&app);
        let (row, col) = (0..30u16)
            .find_map(|y| {
                let line: String = (0..120u16).map(|x| buf[(x, y)].symbol().to_owned()).collect();
                let at = line.find("selectable")?;
                Some((y, line[..at].chars().count() as u16))
            })
            .expect("the worker's message is on screen");
        let mouse = |app: &mut App, kind, column| {
            app.on_mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE })
        };
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), col);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), col + 9);
        let buf = frame(&app);
        assert!(buf[(col, row)].modifier.contains(Modifier::REVERSED));
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), col + 9);
        assert_eq!(app.copied.as_deref(), Some("selectable"));
        // Said on the screen the person is looking at.
        let screen = render_at(&app, 120, 30);
        assert!(screen.contains("copied 10 characters"), "{screen}");
        // A key clears the highlight and the note.
        app.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), Size::default());
        let buf = frame(&app);
        assert!(!buf[(col, row)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn ctrl_v_pastes_the_clipboard_and_a_second_ctrl_v_opens_the_block() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        // Under test the clipboard is `copied`.
        let six = "1\n2\n3\n4\n5\n6".to_owned();
        app.copied = Some(six.clone());
        let ctrl_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        app.on_key(ctrl_v, Size::default());
        let Screen::Start { draft, .. } = &app.screen else { panic!() };
        assert!(draft.raw().contains('\u{E000}'), "six lines: a block");
        assert_eq!(draft.expanded(), six);
        app.on_key(ctrl_v, Size::default());
        let Screen::Start { draft, .. } = &app.screen else { panic!() };
        assert_eq!(draft.raw(), six, "twice: the block is open, as text");
        // Short text is text straight away, and no 'v' is typed.
        app.copied = Some("a\nb".into());
        app.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL), Size::default());
        app.on_key(ctrl_v, Size::default());
        let Screen::Start { draft, .. } = &app.screen else { panic!() };
        assert_eq!(draft.raw(), "a\nb");
    }

    #[test]
    fn the_wheel_scrolls_and_a_click_on_jump_to_latest_goes_back_to_the_end() {
        use forge::session::EventLog;
        use forge::agent::events::EventPayload;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        let sessions = dir.path().join("sessions");
        {
            let mut log = forge::session::store::JsonlSession::create(&sessions, "p1").unwrap();
            for i in 0..60 {
                let text = format!("message {i:02}");
                log.append(0, EventPayload::UserMessage { text }).unwrap();
            }
        }
        app.open("p1").unwrap();
        app.tick();
        let mouse = |app: &mut App, kind, (column, row)| {
            app.on_mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE });
        };
        let button = |shown: &str| {
            shown.lines().enumerate().find_map(|(y, l)| {
                let at = l.find("Jump to latest")?;
                Some((l[..at].chars().count() as u16, y as u16))
            })
        };
        // The questions do not cover the transcript, so with them open the
        // wheel, the button and its key all still work.
        for asking in [false, true] {
            if asking {
                let question = serde_json::from_value(serde_json::json!({
                    "question": "Which?", "header": "Pick",
                    "options": [{"label": "a", "description": ""}, {"label": "b", "description": ""}]
                }))
                .unwrap();
                app.overlay = Some(Overlay::Ask(Box::new(ask::Form::new(vec![question]))));
            }
            let end = render_at(&app, 120, 30);
            assert!(end.contains("message 59") && button(&end).is_none(), "{end}");
            mouse(&mut app, MouseEventKind::ScrollUp, (10, 10));
            let up = render_at(&app, 120, 30);
            assert!(!up.contains("message 59") && up.contains("message 55"), "{up}");
            // A click beside the button is not a click on it.
            let at = button(&up).expect("the button is up");
            mouse(&mut app, MouseEventKind::Down(MouseButton::Left), (2, at.1));
            mouse(&mut app, MouseEventKind::Up(MouseButton::Left), (2, at.1));
            assert_eq!(render_at(&app, 120, 30), up);
            mouse(&mut app, MouseEventKind::Down(MouseButton::Left), at);
            assert_eq!(render_at(&app, 120, 30), end);
            mouse(&mut app, MouseEventKind::ScrollUp, (10, 10));
            app.on_key(
                KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
                Size::new(120, 30),
            );
            assert_eq!(render_at(&app, 120, 30), end);
        }
        assert!(matches!(app.overlay, Some(Overlay::Ask(_))), "still open");
    }

    #[test]
    fn a_button_on_the_mode_row_opens_the_subagents_screen_and_another_goes_back() {
        use forge::agent::events::EventPayload;
        use forge::session::EventLog;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = fresh_with_model(dir.path(), &rt, Some("m"));
        let sessions = dir.path().join("sessions");
        {
            let mut log = forge::session::store::JsonlSession::create(&sessions, "p1").unwrap();
            log.append(
                0,
                EventPayload::RunStart {
                    input: "task".into(),
                    cwd: "/w".into(),
                    provider: "fake".into(),
                    model: "m".into(),
                    context_window: None,
                    mode: Some("work".into()),
                },
            )
            .unwrap();
        }
        app.open("p1").unwrap();
        app.tick();
        let click = |app: &mut App, column, row| {
            app.on_mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            });
        };
        // No helpers yet: no button, and a click on the header does nothing.
        assert!(!render_at(&app, 120, 30).contains("sub-agent"));
        click(&mut app, 30, 0);
        assert!(app.subs.is_none());
        // The agent starts one: the button appears.
        {
            let mut log = forge::session::store::JsonlSession::open(&sessions, "p1").unwrap();
            log.append(
                1,
                EventPayload::SubagentStart {
                    call_id: "c1".into(),
                    session: "p1-sub-1".into(),
                    profile: "explorer".into(),
                    brief: "look".into(),
                    files: Vec::new(),
                    locked: Vec::new(),
                },
            )
            .unwrap();
        }
        app.tick();
        let screen = render_at(&app, 120, 30);
        assert!(screen.contains("◇ 1 sub-agent · 1 working ▸"), "{screen}");
        let (row, line) = screen
            .lines()
            .enumerate()
            .find(|(_, l)| l.contains('◇'))
            .unwrap();
        assert!(line.contains("▌ work"), "on the mode row: {line}");
        let (row, column) = (
            row as u16,
            line.chars().position(|c| c == '◇').unwrap() as u16,
        );
        // A click elsewhere on the row does nothing; on the button it opens.
        click(&mut app, 60, row);
        assert!(app.subs.is_none());
        assert!(column < 4, "the button is at the left end: {line}");
        click(&mut app, column, row);
        assert!(app.subs.is_some());
        let screen = render_at(&app, 120, 30);
        assert!(
            screen.contains("▸ sub-1") && screen.contains("◂ main"),
            "{screen}"
        );
        // The back button leaves; so does a click that misses it not.
        click(&mut app, 60, 10);
        assert!(app.subs.is_some());
        click(&mut app, 2, 0);
        assert!(app.subs.is_none());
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

    fn with_plugin_home(app: &mut App) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(forge::plugins::DIR).join("acme");
        std::fs::create_dir_all(root.join("skills/go")).unwrap();
        std::fs::write(root.join("plugin.json"), r#"{"description":"Acme tools"}"#).unwrap();
        std::fs::write(root.join("skills/go/SKILL.md"), "---\ndescription: d\n---\nx\n").unwrap();
        app.skill_dirs = (PathBuf::from("/nonexistent"), Some(home.path().to_owned()));
        home
    }

    /// A finished session `id` in `dir`: one run, called what its first message said.
    fn finished_log(dir: &Path, id: &str, input: &str) {
        use forge::agent::events::StopReason;
        use forge::session::EventLog;
        let mut log = forge::session::store::JsonlSession::create(dir, id).unwrap();
        for payload in [
            EventPayload::RunStart {
                input: input.into(),
                cwd: "~/Projects/forge-agent".into(),
                provider: "meta".into(),
                model: "glm-5".into(),
                context_window: None,
                mode: None,
            },
            EventPayload::UserMessage { text: input.into() },
            EventPayload::AssistantMessage { text: "done".into(), is_final: true },
            EventPayload::RunEnd { reason: StopReason::FinalResponse },
        ] {
            log.append(1, payload).unwrap();
        }
    }

    #[test]
    fn the_header_shows_what_the_session_is_called_and_its_id() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        finished_log(dir.path(), "s1", "add a --version flag");
        let mut app = App::new(dir.path(), rt.handle().clone(), Vec::new());
        app.open("s1").unwrap();
        app.tick();
        let shown = render(&app);
        assert!(shown.contains("add a --version flag") && shown.contains("s1"), "{shown}");
    }

    #[test]
    fn rename_names_a_finished_session_and_the_header_follows_the_log() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        finished_log(dir.path(), "s1", "add a --version flag");
        let mut app = App::new(dir.path(), rt.handle().clone(), Vec::new());
        app.open("s1").unwrap();
        app.tick();
        type_str(&mut app, "/rename Version flag, take two");
        assert_eq!(app.on_key(press(KeyCode::Enter), SCREEN), Flow::Continue);
        assert_eq!(app.draft(), "", "the line was a command, not a message");
        app.tick();
        let shown = render(&app);
        let header = shown.lines().next().unwrap();
        // The log's name is the new one. The header cuts it short while the
        // "named:" notice is up, and the old name is gone from it.
        assert!(matches!(&app.screen, Screen::Watch(w) if w.name() == Some("Version flag, take two")));
        assert!(header.contains("Version fla") && header.contains("named:"), "{shown}");
        assert!(!header.contains("add a --ver"), "the rename replaced the automatic name: {header}");
        let text = std::fs::read_to_string(dir.path().join("s1.jsonl")).unwrap();
        assert!(text.contains("session.rename") && text.contains("Version flag, take two"), "{text}");
        // The line was never sent to the model as a message.
        assert_eq!(text.matches("user.message").count(), 1, "{text}");
    }

    /// A home with a finished session `s1` whose run changed `keep`, made `new`,
    /// and was stored before and after, as the runtime does it.
    fn changed_by_a_run(rt: &tokio::runtime::Runtime) -> (tempfile::TempDir, App) {
        use forge::agent::events::StopReason;
        use forge::session::EventLog;
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap().join("home");
        let repo = root.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("keep"), "mine").unwrap();
        let sessions = home.join(".forge-agent/sessions");
        let snapshots = forge::undo::Snapshots::new(&home, &repo, "s1").unwrap();
        let mut log = forge::session::store::JsonlSession::create(&sessions, "s1").unwrap();
        let start = EventPayload::RunStart {
            input: "break it".into(),
            cwd: repo.display().to_string(),
            provider: "meta".into(),
            model: "glm-5".into(),
            context_window: None,
            mode: None,
        };
        log.append(1, start).unwrap();
        for end in [false, true] {
            let tree = rt.block_on(snapshots.take()).unwrap();
            log.append(1, EventPayload::WorkspaceSnapshot { tree, end }).unwrap();
            std::fs::write(repo.join("keep"), "broken").unwrap();
            std::fs::write(repo.join("new"), "junk").unwrap();
        }
        log.append(1, EventPayload::RunEnd { reason: StopReason::FinalResponse }).unwrap();
        drop(log);
        let mut app = App::new(&sessions, rt.handle().clone(), Vec::new());
        app.open("s1").unwrap();
        app.tick();
        (root, app)
    }

    /// Types `/undo`. Again if the session looks taken: a test that starts a
    /// program copies, for a moment, every open file of this process, the lock
    /// that was just given back included.
    fn ask_undo(app: &mut App) {
        for _ in 0..100 {
            type_str(app, "/undo");
            app.on_key(press(KeyCode::Enter), SCREEN);
            let shown = render(app);
            // The list first: an old notice stays on the screen behind it.
            if app.overlay.is_some()
                || (!shown.contains("is running") && !shown.contains("in use"))
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the session stayed taken: {}", render(app));
    }

    #[test]
    fn undo_shows_the_list_and_only_y_does_it() {
        let rt = runtime();
        let (root, mut app) = changed_by_a_run(&rt);
        let read = |name: &str| std::fs::read_to_string(root.path().join("repo").join(name)).ok();
        ask_undo(&mut app);
        let shown = render(&app);
        assert!(shown.contains("put back 1, delete 1"), "{shown}");
        assert!(shown.contains("put back keep") && shown.contains("delete   new"), "{shown}");
        // The same Enter again, and a stray letter, change nothing.
        app.on_key(press(KeyCode::Enter), SCREEN);
        app.on_key(press(KeyCode::Char('x')), SCREEN);
        assert_eq!(read("keep").as_deref(), Some("broken"));
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert!(app.overlay.is_none() && read("new").is_some());

        ask_undo(&mut app);
        app.on_key(press(KeyCode::Char('y')), SCREEN);
        assert_eq!(read("keep").as_deref(), Some("mine"));
        assert!(read("new").is_none());
        app.tick();
        assert!(render(&app).contains("undone: 1 put back, 1 deleted"), "{}", render(&app));

        // Closing it gave the session's lock back, and there is no more to undo.
        ask_undo(&mut app);
        assert!(app.overlay.is_none());
        assert!(render(&app).contains("nothing to undo"), "{}", render(&app));
    }

    #[test]
    fn a_double_esc_after_the_run_asks_about_undo_and_an_esc_closes_it() {
        let rt = runtime();
        let (_root, mut app) = changed_by_a_run(&rt);
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert!(app.overlay.is_none());
        assert!(render(&app).contains("Esc again: undo the last run"), "{}", render(&app));
        // Another key takes the offer back, and its words with it.
        app.on_key(press(KeyCode::Up), SCREEN);
        assert!(!render(&app).contains("Esc again"), "{}", render(&app));
        // Tried again if the session looks taken, as in `ask_undo`.
        for _ in 0..100 {
            app.on_key(press(KeyCode::Esc), SCREEN);
            app.on_key(press(KeyCode::Esc), SCREEN);
            if app.overlay.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(600));
        }
        assert!(matches!(app.overlay, Some(Overlay::Undo { .. })), "{}", render(&app));
        // Closing it is not the first half of the next one.
        app.on_key(press(KeyCode::Esc), SCREEN);
        app.on_key(press(KeyCode::Esc), SCREEN);
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert!(app.overlay.is_none());
    }

    #[test]
    fn closing_the_command_list_with_two_escs_does_not_stop_the_agent() {
        let rt = runtime();
        let (_root, mut app) = changed_by_a_run(&rt);
        if let Screen::Watch(w) = &mut app.screen {
            w.run_again_for_test();
        }
        type_str(&mut app, "/he");
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert_eq!(app.draft(), "");
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert!(!render(&app).contains("cancel"), "{}", render(&app));
    }

    #[test]
    fn undo_is_refused_when_a_file_changes_under_the_question() {
        let rt = runtime();
        let (root, mut app) = changed_by_a_run(&rt);
        let keep = root.path().join("repo/keep");
        ask_undo(&mut app);
        std::fs::write(&keep, "written meanwhile").unwrap();
        app.on_key(press(KeyCode::Char('y')), SCREEN);
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "written meanwhile");
        assert!(root.path().join("repo/new").exists(), "all or nothing");
    }

    #[test]
    fn undo_on_a_running_session_says_so() {
        let rt = runtime();
        let (root, mut app) = changed_by_a_run(&rt);
        let sessions = root.path().join("home/.forge-agent/sessions");
        let _worker = (0..100)
            .find_map(|_| {
                let log = forge::session::store::JsonlSession::open(&sessions, "s1").ok();
                if log.is_none() {
                    std::thread::sleep(Duration::from_millis(20));
                }
                log
            })
            .expect("the session is free");
        type_str(&mut app, "/undo");
        app.on_key(press(KeyCode::Enter), SCREEN);
        assert!(app.overlay.is_none());
        assert!(render(&app).contains("is running"), "{}", render(&app));
    }

    #[test]
    fn rename_on_a_running_session_says_why_and_keeps_what_was_typed() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        // Started and not ended, with no question open (Enter would answer that).
        {
            use forge::session::EventLog;
            let mut log = forge::session::store::JsonlSession::create(dir.path(), "p1").unwrap();
            log.append(1, EventPayload::RunStart {
                input: "build it".into(),
                cwd: "/w".into(),
                provider: "meta".into(),
                model: "glm-5".into(),
                context_window: None,
                mode: None,
            })
            .unwrap();
        }
        // A worker holds the log while it runs.
        let _worker = forge::session::store::JsonlSession::open(dir.path(), "p1").unwrap();
        let before = std::fs::read(dir.path().join("p1.jsonl")).unwrap();
        let mut app = App::new(dir.path(), rt.handle().clone(), Vec::new());
        app.open("p1").unwrap();
        app.tick();
        type_str(&mut app, "/rename Nope");
        app.on_key(press(KeyCode::Enter), SCREEN);
        let shown = render(&app);
        assert!(shown.contains("is running"), "{shown}");
        assert_eq!(app.draft(), "/rename Nope", "kept, so it can be sent again");
        assert_eq!(std::fs::read(dir.path().join("p1.jsonl")).unwrap(), before);
    }

    #[test]
    fn rename_alone_gives_the_hint_and_is_not_offered_before_a_session() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        finished_log(dir.path(), "s1", "add a --version flag");
        let mut app = App::new(dir.path(), rt.handle().clone(), Vec::new());
        type_str(&mut app, "/ren");
        assert!(!render(&app).contains("/rename"), "{}", render(&app));
        app.set_draft(String::new());
        app.open("s1").unwrap();
        app.tick();
        type_str(&mut app, "/rename");
        app.on_key(press(KeyCode::Enter), SCREEN);
        let shown = render(&app);
        assert!(shown.contains("type /rename"), "{shown}");
    }

    // The first-run offer of the quince plugin.

    fn offered(home: &Path) -> bool {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(dir.path(), rt.handle().clone(), Vec::new());
        app.skill_dirs = (PathBuf::from("/nonexistent"), Some(home.to_owned()));
        app.offer_plugin();
        matches!(app.overlay, Some(Overlay::Plugins(_)))
    }

    #[test]
    fn the_quince_plugin_is_offered_once_and_never_again() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".forge-agent")).unwrap();
        assert!(offered(home.path()), "first run: offered");
        assert!(home.path().join(".forge-agent/offered-quince").exists());
        assert!(!offered(home.path()), "second run: the marker says it was asked");
        // And nothing was installed by being asked.
        assert!(!home.path().join(forge::plugins::DIR).exists());
    }

    #[test]
    fn it_is_not_offered_when_the_plugin_is_there_or_the_answer_cannot_be_remembered() {
        let has = tempfile::tempdir().unwrap();
        let plugin = has.path().join(forge::plugins::DIR).join("quince/skills/x");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("SKILL.md"), "---\ndescription: d\n---\nx\n").unwrap();
        std::fs::create_dir_all(has.path().join(".forge-agent")).unwrap();
        assert!(!offered(has.path()), "already installed");
        assert!(!has.path().join(".forge-agent/offered-quince").exists(), "no marker written for nothing");
        // The marker cannot be written (the config folder is a file): it would repeat. No offer.
        let stuck = tempfile::tempdir().unwrap();
        std::fs::write(stuck.path().join(".forge-agent"), "").unwrap();
        assert!(!offered(stuck.path()));
    }

    #[test]
    fn the_sessions_list_shows_each_by_its_name() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        finished_log(dir.path(), "s1", "add a --version flag");
        finished_log(dir.path(), "s2", "fix the login redirect");
        forge::session::name::rename(dir.path(), "s2", "Login bug").unwrap();
        let mut app = App::new(dir.path(), rt.handle().clone(), Vec::new());
        type_str(&mut app, "/sessions");
        app.on_key(press(KeyCode::Enter), SCREEN);
        let shown = render(&app);
        assert!(shown.contains("add a --version flag") && shown.contains("Login bug"), "{shown}");
        assert!(!shown.contains("fix the login redirect"), "the rename replaced it: {shown}");
    }

    #[test]
    fn skills_opens_the_screen_lists_what_is_installed_and_esc_closes_it() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let skill = cwd.path().join(".agents/skills/alpha");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\ndescription: does alpha\n---\nx\n").unwrap();
        app.skill_dirs = (cwd.path().to_owned(), Some(home.path().to_owned()));
        type_str(&mut app, "/skills");
        assert_eq!(app.on_key(press(KeyCode::Enter), SCREEN), Flow::Continue);
        assert!(matches!(app.overlay, Some(Overlay::Skills(_))));
        let shown = render(&app);
        assert!(shown.contains("alpha") && shown.contains("i install"), "{shown}");
        app.on_key(press(KeyCode::Char('i')), SCREEN);
        assert!(render(&app).contains("owner/repo"), "{}", render(&app));
        app.on_key(press(KeyCode::Esc), SCREEN);
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert!(app.overlay.is_none());
        // `/skill` (one skill, by name) is still its own command.
        type_str(&mut app, "/skill");
        assert!(matches!(app.on_key(press(KeyCode::Enter), SCREEN), Flow::Continue));
        assert!(app.overlay.is_none(), "/skill is not /skills");
    }

    #[test]
    fn plugins_opens_the_screen_d_switches_one_off_and_esc_goes_back_then_closes() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        let home = with_plugin_home(&mut app);
        type_str(&mut app, "/plugins");
        assert_eq!(app.on_key(press(KeyCode::Enter), SCREEN), Flow::Continue);
        assert!(matches!(app.overlay, Some(Overlay::Plugins(_))));
        let shown = render(&app);
        assert!(shown.contains("acme") && shown.contains("1 skill"), "{shown}");

        app.on_key(press(KeyCode::Char('d')), SCREEN);
        assert!(forge::plugins::disabled(home.path()).contains("acme"));
        assert!(render(&app).contains("off"));

        app.on_key(press(KeyCode::Enter), SCREEN);
        assert!(render(&app).contains("acme:go"));
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert!(matches!(app.overlay, Some(Overlay::Plugins(_))), "Esc left the detail only");
        app.on_key(press(KeyCode::Esc), SCREEN);
        assert!(app.overlay.is_none());
    }

    #[test]
    fn plugins_without_a_home_folder_says_so_instead_of_opening() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        app.skill_dirs = (PathBuf::from("/nonexistent"), None);
        type_str(&mut app, "/plugins");
        app.on_key(press(KeyCode::Enter), SCREEN);
        assert!(app.overlay.is_none());
    }

    #[test]
    fn the_plugin_keys_are_listed_in_keybindings_and_not_on_the_footer() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        type_str(&mut app, "/keybindings");
        app.on_key(press(KeyCode::Enter), SCREEN);
        assert!(render(&app).contains("on /plugins"), "{}", render(&app));
    }

    /// The box is at most 100 columns; a row longer than it was cut off at the
    /// edge, so "Enter opens it" and "close" never reached the screen.
    #[test]
    fn every_keybinding_row_fits_inside_the_box() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone(), Vec::new());
        type_str(&mut app, "/keybindings");
        app.on_key(press(KeyCode::Enter), SCREEN);
        let Some(Overlay::Keybindings { rows, .. }) = &app.overlay else {
            panic!("keybindings did not open");
        };
        let key_width = rows.iter().map(|(k, _)| k.chars().count()).max().unwrap() + 2;
        for (k, what) in rows {
            // 2 border columns; `draw_overlay` caps the box at 100.
            assert!(
                key_width + what.chars().count() <= 100 - 2,
                "row is cut off at the box edge: {k} | {what}"
            );
        }
    }

    /// The popup is 70 columns wide. Behind the rest of its rows the transcript
    /// showed through, so the end of a long line sat next to the list as a
    /// fragment ("sion and exits 0.") with its start hidden.
    #[test]
    fn the_command_popup_leaves_no_piece_of_the_transcript_beside_it() {
        use forge::agent::events::{EventPayload, StopReason};
        let dir = tempfile::tempdir().unwrap();
        let line = |seq, payload| {
            serde_json::to_string(&LogEvent {
                seq,
                ts: "2026-12-14T10:00:00Z".into(),
                turn: 1,
                payload,
            })
            .unwrap()
        };
        let reply = format!("{} ZEBRAMARK", "word ".repeat(15));
        let text = [
            line(
                0,
                EventPayload::RunStart {
                    input: "go".into(),
                    cwd: "/w".into(),
                    provider: "p".into(),
                    model: "m".into(),
                    context_window: None,
                    mode: None,
                },
            ),
            line(1, EventPayload::UserMessage { text: "go".into() }),
            line(
                2,
                EventPayload::AssistantMessage {
                    text: reply,
                    is_final: true,
                },
            ),
            line(
                3,
                EventPayload::RunEnd {
                    reason: StopReason::FinalResponse,
                },
            ),
        ]
        .join("\n");
        std::fs::write(dir.path().join("s1.jsonl"), text + "\n").unwrap();
        let rt = runtime();
        let mut app = App::new(dir.path(), rt.handle().clone(), Vec::new());
        app.open("s1").unwrap();
        app.tick();
        assert!(render_at(&app, 130, 36).contains("ZEBRAMARK"), "the reply is on screen");
        type_str(&mut app, "/");
        let shown = render_at(&app, 130, 36);
        // The reply sat just above the input, so the popup is drawn over it.
        // Its tail may not stay visible beside the list.
        assert!(!shown.contains("ZEBRAMARK"), "{shown}");
        assert!(shown.contains("/cancel"), "the popup is there");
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
    fn skill_sends_the_skill_text_as_the_users_message_and_never_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let (server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", CancellationToken::new()) })
            .unwrap();
        let skills = tempfile::tempdir().unwrap();
        let folder = skills.path().join(".agents/skills/flow");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            "---\ndescription: d\ndisable-model-invocation: true\n---\nDo the flow.\n",
        )
        .unwrap();
        let mut app = watching(dir.path(), &rt);
        app.skill_dirs = (skills.path().to_owned(), None);
        let Screen::Watch(w) = &mut app.screen else {
            panic!()
        };
        w.age_questions_for_test();
        app.on_key(press(KeyCode::Esc), SCREEN);

        // A name that is not there: a notice, nothing sent, the draft stays.
        type_str(&mut app, "/skill nope");
        app.on_key(press(KeyCode::Enter), SCREEN);
        assert_eq!(app.draft(), "/skill nope");
        assert!(server.inbox().drain().is_empty());

        app.set_draft("/skill flow".into());
        app.on_key(press(KeyCode::Enter), SCREEN);
        let mut got = Vec::new();
        for _ in 0..200 {
            got = server.inbox().drain();
            if !got.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].starts_with("Follow the skill `flow`"), "{}", got[0]);
        assert!(got[0].ends_with("Do the flow.\n"), "{}", got[0]);
        assert!(!got[0].contains("/skill"), "the command itself is not sent");
        assert!(app.draft().is_empty());
    }

    #[test]
    fn skill_on_the_start_screen_tries_to_start_a_task_and_keeps_the_draft_if_it_cannot() {
        let rt = runtime();
        let dir = tempfile::tempdir().unwrap();
        let skills = tempfile::tempdir().unwrap();
        let folder = skills.path().join(".agents/skills/flow");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("SKILL.md"), "Do the flow.\n").unwrap();
        let mut app = App::new(
            &dir.path().join("s"),
            rt.handle().clone(),
            vec!["--bad".into()],
        );
        app.skill_dirs = (skills.path().to_owned(), None);

        type_str(&mut app, "/skill nope");
        app.on_key(press(KeyCode::Enter), SCREEN);
        let Screen::Start { draft, notice } = &app.screen else {
            panic!("left the start screen")
        };
        assert_eq!(draft, "/skill nope");
        assert!(
            notice
                .as_deref()
                .is_some_and(|n| n.contains("unknown skill nope"))
        );

        app.set_draft("/skill flow".into());
        app.on_key(press(KeyCode::Enter), SCREEN);
        let Screen::Start { draft, notice } = &app.screen else {
            panic!("a start that fails stays on the start screen")
        };
        // It got as far as starting the worker (which the bad flag fails).
        assert_eq!(draft, "/skill flow");
        assert!(
            notice
                .as_deref()
                .is_some_and(|n| !n.contains("unknown skill")),
            "{notice:?}"
        );
    }

    /// A finished session whose last act was an `ask_user` call.
    fn asked_log(dir: &Path, id: &str) {
        let line = |seq, payload| {
            serde_json::to_string(&LogEvent {
                seq,
                ts: "2026-12-14T10:00:00Z".into(),
                turn: 1,
                payload,
            })
            .unwrap()
        };
        let args = serde_json::json!({"questions": [
            {"header": "Size", "question": "How big?", "options": [
                {"label": "Small", "description": "one file"},
                {"label": "Big", "description": "a feature"}]},
        ]});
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
            line(1, EventPayload::UserMessage { text: "build it".into() }),
            line(2, EventPayload::ToolCall { id: "a1".into(), tool: "ask_user".into(), args }),
            line(
                3,
                EventPayload::RunEnd {
                    reason: forge::agent::events::StopReason::NeedsInput,
                },
            ),
        ]
        .join("\n");
        std::fs::write(dir.join(format!("{id}.jsonl")), text + "\n").unwrap();
    }

    #[test]
    fn a_session_that_stopped_on_questions_shows_them_once_and_a_failed_send_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        asked_log(dir.path(), "s1");
        let mut app = App::new(dir.path(), rt.handle().clone(), vec!["--bad".into()]);
        app.open("s1").unwrap();
        app.tick();
        assert!(matches!(app.overlay, Some(Overlay::Ask(_))), "opened by itself");
        let shown = render_at(&app, 120, 30);
        assert!(shown.contains("How big?") && shown.contains("one file"), "{shown}");
        // Docked under the input box, with no frame of its own: input box,
        // then tabs, question and options, and the mode line.
        let rows: Vec<&str> = shown.lines().collect();
        let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap();
        let input_bottom = rows.iter().rposition(|r| r.contains('└')).unwrap();
        assert!(input_bottom < at("Size"), "{shown}");
        assert!(at("Size") < at("How big?") && at("How big?") < at("▌ auto"), "{shown}");
        // No keys on the screen: they are behind /keybindings.
        assert!(!shown.contains("Esc") && !shown.contains("Space"), "{shown}");
        assert!(!shown.contains("questions ·"), "no title bar: {shown}");
        // And nothing breaks on a small screen.
        let tiny = render_at(&app, 50, 14);
        assert!(!tiny.is_empty());

        // Closing is for good: the next tick does not bring it back.
        app.on_key(press(KeyCode::Esc), SCREEN);
        app.tick();
        assert!(app.overlay.is_none());
        // ...but the command does.
        type_str(&mut app, "/questions");
        app.on_key(press(KeyCode::Enter), SCREEN);
        assert!(matches!(app.overlay, Some(Overlay::Ask(_))));

        // Answer and send: the worker cannot start here (the bad flag), so the
        // form must still be open for another try, with a notice.
        app.on_key(press(KeyCode::Enter), SCREEN); // Small, on to review
        app.on_key(press(KeyCode::Enter), SCREEN); // send
        assert!(matches!(app.overlay, Some(Overlay::Ask(_))), "kept after a failed send");
        let Screen::Watch(w) = &app.screen else { panic!() };
        assert!(w.notice.is_some(), "the failure is said");
    }

    #[test]
    fn a_session_that_stopped_for_another_reason_opens_no_form() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let app = watching(dir.path(), &rt);
        assert!(app.overlay.is_none());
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
