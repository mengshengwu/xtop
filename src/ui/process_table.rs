//! Unified process table: merges per-device `ProcessEntry`s by PID, splits
//! GPU / NPU into separate columns, and supports click/F6-driven sorting.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    widgets::{Cell, Row, Table},
};

use super::state::{ClickMap, SortCol, SortDir, SortState};
use super::widgets::fmt_gi;
use crate::backend::Device;
use crate::sample::DeviceKind;

/// One merged row per PID. GPU / NPU contributions stay in separate columns
/// so a process using both shows its real load on each device.
pub(crate) struct RowRef {
    pub(crate) pid: u32,
    pub(crate) name: String,
    pub(crate) gpu_util: f32,
    pub(crate) gpu_mem: u64,
    pub(crate) npu_util: f32,
    pub(crate) npu_mem: u64,
    pub(crate) cpu_pct: Option<f32>,
    pub(crate) host_mem_bytes: Option<u64>,
}

pub(crate) fn collect_rows(devices: &[Box<dyn Device>], sort: SortState) -> Vec<RowRef> {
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
                    // A pid on two GPUs accumulates: "total GPU load imposed".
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
    rows.sort_by(|a, b| compare(a, b, sort));
    rows
}

fn compare(a: &RowRef, b: &RowRef, sort: SortState) -> Ordering {
    // Compare in descending sense, flip at the end for ascending.
    let primary = match sort.col {
        SortCol::Pid => b.pid.cmp(&a.pid),
        SortCol::Command => b.name.to_lowercase().cmp(&a.name.to_lowercase()),
        SortCol::Gpu => b
            .gpu_util
            .partial_cmp(&a.gpu_util)
            .unwrap_or(Ordering::Equal),
        SortCol::GpuMem => b.gpu_mem.cmp(&a.gpu_mem),
        SortCol::Npu => b
            .npu_util
            .partial_cmp(&a.npu_util)
            .unwrap_or(Ordering::Equal),
        SortCol::NpuMem => b.npu_mem.cmp(&a.npu_mem),
        SortCol::Cpu => b
            .cpu_pct
            .unwrap_or(0.0)
            .partial_cmp(&a.cpu_pct.unwrap_or(0.0))
            .unwrap_or(Ordering::Equal),
        SortCol::HostMem => b
            .host_mem_bytes
            .unwrap_or(0)
            .cmp(&a.host_mem_bytes.unwrap_or(0)),
    };
    let primary = match sort.dir {
        SortDir::Desc => primary,
        SortDir::Asc => primary.reverse(),
    };
    // Secondaries never flip direction: total accelerator load then PID, so
    // equal-ranked rows stay put frame-to-frame (HashMap iteration order is
    // randomized).
    primary
        .then_with(|| {
            (b.gpu_util + b.npu_util)
                .partial_cmp(&(a.gpu_util + a.npu_util))
                .unwrap_or(Ordering::Equal)
        })
        .then_with(|| a.pid.cmp(&b.pid))
}

