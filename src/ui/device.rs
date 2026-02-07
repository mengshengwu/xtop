//! One device section: title, stats line, GPU/MEM bar row, multi-trace chart.

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    symbols,
    text::{Line, Span},
    widgets::{Axis, Block, Borders, Chart, Dataset, GraphType, Paragraph},
};

use super::state::{AppState, DeviceUi, HISTORY_LEN};
use super::widgets::{bracket_bar, fmt_gi, to_points};
use crate::backend::Device;
use crate::sample::DeviceKind;

pub(crate) fn render(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    index: usize,
    device: &dyn Device,
    ui: &DeviceUi,
    app: &AppState,
) {
    // Rows (flat, no outer box):
    //   1. "GPU N [Name] Vendor"
    //   2. "CLK 1250MHz  TEMP 52°C  POW  6.4 W  PROCS 5  DRV ..."
    //   3. "GPU[|||  34%]  MEM[|||  2.30Gi/8.00Gi]"
    //   4..end  chart
    let [title_area, stats_area, bars_area, chart_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(4),
    ])
    .areas(area);

    render_title(f, title_area, index, device);
    render_stats(f, stats_area, device);
    render_bars(f, bars_area, device);
    render_chart(f, chart_area, device, ui, app);
}

fn render_title(f: &mut ratatui::Frame<'_>, area: Rect, index: usize, device: &dyn Device) {
    let (kind, kind_color) = match device.kind() {
        DeviceKind::Gpu => ("GPU", Color::Cyan),
        DeviceKind::Npu => ("NPU", Color::Magenta),
    };
    let si = device.static_info();
    let spans = vec![
        Span::styled(
            format!("{kind} {index}"),
            Style::default().fg(kind_color).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" ["),
        Span::styled(
            si.device_name.clone(),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("] "),
        Span::styled(si.vendor.clone(), Style::default().fg(Color::Gray)),
    ];
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_stats(f: &mut ratatui::Frame<'_>, area: Rect, device: &dyn Device) {
    let dyn_info = device.dynamic();
    let si = device.static_info();
    let label = |s: &str| Span::styled(s.to_string(), Style::default().fg(Color::Blue));
    let val = |s: String| Span::styled(s, Style::default().fg(Color::White));
    let na = || Span::styled("N/A", Style::default().fg(Color::DarkGray));

    let mut spans: Vec<Span> = Vec::new();
    spans.push(label("CLK "));
    spans.push(match dyn_info.clock_mhz {
        Some(c) => val(format!("{c}MHz")),
        None => na(),
    });
    spans.push(Span::raw("  "));
    spans.push(label("TEMP "));
    spans.push(match dyn_info.temp_c {
        Some(t) => {
            let color = if t >= 80.0 {
                Color::Red
            } else if t >= 65.0 {
                Color::Yellow
            } else {
                Color::Green
            };
            Span::styled(format!("{t:.0}°C"), Style::default().fg(color))
        }
        None => na(),
    });
    spans.push(Span::raw("  "));
    spans.push(label("POW "));
    spans.push(match dyn_info.power_w {
        Some(p) => val(format!("{p:.1} W")),
        None => na(),
    });
    spans.push(Span::raw("  "));
    spans.push(label("PROCS "));
    spans.push(val(format!("{}", dyn_info.processes.len())));
    if let Some(drv) = &si.driver_version {
        spans.push(Span::raw("  "));
        spans.push(label("DRV "));
        spans.push(val(drv.clone()));
    }

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_bars(f: &mut ratatui::Frame<'_>, area: Rect, device: &dyn Device) {
    let dyn_info = device.dynamic();
    let util = dyn_info.util_pct.unwrap_or(0.0).clamp(0.0, 100.0);
    let util_text = match (dyn_info.util_pct, dyn_info.util_eff_pct) {
        (Some(u), Some(eff)) => format!("{u:.0}%(eff {eff:.0}%)"),
        (Some(u), None) => format!("{u:.0}%"),
        _ => "N/A".into(),
    };

    let (mem_frac, mem_text) = match (dyn_info.mem_used, dyn_info.mem_total) {
        (Some(u), Some(t)) if t > 0 => (
            (u as f64 / t as f64).clamp(0.0, 1.0),
            format!("{} / {}", fmt_gi(u), fmt_gi(t)),
        ),
        _ => (0.0, "N/A".into()),
    };

    let (util_label, util_color) = match device.kind() {
        DeviceKind::Gpu => ("GPU", Color::Cyan),
        DeviceKind::Npu => ("NPU", Color::Magenta),
    };

    // Two halves separated by a 2-cell gap.
    let gap: u16 = 2;
    let half = area.width.saturating_sub(gap) / 2;
    let gpu_area = Rect {
        x: area.x,
        y: area.y,
        width: half,
        height: 1,
    };
    let mem_area = Rect {
        x: area.x + half + gap,
        y: area.y,
        width: area.width - half - gap,
        height: 1,
    };

    let gpu_line = bracket_bar(
        util_label,
        (util / 100.0) as f64,
        &util_text,
        gpu_area.width,
        util_color,
    );
    let mem_line = bracket_bar("MEM", mem_frac, &mem_text, mem_area.width, Color::Yellow);
    f.render_widget(Paragraph::new(gpu_line), gpu_area);
    f.render_widget(Paragraph::new(mem_line), mem_area);
}

fn render_chart(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    device: &dyn Device,
    ui: &DeviceUi,
    app: &AppState,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let util_pts: Vec<(f64, f64)> = to_points(&ui.util_history);
    let mem_pts: Vec<(f64, f64)> = to_points(&ui.mem_history);
    let temp_pts: Vec<(f64, f64)> = ui
        .temp_history
        .iter()
        .enumerate()
        .map(|(i, v)| (i as f64, (*v as f64).clamp(0.0, 100.0)))
        .collect();
    // Power is plotted against a fixed 50 W ceiling so lines stay comparable
    // across iGPUs (a few W) and dGPUs (tens of W). Anything above clamps.
    const POWER_CHART_CEILING_W: f32 = 50.0;
    let power_pts: Vec<(f64, f64)> = ui
        .power_history
        .iter()
        .enumerate()
        .map(|(i, v)| {
            (
                i as f64,
                ((*v / POWER_CHART_CEILING_W) * 100.0).clamp(0.0, 100.0) as f64,
            )
        })
        .collect();

    let has_temp = device.dynamic().temp_c.is_some() || ui.temp_history.iter().any(|v| *v > 0.0);
    let has_power = device.dynamic().power_w.is_some() || ui.power_history.iter().any(|v| *v > 0.0);

    let (util_label, mem_label) = match device.kind() {
        DeviceKind::Gpu => ("GPU %", "GPU mem %"),
        DeviceKind::Npu => ("NPU %", "NPU mem %"),
    };

    let mut datasets = Vec::with_capacity(4);
    datasets.push(
        Dataset::default()
            .name(util_label)
            .marker(symbols::Marker::Braille)
            .graph_type(GraphType::Line)
            .style(Style::default().fg(Color::Cyan))
            .data(&util_pts),
    );
    datasets.push(
        Dataset::default()
            .name(mem_label)
            .marker(symbols::Marker::Braille)
            .graph_type(GraphType::Line)
            .style(Style::default().fg(Color::Yellow))
            .data(&mem_pts),
    );
    if has_temp {
        datasets.push(
            Dataset::default()
                .name("Temp C")
                .marker(symbols::Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(Color::Red))
                .data(&temp_pts),
        );
    }
    if has_power {
        datasets.push(
            Dataset::default()
                .name("Power W")
                .marker(symbols::Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(Color::Green))
                .data(&power_pts),
        );
    }

    let history_span_s = (HISTORY_LEN.saturating_sub(1) as u64) * app.sample_interval_secs;
    let x_labels = vec![
        Span::styled(
            format!("-{history_span_s}s"),
            Style::default().fg(Color::DarkGray),
        ),
        Span::styled(
            format!("-{}s", history_span_s * 3 / 4),
            Style::default().fg(Color::DarkGray),
        ),
        Span::styled(
            format!("-{}s", history_span_s / 2),
            Style::default().fg(Color::DarkGray),
        ),
        Span::styled(
            format!("-{}s", history_span_s / 4),
            Style::default().fg(Color::DarkGray),
        ),
        Span::styled("0s", Style::default().fg(Color::DarkGray)),
    ];

    let chart = Chart::new(datasets)
        .block(Block::default().borders(Borders::ALL))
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
                .labels(vec![
                    Span::raw("0"),
                    Span::raw("25"),
                    Span::raw("50"),
                    Span::raw("75"),
                    Span::raw("100"),
                ]),
        );
    f.render_widget(chart, area);

    // Inline dataset labels in the chart's top-left corner — cheaper than
    // ratatui's boxed legend and matches the nvtop screenshot style.
    let mut labels: Vec<(&'static str, Color)> =
        vec![(util_label, Color::Cyan), (mem_label, Color::Yellow)];
    if has_temp {
        labels.push(("Temp C", Color::Red));
    }
    if has_power {
        labels.push(("Power W", Color::Green));
    }
    for (i, (label, color)) in labels.iter().enumerate() {
        let y = area.y + 1 + i as u16;
        if y >= area.y + area.height.saturating_sub(1) {
            break;
        }
        let label_area = Rect {
            x: area.x + 5, // clear the left-axis "100" label
            y,
            width: area.width.saturating_sub(6).min(label.len() as u16 + 1),
            height: 1,
        };
        if label_area.width == 0 {
            continue;
        }
        f.render_widget(
            Paragraph::new(Span::styled(
                (*label).to_string(),
                Style::default().fg(*color).add_modifier(Modifier::BOLD),
            )),
            label_area,
        );
    }
}
