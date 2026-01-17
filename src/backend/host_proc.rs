//! Host-side per-process CPU% + working-set sampling.
//!
//! Uses `GetProcessTimes` for CPU (kernel+user 100ns ticks, deltas between
//! refreshes) and `GetProcessMemoryInfo` for the resident working set. CPU%
//! is normalized to 0..=100 across all logical cores, matching Task
//! Manager's "Processes" view.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::GetSystemInfo;
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

struct Prev {
    at: Instant,
    cpu_100ns: u64,
}

/// Entries older than this are evicted each tick. Must be longer than the
/// longest plausible sampling interval so normal cadences never lose prev.
const PREV_TTL: Duration = Duration::from_secs(30);

static STATE: Mutex<Option<State>> = Mutex::new(None);

struct State {
    prev: HashMap<u32, Prev>,
    logical_cores: f64,
}

impl State {
    fn new() -> Self {
        let mut info = unsafe { std::mem::zeroed() };
        unsafe { GetSystemInfo(&mut info) };
        let cores = info.dwNumberOfProcessors.max(1) as f64;
        Self {
            prev: HashMap::new(),
            logical_cores: cores,
        }
    }
}

#[derive(Default, Clone, Copy)]
pub struct HostSample {
    pub cpu_pct: Option<f32>,
    pub host_mem_bytes: Option<u64>,
}

/// Sample CPU% + working set for `pids`. The prev cache is shared across
/// all callers (GPU + NPU device both call this each tick with disjoint pid
/// sets), so we must NOT evict based on "pids we didn't touch this round" —
/// that would wipe GPU's prev when NPU samples and vice versa, and CPU%
/// would be stuck at None forever. Instead we age out entries by timestamp.
pub fn sample_batch(pids: &[u32]) -> HashMap<u32, HostSample> {
    let mut guard = STATE.lock().unwrap();
    let state = guard.get_or_insert_with(State::new);

    let now = Instant::now();
    let mut out = HashMap::with_capacity(pids.len());

    for &pid in pids {
        let sample = measure(pid, state, now);
        out.insert(pid, sample);
    }

    // Age-based eviction: drop any pid whose last update is stale. Dead pids
    // get cleaned up naturally once they stop being sampled.
    state
        .prev
        .retain(|_, prev| now.saturating_duration_since(prev.at) < PREV_TTL);

    out
}

fn measure(pid: u32, state: &mut State, now: Instant) -> HostSample {
    // pid 0 / 4 can't be opened for times; skip without churning.
    if pid == 0 || pid == 4 {
        return HostSample::default();
    }
    // PROCESS_QUERY_LIMITED_INFORMATION alone is enough for both
    // GetProcessTimes and (Win8.1+) GetProcessMemoryInfo. Keeping the
    // permissions tight lets us open more of the protected system
    // processes without needing admin.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) };
    let handle: HANDLE = match handle {
        Ok(h) if !h.is_invalid() => h,
        _ => return HostSample::default(),
    };

    let mut sample = HostSample::default();

    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let times_ok = unsafe {
        GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user).is_ok()
    };
    if times_ok {
        let cpu_100ns = ft_to_u64(&kernel) + ft_to_u64(&user);
        if let Some(prev) = state.prev.get(&pid) {
            let elapsed = now.saturating_duration_since(prev.at).as_secs_f64();
            if elapsed > 0.0 {
                let delta = cpu_100ns.saturating_sub(prev.cpu_100ns) as f64;
                // 1 tick = 100ns = 1e-7s. Normalize across all logical cores.
                let pct = (delta * 1e-7) / elapsed / state.logical_cores * 100.0;
                sample.cpu_pct = Some(pct.clamp(0.0, 100.0) as f32);
            }
        }
        state.prev.insert(pid, Prev { at: now, cpu_100ns });
    }

    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mem_ok = unsafe { GetProcessMemoryInfo(handle, &mut counters, size).is_ok() };
    if mem_ok {
        sample.host_mem_bytes = Some(counters.WorkingSetSize as u64);
    }

    unsafe {
        let _ = CloseHandle(handle);
    }
    sample
}

fn ft_to_u64(ft: &FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}
