use std::{
    collections::VecDeque,
    io,
    time::{Duration, Instant},
};

use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, MouseButton,
        MouseEventKind,
    },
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
use crate::sample::DeviceKind;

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
    Pid,
    Cpu,
    HostMem,
    Gpu,
    GpuMem,
    Npu,
    NpuMem,
    Command,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum SortDir {
    Desc,
    Asc,
}

/// Active sort state. `None` means "default" (CPU%, descending) — produced
/// when the user clicks through the full Desc -> Asc -> default cycle.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct SortState {
    pub(crate) col: SortCol,
    pub(crate) dir: SortDir,
    /// True when this state is the fallback, not a user selection. The
    /// header indicator is suppressed in that case.
    pub(crate) is_default: bool,
}

impl SortState {
    fn default_state() -> Self {
        Self {
            col: SortCol::Cpu,
            dir: SortDir::Desc,
            is_default: true,
        }
    }

    /// Click handler: same column cycles Desc -> Asc -> default (CPU Desc).
    /// A different column jumps straight to (that column, Desc).
    fn click(self, col: SortCol) -> Self {
        if self.col == col && !self.is_default {
            match self.dir {
                SortDir::Desc => Self { col, dir: SortDir::Asc, is_default: false },
                SortDir::Asc => Self::default_state(),
            }
        } else {
            Self { col, dir: SortDir::Desc, is_default: false }
        }
    }

    /// F6 cycles through the same left-to-right column order the table uses.
    fn next_col(self) -> Self {
        let col = match self.col {
            SortCol::Pid => SortCol::Cpu,
            SortCol::Cpu => SortCol::HostMem,
            SortCol::HostMem => SortCol::Gpu,
            SortCol::Gpu => SortCol::GpuMem,
            SortCol::GpuMem => SortCol::Npu,
            SortCol::Npu => SortCol::NpuMem,
            SortCol::NpuMem => SortCol::Command,
            SortCol::Command => SortCol::Pid,
        };
        Self { col, dir: SortDir::Desc, is_default: false }
    }
}

/// Which CPU trace the user has focused. `All` is the default: every core is
/// drawn. Any other variant hides the rest.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum CpuFocus {
    All,
    /// Average of all cores — synthesized at render time.
    Avg,
    /// Currently-most-loaded core — also synthesized at render time.
    Max,
    /// Specific logical core by index.
    Core(usize),
}

/// Hit-test regions populated by the render pass; consumed by the event loop
/// on the next mouse click. Using rectangles keeps render/event decoupled —
/// render owns layout, the loop just does pt-in-rect tests.
#[derive(Default, Clone)]
pub(crate) struct ClickMap {
    /// Rect per sort column header cell, in the order they appear.
    pub(crate) sort_headers: Vec<(SortCol, Rect)>,
    /// Rect per row of the CPU legend.
    pub(crate) cpu_legend: Vec<(CpuFocus, Rect)>,
}

pub(crate) struct AppState {
    pub(crate) top_n: usize,
    pub(crate) sample_interval_secs: u64,
    pub(crate) sort: SortState,
    pub(crate) cpu: CpuUi,
    pub(crate) host_mem: HostMemUi,
    pub(crate) cpu_focus: CpuFocus,
    pub(crate) click_map: std::cell::RefCell<ClickMap>,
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
            sort: SortState::default_state(),
            cpu: CpuUi::new(),
            host_mem: HostMemUi::default(),
            cpu_focus: CpuFocus::All,
            click_map: std::cell::RefCell::new(ClickMap::default()),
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
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let (mut state, mut app) = make_state(&devices, 5);
    app.sample_interval_secs = interval.as_secs().max(1);

