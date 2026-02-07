//! Live TUI: event loop, top-level layout, input routing.
//!
//! Each sub-module renders one region of the frame. State types and the
//! per-frame `ClickMap` (populated by render, consumed by the event loop)
//! live in `state`; shared widget primitives live in `widgets`.

use std::{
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
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

mod device;
mod host;
mod process_table;
mod state;
mod widgets;

use state::{AppState, CpuFocus, TOP_N_MAX, TOP_N_MIN};
pub(crate) use state::{DeviceUi, make_state, push_samples};

use crate::backend::Device;

pub(crate) fn run(mut devices: Vec<Box<dyn Device>>, interval: Duration) -> io::Result<()> {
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
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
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
            // Second click on the same row restores "All" so it feels toggly.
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

/// Separate `_Total` from per-core rows. PDH emits instances like `"0,0"`
/// (group,core) for real cores, `"_Total"` for the global average, and one
/// `"<group>,_Total"` per NUMA group we drop as noise.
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
    ui: &[DeviceUi],
    app: &AppState,
) {
    // Reset click-hit regions; this frame's render pass re-populates them.
    {
        let mut cm = app.click_map.borrow_mut();
        cm.sort_headers.clear();
        cm.cpu_legend.clear();
    }

    let full = f.area();

    // Outer frame + key-binding help.
    let title = Line::from(vec![Span::styled(
        " xtop ",
        Style::default()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )]);
    let help = Line::from(vec![
        Span::styled(
            " q/Esc",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" quit  "),
        Span::styled(
            "+/-",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" rows  "),
        Span::styled(
            "F6",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" sort  "),
        Span::styled(
            "click",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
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
    //   [ RAM/SWP line              1 row   ]  hidden when no data yet
    //   [ CPU panel                 Fill(1) ]  hidden when no data yet
    //   [ one section per device    Fill(2) ]
    //   [ unified process table     Length  ]
    let show_host_mem = app.host_mem.ram_total > 0;
    let show_cpu = !app.cpu.total_history.is_empty();
    let table_height = if app.top_n > 0 {
        1 + app.top_n as u16
    } else {
        0
    };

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
        host::render_host_mem(f, regions[idx], &app.host_mem);
        idx += 1;
    }
    if show_cpu {
        host::render_cpu_panel(f, regions[idx], app);
        idx += 1;
    }
    let devices_area = regions[idx];
    let table_area = regions[idx + 1];

    let dev_constraints: Vec<Constraint> =
        (0..devices.len()).map(|_| Constraint::Fill(1)).collect();
    let rows = Layout::vertical(dev_constraints).split(devices_area);
    for (i, (d, s)) in devices.iter().zip(ui.iter()).enumerate() {
        device::render(f, rows[i], i, d.as_ref(), s, app);
    }

    if app.top_n > 0 {
        let rows = process_table::collect_rows(devices, app.sort);
        process_table::render(f, table_area, &rows, app.top_n, app.sort, &app.click_map);
    }
}
