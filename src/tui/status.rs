//! The bottom bar every screen shares: that screen's keys.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::metrics::{Reading, format_ram, sparkline};

/// The machine's load as the footer shows it.
pub struct Telemetry<'a> {
    pub reading: &'a Reading,
    /// Recent CPU percentages, oldest first, for the sparkline.
    pub history: &'a [u8],
}

const INK: Color = Color::Rgb(0x14, 0x11, 0x0f);
const TEXT: Color = Color::Rgb(0xe8, 0xe0, 0xd4);
const RAISED: Color = Color::Rgb(0x2a, 0x24, 0x20);
const DIM: Color = Color::Rgb(0x9a, 0x8e, 0x80);
const AMBER: Color = Color::Rgb(0xf0, 0xa0, 0x4b);

/// Keycaps on the left, the machine's load on the right (the Stitch footer).
/// The first key is the screen's main action and is drawn light; the rest are
/// raised. Telemetry gives way before the keys do: the sparkline goes first,
/// then the figures, so a narrow terminal still shows every key.
pub fn draw(frame: &mut Frame, area: Rect, keys: &[(&str, &str)], load: Option<Telemetry>) {
    let dim = Style::new().fg(DIM);
    let mut spans = Vec::new();
    for (i, (key, label)) in keys.iter().enumerate() {
        let cap = if i == 0 {
            Style::new().fg(INK).bg(TEXT)
        } else {
            Style::new().fg(TEXT).bg(RAISED)
        };
        spans.push(Span::styled(
            format!(" {key} "),
            cap.add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(format!(" {label}  "), dim));
    }
    let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    frame.render_widget(Paragraph::new(Line::from(spans)), area);

    let Some(load) = load else { return };
    let hi = Style::new().fg(TEXT);
    let cpu = load
        .reading
        .cpu_percent
        .map_or("--".to_owned(), |p| format!("{p}%"));
    let ram = load.reading.ram.map_or("--".to_owned(), format_ram);
    let graph = sparkline(load.history);
    let with_graph = !graph.is_empty();
    // Widest first; keep the first that fits beside the keys.
    for show_graph in [with_graph, false] {
        let mut right = Vec::new();
        if show_graph {
            right.push(Span::styled(format!("{graph}  "), Style::new().fg(AMBER)));
        }
        right.extend([
            Span::styled("cpu ", dim),
            Span::styled(cpu.clone(), hi),
            Span::styled("  ram ", dim),
            Span::styled(ram.clone(), hi),
            Span::raw(" "),
        ]);
        let width: usize = right.iter().map(|s| s.content.chars().count()).sum();
        if used + width < area.width as usize {
            frame.render_widget(
                Paragraph::new(Line::from(right)).alignment(Alignment::Right),
                area,
            );
            return;
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::metrics::Ram;

    fn footer(width: u16, keys: &[(&str, &str)], history: &[u8]) -> String {
        let reading = Reading {
            cpu_percent: Some(12),
            ram: Some(Ram {
                used_kb: 6_000_000,
                total_kb: 16_000_000,
            }),
        };
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 1)).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    f.area(),
                    keys,
                    Some(Telemetry {
                        reading: &reading,
                        history,
                    }),
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..width).map(|x| buffer[(x, 0)].symbol()).collect()
    }

    const KEYS: [(&str, &str); 2] = [("Enter", "send"), ("F4", "cancel run")];

    #[test]
    fn keys_on_the_left_and_the_load_on_the_right() {
        let line = footer(100, &KEYS, &[10, 40, 90]);
        println!("{line}");
        assert!(
            line.contains("Enter  send") && line.contains("F4  cancel run"),
            "{line}"
        );
        assert!(line.contains("▂▄▇"), "{line}");
        assert!(line.trim_end().ends_with("ram 5.7/15.3G"), "{line}");
    }

    #[test]
    fn the_sparkline_goes_first_then_the_figures_so_the_keys_stay() {
        let keys_width = 32;
        // Room for the figures, not the graph.
        let mid = footer(keys_width + 26, &KEYS, &[10, 40, 90]);
        assert!(mid.contains("cpu 12%") && !mid.contains('▂'), "{mid}");
        // No room for either: the keys alone.
        let tight = footer(keys_width + 4, &KEYS, &[10, 40, 90]);
        assert!(
            tight.contains("cancel run") && !tight.contains("cpu"),
            "{tight}"
        );
    }
}
