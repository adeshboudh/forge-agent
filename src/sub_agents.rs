//! Sub-agent panes (ticket #11): another agent program (Claude Code, Codex,
//! OpenCode, Pi and others) running in a pane the main agent started.
//!
//! The problem: the main agent can type into any pane, but what runs inside a
//! sub-agent pane is outside forge's control -- no reporting channel, no
//! output contract, just a screen. Three other systems shape the answer.
//! herdr (help text read) splits authority explicitly (`report-agent` claims a
//! lifecycle state the server trusts); tmux (man page read) only observes the
//! foreground command and never marks anything; pi and Codex (via our notes)
//! delegate through skills that hand a brief file to the sub-agent and read
//! back a report file. We do both halves of that: observe first (the
//! agent-name table in `pane_kinds`, extended to scripts run through an
//! interpreter), and let the starter's label mark what observation cannot see
//! (a renamed binary). Either way the pane carries a permanent marker, and
//! hand-off itself is a skill's job (`delegate`), not a protocol.
//!
//! This module owns the two sentences everything else shares: when a program
//! name counts as an agent, and what the approval prompt says about it.
//! Marking lives on `Pane` (`mark_ungoverned`, sticky); reporting rides the
//! existing kinds reply as one additive `ungoverned` field.

use crate::pane::Pane;
use crate::pane_kinds::{AgentConfig, is_agent_name};

/// What the approval prompt says when the model starts an agent program: the
/// existing `ExternalEffect` rule still decides allow/ask/deny, this only
/// names what the person is agreeing to.
pub fn ungoverned_note(program: &str) -> String {
    format!(
        "this starts an agent program ({program}) that forge cannot govern: \
         it runs ungoverned in its pane, outside the permission boundary, and \
         reports back only through files your skill arranges"
    )
}

/// Mark `pane` when `program` names an agent-table program. Creation paths
/// call this so the first write is already exempt; the kinds poll in
/// `server.rs` marks what is only discovered after the pane started.
pub fn mark_if_agent(pane: &Pane, program: &str, config: &AgentConfig) {
    if is_agent_name(program, &config.names) {
        pane.mark_ungoverned();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pane::PaneSpec;

    #[test]
    fn the_note_names_the_program_and_the_missing_governance() {
        let note = ungoverned_note("codex");
        assert!(note.contains("codex"), "{note}");
        assert!(note.contains("cannot govern"), "{note}");
    }

    #[test]
    fn marking_follows_the_table_and_sticks() {
        let pane = Pane::spawn(&PaneSpec::command("sh", Vec::<String>::new())).unwrap();
        assert!(!pane.is_ungoverned());
        mark_if_agent(&pane, "sleep", &AgentConfig::default());
        assert!(!pane.is_ungoverned());
        mark_if_agent(&pane, "/usr/local/bin/codex", &AgentConfig::default());
        assert!(pane.is_ungoverned());
        assert!(pane.is_agent_exempt());
    }
}
