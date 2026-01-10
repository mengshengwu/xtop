use std::{
    collections::VecDeque,
    io,
    time::{Duration, Instant},
};

use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    symbols,
    text::{Line, Span},
    widgets::{Axis, Block, Borders, Cell, Chart, Dataset, GraphType, Paragraph, Row, Table},
};

use crate::backend::Device;
use crate::sample::{DeviceKind, ProcessEntry};

const HISTORY_LEN: usize = 120;
const TOP_N_MIN: usize = 0;
const TOP_N_MAX: usize = 20;

/// Sampling interval assumed for axis labels in snapshot tests. The live TUI
/// overrides this from the actual refresh interval.
const DEFAULT_SAMPLE_INTERVAL_SECS: u64 = 1;

pub(crate) struct DeviceUi {
    pub(crate) util_history: VecDeque<u64>,
    pub(crate) mem_history: VecDeque<u64>,
    pub(crate) temp_history: VecDeque<f32>,
    pub(crate) power_history: VecDeque<f32>,
}

impl DeviceUi {
    fn new() -> Self {
        Self {
            util_history: VecDeque::with_capacity(HISTORY_LEN),
            mem_history: VecDeque::with_capacity(HISTORY_LEN),
            temp_history: VecDeque::with_capacity(HISTORY_LEN),
            power_history: VecDeque::with_capacity(HISTORY_LEN),
        }
    }
}

pub(crate) struct AppState {
    pub(crate) top_n: usize,
    pub(crate) sample_interval_secs: u64,
}

pub(crate) fn make_state(
    devices: &[Box<dyn Device>],
    top_n: usize,
) -> (Vec<DeviceUi>, AppState) {
    let ui = (0..devices.len()).map(|_| DeviceUi::new()).collect();
    (
        ui,
        AppState {
            top_n,
            sample_interval_secs: DEFAULT_SAMPLE_INTERVAL_SECS,
        },
    )
}

pub(crate) fn push_samples(ui: &mut DeviceUi, d: &dyn Device) {
    let dyn_info = d.dynamic();
    let util = dyn_info.util_pct.unwrap_or(0.0);
    push_bounded(&mut ui.util_history, util.round() as u64);

    let mem_pct = match (dyn_info.mem_used, dyn_info.mem_total) {
        (Some(u), Some(t)) if t > 0 => ((u as f64 / t as f64) * 100.0).clamp(0.0, 100.0) as u64,
        _ => 0,
    };
    push_bounded(&mut ui.mem_history, mem_pct);

    push_bounded_f32(&mut ui.temp_history, dyn_info.temp_c.unwrap_or(0.0));
    push_bounded_f32(&mut ui.power_history, dyn_info.power_w.unwrap_or(0.0));
}

fn push_bounded(q: &mut VecDeque<u64>, v: u64) {
    if q.len() == HISTORY_LEN {
        q.pop_front();
    }
    q.push_back(v);
}

fn push_bounded_f32(q: &mut VecDeque<f32>, v: f32) {
    if q.len() == HISTORY_LEN {
        q.pop_front();
    }
    q.push_back(v);
}

