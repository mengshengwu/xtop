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

/// Per-logical-core CPU util history + summary signals.
pub(crate) struct CpuUi {
    /// One history per logical core, indexed by PDH ordinal.
    pub(crate) per_core: Vec<VecDeque<u64>>,
    pub(crate) total_history: VecDeque<u64>,
    pub(crate) last_per_core: Vec<f32>,
    pub(crate) last_total: f32,
}

impl CpuUi {
    fn new() -> Self {
        Self {
            per_core: Vec::new(),
            total_history: VecDeque::with_capacity(HISTORY_LEN),
            last_per_core: Vec::new(),
            last_total: 0.0,
        }
    }

    /// Replace last-tick values with a fresh sample. `total_pct` is the
    /// "_Total" PDH row; `cores` is ordered by logical-core index.
    pub(crate) fn push(&mut self, total_pct: f32, cores: &[f32]) {
        if self.per_core.len() != cores.len() {
            self.per_core = (0..cores.len())
                .map(|_| VecDeque::with_capacity(HISTORY_LEN))
                .collect();
        }
        push_bounded(&mut self.total_history, total_pct.round().clamp(0.0, 100.0) as u64);
        for (q, v) in self.per_core.iter_mut().zip(cores.iter()) {
            push_bounded(q, v.round().clamp(0.0, 100.0) as u64);
        }
        self.last_per_core = cores.to_vec();
        self.last_total = total_pct;
    }
}

#[derive(Default)]
pub(crate) struct HostMemUi {
    pub(crate) ram_used: u64,
    pub(crate) ram_total: u64,
    pub(crate) swap_used: u64,
    pub(crate) swap_total: u64,
}

impl HostMemUi {
    pub(crate) fn set(&mut self, ram_used: u64, ram_total: u64, swap_used: u64, swap_total: u64) {
        self.ram_used = ram_used;
        self.ram_total = ram_total;
        self.swap_used = swap_used;
        self.swap_total = swap_total;
    }
}

/// Columns the unified process table can be sorted on. F6 cycles through.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum SortCol {
    Gpu,
    GpuMem,
    Cpu,
    HostMem,
}

impl SortCol {
    fn next(self) -> Self {
        match self {
            SortCol::Gpu => SortCol::GpuMem,
            SortCol::GpuMem => SortCol::Cpu,
            SortCol::Cpu => SortCol::HostMem,
            SortCol::HostMem => SortCol::Gpu,
        }
    }
}

pub(crate) struct AppState {
    pub(crate) top_n: usize,
    pub(crate) sample_interval_secs: u64,
    pub(crate) sort: SortCol,
    pub(crate) cpu: CpuUi,
    pub(crate) host_mem: HostMemUi,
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
            sort: SortCol::Gpu,
            cpu: CpuUi::new(),
            host_mem: HostMemUi::default(),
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

    #[cfg(windows)]
    let mut cpu_query = crate::backend::pdh::CpuQuery::open().ok();

    let mut last_tick = Instant::now() - interval;

