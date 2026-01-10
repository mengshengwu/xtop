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
    text::Line,
    widgets::{Block, Borders, Cell, Gauge, Paragraph, Row, Sparkline, Table},
};

use crate::backend::Device;
use crate::sample::DeviceKind;

const HISTORY_LEN: usize = 120;
const TOP_N_MIN: usize = 0;
const TOP_N_MAX: usize = 20;

pub(crate) struct DeviceUi {
    pub(crate) util_history: VecDeque<u64>,
}

pub(crate) struct AppState {
    pub(crate) top_n: usize,
}

pub(crate) fn make_state(
    devices: &[Box<dyn Device>],
    top_n: usize,
) -> (Vec<DeviceUi>, AppState) {
    let ui = (0..devices.len())
        .map(|_| DeviceUi {
            util_history: VecDeque::with_capacity(HISTORY_LEN),
        })
        .collect();
    (ui, AppState { top_n })
}

pub(crate) fn push_util_sample(ui: &mut DeviceUi, util_pct: f32) {
    if ui.util_history.len() == HISTORY_LEN {
        ui.util_history.pop_front();
    }
    ui.util_history.push_back(util_pct.round() as u64);
}

pub fn run(mut devices: Vec<Box<dyn Device>>, interval: Duration) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let (mut state, mut app) = make_state(&devices, 5);

    let mut last_tick = Instant::now() - interval;

    let result = loop {
        if last_tick.elapsed() >= interval {
            for (d, s) in devices.iter_mut().zip(state.iter_mut()) {
                let _ = d.refresh();
                let v = d.dynamic().util_pct.unwrap_or(0.0);
                push_util_sample(s, v);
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
    let outer = Block::default().borders(Borders::ALL).title(format!(
        " xtop — q/Esc quit   +/- procs ({})",
        app.top_n
    ));
    let inner = outer.inner(area);
    f.render_widget(outer, area);

    if devices.is_empty() {
        f.render_widget(
            Paragraph::new("No devices detected.").style(Style::default().fg(Color::Red)),
            inner,
        );
        return;
    }

    let constraints: Vec<Constraint> =
        (0..devices.len()).map(|_| Constraint::Fill(1)).collect();
    let rows = Layout::vertical(constraints).split(inner);
    for (i, (d, s)) in devices.iter().zip(state.iter()).enumerate() {
        render_device(f, rows[i], d.as_ref(), s, app);
    }
}

fn fmt_mb(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.2} GiB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.0} MiB", bytes as f64 / (1u64 << 20) as f64)
    }
}

fn render_device(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    device: &dyn Device,
    ui: &DeviceUi,
    app: &AppState,
) {
    let kind = match device.kind() {
        DeviceKind::Gpu => "GPU",
        DeviceKind::Npu => "NPU",
    };
    let title = format!(
        " {kind}: {} [{}] ",
        device.static_info().device_name,
        device.static_info().vendor
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .style(Style::default().fg(match device.kind() {
            DeviceKind::Gpu => Color::Cyan,
            DeviceKind::Npu => Color::Magenta,
        }));
    let inner = block.inner(area);
    f.render_widget(block, area);

    // Top section: gauges + info + sparkline (compact, 4 rows).
    // Bottom section: process table (top_n rows + header).
    let table_rows = if app.top_n > 0 {
        Constraint::Length(1 + app.top_n as u16)
    } else {
        Constraint::Length(0)
    };
    let [summary_area, table_area] =
        Layout::vertical([Constraint::Min(4), table_rows]).areas(inner);

    render_summary(f, summary_area, device, ui);
    if app.top_n > 0 {
        render_process_table(f, table_area, device, app.top_n);
    }
}

fn render_summary(f: &mut ratatui::Frame<'_>, area: Rect, device: &dyn Device, ui: &DeviceUi) {
    let dyn_info = device.dynamic();

    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .split(area);

    let util = dyn_info.util_pct.unwrap_or(0.0).clamp(0.0, 100.0);
    let util_label = dyn_info
        .util_pct
        .map(|v| format!("util {v:>5.1}%"))
        .unwrap_or_else(|| "util N/A".into());
    let util_gauge = Gauge::default()
        .label(util_label)
        .ratio((util / 100.0) as f64)
        .gauge_style(
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        );
    f.render_widget(util_gauge, rows[0]);

    let (mem_ratio, mem_label) = match (dyn_info.mem_used, dyn_info.mem_total) {
        (Some(u), Some(t)) if t > 0 => (
            (u as f64 / t as f64).clamp(0.0, 1.0),
            format!("mem  {} / {}", fmt_mb(u), fmt_mb(t)),
        ),
        _ => (0.0, "mem  N/A".to_string()),
    };
    let mem_gauge = Gauge::default()
        .label(mem_label)
        .ratio(mem_ratio)
        .gauge_style(Style::default().fg(Color::Blue));
    f.render_widget(mem_gauge, rows[1]);

    let mut info_line = Vec::new();
    if let Some(c) = dyn_info.clock_mhz {
        info_line.push(format!("clk {c} MHz"));
    }
    if let Some(t) = dyn_info.temp_c {
        info_line.push(format!("temp {t:.0}°C"));
    }
    if let Some(p) = dyn_info.power_w {
        info_line.push(format!("pwr {p:.1}W"));
    }
    if let Some(luid) = &device.static_info().adapter_luid {
        info_line.push(format!("luid {luid}"));
    }
    info_line.push(format!("{} procs", dyn_info.processes.len()));
    let info = Paragraph::new(Line::from(info_line.join("  ")))
        .style(Style::default().fg(Color::Gray));
    f.render_widget(info, rows[2]);

    let data: Vec<u64> = ui.util_history.iter().copied().collect();
    let spark = Sparkline::default()
        .data(&data)
        .max(100)
        .style(Style::default().fg(Color::Yellow));
    f.render_widget(spark, rows[3]);
}

fn render_process_table(f: &mut ratatui::Frame<'_>, area: Rect, device: &dyn Device, top_n: usize) {
    let procs = &device.dynamic().processes;
    let header = Row::new(vec![
        Cell::from("PID"),
        Cell::from("Name"),
        Cell::from("Util"),
        Cell::from("Shared"),
        Cell::from("Dedic."),
    ])
    .style(Style::default().add_modifier(Modifier::BOLD | Modifier::DIM));

    let rows: Vec<Row> = procs
        .iter()
        .take(top_n)
        .map(|p| {
            Row::new(vec![
                Cell::from(p.pid.to_string()),
                Cell::from(p.name.clone()),
                Cell::from(format!("{:>5.1}%", p.util_pct)),
                Cell::from(fmt_mb(p.mem_shared)),
                Cell::from(fmt_mb(p.mem_dedicated)),
            ])
        })
        .collect();

    let widths = [
        Constraint::Length(7),
        Constraint::Fill(2),
        Constraint::Length(7),
        Constraint::Length(10),
        Constraint::Length(10),
    ];
    let table = Table::new(rows, widths)
        .header(header)
        .style(Style::default().fg(Color::White));
    f.render_widget(table, area);
}
