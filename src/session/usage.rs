//! What was spent on each day, over every session in a directory (`/stats`).
//!
//! Nothing is counted while forge runs: every reply's tokens and price are in
//! the logs already (`usage`), so this adds them up. A sub-agent has a log of its
//! own in the same directory, and is counted by it.
//!
//! What the logs do not have is missing here too: a log that was deleted, a reply
//! that failed half-way, and the request that sums up a long chat (compaction),
//! whose usage is not recorded yet.
//!
//! NAIVE: every log is read in full each time, like `list`. An index, or totals
//! kept per day, comes if that gets slow.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

use super::SessionError;
use crate::agent::events::{Event, EventPayload};

/// Tokens and money, of one day or of several.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Spent {
    /// Whole prompts, the cached part included.
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub cost: f64,
    /// Some replies came from a model without a published price, so `cost` is
    /// the least it can have been.
    pub unpriced: bool,
}

impl Spent {
    pub fn tokens(&self) -> u64 {
        self.input.saturating_add(self.output)
    }

    pub fn add(&mut self, other: &Self) {
        self.input = self.input.saturating_add(other.input);
        self.cached = self.cached.saturating_add(other.cached);
        self.output = self.output.saturating_add(other.output);
        self.cost += other.cost;
        self.unpriced |= other.unpriced;
    }
}

#[derive(Debug, Default)]
pub struct Usage {
    /// Only days with a reply.
    pub days: BTreeMap<Date, Spent>,
    /// Logs that could not be read, and so are not in the sums.
    pub unread: usize,
}

/// The days are those of `zone`: a reply at one in the morning belongs to the
/// day on the person's own calendar, and the log's time is UTC.
pub fn by_day(dir: &Path, zone: &TimeZone) -> Result<Usage, SessionError> {
    let mut usage = Usage::default();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(usage),
        Err(e) => return Err(SessionError(format!("{}: {e}", dir.display()))),
    };
    for entry in entries {
        let path = entry.map_err(|e| SessionError(format!("{}: {e}", dir.display())))?.path();
        if path.extension().is_none_or(|ext| ext != "jsonl") || !path.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            usage.unread += 1;
            continue;
        };
        for line in String::from_utf8_lossy(&bytes).lines() {
            // Parsing each line of a long log as JSON is the slow part. In text
            // that a log quotes, these quotation marks have a `\` before them.
            if !line.contains(r#""type":"usage""#) {
                continue;
            }
            // A line that does not parse is one still being written.
            let Ok(Event { ts, payload, .. }) = serde_json::from_str(line) else {
                continue;
            };
            let EventPayload::Usage { input_tokens, output_tokens, cache_read_tokens, cost_usd } = payload else {
                continue;
            };
            let Ok(at) = ts.parse::<Timestamp>() else {
                continue;
            };
            usage.days.entry(zone.to_datetime(at).date()).or_default().add(&Spent {
                input: input_tokens,
                cached: cache_read_tokens.unwrap_or(0),
                output: output_tokens,
                cost: cost_usd.unwrap_or(0.0),
                unpriced: cost_usd.is_none(),
            });
        }
    }
    Ok(usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn replies_of_all_sessions_are_added_up_by_the_persons_own_day() {
        let dir = tempfile::tempdir().unwrap();
        let line = |ts: &str, rest: &str| {
            format!(r#"{{"seq":1,"ts":"{ts}","turn":1,"type":"usage","inputTokens":100,"outputTokens":10{rest}}}"#) + "\n"
        };
        let priced = r#","cacheReadTokens":40,"costUsd":0.5"#;
        let write = |name: &str, text: String| fs::write(dir.path().join(name), text).unwrap();
        // 20:00 in UTC is already the next day at UTC+5.
        let quoted = r#"{"seq":2,"ts":"2026-12-30T10:00:00Z","turn":1,"type":"user.message","text":"{\"type\":\"usage\"}"}"#;
        write("a.jsonl", line("2026-12-30T10:00:00Z", priced) + quoted + "\n" + &line("2026-12-30T20:00:00Z", priced));
        // A sub-agent's log, a model without a price, and a line cut short.
        write("b.jsonl", line("2026-12-31T10:00:00Z", "") + r#"{"seq":2,"type":"usage","inp"#);
        write("b.lock", line("2026-12-31T10:00:00Z", priced));

        let zone = TimeZone::fixed(jiff::tz::offset(5));
        let usage = by_day(dir.path(), &zone).unwrap();
        let days: Vec<_> = usage.days.into_iter().collect();
        let first = Spent { input: 100, cached: 40, output: 10, cost: 0.5, unpriced: false };
        let second = Spent { input: 200, cached: 40, output: 20, cost: 0.5, unpriced: true };
        assert_eq!(days, [(date(2026, 12, 30), first), (date(2026, 12, 31), second)]);
        assert_eq!((second.tokens(), usage.unread), (220, 0));
        assert!(by_day(&dir.path().join("none"), &zone).unwrap().days.is_empty());
    }
}
