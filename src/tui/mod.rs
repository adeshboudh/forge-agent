//! `forge tui`: the terminal view over the session logs.
//!
//! It is a viewer and a remote control, never the agent. The sessions run in
//! their own processes; this reads their logs and, when asked, sends an
//! approval or a cancel over the control socket. Closing it changes nothing
//! about any run (the CLI is not the agent, ARCHITECTURE.md section 16).
//!
//! The loop is blocking, not async: the work is reading files and waiting for
//! a key, and `event::poll` already waits with a timeout. The one async call,
//! sending a request to a session, goes through the runtime's `Handle`; that
//! is why `run` must be called from `spawn_blocking`, not from the runtime's
//! own thread (which `block_on` would deadlock).

mod fleet;
mod metrics;
mod status;
mod watch;

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use forge::session::control::{Reply, Request, ask, send};
use forge::session::list::list;
use forge::session::state::session_state;
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Size};
use tokio::runtime::Handle;

use fleet::View;
use metrics::{Reading, Sampler};
use watch::{Action, Watch};

/// How often the session list, the session's state and the load are re-read.
/// NAIVE: `list` reads every log in full each time. A session index, or
/// watching the files for changes, replaces this when the list gets long.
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
pub fn run(sessions: &Path, runtime: Handle) -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, App::new(sessions, runtime));
    ratatui::restore();
    result
}

enum Screen {
    Fleet,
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
    fleet: View,
    screen: Screen,
    reading: Reading,
    sampler: Sampler,
    next_refresh: Instant,
    next_terms: Instant,
}

impl App {
    fn new(sessions: &Path, runtime: Handle) -> Self {
        Self {
            sessions: sessions.to_owned(),
            runtime,
            fleet: View::default(),
            screen: Screen::Fleet,
            reading: Reading::default(),
            sampler: Sampler::default(),
            next_refresh: Instant::now(),
            next_terms: Instant::now(),
        }
    }

    /// Everything that happens without a key: follow the log, and once a
    /// second re-read the list (or the watched session's state) and the load.
    fn tick(&mut self) {
        if let Screen::Watch(watch) = &mut self.screen
            && let Err(error) = watch.poll()
        {
            watch.notice = Some(error.to_string());
        }
        self.poll_terminals();
        if Instant::now() < self.next_refresh {
            return;
        }
        self.next_refresh = Instant::now() + REFRESH;
        self.reading = self.sampler.sample();
        match &mut self.screen {
            Screen::Fleet => self
                .fleet
                .refresh(list(&self.sessions).map_err(|e| e.to_string())),
            Screen::Watch(watch) => watch.state = session_state(&self.sessions, &watch.id).ok(),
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
        for (terminal, from) in watch.terminal_cursors() {
            match ask_one(Request::ReadTerminal { id: terminal, from }) {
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
            Screen::Fleet => until_refresh,
            Screen::Watch(_) => until_refresh.min(FOLLOW),
        }
    }

    fn draw(&self, frame: &mut Frame) {
        let [body, bar] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(frame.area());
        let keys: &[(&str, &str)] = match &self.screen {
            Screen::Fleet => {
                fleet::draw(frame, body, &self.fleet, SystemTime::now());
                &[("Enter", "watch"), ("j/k", "select"), ("q", "quit")]
            }
            Screen::Watch(watch) => {
                watch::draw(frame, body, watch);
                if watch.typing_to_terminal() {
                    &[
                        ("Enter", "send line"),
                        ("Ctrl-C", "interrupt"),
                        ("Esc", "stop typing"),
                        ("F4", "cancel session"),
                    ]
                } else if watch.composing() && watch.has_question() {
                    &[
                        ("Enter", "deny + send"),
                        ("Esc", "stop typing"),
                        ("F4", "cancel session"),
                    ]
                } else if watch.has_terminals() && !watch.composing() {
                    &[
                        ("y/n", "answer"),
                        ("i", "type"),
                        ("Tab", "next pty"),
                        ("F2", "zoom pty"),
                        ("F3", "type to pty"),
                        ("F4", "cancel session"),
                        ("q", "back"),
                    ]
                } else if watch.composing() {
                    &[
                        ("Enter", "send"),
                        ("Esc", "stop typing"),
                        ("F4", "cancel session"),
                    ]
                } else {
                    &[
                        ("y/n", "answer"),
                        ("i", "type"),
                        ("↑↓ PgUp PgDn", "scroll"),
                        ("F4", "cancel session"),
                        ("q", "back"),
                    ]
                }
            }
        };
        status::draw(frame, bar, keys, &self.reading);
    }

    fn on_key(&mut self, key: KeyEvent, screen: Size) -> Flow {
        let action = match &mut self.screen {
            Screen::Fleet => return self.on_fleet_key(key),
            Screen::Watch(watch) => watch.on_key(key, screen),
        };
        match action {
            Action::None => {}
            Action::Back => {
                self.screen = Screen::Fleet;
                // Show the list as it is now, not as it was a second ago.
                self.next_refresh = Instant::now();
            }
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

    fn on_fleet_key(&mut self, key: KeyEvent) -> Flow {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Flow::Quit,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Flow::Quit;
            }
            KeyCode::Char('j') | KeyCode::Down => self.fleet.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.fleet.move_selection(-1),
            KeyCode::Enter => self.open(),
            _ => {}
        }
        Flow::Continue
    }

    fn open(&mut self) {
        let Some(id) = self.fleet.selected_id().map(str::to_owned) else {
            return;
        };
        match Watch::new(&self.sessions, &id) {
            Ok(watch) => self.screen = Screen::Watch(Box::new(watch)),
            Err(error) => self.fleet.fail(error.to_string()),
        }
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
        if let Screen::Watch(watch) = &mut self.screen {
            watch.notice = Some(result.unwrap_or_else(|error| error)).filter(|n| !n.is_empty());
        }
    }
}

fn event_loop(terminal: &mut DefaultTerminal, mut app: App) -> io::Result<()> {
    loop {
        app.tick();
        terminal.draw(|frame| app.draw(frame))?;
        // Wakes on a key, a resize, or when something is due.
        if event::poll(app.wait())?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
            && app.on_key(key, terminal.size()?) == Flow::Quit
        {
            return Ok(());
        }
    }
}

/// A screen as plain text, one string per row, for tests to look at.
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
    use metrics::Ram;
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

    fn watching(dir: &Path, rt: &tokio::runtime::Runtime) -> App {
        waiting_log(dir, "s1");
        let mut app = App::new(dir, rt.handle().clone());
        app.tick();
        app.on_key(press(KeyCode::Enter), SCREEN);
        app.tick();
        app
    }

    #[test]
    fn the_status_bar_shows_cpu_and_ram_on_every_screen() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone());
        app.reading = Reading {
            cpu_percent: Some(12),
            ram: Some(Ram {
                used_kb: 6_000_000,
                total_kb: 16_000_000,
            }),
        };
        let shown = render(&app);
        println!("{shown}");
        assert!(shown.contains("cpu 12%  ram 5.7/15.3G"));
        assert!(shown.contains(" Enter  watch"));