pub fn run(mut devices: Vec<Box<dyn Device>>, interval: Duration) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let (mut state, mut app) = make_state(&devices, 5);
    app.sample_interval_secs = interval.as_secs().max(1);

    let mut last_tick = Instant::now() - interval;

    let result = loop {
        if last_tick.elapsed() >= interval {
            for (d, s) in devices.iter_mut().zip(state.iter_mut()) {
                let _ = d.refresh();
                push_samples(s, d.as_ref());
            }
            last_tick = Instant::now();
        }

        terminal.draw(|f| render(f, &devices, &state, &app))?;

        let remaining = interval.saturating_sub(last_tick.elapsed());
        let poll_dur = remaining.min(Duration::from_millis(100));
        if event::poll(poll_dur)? {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press {
                    match k.code {
                        KeyCode::Char('q') | KeyCode::Esc => break Ok(()),
                        KeyCode::Char('+') | KeyCode::Char('=') => {
                            if app.top_n < TOP_N_MAX {
                                app.top_n += 1;
                            }
                        }
                        KeyCode::Char('-') | KeyCode::Char('_') => {
                            if app.top_n > TOP_N_MIN {
                                app.top_n -= 1;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    };

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    result
}

pub(crate) fn render(
    f: &mut ratatui::Frame<'_>,
    devices: &[Box<dyn Device>],
    state: &[DeviceUi],
    app: &AppState,
) {
    let area = f.area();

    if devices.is_empty() {
        f.render_widget(
            Paragraph::new("No devices detected.").style(Style::default().fg(Color::Red)),
            area,
        );
        return;
    }

    // One full-width process table at the bottom, shared by all devices.
    // Height = 1 header row + top_n rows. When top_n == 0 the table collapses
    // and the extra space goes to the charts above.
    let table_height = if app.top_n > 0 { 1 + app.top_n as u16 } else { 0 };
    let [devices_area, table_area] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(table_height),
    ])
    .areas(area);

    let constraints: Vec<Constraint> =
        (0..devices.len()).map(|_| Constraint::Fill(1)).collect();
    let rows = Layout::vertical(constraints).split(devices_area);
    for (i, (d, s)) in devices.iter().zip(state.iter()).enumerate() {
        render_device(f, rows[i], i, d.as_ref(), s, app);
    }

    if app.top_n > 0 {
        let rows = collect_rows(devices);
        render_unified_process_table(f, table_area, &rows, app.top_n);
    }
}

fn render_device(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    index: usize,
    device: &dyn Device,
    ui: &DeviceUi,
    app: &AppState,
) {
    // Rows (no outer box — reference design is flat):
    //   1. Title line:  "GPU N [Name] Vendor"
    //   2. Stats line:  "CLK 1250MHz  TEMP 52°C  POW  6.4 W  PROCS 5  DRV ..."
    //   3. Bar line:    "GPU[|||  34%]  MEM[|||  2.30Gi/8.00Gi]"
    //   4..end          chart
    // Process table lives at frame level, not here.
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
    let kind = match device.kind() {
        DeviceKind::Gpu => "GPU",
        DeviceKind::Npu => "NPU",
    };
    let kind_color = match device.kind() {
        DeviceKind::Gpu => Color::Cyan,
        DeviceKind::Npu => Color::Magenta,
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
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::raw("] "),
        Span::styled(si.vendor.clone(), Style::default().fg(Color::Gray)),
    ];
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_stats(f: &mut ratatui::Frame<'_>, area: Rect, device: &dyn Device) {
    let dyn_info = device.dynamic();
    let si = device.static_info();
    let mut spans: Vec<Span> = Vec::new();

    let label = |s: &str| Span::styled(s.to_string(), Style::default().fg(Color::Blue));
    let val = |s: String| Span::styled(s, Style::default().fg(Color::White));
    let na = || Span::styled("N/A", Style::default().fg(Color::DarkGray));

    spans.push(label("CLK "));
    spans.push(match dyn_info.clock_mhz {
        Some(c) => val(format!("{c}MHz")),
        None => na(),
    });
    spans.push(Span::raw("  "));
    spans.push(label("TEMP "));
    spans.push(match dyn_info.temp_c {
        Some(t) => {
            let color = if t >= 80.0 { Color::Red } else if t >= 65.0 { Color::Yellow } else { Color::Green };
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
    let util_text = dyn_info
        .util_pct
        .map(|v| format!("{v:.0}%"))
        .unwrap_or_else(|| "N/A".into());

    let (mem_frac, mem_text) = match (dyn_info.mem_used, dyn_info.mem_total) {
        (Some(u), Some(t)) if t > 0 => (
            (u as f64 / t as f64).clamp(0.0, 1.0),
            format!("{} / {}", fmt_gi(u), fmt_gi(t)),
        ),
        _ => (0.0, "N/A".into()),
    };

    let util_label = match device.kind() {
        DeviceKind::Gpu => "GPU",
        DeviceKind::Npu => "NPU",
    };
    let util_color = match device.kind() {
        DeviceKind::Gpu => Color::Cyan,
        DeviceKind::Npu => Color::Magenta,
    };

    // Two halves separated by a 2-cell gap for visual separation.
    let gap: u16 = 2;
    let half = area.width.saturating_sub(gap) / 2;
    let gpu_area = Rect { x: area.x, y: area.y, width: half, height: 1 };
    let mem_area = Rect {
        x: area.x + half + gap,
        y: area.y,
        width: area.width - half - gap,
        height: 1,
    };

    let gpu_line = bracket_bar(util_label, (util / 100.0) as f64, &util_text, gpu_area.width, util_color);
    let mem_line = bracket_bar("MEM", mem_frac, &mem_text, mem_area.width, Color::Yellow);
    f.render_widget(Paragraph::new(gpu_line), gpu_area);
    f.render_widget(Paragraph::new(mem_line), mem_area);
}

/// Render one bracketed bar: `LABEL[||||  text]`. `text` is right-aligned
/// inside the bracketed region; the fill plays across the available cells.
fn bracket_bar(label: &str, frac: f64, text: &str, width: u16, bar_color: Color) -> Line<'static> {
    // Compose: "LABEL[" + inner + "]"
    // Reserve space for brackets and label.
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
    // Text sits flush-right; bars fill the rest.
    let txt = if text.chars().count() > inner_width {
        text.chars().take(inner_width).collect()
    } else {
        text.to_string()
    };
    let text_cells = txt.chars().count();
    let bar_region = inner_width.saturating_sub(text_cells);
    let filled = ((bar_region as f64) * frac.clamp(0.0, 1.0)).round() as usize;
    let empty = bar_region.saturating_sub(filled);

    let bars = "|".repeat(filled);
    let empties = " ".repeat(empty);
    Line::from(vec![
        Span::styled(prefix, Style::default().fg(bar_color)),
        Span::styled(bars, Style::default().fg(bar_color).add_modifier(Modifier::BOLD)),
        Span::raw(empties),
        Span::styled(txt, Style::default().fg(Color::White)),
        Span::raw(suffix.to_string()),
    ])
}

fn fmt_gi(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.2}Gi", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.0}Mi", bytes as f64 / (1u64 << 20) as f64)
    }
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
    // across iGPUs (a few W) and dGPUs (tens of W) without silently
    // renormalizing every tick. Anything above is clamped to 100%.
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

    let has_temp = device.dynamic().temp_c.is_some()
        || ui.temp_history.iter().any(|v| *v > 0.0);
    let has_power = device.dynamic().power_w.is_some()
        || ui.power_history.iter().any(|v| *v > 0.0);

    let mut datasets = Vec::with_capacity(4);
    let (util_label, mem_label) = match device.kind() {
        DeviceKind::Gpu => ("GPU %", "GPU mem %"),
        DeviceKind::Npu => ("NPU %", "NPU mem %"),
    };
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
        Span::styled(format!("-{history_span_s}s"), Style::default().fg(Color::DarkGray)),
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
        .hidden_legend_constraints((Constraint::Percentage(50), Constraint::Percentage(90)))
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
}

fn to_points(q: &VecDeque<u64>) -> Vec<(f64, f64)> {
    q.iter()
        .enumerate()
        .map(|(i, v)| (i as f64, *v as f64))
        .collect()
}

struct RowRef<'a> {
    device_index: usize,
    device_kind: DeviceKind,
    entry: &'a ProcessEntry,
}

fn collect_rows<'a>(devices: &'a [Box<dyn Device>]) -> Vec<RowRef<'a>> {
    let mut rows: Vec<RowRef<'a>> = devices
        .iter()
        .enumerate()
        .flat_map(|(i, d)| {
            d.dynamic().processes.iter().map(move |e| RowRef {
                device_index: i,
                device_kind: d.kind(),
                entry: e,
            })
        })
        .collect();
    // Mirrors the per-device sort in win_wddm.rs (util desc, mem desc).
    rows.sort_by(|a, b| {
        b.entry
            .util_pct
            .partial_cmp(&a.entry.util_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                (b.entry.mem_shared + b.entry.mem_dedicated)
                    .cmp(&(a.entry.mem_shared + a.entry.mem_dedicated))
            })
    });
    rows
}

