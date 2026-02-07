//! Host-side panels: RAM/SWP strip and CPU chart + legend.

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    symbols,
    text::Span,
    widgets::{Axis, Block, Borders, Chart, Dataset, GraphType, Paragraph},
};

use super::state::{AppState, CpuFocus, HISTORY_LEN, HostMemUi};
use super::widgets::{bracket_bar, core_palette, fmt_gi, to_points};

pub(crate) fn render_host_mem(f: &mut ratatui::Frame<'_>, area: Rect, hm: &HostMemUi) {
    let ram_frac = if hm.ram_total > 0 {
        (hm.ram_used as f64 / hm.ram_total as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ram_text = format!("{} / {}", fmt_gi(hm.ram_used), fmt_gi(hm.ram_total));

    if hm.swap_total == 0 {
        let line = bracket_bar("RAM", ram_frac, &ram_text, area.width, Color::Magenta);
        f.render_widget(Paragraph::new(line), area);
        return;
    }

    let swap_frac = (hm.swap_used as f64 / hm.swap_total as f64).clamp(0.0, 1.0);
    let swap_text = format!("{} / {}", fmt_gi(hm.swap_used), fmt_gi(hm.swap_total));

    // Mirror device bars(): two equal halves with a 2-cell gap.
    let gap: u16 = 2;
    let half = area.width.saturating_sub(gap) / 2;
    let ram_area = Rect {
        x: area.x,
        y: area.y,
        width: half,
        height: 1,
    };
    let swp_area = Rect {
        x: area.x + half + gap,
        y: area.y,
        width: area.width - half - gap,
        height: 1,
    };
    let ram_line = bracket_bar("RAM", ram_frac, &ram_text, ram_area.width, Color::Magenta);
    let swp_line = bracket_bar("SWP", swap_frac, &swap_text, swp_area.width, Color::Blue);
    f.render_widget(Paragraph::new(ram_line), ram_area);
    f.render_widget(Paragraph::new(swp_line), swp_area);
}

pub(crate) fn render_cpu_panel(f: &mut ratatui::Frame<'_>, area: Rect, app: &AppState) {
    if area.height < 3 {
        return;
    }
    // Reserve a fixed-width legend on the right; chart gets the rest.
    let legend_width = cpu_legend_width().min(area.width / 3);
    let [chart_area, legend_area] =
        Layout::horizontal([Constraint::Min(10), Constraint::Length(legend_width)]).areas(area);

    render_cpu_chart(f, chart_area, app);
    render_cpu_legend(f, legend_area, app);
}

/// "CPU12 100%" = 10 chars + 2 for the block border = 12. Use 14 so the
/// wider "Max 100%" row also breathes.
fn cpu_legend_width() -> u16 {
    14
}

fn render_cpu_chart(f: &mut ratatui::Frame<'_>, area: Rect, app: &AppState) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let total_pts: Vec<(f64, f64)> = to_points(&app.cpu.total_history);
    let per_core_pts: Vec<Vec<(f64, f64)>> = app.cpu.per_core.iter().map(to_points).collect();

    // Avg / Max series synthesized from per-core history so "focus Avg/Max"
    // gets a real trace. We walk each history column at the same index.
    let series_len = per_core_pts.first().map(|v| v.len()).unwrap_or(0);
    let avg_pts: Vec<(f64, f64)> = (0..series_len)
        .map(|i| {
            let sum: f64 = per_core_pts.iter().map(|pts| pts[i].1).sum();
            (i as f64, sum / per_core_pts.len().max(1) as f64)
        })
        .collect();
    let max_pts: Vec<(f64, f64)> = (0..series_len)
        .map(|i| {
            let m = per_core_pts
                .iter()
                .map(|pts| pts[i].1)
                .fold(0.0_f64, f64::max);
            (i as f64, m)
        })
        .collect();

    let palette = core_palette();
    let focus = app.cpu_focus;
    let mut datasets: Vec<Dataset> = Vec::with_capacity(per_core_pts.len() + 3);

    let show_core = |i: usize| match focus {
        CpuFocus::All => true,
        CpuFocus::Core(ci) => ci == i,
        _ => false,
    };
    for (i, pts) in per_core_pts.iter().enumerate() {
        if show_core(i) {
            datasets.push(
                Dataset::default()
                    .name("")
                    .marker(symbols::Marker::Braille)
                    .graph_type(GraphType::Line)
                    .style(Style::default().fg(palette[i % palette.len()]))
                    .data(pts.as_slice()),
            );
        }
    }
    if matches!(focus, CpuFocus::Avg) {
        datasets.push(
            Dataset::default()
                .name("")
                .marker(symbols::Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(Color::Red).add_modifier(Modifier::BOLD))
                .data(&avg_pts),
        );
    }
    if matches!(focus, CpuFocus::Max) {
        datasets.push(
            Dataset::default()
                .name("")
                .marker(symbols::Marker::Braille)
                .graph_type(GraphType::Line)
                .style(
                    Style::default()
                        .fg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                )
                .data(&max_pts),
        );
    }
    if matches!(focus, CpuFocus::All) {
        // "All" drawn last, heavy white on top.
        datasets.push(
            Dataset::default()
                .name("")
                .marker(symbols::Marker::Braille)
                .graph_type(GraphType::Line)
                .style(
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )
                .data(&total_pts),
        );
    }

    let history_span_s = (HISTORY_LEN.saturating_sub(1) as u64) * app.sample_interval_secs;
    let x_labels = vec![
        Span::styled(
            format!("-{history_span_s}s"),
            Style::default().fg(Color::DarkGray),
        ),
        Span::styled("0s", Style::default().fg(Color::DarkGray)),
    ];

    let chart = Chart::new(datasets)
        .block(
            Block::default().borders(Borders::ALL).title(Span::styled(
                "CPU",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
        )
        .legend_position(None)
        .x_axis(
            Axis::default()
                .style(Style::default().fg(Color::DarkGray))
                .bounds([0.0, HISTORY_LEN as f64 - 1.0])
                .labels(x_labels),
        )
        .y_axis(
            Axis::default()
                .style(Style::default().fg(Color::DarkGray))
                .bounds([0.0, 100.0])
                .labels(vec![Span::raw("0%"), Span::raw("100%")]),
        );
    f.render_widget(chart, area);
}

fn render_cpu_legend(f: &mut ratatui::Frame<'_>, area: Rect, app: &AppState) {
    if area.width < 5 || area.height < 3 {
        return;
    }
    let palette = core_palette();
    let cpu = &app.cpu;
    let focus = app.cpu_focus;

    let avg = if cpu.last_per_core.is_empty() {
        0.0
    } else {
        cpu.last_per_core.iter().sum::<f32>() / cpu.last_per_core.len() as f32
    };
    let max = cpu.last_per_core.iter().copied().fold(0.0_f32, f32::max);

    let block = Block::default().borders(Borders::ALL);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let mut entries: Vec<(String, Color, Option<CpuFocus>)> = Vec::new();
    entries.push(("CPU   Use".into(), Color::Cyan, None));
    entries.push((
        format!("All  {:>3.0}%", cpu.last_total),
        Color::White,
        Some(CpuFocus::All),
    ));
    entries.push((format!("Avg  {avg:>3.0}%"), Color::Red, Some(CpuFocus::Avg)));
    entries.push((
        format!("Max  {max:>3.0}%"),
        Color::Magenta,
        Some(CpuFocus::Max),
    ));
    for (i, v) in cpu.last_per_core.iter().enumerate() {
        let color = palette[i % palette.len()];
        entries.push((
            format!("CPU{:<2} {v:>3.0}%", i + 1),
            color,
            Some(CpuFocus::Core(i)),
        ));
    }

    let visible = (inner.height as usize).min(entries.len());
    let mut map = app.click_map.borrow_mut();
    for (row_idx, (text, color, target)) in entries.iter().enumerate().take(visible) {
        let y = inner.y + row_idx as u16;
        let rect = Rect {
            x: inner.x,
            y,
            width: inner.width,
            height: 1,
        };
        let selected = matches!((target, focus), (Some(t), f) if *t == f);
        let mut style = Style::default().fg(*color).add_modifier(Modifier::BOLD);
        if selected {
            style = style.bg(Color::Blue).fg(Color::White);
        }
        f.render_widget(Paragraph::new(Span::styled(text.clone(), style)), rect);
        if let Some(t) = target {
            map.cpu_legend.push((*t, rect));
        }
    }
}
