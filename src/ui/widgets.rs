//! Shared widget primitives: bracket bar, byte formatting, and the per-core
//! color palette used by both the CPU panel and the device charts.

use std::collections::VecDeque;

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

/// Render one bracketed bar: `LABEL[||||  text]`. `text` is right-aligned
/// inside the bracketed region; the fill plays across the available cells.
pub(crate) fn bracket_bar(
    label: &str,
    frac: f64,
    text: &str,
    width: u16,
    bar_color: Color,
) -> Line<'static> {
    let prefix = format!("{label}[");
    let suffix = "]";
    let reserved = prefix.chars().count() + suffix.chars().count();
    let inner_width = (width as usize).saturating_sub(reserved);
    if inner_width == 0 {
        return Line::from(vec![
            Span::styled(prefix, Style::default().fg(bar_color)),
            Span::raw(suffix.to_string()),
        ]);
    }
    let txt = if text.chars().count() > inner_width {
        text.chars().take(inner_width).collect()
    } else {
        text.to_string()
    };
    let text_cells = txt.chars().count();
    let bar_region = inner_width.saturating_sub(text_cells);
    let filled = ((bar_region as f64) * frac.clamp(0.0, 1.0)).round() as usize;
    let empty = bar_region.saturating_sub(filled);

    Line::from(vec![
        Span::styled(prefix, Style::default().fg(bar_color)),
        Span::styled(
            "|".repeat(filled),
            Style::default().fg(bar_color).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" ".repeat(empty)),
        Span::styled(txt, Style::default().fg(Color::White)),
        Span::raw(suffix.to_string()),
    ])
}

pub(crate) fn fmt_gi(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.2}Gi", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.0}Mi", bytes as f64 / (1u64 << 20) as f64)
    }
}

pub(crate) fn to_points(q: &VecDeque<u64>) -> Vec<(f64, f64)> {
    q.iter()
        .enumerate()
        .map(|(i, v)| (i as f64, *v as f64))
        .collect()
}

/// Matches nvtop's roygbiv-ish cycling.
pub(crate) fn core_palette() -> &'static [Color] {
    &[
        Color::LightYellow,
        Color::LightGreen,
        Color::LightCyan,
        Color::LightBlue,
        Color::LightMagenta,
        Color::LightRed,
        Color::Yellow,
        Color::Green,
        Color::Cyan,
        Color::Blue,
        Color::Magenta,
        Color::Red,
    ]
}
