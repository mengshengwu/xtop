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
    widgets::{Block, Borders, Gauge, Paragraph, Sparkline},
};

use crate::backend::Device;
use crate::sample::DeviceKind;

const HISTORY_LEN: usize = 120;

struct DeviceUi {
    util_history: VecDeque<u64>,
}

pub fn run(mut devices: Vec<Box<dyn Device>>, interval: Duration) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut state: Vec<DeviceUi> = (0..devices.len())
        .map(|_| DeviceUi {
            util_history: VecDeque::with_capacity(HISTORY_LEN),
        })
        .collect();

    let mut last_tick = Instant::now() - interval;

    let result = loop {
        if last_tick.elapsed() >= interval {
            for (d, s) in devices.iter_mut().zip(state.iter_mut()) {
                let _ = d.refresh();
                let v = d.dynamic().util_pct.unwrap_or(0.0);
                if s.util_history.len() == HISTORY_LEN {
                    s.util_history.pop_front();
                }
                s.util_history.push_back(v.round() as u64);
            }
            last_tick = Instant::now();
        }

        terminal.draw(|f| render(f, &devices, &state))?;

        let remaining = interval.saturating_sub(last_tick.elapsed());
        let poll_dur = remaining.min(Duration::from_millis(100));
        if event::poll(poll_dur)? {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press
                    && matches!(k.code, KeyCode::Char('q') | KeyCode::Esc)
                {
                    break Ok(());
                }
            }
        }
    };

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    result
}

fn render(f: &mut ratatui::Frame<'_>, devices: &[Box<dyn Device>], state: &[DeviceUi]) {
    let area = f.area();
    let outer =
        Block::default().borders(Borders::ALL).title(" xtop — q/Esc quit ");
    let inner = outer.inner(area);
    f.render_widget(outer, area);

    if devices.is_empty() {
        f.render_widget(
            Paragraph::new("No devices detected.").style(Style::default().fg(Color::Red)),
            inner,
        );
        return;
    }

    let constraints: Vec<Constraint> = (0..devices.len())
        .map(|_| Constraint::Min(8))
        .collect();
    let rows = Layout::vertical(constraints).split(inner);
    for (i, (d, s)) in devices.iter().zip(state.iter()).enumerate() {
        render_device(f, rows[i], d.as_ref(), s);
    }
}

fn fmt_mb(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.2} GiB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.0} MiB", bytes as f64 / (1u64 << 20) as f64)
    }
}

fn render_device(f: &mut ratatui::Frame<'_>, area: Rect, device: &dyn Device, ui: &DeviceUi) {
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

    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .split(inner);

    let dyn_info = device.dynamic();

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
