//! `/stats`: the tokens used and what they cost, day by day, over every session.

use forge::session::usage::{Spent, Usage};
use jiff::ToSpan;
use jiff::civil::Date;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::watch::{AMBER, DIM, FAINT, GREEN, bar, kmg, money};

const TITLE: &str = " stats · ↑↓ scroll · Esc to close ";
/// `12 Sep 2026`.
const DAY: usize = 11;
const FIGURE: usize = 8;
/// `no price listed`.
const COST: usize = 15;
const BAR: usize = 24;

pub(super) fn page(usage: &Usage, today: Date, width: usize) -> (String, Vec<Line<'static>>) {
    let dim = Style::new().fg(DIM);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut lines = Vec::new();
    if usage.days.is_empty() {
        lines.push(Line::styled("No tokens used yet.", dim));
    } else {
        let week = today.saturating_sub(6.days());
        for (name, from) in [("Today", today), ("Last 7 days", week), ("All time", Date::MIN)] {
            let mut sum = Spent::default();
            usage.days.range(from..).for_each(|(_, spent)| sum.add(spent));
            lines.push(Line::from(vec![
                Span::styled(format!("{name:<DAY$}  "), dim),
                Span::styled(format!("{:>FIGURE$}", kmg(sum.tokens())), bold),
                Span::styled(" tokens  ", dim),
                Span::styled(money(sum.cost, sum.unpriced), Style::new().fg(GREEN)),
            ]));
        }
        lines.push(Line::raw(""));
        lines.extend(table(usage, today, width));
    }
    let mut notes = Vec::new();
    if usage.days.values().any(|spent| spent.unpriced) {
        notes.push("+ some replies came from a model without a listed price: the real cost is higher.".to_owned());
    }
    if usage.unread > 0 {
        notes.push(match usage.unread {
            1 => "1 session log could not be read and is not counted.".to_owned(),
            n => format!("{n} session logs could not be read and are not counted."),
        });
    }
    if !notes.is_empty() {
        lines.push(Line::raw(""));
        lines.extend(notes.into_iter().map(|note| Line::styled(note, dim)));
    }
    (TITLE.to_owned(), lines)
}

/// Newest day first. Where there is no room, the bar goes first and then what
/// the tokens are made of: the day, the tokens and the cost always stay.
fn table(usage: &Usage, today: Date, width: usize) -> Vec<Line<'static>> {
    let least = DAY + 2 + FIGURE + 2 + COST;
    let parts = 3 * (FIGURE + 2);
    let split = width >= least + parts;
    let room = width.saturating_sub(least + parts + 2);
    let cells = if room >= 8 { room.min(BAR) } else { 0 };
    let most = usage.days.values().map(Spent::tokens).max().unwrap_or(0).max(1);

    let row = |day: &str, figures: [String; 4], share: Option<f64>, cost: String, colors: [Style; 3]| {
        let [tokens, rest @ ..] = figures;
        let mut spans = vec![
            Span::styled(format!("{day:<DAY$}  "), colors[0]),
            Span::styled(format!("{tokens:>FIGURE$}  "), colors[1]),
        ];
        if cells > 0 {
            match share {
                Some(share) => spans.extend(bar(share, cells, AMBER)),
                None => spans.push(Span::raw(" ".repeat(cells))),
            }
            spans.push(Span::raw("  "));
        }
        if split {
            spans.extend(rest.map(|figure| Span::styled(format!("{figure:>FIGURE$}  "), colors[0])));
        }
        spans.push(Span::styled(format!("{cost:>COST$}"), colors[2]));
        Line::from(spans)
    };
    let faint = Style::new().fg(FAINT);
    let heads = ["tokens", "in", "cached", "out"].map(str::to_owned);
    let mut lines = vec![row("day", heads, None, "cost".into(), [faint; 3])];
    let colors = [Style::new().fg(DIM), Style::new(), Style::new().fg(GREEN)];
    for (day, spent) in usage.days.iter().rev() {
        let name = match today.since(*day).map(|ago| ago.get_days()) {
            Ok(0) => "Today".to_owned(),
            Ok(1) => "Yesterday".to_owned(),
            _ => day.strftime("%e %b %Y").to_string(),
        };
        let figures = [spent.tokens(), spent.input, spent.cached, spent.output].map(kmg);
        let share = spent.tokens() as f64 / most as f64;
        lines.push(row(&name, figures, Some(share), money(spent.cost, spent.unpriced), colors));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn days_are_newest_first_with_sums_above_and_fit_in_a_narrow_pane() {
        let spent = |input, cost, unpriced| Spent { input, cached: 50, output: 1_000, cost, unpriced };
        let usage = Usage {
            days: [
                (date(2026, 12, 2), spent(9_000, 0.0, true)),
                (date(2026, 12, 31), spent(4_000, 1.5, false)),
                (date(2027, 1, 1), spent(1_000, 0.25, false)),
            ]
            .into(),
            unread: 1,
        };
        for width in [97, 70, 40] {
            let (_, lines) = page(&usage, date(2027, 1, 1), width);
            let text: Vec<String> = lines.iter().map(Line::to_string).collect();
            println!("{}\n", text.join("\n"));
            assert!(text[0].starts_with("Today") && text[0].contains("2.0k tokens  $0.250"), "{text:?}");
            assert!(text[1].contains("7.0k tokens  $1.75") && text[2].contains("17.0k tokens  $1.75+"), "{text:?}");
            let days: Vec<&str> = text[5..8].iter().map(|l| l[..DAY].trim()).collect();
            assert_eq!(days, ["Today", "Yesterday", "2 Dec 2026"]);
            assert!(text[7].ends_with("no price listed") && text[10].starts_with("1 session log"), "{text:?}");
            assert!(lines[4..8].iter().all(|l| l.width() <= width), "{width}: {text:?}");
            assert_eq!(text[5].contains('━'), width == 97);
            assert_eq!(text[4].contains("cached"), width >= 70, "{width}");
        }
        assert!(page(&Usage::default(), date(2027, 1, 1), 60).1[0].to_string().contains("No tokens"));
    }

    #[test]
    fn a_day_a_month_ago_is_not_called_today() {
        let usage = Usage { days: [(date(2026, 12, 1), Spent::default())].into(), unread: 0 };
        let text = page(&usage, date(2027, 1, 1), 97).1;
        assert!(text[5].to_string().starts_with(" 1 Dec 2026"), "{text:?}");
    }
}
