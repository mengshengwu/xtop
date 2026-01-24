//! Linux per-process sampler: CPU% + RSS + command name via /proc.
//!
//! Parallel to the Windows `host_proc` module. CPU% is computed from
//! `(utime+stime)` deltas in clock ticks, normalized across all logical
//! cores to 0..=100 to match Task Manager / `top`'s "Irix off" view.
//!
//! Sampled values are cached in a shared STATE so one sample per tick feeds
//! every device's refresh, and stale entries age out by timestamp.

use std::collections::HashMap;
use std::ffi::c_long;
use std::fs;
use std::sync::Mutex;
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn sysconf(name: i32) -> c_long;
}
const SC_CLK_TCK: i32 = 2;
const SC_NPROCESSORS_ONLN: i32 = 84;
const SC_PAGESIZE: i32 = 30;

const PREV_TTL: Duration = Duration::from_secs(30);

static STATE: Mutex<Option<State>> = Mutex::new(None);

struct State {
    prev: HashMap<u32, Prev>,
    clk_tck: f64,
    page_size: u64,
    logical_cores: f64,
}

struct Prev {
    at: Instant,
    cpu_ticks: u64,
}

impl State {
    fn new() -> Self {
        let clk = unsafe { sysconf(SC_CLK_TCK) }.max(1) as f64;
        let page = unsafe { sysconf(SC_PAGESIZE) }.max(1) as u64;
        let cores = unsafe { sysconf(SC_NPROCESSORS_ONLN) }.max(1) as f64;
        Self {
            prev: HashMap::new(),
            clk_tck: clk,
            page_size: page,
            logical_cores: cores,
        }
    }
}

#[derive(Default, Clone)]
pub struct HostSample {
    pub cpu_pct: Option<f32>,
    pub host_mem_bytes: Option<u64>,
    pub name: Option<String>,
}

pub fn sample_batch(pids: &[u32]) -> HashMap<u32, HostSample> {
    let mut guard = STATE.lock().unwrap();
    let state = guard.get_or_insert_with(State::new);
    let now = Instant::now();
    let mut out = HashMap::with_capacity(pids.len());
    for &pid in pids {
        out.insert(pid, measure(pid, state, now));
    }
    state
        .prev
        .retain(|_, p| now.saturating_duration_since(p.at) < PREV_TTL);
    out
}

fn measure(pid: u32, state: &mut State, now: Instant) -> HostSample {
    let mut s = HostSample::default();

    // /proc/<pid>/stat format: "pid (comm) state ppid ..." — comm may contain
    // spaces and parens, so split off everything after the final ')'.
    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s,
        Err(_) => return s,
    };
    let close = match stat.rfind(')') {
        Some(i) => i,
        None => return s,
    };
    let rest = &stat[close + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // fields[0] = state, fields[11] = utime, fields[12] = stime, fields[21] = rss (pages)
    if fields.len() < 22 {
        return s;
    }
    let utime: u64 = fields[11].parse().unwrap_or(0);
    let stime: u64 = fields[12].parse().unwrap_or(0);
    let rss_pages: u64 = fields[21].parse().unwrap_or(0);
    let cpu_ticks = utime + stime;

    if let Some(prev) = state.prev.get(&pid) {
        let elapsed = now.saturating_duration_since(prev.at).as_secs_f64();
        if elapsed > 0.0 {
            let delta = cpu_ticks.saturating_sub(prev.cpu_ticks) as f64;
            let secs = delta / state.clk_tck;
            let pct = secs / elapsed / state.logical_cores * 100.0;
            s.cpu_pct = Some(pct.clamp(0.0, 100.0) as f32);
        }
    }
    state.prev.insert(pid, Prev { at: now, cpu_ticks });

    s.host_mem_bytes = Some(rss_pages * state.page_size);
    s.name = resolve_name(pid);
    s
}

/// Scan `/proc/*/fd` for processes holding any of the given device nodes
/// open. Used as a fallback GPU-process list when NVML's process API is
/// blind — notably on WSL2, where NVML always returns empty but every CUDA
/// client still has `/dev/dxg` open.
pub fn pids_with_dev_open(dev_paths: &[&str]) -> Vec<u32> {
    let dir = match fs::read_dir("/proc") {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for entry in dir.flatten() {
        let name = entry.file_name();
        let pid: u32 = match name.to_str().and_then(|s| s.parse().ok()) {
            Some(p) => p,
            None => continue,
        };
        let fd_dir = match fs::read_dir(format!("/proc/{pid}/fd")) {
            Ok(d) => d,
            Err(_) => continue,
        };
        for fd in fd_dir.flatten() {
            if let Ok(target) = fs::read_link(fd.path()) {
                let s = target.to_string_lossy();
                if dev_paths.iter().any(|dev| s == *dev || s.starts_with(dev)) {
                    out.push(pid);
                    break;
                }
            }
        }
    }
    out
}

fn resolve_name(pid: u32) -> Option<String> {
    // cmdline is NUL-separated; take argv[0]'s basename for a user-friendly
    // label. Kernel threads and zygotes have empty cmdline — fall back to
    // /proc/<pid>/comm, which is always populated.
    if let Ok(raw) = fs::read(format!("/proc/{pid}/cmdline")) {
        if let Some(end) = raw.iter().position(|&b| b == 0) {
            let argv0 = &raw[..end];
            if !argv0.is_empty() {
                let s = String::from_utf8_lossy(argv0);
                let base = s.rsplit('/').next().unwrap_or(&s);
                if !base.is_empty() {
                    return Some(base.to_string());
                }
            }
        }
    }
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim_end().to_string())
        .filter(|s| !s.is_empty())
}
