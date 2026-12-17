//! The interactive loop: `forge` with no prompt (ARCHITECTURE.md section 16).
//!
//! One process keeps one session open and runs each line you type as a run in
//! it. That is also why this is a loop and not `forge --resume` per line: the
//! terminals the model started with `pty_start` belong to this process and
//! would not survive being reopened.
//!
//! The loop knows nothing about the terminal. Lines come from an `Input` and
//! Ctrl-C arrives as a `Notify`, so tests drive it without a TTY; `main` wires
//! in the real ones.

use std::io::Write;

use forge::agent::events::Event;
use forge::agent::runtime::Runtime;
use forge::session::{EventLog, SessionError};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

/// Where lines come from.
pub trait Input {
    /// The next line, or `None` at end of input.
    async fn next_line(&mut self) -> Option<String>;

    /// A line the terminal must not show: an API key. `Err` means it could
    /// not be hidden, and the caller must not read one anyway. No default:
    /// an implementor that forgot would echo keys.
    ///
    /// The prompt is passed in, not printed first by the caller, because the
    /// order matters: echo must be off *before* the prompt appears, or a key
    /// typed (or pasted) the instant it shows would be echoed.
    async fn next_secret(&mut self, prompt: &str) -> Result<Option<String>, String>;
}

/// What `/connect` and `/logout` do. A trait so the loop stays ignorant of
/// providers, keys and files (boundary 1: the loop is not the agent), and so
/// tests can watch what it is asked.
///
/// These commands never reach the runtime. That is the point: a line typed
/// in chat becomes a `user.message` in the log and goes to the model, and a
/// key must do neither.
pub trait Accounts {
    async fn connect<I: Input, W: Write>(
        &mut self,
        args: &str,
        input: &mut I,
        out: &mut W,
        interrupt: &Notify,
    ) -> std::io::Result<()>;

    async fn logout<W: Write>(&mut self, args: &str, out: &mut W) -> std::io::Result<()>;
}

pub const HELP: &str = "\
commands (A to Z):
  /connect   add a provider: pick one, paste its key (hidden), choose a model
             (/login is the same). Takes effect at once.
  /exit      leave (so does Ctrl-D, or Ctrl-C at the prompt)
  /help      show this
  /logout    forget a provider's stored key
anything else is sent to the agent. Ctrl-C while it works stops that run, not the session.";