    let result = loop {
        if last_tick.elapsed() >= interval {
            for (d, s) in devices.iter_mut().zip(state.iter_mut()) {
                let _ = d.refresh();
                push_samples(s, d.as_ref());
            }
            #[cfg(windows)]
            {
                if let Some(q) = cpu_query.as_mut() {
                    if let Ok(rows) = q.sample() {
                        let (total, cores) = split_cpu_rows(&rows);
                        app.cpu.push(total, &cores);
                    }
                }
                if let Some(hm) = crate::backend::host_mem::sample() {
                    app.host_mem.set(
                        hm.ram_used,
                        hm.ram_total,
                        hm.commit_used.saturating_sub(hm.ram_used),
                        hm.commit_total.saturating_sub(hm.ram_total),
                    );
                }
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
                        KeyCode::F(6) => app.sort = app.sort.next(),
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

/// Separate the `_Total` row from per-core rows. PDH emits instance names
/// like `"0,0"` (group,core) for individual cores and `"_Total"` for the
/// global average; there's also one `"<group>,_Total"` per NUMA group we
/// treat as noise and drop.
#[cfg(windows)]
fn split_cpu_rows(rows: &[(String, f64)]) -> (f32, Vec<f32>) {
    let mut total = 0.0f32;
    let mut cores: Vec<(u32, u32, f32)> = Vec::new();
    for (name, v) in rows {
        if name == "_Total" {
            total = *v as f32;
            continue;
        }
        if name.ends_with(",_Total") {
            continue;
        }
        if let Some((g, c)) = name.split_once(',') {
            if let (Ok(g), Ok(c)) = (g.parse::<u32>(), c.parse::<u32>()) {
                cores.push((g, c, *v as f32));
            }
        }
    }
    cores.sort_by_key(|(g, c, _)| (*g, *c));
    (total, cores.into_iter().map(|(_, _, v)| v).collect())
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

    // Layout:
    //   [ RAM/SWP line              1 row   ]
    //   [ CPU panel                 Fill(1) ]  (~1/3 of vertical budget)
    //   [ one section per device    Fill(2) ]
    //   [ unified process table     Length  ]
    //
    // The host-mem strip is hidden when we don't have data yet (snapshot
    // tests that don't inject a value). The CPU panel is similarly skipped
    // when no samples have been pushed.
    let show_host_mem = app.host_mem.ram_total > 0;
    let show_cpu = !app.cpu.total_history.is_empty();
    let table_height = if app.top_n > 0 { 1 + app.top_n as u16 } else { 0 };

    let mut constraints: Vec<Constraint> = Vec::new();
    if show_host_mem {
        constraints.push(Constraint::Length(1));
    }
    if show_cpu {
        constraints.push(Constraint::Fill(1));
    }
    constraints.push(Constraint::Fill(2));
    constraints.push(Constraint::Length(table_height));

    let regions = Layout::vertical(constraints).split(area);
    let mut idx = 0;
    if show_host_mem {
        render_host_mem(f, regions[idx], &app.host_mem);
        idx += 1;
    }
    if show_cpu {
        render_cpu_panel(f, regions[idx], app);
        idx += 1;
    }
    let devices_area = regions[idx];
    let table_area = regions[idx + 1];

    let dev_constraints: Vec<Constraint> =
        (0..devices.len()).map(|_| Constraint::Fill(1)).collect();
    let rows = Layout::vertical(dev_constraints).split(devices_area);
    for (i, (d, s)) in devices.iter().zip(state.iter()).enumerate() {
        render_device(f, rows[i], i, d.as_ref(), s, app);
    }

    if app.top_n > 0 {
        let rows = collect_rows(devices, app.sort);
        render_unified_process_table(f, table_area, &rows, app.top_n, app.sort);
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

fn collect_rows<'a>(devices: &'a [Box<dyn Device>], sort: SortCol) -> Vec<RowRef<'a>> {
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
    rows.sort_by(|a, b| {
        let primary = match sort {
            SortCol::Gpu => b
                .entry
                .util_pct
                .partial_cmp(&a.entry.util_pct)
                .unwrap_or(std::cmp::Ordering::Equal),
            SortCol::GpuMem => (b.entry.mem_shared + b.entry.mem_dedicated)
                .cmp(&(a.entry.mem_shared + a.entry.mem_dedicated)),
            SortCol::Cpu => b
                .entry
                .cpu_pct
                .unwrap_or(0.0)
                .partial_cmp(&a.entry.cpu_pct.unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal),
            SortCol::HostMem => b
                .entry
                .host_mem_bytes
                .unwrap_or(0)
                .cmp(&a.entry.host_mem_bytes.unwrap_or(0)),
        };
        // Stable secondary on gpu_util so ties look reasonable.
        primary.then_with(|| {
            b.entry
                .util_pct
                .partial_cmp(&a.entry.util_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    rows
}

fn render_unified_process_table(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    rows: &[RowRef<'_>],
    top_n: usize,
    sort: SortCol,
) {
    // Header row: flat green banner. The active sort column is emphasized
    // via reverse video so it reads as "selected" without a second color.
    let base_header = Style::default()
        .fg(Color::Black)
        .bg(Color::Green)
        .add_modifier(Modifier::BOLD);
    let active_header = base_header.add_modifier(Modifier::REVERSED);

    let mk_hdr = |name: &'static str, col: Option<SortCol>| {
        let style = match col {
            Some(c) if c == sort => active_header,
            _ => base_header,
        };
        Cell::from(name).style(style)
    };
    let header = Row::new(vec![
        mk_hdr("PID", None),
        mk_hdr("DEV", None),
        mk_hdr("TYPE", None),
        mk_hdr("GPU%", Some(SortCol::Gpu)),
        mk_hdr("GPU MEM", Some(SortCol::GpuMem)),
        mk_hdr("CPU%", Some(SortCol::Cpu)),
        mk_hdr("HOST MEM", Some(SortCol::HostMem)),
        mk_hdr("Command", None),
    ])
    .style(base_header);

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

// ---------------------------------------------------------------------------
// Host mem strip + CPU panel
// ---------------------------------------------------------------------------

fn render_host_mem(f: &mut ratatui::Frame<'_>, area: Rect, hm: &HostMemUi) {
    let ram_pct = pct_of(hm.ram_used, hm.ram_total);
    let swap_pct = pct_of(hm.swap_used, hm.swap_total);

    let mut spans = vec![
        Span::styled("RAM ", Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)),
        Span::styled(
            format!("{ram_pct:>3.0}%  "),
            Style::default().fg(Color::Magenta),
        ),
        Span::styled(
            format!("{} / {}", fmt_gi(hm.ram_used), fmt_gi(hm.ram_total)),
            Style::default().fg(Color::White),
        ),
    ];
    if hm.swap_total > 0 {
        spans.push(Span::raw("    "));
        spans.push(Span::styled(
            "SWP ",
            Style::default().fg(Color::Blue).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!("{swap_pct:>3.0}%  "),
            Style::default().fg(Color::Blue),
        ));
        spans.push(Span::styled(
            format!("{} / {}", fmt_gi(hm.swap_used), fmt_gi(hm.swap_total)),
            Style::default().fg(Color::White),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn pct_of(used: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (used as f64 / total as f64 * 100.0).clamp(0.0, 100.0) as f32
    }
}

fn render_cpu_panel(f: &mut ratatui::Frame<'_>, area: Rect, app: &AppState) {
    if area.height < 3 {
        return;
    }
    // Reserve a fixed-width legend on the right; chart gets the rest.
    let legend_width = cpu_legend_width(app.cpu.per_core.len()).min(area.width / 3);
    let [chart_area, legend_area] = Layout::horizontal([
        Constraint::Min(10),
        Constraint::Length(legend_width),
    ])
    .areas(area);

    render_cpu_chart(f, chart_area, app);
    render_cpu_legend(f, legend_area, app);
}

fn cpu_legend_width(_core_count: usize) -> u16 {
    // "CPU12 100%" = 10 chars, + 2 for the block border = 12. Use 14 so the
    // wider "Max 100%" row also breathes.
    14
}

fn render_cpu_chart(f: &mut ratatui::Frame<'_>, area: Rect, app: &AppState) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let total_pts: Vec<(f64, f64)> = to_points(&app.cpu.total_history);
    // One Dataset per core. Styled by cycling a palette.
    let per_core_pts: Vec<Vec<(f64, f64)>> = app
        .cpu
        .per_core
        .iter()
        .map(|q| to_points(q))
        .collect();

    let palette = core_palette();
    let mut datasets = Vec::with_capacity(per_core_pts.len() + 1);
    for (i, pts) in per_core_pts.iter().enumerate() {
        datasets.push(
            Dataset::default()
                .name("")
                .marker(symbols::Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(palette[i % palette.len()]))
                .data(pts.as_slice()),
        );
    }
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

    let history_span_s = (HISTORY_LEN.saturating_sub(1) as u64) * app.sample_interval_secs;
    let x_labels = vec![
        Span::styled(format!("-{history_span_s}s"), Style::default().fg(Color::DarkGray)),
        Span::styled("0s", Style::default().fg(Color::DarkGray)),
    ];

    let chart = Chart::new(datasets)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(Span::styled(
                    "CPU",
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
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

    let avg = if cpu.last_per_core.is_empty() {
        0.0
    } else {
        cpu.last_per_core.iter().sum::<f32>() / cpu.last_per_core.len() as f32
    };
    let max = cpu
        .last_per_core
        .iter()
        .copied()
        .fold(0.0_f32, f32::max);

    let mut lines: Vec<Line> = Vec::new();
    let label_style = Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD);
    let val_style = Style::default().fg(Color::Cyan);
    lines.push(Line::from(vec![
        Span::styled("CPU", label_style),
        Span::raw("   "),
        Span::styled("Use", val_style),
    ]));
    lines.push(Line::from(vec![
        Span::styled(
            "All",
            Style::default().fg(Color::White).add_modifier(Modifier::REVERSED),
        ),
        Span::raw("  "),
        Span::styled(
            format!("{:>3.0}%", cpu.last_total),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Avg", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(format!("{avg:>3.0}%"), Style::default().fg(Color::Red)),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Max", Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(format!("{max:>3.0}%"), Style::default().fg(Color::Magenta)),
    ]));
    for (i, v) in cpu.last_per_core.iter().enumerate() {
        let color = palette[i % palette.len()];
        lines.push(Line::from(vec![
            Span::styled(
                format!("CPU{:<2}", i + 1),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(format!("{v:>3.0}%"), Style::default().fg(color)),
        ]));
    }
    let block = Block::default().borders(Borders::ALL);
    // Truncate to the visible region instead of letting ratatui clip mid-line
    // — Paragraph by itself doesn't scroll; we manually shrink.
    let inner_height = area.height.saturating_sub(2) as usize;
    if lines.len() > inner_height && inner_height > 0 {
        lines.truncate(inner_height);
    }
    let paragraph = Paragraph::new(lines).block(block);
    f.render_widget(paragraph, area);
}

fn core_palette() -> &'static [Color] {
    // Matches the reference image's roygbiv-ish cycling.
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
