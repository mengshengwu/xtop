//! State types, constants, and small pushers shared across render modules.

use std::cell::RefCell;
use std::collections::VecDeque;

use ratatui::layout::Rect;

use crate::backend::Device;

pub(crate) const HISTORY_LEN: usize = 120;
pub(crate) const TOP_N_MIN: usize = 0;
pub(crate) const TOP_N_MAX: usize = 20;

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
        push_bounded(
            &mut self.total_history,
            total_pct.round().clamp(0.0, 100.0) as u64,
        );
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

/// Active sort state. `is_default = true` marks the implicit fallback (CPU
/// descending) so the header doesn't draw an indicator in that case.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct SortState {
    pub(crate) col: SortCol,
    pub(crate) dir: SortDir,
    pub(crate) is_default: bool,
}

impl SortState {
    pub(crate) fn default_state() -> Self {
        Self {
            col: SortCol::Cpu,
            dir: SortDir::Desc,
            is_default: true,
        }
    }

    /// Click handler: same column cycles Desc -> Asc -> default (CPU Desc).
    /// A different column jumps straight to (that column, Desc).
    pub(crate) fn click(self, col: SortCol) -> Self {
        if self.col == col && !self.is_default {
            match self.dir {
                SortDir::Desc => Self {
                    col,
                    dir: SortDir::Asc,
                    is_default: false,
                },
                SortDir::Asc => Self::default_state(),
            }
        } else {
            Self {
                col,
                dir: SortDir::Desc,
                is_default: false,
            }
        }
    }

    /// F6 cycles through the same left-to-right column order the table uses.
    pub(crate) fn next_col(self) -> Self {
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
        Self {
            col,
            dir: SortDir::Desc,
            is_default: false,
        }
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
    pub(crate) sort_headers: Vec<(SortCol, Rect)>,
    pub(crate) cpu_legend: Vec<(CpuFocus, Rect)>,
}

pub(crate) struct AppState {
    pub(crate) top_n: usize,
    pub(crate) sample_interval_secs: u64,
    pub(crate) sort: SortState,
    pub(crate) cpu: CpuUi,
    pub(crate) host_mem: HostMemUi,
    pub(crate) cpu_focus: CpuFocus,
    pub(crate) click_map: RefCell<ClickMap>,
}

pub(crate) fn make_state(devices: &[Box<dyn Device>], top_n: usize) -> (Vec<DeviceUi>, AppState) {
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
            click_map: RefCell::new(ClickMap::default()),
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

pub(crate) fn push_bounded(q: &mut VecDeque<u64>, v: u64) {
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