/// Run lines until input ends, `/exit`, or Ctrl-C at the prompt. `Err` only
/// when the log itself fails: a run that cannot record what it did must stop.
///
/// Ctrl-C means what a shell user expects: it stops the thing in front of you.
/// During a run that is the run, and the session lives on, because a session
/// is its log. At the prompt there is nothing to stop, so it leaves.
///
/// `show` renders each event. The loop calls it itself, in this task, and
/// drains what a run left queued before it prints the next prompt. A separate
/// printer task let the prompt overtake the end of a cancelled run's output.
pub async fn chat<I: Input, L: EventLog, W: Write, A: Accounts>(
    runtime: &Runtime,
    log: &mut L,
    input: &mut I,
    out: &mut W,
    accounts: &mut A,
    show: &mut impl FnMut(&Event),
    interrupt: &Notify,
) -> Result<(), SessionError> {
    let say = |e: std::io::Error| SessionError(format!("cannot write to the terminal: {e}"));
    loop {
        write!(out, "> ").and_then(|()| out.flush()).map_err(say)?;
        let line = tokio::select! {
            line = input.next_line() => line,
            () = interrupt.notified() => None,
        };
        // End of input and Ctrl-C both leave; the newline keeps the shell's
        // prompt off the end of ours.
        let Some(line) = line else {
            writeln!(out).map_err(say)?;
            return Ok(());
        };

        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(command) = line.strip_prefix('/') {
            let (name, args) = command
                .split_once(char::is_whitespace)
                .map_or((command, ""), |(name, args)| (name, args.trim()));
            match name {
                "exit" | "quit" => return Ok(()),
                "help" => writeln!(out, "{HELP}").map_err(say)?,
                "connect" | "login" => accounts
                    .connect(args, input, out, interrupt)
                    .await
                    .map_err(say)?,
                "logout" => accounts.logout(args, out).await.map_err(say)?,
                other => writeln!(out, "unknown command /{other}. Try /help.").map_err(say)?,
            }
            continue;
        }

        let cancel = CancellationToken::new();
        let (sender, mut events) = mpsc::channel(64);
        let run = runtime.run(line, log, sender, cancel.clone());
        tokio::pin!(run);
        // Registered now, so a Ctrl-C between two polls is not lost.
        let mut pressed = std::pin::pin!(interrupt.notified());
        pressed.as_mut().enable();
        let mut stopping = false;
        let outcome = loop {
            tokio::select! {
                outcome = &mut run => break outcome,
                Some(event) = events.recv() => show(&event),
                () = &mut pressed, if !stopping => {
                    stopping = true;
                    // The run still records how it ended, so keep polling it.
                    cancel.cancel();
                }
            }
        };
        // The run is over and its sender is gone: show what it left queued.
        while let Ok(event) = events.try_recv() {
            show(&event);
        }
        // How the run ended is in the log and on screen already. Only a log
        // failure is an error here.
        outcome?;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use forge::agent::events::{EventPayload, StopReason};
    use forge::agent::runtime::RunConfig;
    use forge::providers::fake::{FakeProvider, says};
    use forge::providers::provider::{
        GenerateFuture, LlmProvider, ModelMessage, ModelRequest, ModelResponse, ModelStopReason,
        ProviderCapabilities, ProviderError,
    };
    use forge::session::MemoryLog;
    use forge::tools::registry::ToolRegistry;

    /// Lines typed ahead of time.
    struct Script(VecDeque<String>);

    impl Script {
        fn new(lines: &[&str]) -> Self {
            Self(lines.iter().map(|l| (*l).to_owned()).collect())
        }
    }

    impl Input for Script {
        async fn next_line(&mut self) -> Option<String> {
            self.0.pop_front()
        }
        async fn next_secret(&mut self, _: &str) -> Result<Option<String>, String> {
            Ok(self.0.pop_front())
        }
    }

    /// Records what the loop handed over, and answers nothing.
    #[derive(Default)]
    struct Recorder {
        connects: Vec<String>,
        logouts: Vec<String>,
    }

    impl Accounts for Recorder {
        async fn connect<I: Input, W: Write>(
            &mut self,
            args: &str,
            _: &mut I,
            out: &mut W,
            _: &Notify,
        ) -> std::io::Result<()> {
            self.connects.push(args.to_owned());
            writeln!(out, "[connect called]")
        }
        async fn logout<W: Write>(&mut self, args: &str, out: &mut W) -> std::io::Result<()> {
            self.logouts.push(args.to_owned());
            writeln!(out, "[logout called]")
        }
    }

    /// Never answers: the user is still waiting at the prompt.
    struct Silence;

    impl Input for Silence {
        async fn next_line(&mut self) -> Option<String> {
            std::future::pending().await
        }
        async fn next_secret(&mut self, _: &str) -> Result<Option<String>, String> {
            std::future::pending().await
        }
    }

    /// The first call hangs until cancelled; later ones answer.
    struct HangsOnce(AtomicUsize);

    impl LlmProvider for HangsOnce {
        fn id(&self) -> &str {
            "hangs-once"
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        fn generate(&self, _: ModelRequest, cancel: CancellationToken) -> GenerateFuture<'_> {
            let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
            Box::pin(async move {
                if first {
                    cancel.cancelled().await;
                    return Err(ProviderError::Cancelled);
                }
                Ok(ModelResponse {
                    text: "second answer".into(),
                    tool_calls: Vec::new(),
                    stop_reason: ModelStopReason::Stop,
                    usage: None,
                })
            })
        }
    }

    fn runtime(provider: Arc<dyn LlmProvider>) -> Runtime {
        Runtime::new(
            provider,
            Arc::new(ToolRegistry::default()),
            RunConfig::new("fake-1", "/repo".into()),
        )
    }

    /// A terminal that two parties write to, so order can be checked.
    #[derive(Clone, Default)]
    struct Screen(Arc<Mutex<Vec<u8>>>);

    impl Write for Screen {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Screen {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    /// Run the loop to its end. Events are written to the same screen as the
    /// prompt, as `<type>`, so their order can be read off it.
    async fn drive<I: Input>(
        provider: Arc<dyn LlmProvider>,
        input: &mut I,
        interrupt: &Notify,
    ) -> (MemoryLog, String) {
        let (log, screen, _) = drive_full(provider, input, interrupt).await;
        (log, screen)
    }

    async fn drive_full<I: Input>(
        provider: Arc<dyn LlmProvider>,
        input: &mut I,
        interrupt: &Notify,
    ) -> (MemoryLog, String, Recorder) {
        let mut accounts = Recorder::default();
        let mut log = MemoryLog::default();
        let screen = Screen::default();
        let mut shown = screen.clone();
        let mut show = |event: &Event| {
            let value = serde_json::to_value(&event.payload).unwrap();
            write!(shown, "<{}>", value["type"].as_str().unwrap()).unwrap();
        };
        let mut out = screen.clone();
        chat(
            &runtime(provider),
            &mut log,
            input,
            &mut out,
            &mut accounts,
            &mut show,
            interrupt,
        )
        .await
        .unwrap();
        (log, screen.text(), accounts)
    }

    fn user_messages(log: &MemoryLog) -> Vec<String> {
        log.events()
            .iter()
            .filter_map(|e| match &e.payload {
                EventPayload::UserMessage { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn count(log: &MemoryLog, is: fn(&EventPayload) -> bool) -> usize {
        log.events().iter().filter(|e| is(&e.payload)).count()
    }

    #[tokio::test]
    async fn each_line_is_a_run_in_the_same_session() {
        let provider = Arc::new(FakeProvider::new(vec![says("one"), says("two")]));
        let (log, _) = drive(
            provider.clone(),
            &mut Script::new(&["first", "second"]),
            &Notify::new(),
        )
        .await;

        assert_eq!(user_messages(&log), ["first", "second"]);
        assert_eq!(
            count(&log, |e| matches!(e, EventPayload::RunStart { .. })),
            2
        );

        // The second request carries the first exchange: it is one conversation.
        let second = &provider.requests()[1].messages;
        let said = format!("{second:?}");
        assert!(
            said.contains("first") && said.contains("one") && said.contains("second"),
            "{said}"
        );
        assert!(
            second
                .iter()
                .any(|m| matches!(m, ModelMessage::Assistant { .. }))
        );
    }

    #[tokio::test]
    async fn blank_lines_are_not_sent_and_the_end_of_input_leaves_quietly() {
        let provider = Arc::new(FakeProvider::new(vec![says("only")]));
        let (log, _) = drive(
            provider.clone(),
            &mut Script::new(&["", "   ", "real", ""]),
            &Notify::new(),
        )
        .await;
        assert_eq!(user_messages(&log), ["real"]);
        assert_eq!(provider.requests().len(), 1);
    }

    #[tokio::test]
    async fn exit_stops_before_reading_more() {
        let provider = Arc::new(FakeProvider::new(vec![says("a"), says("b")]));
        let (log, _) = drive(
            provider.clone(),
            &mut Script::new(&["one", "/exit", "never sent"]),
            &Notify::new(),
        )
        .await;
        assert_eq!(user_messages(&log), ["one"]);
    }

    #[tokio::test]
    async fn quit_is_exit() {
        let provider = Arc::new(FakeProvider::new(vec![]));
        let (log, _) = drive(
            provider,
            &mut Script::new(&["/quit", "never sent"]),
            &Notify::new(),
        )
        .await;
        assert!(user_messages(&log).is_empty());
    }

    #[tokio::test]
    async fn commands_are_not_sent_to_the_model() {
        let provider = Arc::new(FakeProvider::new(vec![]));
        let (log, out) = drive(
            provider.clone(),
            &mut Script::new(&["/help", "/nonsense"]),
            &Notify::new(),
        )
        .await;
        assert!(log.events().is_empty(), "no run, so nothing recorded");
        assert!(provider.requests().is_empty());
        assert!(out.contains("/exit"), "help lists the commands: {out}");
        assert!(
            out.contains("unknown command") && out.contains("/nonsense"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn connect_and_logout_go_to_the_accounts_and_never_to_the_model() {
        let provider = Arc::new(FakeProvider::new(vec![says("never")]));
        let (log, out, accounts) = drive_full(
            provider.clone(),
            &mut Script::new(&[
                "/connect openai --force",
                "/login",
                "/logout groq",
                "/logout",
            ]),
            &Notify::new(),
        )
        .await;
        assert_eq!(
            accounts.connects,
            ["openai --force", ""],
            "/login is /connect"
        );
        assert_eq!(accounts.logouts, ["groq", ""]);
        assert!(out.contains("[connect called]") && out.contains("[logout called]"));
        // The point: nothing typed after the slash is a message to the model.
        assert!(user_messages(&log).is_empty(), "{:?}", user_messages(&log));
        assert!(provider.requests().is_empty());
    }

    #[tokio::test]
    async fn help_lists_the_account_commands() {
        let provider = Arc::new(FakeProvider::new(vec![]));
        let (_, out) = drive(provider, &mut Script::new(&["/help"]), &Notify::new()).await;
        for name in ["/connect", "/login", "/logout"] {
            assert!(out.contains(name), "{name}: {out}");
        }
    }

    #[test]
    fn help_lists_its_commands_alphabetically() {
        let names: Vec<&str> = HELP
            .lines()
            .filter_map(|l| l.strip_prefix("  /"))
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, ["connect", "exit", "help", "logout"]);
        assert_eq!(names, sorted);
    }

    #[tokio::test]
    async fn the_prompt_is_printed_before_each_line_is_read() {
        let provider = Arc::new(FakeProvider::new(vec![says("a"), says("b")]));
        let (_, out) = drive(provider, &mut Script::new(&["one", "two"]), &Notify::new()).await;
        assert!(
            out.matches("> ").count() >= 3,
            "two lines and the end: {out:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_run_does_not_end_the_session() {
        // The fake runs out of replies, so the first run fails; the loop goes on.
        let provider = Arc::new(
            FakeProvider::new(vec![]).failing_with(ProviderError::Transient("503".into())),
        );
        let (log, _) = drive(provider, &mut Script::new(&["one", "two"]), &Notify::new()).await;
        assert_eq!(user_messages(&log), ["one", "two"]);
        assert_eq!(count(&log, |e| matches!(e, EventPayload::Error { .. })), 2);
    }

    #[tokio::test]
    async fn ctrl_c_during_a_run_stops_that_run_and_the_chat_goes_on() {
        let interrupt = Arc::new(Notify::new());
        let pressed = interrupt.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            pressed.notify_waiters();
        });
        let provider = Arc::new(HangsOnce(AtomicUsize::new(0)));
        let (log, _) = drive(
            provider,
            &mut Script::new(&["slow one", "next one"]),
            &interrupt,
        )
        .await;

        let ends: Vec<StopReason> = log
            .events()
            .iter()
            .filter_map(|e| match e.payload {
                EventPayload::RunEnd { reason } => Some(reason),
                _ => None,
            })
            .collect();
        assert_eq!(ends, [StopReason::Cancelled, StopReason::FinalResponse]);
        assert_eq!(user_messages(&log), ["slow one", "next one"]);
    }

    #[tokio::test]
    async fn what_a_run_printed_comes_before_the_next_prompt() {
        // Rendering on another task let the prompt overtake the end of a
        // cancelled run's output. The loop renders events itself, so the order
        // is the order they happened in.
        let interrupt = Arc::new(Notify::new());
        let pressed = interrupt.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            pressed.notify_waiters();
        });
        let provider = Arc::new(HangsOnce(AtomicUsize::new(0)));
        let (_, screen) = drive(provider, &mut Script::new(&["slow one"]), &interrupt).await;

        let ended = screen
            .find("<run.end>")
            .expect("the run's last event was shown");
        let next_prompt = screen.rfind("> ").unwrap();
        assert!(ended < next_prompt, "prompt came first: {screen:?}");
    }

    #[tokio::test]
    async fn ctrl_c_at_the_prompt_leaves() {
        let interrupt = Arc::new(Notify::new());
        let pressed = interrupt.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            pressed.notify_waiters();
        });
        let provider = Arc::new(FakeProvider::new(vec![]));
        let (log, _) = tokio::time::timeout(
            Duration::from_secs(5),
            drive(provider, &mut Silence, &interrupt),
        )
        .await
        .expect("Ctrl-C at the prompt must end the chat");
        assert!(log.events().is_empty());
    }
}
