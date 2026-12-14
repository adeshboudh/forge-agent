//! The bottom bar every screen shares: that screen's keys on the left, the
//! machine's CPU and RAM on the right.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::metrics::{Reading, format_ram};

/// `--` is a figure not read yet (or unreadable here), never a zero.
fn load_text(reading: &Reading) -> String {
    let cpu = reading
        .cpu_percent
        .map_or("--".to_owned(), |p| format!("{p}%"));
    let ram = reading.ram.map_or("--".to_owned(), format_ram);
    format!("cpu {cpu}  ram {ram} ")
}

pub fn draw(frame: &mut Frame, area: Rect, keys: &[(&str, &str)], reading: &Reading) {
    let dim = Style::new().fg(Color::DarkGray);
    let load = load_text(reading);
    let [left, right] = Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(load.chars().count() as u16),
    ])
    .areas(area);
    let cap = Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
    let mut spans = Vec::new();
    for (key, label) in keys {
        spans.push(Span::styled(format!(" {key} "), cap));
        spans.push(Span::styled(format!(" {label}  "), dim));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), left);
    frame.render_widget(Paragraph::new(load).style(dim), right);
}