fn render_unified_process_table(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    rows: &[RowRef<'_>],
    top_n: usize,
) {
    // Colored header bar — background-filled cells so the row reads as a
    // banner even without bold, matching the reference design.
    let header_style = Style::default()
        .fg(Color::Black)
        .bg(Color::Green)
        .add_modifier(Modifier::BOLD);
    let header = Row::new(vec![
        Cell::from("PID"),
        Cell::from("DEV"),
        Cell::from("TYPE"),
        Cell::from("GPU%"),
        Cell::from("GPU MEM"),
        Cell::from("CPU%"),
        Cell::from("HOST MEM"),
        Cell::from("Command"),
    ])
    .style(header_style);

    let body: Vec<Row> = rows
        .iter()
        .take(top_n)
        .map(|r| {
            let p = r.entry;
            let type_label = match r.device_kind {
                DeviceKind::Gpu => "GPU",
                DeviceKind::Npu => "NPU",
            };
            let gpu_mem = p.mem_shared + p.mem_dedicated;
            let cpu = p
                .cpu_pct
                .map(|v| format!("{v:>4.1}"))
                .unwrap_or_else(|| "  -".into());
            let host_mem = p
                .host_mem_bytes
                .map(fmt_gi)
                .unwrap_or_else(|| "-".into());
            Row::new(vec![
                Cell::from(p.pid.to_string()),
                Cell::from(r.device_index.to_string()),
                Cell::from(type_label.to_string()),
                Cell::from(format!("{:>5.1}", p.util_pct)),
                Cell::from(fmt_gi(gpu_mem)),
                Cell::from(cpu),
                Cell::from(host_mem),
                Cell::from(p.name.clone()),
            ])
        })
        .collect();

    let widths = [
        Constraint::Length(7),  // PID
        Constraint::Length(4),  // DEV
        Constraint::Length(5),  // TYPE
        Constraint::Length(6),  // GPU%
        Constraint::Length(9),  // GPU MEM
        Constraint::Length(6),  // CPU%
        Constraint::Length(9),  // HOST MEM
        Constraint::Fill(1),    // Command
    ];
    let table = Table::new(body, widths)
        .header(header)
        .style(Style::default().fg(Color::White));
    f.render_widget(table, area);
}
