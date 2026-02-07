//! Synthetic backend used for deterministic TUI rendering in tests and for
//! the `--render-snapshot` CLI path. Only compiled when the `fixture` feature
//! is enabled so no synthetic data can leak into production binaries.

use crate::backend::{BackendError, Device, DeviceBackend};
use crate::sample::{DeviceKind, DynamicInfo, ProcessEntry, StaticInfo};

#[derive(Copy, Clone, Debug)]
pub enum Scenario {
    Empty,
    Typical,
    Stress,
    EdgeValues,
}

impl Scenario {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "empty" => Some(Self::Empty),
            "typical" => Some(Self::Typical),
            "stress" => Some(Self::Stress),
            "edge" | "edge-values" | "edge_values" => Some(Self::EdgeValues),
            _ => None,
        }
    }
}

pub struct FixtureDevice {
    kind: DeviceKind,
    static_info: StaticInfo,
    dynamic: DynamicInfo,
    // Each refresh() advances this by one so a caller driving the device in a
    // loop sees deterministic util movement (for sparkline warm-up).
    tick: u32,
    util_trace: Vec<f32>,
}

impl Device for FixtureDevice {
    fn kind(&self) -> DeviceKind {
        self.kind
    }

    fn static_info(&self) -> &StaticInfo {
        &self.static_info
    }

    fn refresh(&mut self) -> Result<(), BackendError> {
        if !self.util_trace.is_empty() {
            let idx = (self.tick as usize) % self.util_trace.len();
            self.dynamic.util_pct = Some(self.util_trace[idx]);
        }
        self.tick = self.tick.wrapping_add(1);
        Ok(())
    }

    fn dynamic(&self) -> &DynamicInfo {
        &self.dynamic
    }
}

pub struct FixtureBackend {
    scenario: Scenario,
}

impl FixtureBackend {
    pub fn new(scenario: Scenario) -> Self {
        Self { scenario }
    }
}

impl DeviceBackend for FixtureBackend {
    fn name(&self) -> &'static str {
        "fixture"
    }

    fn probe(&mut self) -> Result<Vec<Box<dyn Device>>, BackendError> {
        Ok(build(self.scenario))
    }
}

fn build(scenario: Scenario) -> Vec<Box<dyn Device>> {
    match scenario {
        Scenario::Empty => Vec::new(),
        Scenario::Typical => vec![
            Box::new(typical_gpu()) as Box<dyn Device>,
            Box::new(typical_npu()) as Box<dyn Device>,
        ],
        Scenario::Stress => vec![Box::new(stress_gpu()) as Box<dyn Device>],
        Scenario::EdgeValues => vec![Box::new(edge_device()) as Box<dyn Device>],
    }
}

fn typical_gpu() -> FixtureDevice {
    let procs = vec![
        proc_entry(
            4242,
            "chrome.exe",
            18.3,
            mib(512),
            mib(256),
            Some(12.4),
            Some(mib(1536)),
        ),
        proc_entry(
            4300,
            "code.exe",
            9.1,
            mib(310),
            mib(140),
            Some(4.8),
            Some(mib(820)),
        ),
        proc_entry(
            1860,
            "dwm.exe",
            4.7,
            mib(180),
            mib(72),
            Some(1.1),
            Some(mib(210)),
        ),
        proc_entry(
            9001,
            "explorer.exe",
            1.2,
            mib(64),
            mib(20),
            Some(0.4),
            Some(mib(180)),
        ),
        proc_entry(
            7777,
            "Spotify.exe",
            0.8,
            mib(48),
            mib(12),
            Some(0.2),
            Some(mib(260)),
        ),
    ];
    FixtureDevice {
        kind: DeviceKind::Gpu,
        static_info: StaticInfo {
            device_name: "Qualcomm Adreno X1-85".into(),
            vendor: "Qualcomm".into(),
            adapter_luid: Some("0x0000F15B".into()),
            driver_version: Some("30.0.220.3000".into()),
            is_integrated: true,
        },
        dynamic: DynamicInfo {
            util_pct: Some(34.0),
            util_eff_pct: Some(22.0),
            mem_used: Some(gib_frac(2.3)),
            mem_total: Some(gib(8)),
            clock_mhz: Some(1250),
            clock_max_mhz: Some(1500),
            temp_c: Some(52.0),
            power_w: Some(6.4),
            processes: procs,
        },
        tick: 0,
        util_trace: sine_trace(30, 35.0, 25.0),
    }
}

