//! The bottom bar every screen shares: that screen's keys.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

pub fn draw(frame: &mut Frame, area: Rect, keys: &[(&str, &str)]) {
    let dim = Style::new().fg(Color::DarkGray);
    let cap = Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
    let mut spans = Vec::new();
    for (key, label) in keys {
        spans.push(Span::styled(format!(" {key} "), cap));
        spans.push(Span::styled(format!(" {label}  "), dim));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// How a one-line notice should look. A success must not look like an error:
/// a green "connected" was once drawn red because every notice was.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Level {
    Good,
    #[default]
    Info,
    Bad,
}

impl Level {
    pub fn color(self) -> Color {
        match self {
            Self::Good => Color::Rgb(0x8f, 0xbf, 0x7f),
            Self::Info => Color::Rgb(0xf0, 0xa0, 0x4b),
            Self::Bad => Color::Rgb(0xe0, 0x6c, 0x5a),
        }
    }
}

/// A notice and how to show it.
pub struct Note {
    pub text: String,
    pub level: Level,
}

impl Note {
    pub fn new(text: impl Into<String>, level: Level) -> Self {
        Self {
            text: text.into(),
            level,
        }
    }
}