    #[cfg(windows)]
    let mut cpu_query = crate::backend::pdh::CpuQuery::open().ok();
    #[cfg(target_os = "linux")]
    let mut cpu_sampler = crate::backend::linux_host::CpuSampler::new();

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
            #[cfg(target_os = "linux")]
            {
                let (total, cores) = cpu_sampler.sample();
                app.cpu.push(total, &cores);
                if let Some(hm) = crate::backend::linux_host::sample_mem() {
                    app.host_mem
                        .set(hm.ram_used, hm.ram_total, hm.swap_used, hm.swap_total);
                }
            }
            last_tick = Instant::now();
        }

        terminal.draw(|f| render(f, &devices, &state, &app))?;

        let remaining = interval.saturating_sub(last_tick.elapsed());
        let poll_dur = remaining.min(Duration::from_millis(100));
        if event::poll(poll_dur)? {
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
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
                    KeyCode::F(6) => app.sort = app.sort.next_col(),
                    _ => {}
                },
                Event::Mouse(m) if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) => {
                    handle_click(&mut app, m.column, m.row);
                }
                _ => {}
            }
        }
    };

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture)?;
    terminal.show_cursor()?;
    result
}

fn handle_click(app: &mut AppState, x: u16, y: u16) {
    let click_map = app.click_map.borrow();
    for (col, rect) in &click_map.sort_headers {
        if rect_contains(*rect, x, y) {
            app.sort = app.sort.click(*col);
            return;
        }
    }
    for (focus, rect) in &click_map.cpu_legend {
        if rect_contains(*rect, x, y) {
            // Second click on the same row restores the "All" default so the
            // interaction feels toggle-able.
            app.cpu_focus = if app.cpu_focus == *focus {
                CpuFocus::All
            } else {
                *focus
            };
            return;
        }
    }
}