fn typical_npu() -> FixtureDevice {
    let procs = vec![
        proc_entry(
            5555,
            "WindowsStudioEffects.exe",
            62.0,
            mib(140),
            mib(90),
            Some(3.2),
            Some(mib(220)),
        ),
        proc_entry(
            6010,
            "LiveCaptions.exe",
            12.4,
            mib(48),
            mib(30),
            Some(0.9),
            Some(mib(85)),
        ),
    ];
    FixtureDevice {
        kind: DeviceKind::Npu,
        static_info: StaticInfo {
            device_name: "Qualcomm Hexagon NPU".into(),
            vendor: "Qualcomm".into(),
            adapter_luid: Some("0x0000FCEB".into()),
            driver_version: Some("30.0.220.3000".into()),
            is_integrated: true,
        },
        dynamic: DynamicInfo {
            util_pct: Some(74.5),
            util_eff_pct: Some(74.5),
            mem_used: Some(mib(360)),
            mem_total: Some(gib(2)),
            clock_mhz: None,
            clock_max_mhz: None,
            temp_c: None,
            power_w: Some(2.1),
            processes: procs,
        },
        tick: 0,
        util_trace: sine_trace(30, 70.0, 20.0),
    }
}

fn stress_gpu() -> FixtureDevice {
    let mut procs = Vec::new();
    for i in 0..20 {
        procs.push(proc_entry(
            10_000 + i,
            &format!("worker_{i:02}.exe"),
            99.0 - (i as f32) * 3.0,
            mib(400 - i as u64 * 15),
            mib(200 - i as u64 * 8),
            Some(50.0 - (i as f32) * 2.0),
            Some(mib(900 - i as u64 * 30)),
        ));
    }
    // One CJK-heavy name to exercise double-width truncation.
    procs[3] = proc_entry(
        12_345,
        "超长进程名_テスト_프로세스_with_latin_tail_0123456789_more_padding.exe",
        88.0,
        mib(350),
        mib(180),
        Some(30.0),
        Some(mib(620)),
    );

    FixtureDevice {
        kind: DeviceKind::Gpu,
        static_info: StaticInfo {
            device_name: "Qualcomm Adreno X1-85".into(),
            vendor: "Qualcomm".into(),
            adapter_luid: Some("0x0000F15B".into()),
            driver_version: Some("30.0.220.3000".into()),
            is_integrated: true,
        },
        dynamic: DynamicInfo {
            util_pct: Some(100.0),
            util_eff_pct: Some(98.0),
            mem_used: Some(gib_frac(7.9)),
            mem_total: Some(gib(8)),
            clock_mhz: Some(1500),
            clock_max_mhz: Some(1500),
            temp_c: Some(84.0),
            power_w: Some(14.2),
            processes: procs,
        },
        tick: 0,
        util_trace: vec![100.0; 30],
    }
}

fn edge_device() -> FixtureDevice {
    FixtureDevice {
        kind: DeviceKind::Gpu,
        static_info: StaticInfo {
            device_name: "Unknown Adapter".into(),
            vendor: "Unknown".into(),
            adapter_luid: None,
            driver_version: None,
            is_integrated: false,
        },
        dynamic: DynamicInfo {
            util_pct: None,
            util_eff_pct: None,
            mem_used: Some(mib(128)),
            mem_total: None,
            clock_mhz: None,
            clock_max_mhz: None,
            temp_c: None,
            power_w: None,
            processes: Vec::new(),
        },
        tick: 0,
        util_trace: Vec::new(),
    }
}

fn proc_entry(
    pid: u32,
    name: &str,
    util: f32,
    shared: u64,
    dedicated: u64,
    host_cpu: Option<f32>,
    host_mem: Option<u64>,
) -> ProcessEntry {
    ProcessEntry {
        pid,
        name: name.to_string(),
        util_pct: util,
        mem_shared: shared,
        mem_dedicated: dedicated,
        cpu_pct: host_cpu,
        host_mem_bytes: host_mem,
    }
}

fn mib(n: u64) -> u64 {
    n * (1u64 << 20)
}

fn gib(n: u64) -> u64 {
    n * (1u64 << 30)
}

fn gib_frac(f: f64) -> u64 {
    (f * (1u64 << 30) as f64) as u64
}

// Deterministic sine-ish curve centered on `mid` with amplitude `amp`.
fn sine_trace(n: usize, mid: f32, amp: f32) -> Vec<f32> {
    (0..n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let s = (t * std::f32::consts::TAU).sin();
            (mid + amp * s).clamp(0.0, 100.0)
        })
        .collect()
}