        app.reading = Reading::default();
        assert!(
            render(&app).contains("cpu --  ram --"),
            "unread is dashes, not zero"
        );
    }

    #[test]
    fn enter_watches_the_selected_session_and_q_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let mut app = watching(dir.path(), &rt);
        let shown = render(&app);
        println!("{shown}");
        assert!(shown.contains("watching s1"));
        assert!(shown.contains("you   build it"));
        assert!(shown.contains("bash wants to run: runs a command"));
        assert!(shown.contains("make"), "the dialog shows the command");
        assert!(shown.contains("cpu "), "the bar is still there");

        assert_eq!(
            app.on_key(press(KeyCode::Char('q')), SCREEN),
            Flow::Continue
        );
        assert!(matches!(app.screen, Screen::Fleet));
    }

    #[test]
    fn y_sends_an_allow_that_the_waiting_session_receives() {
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

        app.on_key(press(KeyCode::Char('y')), SCREEN);

        assert_eq!(rt.block_on(waiting).unwrap(), ApprovalChoice::Allow);
        let Screen::Watch(watch) = &app.screen else {
            panic!("left the watch")
        };
        assert!(watch.notice.is_none(), "{:?}", watch.notice);
        assert!(
            !render(&app).contains("deny (default)"),
            "the dialog closed"
        );
    }

    #[test]
    fn a_typed_message_reaches_the_session_and_shows_as_queued() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let (server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", CancellationToken::new()) })
            .unwrap();
        let mut app = watching(dir.path(), &rt);
        for key in "ihello".chars() {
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
        for key in "iuse ninja".chars() {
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
        fn read(&self, _: u32, from: u64) -> Option<forge::session::terminals::TerminalRead> {
            Some(forge::session::terminals::TerminalRead {
                text: if from == 0 {
                    "compiling\n".into()
                } else {
                    String::new()
                },
                next: 10,
                lost: false,
                running: true,
                exit: None,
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
        fn read(&self, _: u32, _: u64) -> Option<forge::session::terminals::TerminalRead> {
            Some(forge::session::terminals::TerminalRead {
                text: String::new(),
                next: 0,
                lost: false,
                running: true,
                exit: None,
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
        for key in "ihello".chars() {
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
    fn n_sends_a_deny() {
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
        app.on_key(press(KeyCode::Char('n')), SCREEN);
        assert_eq!(rt.block_on(waiting).unwrap(), ApprovalChoice::Deny);
    }

    #[test]
    fn f4_cancels_the_session_and_q_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        let cancel = CancellationToken::new();
        let (_server, _approver) = rt
            .block_on(async { serve(dir.path(), "s1", cancel.clone()) })
            .unwrap();
        let mut app = watching(dir.path(), &rt);

        app.on_key(press(KeyCode::Char('q')), SCREEN);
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
        app.on_key(press(KeyCode::Char('y')), SCREEN);
        let shown = render(&app);
        assert!(shown.contains("is not running"), "{shown}");
        assert!(
            shown.contains("deny (default)"),
            "the question must stay open"
        );
    }

    #[test]
    fn q_esc_and_ctrl_c_quit_from_the_fleet_and_c_alone_does_not() {
        let rt = runtime();
        let mut app = App::new(Path::new("/nonexistent"), rt.handle().clone());
        for key in [
            press(KeyCode::Char('q')),
            press(KeyCode::Esc),
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ] {
            assert_eq!(app.on_key(key, SCREEN), Flow::Quit, "{key:?}");
        }
        assert_eq!(
            app.on_key(press(KeyCode::Char('c')), SCREEN),
            Flow::Continue
        );
    }

    #[test]
    fn opening_a_session_whose_log_vanished_says_so_and_stays_on_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime();
        waiting_log(dir.path(), "s1");
        let mut app = App::new(dir.path(), rt.handle().clone());
        app.tick();
        std::fs::remove_file(dir.path().join("s1.jsonl")).unwrap();
        app.on_key(press(KeyCode::Enter), SCREEN);
        assert!(matches!(app.screen, Screen::Fleet));
        assert!(render(&app).contains("no session"));
    }
}
