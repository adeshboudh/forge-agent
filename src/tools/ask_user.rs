//! `ask_user`: put a few questions to the person, with options to pick from.
//!
//! The same shape as `ask_manager`: asking *is* stopping. The call ends the
//! run (`StopReason::NeedsInput`), the screen reads the questions from the
//! logged call, and the answers come back as the person's next message, which
//! resumes the session. Nothing waits inside a process, so a closed screen, a
//! restarted worker or a log read later all see the same open question.
//!
//! Only a session with a person at a screen has it (`--ask-user`, which the TUI
//! passes). A script or a benchmark run would stop at the first question and
//! get no answer, so it is never offered there.
//!
//! The screen adds an "other" box to every question; the model does not list
//! one.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::ask_manager::PAUSE;
use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};

pub const MAX_QUESTIONS: usize = 4;
pub const MAX_OPTIONS: usize = 4;
const MAX_HEADER: usize = 12;
const MAX_QUESTION: usize = 300;
const MAX_LABEL: usize = 60;
const MAX_DESCRIPTION: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct AskOption {
    /// What the person picks: a few words.
    pub label: String,
    /// One short line on what picking it means or costs.
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct AskQuestion {
    /// A very short title, one or two words, shown as a tab.
    pub header: String,
    /// The question, ending with a question mark.
    pub question: String,
    /// Two to four distinct choices. Do not add an "other" choice: the screen
    /// always has a box for the person's own answer.
    pub options: Vec<AskOption>,
    /// Let the person pick more than one.
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct AskUserArgs {
    /// One to four questions, asked together.
    questions: Vec<AskQuestion>,
}

/// The questions in a logged `ask_user` call, or `None` when the call would
/// have been refused. The screen uses this, so it never shows what the tool
/// would not have accepted.
pub fn parse(args: &Value) -> Option<Vec<AskQuestion>> {
    let parsed: AskUserArgs = serde_json::from_value(args.clone()).ok()?;
    check(&parsed.questions).ok()?;
    Some(parsed.questions)
}

fn check(questions: &[AskQuestion]) -> Result<(), String> {
    if questions.is_empty() || questions.len() > MAX_QUESTIONS {
        return Err(format!("ask 1 to {MAX_QUESTIONS} questions at once"));
    }
    for (i, q) in questions.iter().enumerate() {
        let n = i + 1;
        let size = |text: &str| text.trim().chars().count();
        if !(1..=MAX_HEADER).contains(&size(&q.header)) {
            return Err(format!(
                "question {n}: the header must be 1 to {MAX_HEADER} characters"
            ));
        }
        if !(1..=MAX_QUESTION).contains(&size(&q.question)) {
            return Err(format!(
                "question {n}: the question must be 1 to {MAX_QUESTION} characters"
            ));
        }
        if !(2..=MAX_OPTIONS).contains(&q.options.len()) {
            return Err(format!("question {n}: give 2 to {MAX_OPTIONS} options"));
        }
        for (j, o) in q.options.iter().enumerate() {
            if !(1..=MAX_LABEL).contains(&size(&o.label)) {
                return Err(format!(
                    "question {n}: option {} needs a label of 1 to {MAX_LABEL} characters",
                    j + 1
                ));
            }
            if size(&o.description) > MAX_DESCRIPTION {
                return Err(format!(
                    "question {n}: option {} has a description over {MAX_DESCRIPTION} characters",
                    j + 1
                ));
            }
            if q.options[..j]
                .iter()
                .any(|p| p.label.trim().eq_ignore_ascii_case(o.label.trim()))
            {
                return Err(format!(
                    "question {n}: two options are both called {}",
                    o.label.trim()
                ));
            }
        }
    }
    Ok(())
}

/// What one question came back with: the options picked (by position), and
/// what the person wrote in the other box, if anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    pub picked: Vec<usize>,
    pub other: String,
}

/// The person's answers as the message that resumes the session. Written in
/// the person's voice, so the model reads it as them speaking, not as a tool.
pub fn answers_text(questions: &[AskQuestion], answers: &[Answer]) -> String {
    let mut text = String::from("My answers:");
    for (q, a) in questions.iter().zip(answers) {
        let mut parts: Vec<String> = a
            .picked
            .iter()
            .filter_map(|&i| q.options.get(i))
            .map(|o| o.label.trim().to_owned())
            .collect();
        let other = a.other.trim();
        if !other.is_empty() {
            parts.push(format!("(my own answer) {other}"));
        }
        let said = if parts.is_empty() {
            "(no answer)".to_owned()
        } else {
            parts.join("; ")
        };
        text.push_str(&format!("\n- {}: {said}", q.header.trim()));
    }
    text
}

pub struct AskUser;

impl TypedTool for AskUser {
    type Args = AskUserArgs;

    fn name(&self) -> &'static str {
        "ask_user"
    }

    fn description(&self) -> &'static str {
        "Ask the person one to four questions at once, each with two to four options and a \
         line on each. Use it for a decision that is theirs and that you cannot read from the \
         code: what to build, which way, what is out of scope. Put your recommended option \
         first. Your work stops here and resumes with their answers as their next message, so \
         ask everything you need in one call and do nothing after calling it. Do not use it \
         for facts you can look up, or to report that you are done."
    }

    // It changes nothing; it only asks.
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn validate(&self, args: &AskUserArgs) -> Result<(), String> {
        check(&args.questions)
    }

    async fn run(&self, args: AskUserArgs, _ctx: ToolContext) -> ToolOutcome {
        let mut outcome = ToolOutcome::success(
            "The questions are on the person's screen. Their answers will arrive as their next \
             message; this task is paused until then.",
        );
        outcome.metadata =
            Some(json!({ PAUSE: format!("{} question(s) for the user", args.questions.len()) }));
        outcome
    }
}