pub(crate) fn render(
    f: &mut ratatui::Frame<'_>,
    area: Rect,
    rows: &[RowRef],
    top_n: usize,
    sort: SortState,
    click_map: &RefCell<ClickMap>,
) {
    // Flat green header banner; the active sort column flips to blue so it
    // reads as "selected" at a glance (matches nvtop).
    let base_header = Style::default()
        .fg(Color::Black)
        .bg(Color::Green)
        .add_modifier(Modifier::BOLD);
    let active_header = Style::default()
        .fg(Color::White)
        .bg(Color::Blue)
        .add_modifier(Modifier::BOLD);

    let active_col = if sort.is_default {
        None
    } else {
        Some(sort.col)
    };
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

    // Zero-util / zero-mem cells show "-" so one-device processes stay
    // visually clean.
    let dash_pct = |v: f32| {
        if v <= 0.0 {
            "   -".to_string()
        } else {
            format!("{v:>4.1}")
        }
    };
    let dash_mem = |v: u64| if v == 0 { "-".to_string() } else { fmt_gi(v) };

    let body: Vec<Row> = rows
        .iter()
        .take(top_n)
        .map(|r| {
            let cpu = r
                .cpu_pct
                .map(|v| format!("{v:>4.1}"))
                .unwrap_or_else(|| "   -".into());
            let host_mem = r.host_mem_bytes.map(fmt_gi).unwrap_or_else(|| "-".into());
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
    // doesn't jump sideways when the sort column changes.
    let widths = [
        Constraint::Length(7),  // PID
        Constraint::Length(6),  // CPU%
        Constraint::Length(10), // HOST MEM
        Constraint::Length(6),  // GPU%
        Constraint::Length(9),  // GPU MEM
        Constraint::Length(6),  // NPU%
        Constraint::Length(9),  // NPU MEM
        Constraint::Fill(1),    // Command
    ];

    // Record header hit-rects BEFORE rendering so the layout split matches
    // Table's internal split. Every column is clickable.
    if area.height > 0 {
        let header_row = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1,
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, cpu: f32, gpu: f32, npu: f32, name: &str) -> RowRef {
        RowRef {
            pid,
            name: name.into(),
            gpu_util: gpu,
            gpu_mem: 0,
            npu_util: npu,
            npu_mem: 0,
            cpu_pct: Some(cpu),
            host_mem_bytes: None,
        }
    }

    fn sorted(input: Vec<RowRef>, col: SortCol, dir: SortDir) -> Vec<u32> {
        let mut v = input;
        let state = SortState {
            col,
            dir,
            is_default: false,
        };
        v.sort_by(|a, b| compare(a, b, state));
        v.into_iter().map(|r| r.pid).collect()
    }

    #[test]
    fn sort_by_cpu_desc_then_by_accel_total() {
        let rows = vec![
            row(1, 10.0, 0.0, 0.0, "a"),
            row(2, 50.0, 0.0, 0.0, "b"),
            row(3, 30.0, 0.0, 0.0, "c"),
        ];
        assert_eq!(sorted(rows, SortCol::Cpu, SortDir::Desc), vec![2, 3, 1]);
    }

    #[test]
    fn sort_by_cpu_asc_reverses() {
        let rows = vec![
            row(1, 10.0, 0.0, 0.0, "a"),
            row(2, 50.0, 0.0, 0.0, "b"),
            row(3, 30.0, 0.0, 0.0, "c"),
        ];
        assert_eq!(sorted(rows, SortCol::Cpu, SortDir::Asc), vec![1, 3, 2]);
    }

    #[test]
    fn sort_by_gpu_splits_ties_on_accel_total_then_pid() {
        // Equal GPU util: the tiebreak on (gpu+npu) and then PID must
        // produce a deterministic order, frame-stable.
        let rows = vec![
            row(30, 0.0, 10.0, 0.0, "x"),
            row(10, 0.0, 10.0, 5.0, "y"), // bigger gpu+npu -> first
            row(20, 0.0, 10.0, 0.0, "z"),
        ];
        assert_eq!(sorted(rows, SortCol::Gpu, SortDir::Desc), vec![10, 20, 30]);
    }

    #[test]
    fn sort_by_pid() {
        let rows = vec![
            row(3, 0.0, 0.0, 0.0, "a"),
            row(1, 0.0, 0.0, 0.0, "b"),
            row(2, 0.0, 0.0, 0.0, "c"),
        ];
        assert_eq!(sorted(rows, SortCol::Pid, SortDir::Asc), vec![1, 2, 3]);
    }

    #[test]
    fn sort_by_command_case_insensitive() {
        let rows = vec![
            row(1, 0.0, 0.0, 0.0, "Zebra"),
            row(2, 0.0, 0.0, 0.0, "apple"),
            row(3, 0.0, 0.0, 0.0, "Mango"),
        ];
        assert_eq!(sorted(rows, SortCol::Command, SortDir::Asc), vec![2, 3, 1]);
    }

    #[test]
    fn missing_cpu_treated_as_zero() {
        let mut rows = vec![row(1, 10.0, 0.0, 0.0, "a"), row(2, 0.0, 0.0, 0.0, "b")];
        rows[1].cpu_pct = None;
        assert_eq!(sorted(rows, SortCol::Cpu, SortDir::Desc), vec![1, 2]);
    }
}