fn rect_contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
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
    // Reset click-hit regions; the rest of this frame's render pass will
    // re-populate them. Kept in RefCell because render takes &AppState.
    {
        let mut cm = app.click_map.borrow_mut();
        cm.sort_headers.clear();
        cm.cpu_legend.clear();
    }

    let full = f.area();

    // Outer frame + key-binding help. The title sits top-left, the help
    // sits bottom-centered so it doubles as an always-visible cheatsheet.
    let title = Line::from(vec![Span::styled(
        " xtop ",
        Style::default()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )]);
    let help = Line::from(vec![
        Span::styled(" q/Esc", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw(" quit  "),
        Span::styled("+/-", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw(" rows  "),
        Span::styled("F6", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw(" sort  "),
        Span::styled("click", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw(" header/CPU legend "),
    ]);
    let outer = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(title)
        .title_bottom(help.centered());
    let area = outer.inner(full);
    f.render_widget(outer, full);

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
        render_unified_process_table(f, table_area, &rows, app.top_n, app.sort, &app.click_map);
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

    // Overlay inline dataset labels in the chart's top-left corner — cheaper
    // visual real estate than ratatui's boxed legend, and matches the nvtop
    // screenshot style (plain "GPU0 %" / "GPU0 mem%" over the plot).
    let mut labels: Vec<(&'static str, Color)> = vec![
        (util_label, Color::Cyan),
        (mem_label, Color::Yellow),
    ];
    if has_temp {
        labels.push(("Temp C", Color::Red));
    }
    if has_power {
        labels.push(("Power W", Color::Green));
    }
    // The chart border eats a row + column; labels sit just inside.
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

fn to_points(q: &VecDeque<u64>) -> Vec<(f64, f64)> {
    q.iter()
        .enumerate()
        .map(|(i, v)| (i as f64, *v as f64))
        .collect()
}

/// One merged row per PID. GPU / NPU contributions are split into separate
/// columns — a process that uses both shows its real load on each device
/// without us summing or dropping data.
struct RowRef {
    pid: u32,
    name: String,
    gpu_util: f32,
    gpu_mem: u64,
    npu_util: f32,
    npu_mem: u64,
    cpu_pct: Option<f32>,
    host_mem_bytes: Option<u64>,
}

fn collect_rows(devices: &[Box<dyn Device>], sort: SortState) -> Vec<RowRef> {
    use std::collections::HashMap;
    let mut by_pid: HashMap<u32, RowRef> = HashMap::new();
    for d in devices.iter() {
        let kind = d.kind();
        for e in &d.dynamic().processes {
            let slot = by_pid.entry(e.pid).or_insert_with(|| RowRef {
                pid: e.pid,
                name: e.name.clone(),
                gpu_util: 0.0,
                gpu_mem: 0,
                npu_util: 0.0,
                npu_mem: 0,
                cpu_pct: None,
                host_mem_bytes: None,
            });
            let mem = e.mem_shared + e.mem_dedicated;
            match kind {
                DeviceKind::Gpu => {
                    // If a pid happens to appear on two GPUs, accumulate —
                    // that's the "total GPU load this process imposes".
                    slot.gpu_util += e.util_pct;
                    slot.gpu_mem += mem;
                }
                DeviceKind::Npu => {
                    slot.npu_util += e.util_pct;
                    slot.npu_mem += mem;
                }
            }
            // CPU% / host mem are device-independent; first-non-None wins.
            if slot.cpu_pct.is_none() {
                slot.cpu_pct = e.cpu_pct;
            }
            if slot.host_mem_bytes.is_none() {
                slot.host_mem_bytes = e.host_mem_bytes;
            }
        }
    }

    let mut rows: Vec<RowRef> = by_pid.into_values().collect();
    rows.sort_by(|a, b| {
        use std::cmp::Ordering::Equal;
        // Always compare in descending sense, then flip at the end if the
        // user picked ascending. Simpler than threading dir into each arm.
        let primary = match sort.col {
            SortCol::Pid => b.pid.cmp(&a.pid),
            SortCol::Command => b.name.to_lowercase().cmp(&a.name.to_lowercase()),
            SortCol::Gpu => b.gpu_util.partial_cmp(&a.gpu_util).unwrap_or(Equal),
            SortCol::GpuMem => b.gpu_mem.cmp(&a.gpu_mem),
            SortCol::Npu => b.npu_util.partial_cmp(&a.npu_util).unwrap_or(Equal),
            SortCol::NpuMem => b.npu_mem.cmp(&a.npu_mem),
            SortCol::Cpu => b
                .cpu_pct
                .unwrap_or(0.0)
                .partial_cmp(&a.cpu_pct.unwrap_or(0.0))
                .unwrap_or(Equal),
            SortCol::HostMem => b
                .host_mem_bytes
                .unwrap_or(0)
                .cmp(&a.host_mem_bytes.unwrap_or(0)),
        };
        let primary = match sort.dir {
            SortDir::Desc => primary,
            SortDir::Asc => primary.reverse(),
        };
        // Secondaries never flip with direction: total accelerator load then
        // PID, so equal-ranked rows stay put instead of reshuffling each
        // frame (HashMap iteration order is randomized).
        primary
            .then_with(|| {
                (b.gpu_util + b.npu_util)
                    .partial_cmp(&(a.gpu_util + a.npu_util))
                    .unwrap_or(Equal)
            })
            .then_with(|| a.pid.cmp(&b.pid))
    });
    rows
}

fn render_unified_process_table(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    rows: &[RowRef],
    top_n: usize,
    sort: SortState,
    click_map: &std::cell::RefCell<ClickMap>,
) {
    // Header row: flat green banner. The active sort column is painted on a
    // blue background so it reads as "selected" at a glance (matches the
    // reference nvtop screenshot).
    let base_header = Style::default()
        .fg(Color::Black)
        .bg(Color::Green)
        .add_modifier(Modifier::BOLD);
    let active_header = Style::default()
        .fg(Color::White)
        .bg(Color::Blue)
        .add_modifier(Modifier::BOLD);

    let active_col = if sort.is_default { None } else { Some(sort.col) };
    let dir_arrow = match sort.dir {
        SortDir::Desc => '↓',
        SortDir::Asc => '↑',
    };
    let mk_hdr = |name: &str, col: SortCol| {
        let text = if active_col == Some(col) {
            format!("{name}{dir_arrow}")
        } else {
            name.to_string()
        };
        let style = if active_col == Some(col) {
            active_header
        } else {
            base_header
        };
        Cell::from(text).style(style)
    };
    let header = Row::new(vec![
        mk_hdr("PID", SortCol::Pid),
        mk_hdr("CPU%", SortCol::Cpu),
        mk_hdr("HOST MEM", SortCol::HostMem),
        mk_hdr("GPU%", SortCol::Gpu),
        mk_hdr("GPU MEM", SortCol::GpuMem),
        mk_hdr("NPU%", SortCol::Npu),
        mk_hdr("NPU MEM", SortCol::NpuMem),
        mk_hdr("Command", SortCol::Command),
    ])
    .style(base_header);

    // A zero-util/zero-mem cell is shown as "-" rather than "0.0" / "0Mi" to
    // keep the signal-to-noise high when a process only hits one device.
    let dash_pct = |v: f32| {
        if v <= 0.0 {
            "   -".to_string()
        } else {
            format!("{v:>4.1}")
        }
    };
    let dash_mem = |v: u64| {
        if v == 0 {
            "-".to_string()
        } else {
            fmt_gi(v)
        }
    };

    let body: Vec<Row> = rows
        .iter()
        .take(top_n)
        .map(|r| {
            let cpu = r
                .cpu_pct
                .map(|v| format!("{v:>4.1}"))
                .unwrap_or_else(|| "   -".into());
            let host_mem = r
                .host_mem_bytes
                .map(fmt_gi)
                .unwrap_or_else(|| "-".into());
            Row::new(vec![
                Cell::from(r.pid.to_string()),
                Cell::from(cpu),
                Cell::from(host_mem),
                Cell::from(dash_pct(r.gpu_util)),
                Cell::from(dash_mem(r.gpu_mem)),
                Cell::from(dash_pct(r.npu_util)),
                Cell::from(dash_mem(r.npu_mem)),
                Cell::from(r.name.clone()),
            ])
        })
        .collect();

    // Widths include +1 cell for the optional direction arrow so the header
    // doesn't jump sideways when the user switches sort columns.
    let widths = [
        Constraint::Length(7),   // PID
        Constraint::Length(6),   // CPU%
        Constraint::Length(10),  // HOST MEM
        Constraint::Length(6),   // GPU%
        Constraint::Length(9),   // GPU MEM
        Constraint::Length(6),   // NPU%
        Constraint::Length(9),   // NPU MEM
        Constraint::Fill(1),     // Command
    ];

    // Record header hit rects BEFORE rendering so the layout split uses the
    // same widths list Table will use internally. Every column is clickable
    // — including PID and Command, since sort can target them now.
    if area.height > 0 {
        let header_row = Rect { x: area.x, y: area.y, width: area.width, height: 1 };
        let cols = Layout::horizontal(widths).spacing(1).split(header_row);
        let mut map = click_map.borrow_mut();
        let sortable: [(usize, SortCol); 8] = [
            (0, SortCol::Pid),
            (1, SortCol::Cpu),
            (2, SortCol::HostMem),
            (3, SortCol::Gpu),
            (4, SortCol::GpuMem),
            (5, SortCol::Npu),
            (6, SortCol::NpuMem),
            (7, SortCol::Command),
        ];
        for (idx, col) in sortable {
            if let Some(r) = cols.get(idx) {
                map.sort_headers.push((col, *r));
            }
        }
    }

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

    // Avg / Max series synthesized from per-core history so "focus Avg/Max"
    // gets a real trace. We walk each history column at the same index.
    let series_len = per_core_pts
        .first()
        .map(|v| v.len())
        .unwrap_or(0);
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
    // Draw the focused synthetic series (Avg/Max) only when explicitly
    // focused — otherwise per-core + total already cover the picture.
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
                .style(Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD))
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
    let focus = app.cpu_focus;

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

    // Render block first so we can compute the inner rect for hit-testing.
    let block = Block::default().borders(Borders::ALL);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    // Each entry: (text, color, focus this click selects, is-clickable).
    let mut entries: Vec<(String, Color, Option<CpuFocus>)> = Vec::new();
    entries.push(("CPU   Use".into(), Color::Cyan, None));
    entries.push((
        format!("All  {:>3.0}%", cpu.last_total),
        Color::White,
        Some(CpuFocus::All),
    ));
    entries.push((format!("Avg  {avg:>3.0}%"), Color::Red, Some(CpuFocus::Avg)));
    entries.push((format!("Max  {max:>3.0}%"), Color::Magenta, Some(CpuFocus::Max)));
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
        let selected = match (target, focus) {
            (Some(t), f) if *t == f => true,
            _ => false,
        };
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
