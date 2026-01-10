//! Host-side per-process CPU% + working-set sampling.
//!
//! Uses `GetProcessTimes` for CPU (kernel+user 100ns ticks, deltas between
//! refreshes) and `GetProcessMemoryInfo` for the resident working set. CPU%
//! is normalized to 0..=100 across all logical cores, matching Task
//! Manager's "Processes" view.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::GetSystemInfo;
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

struct Prev {
    at: Instant,
    cpu_100ns: u64,
}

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

/// Sample CPU% + working set for `pids`. Evicts cache entries that aren't in
/// `pids`, so callers should pass every live pid they care about each tick.
pub fn sample_batch(pids: &[u32]) -> HashMap<u32, HostSample> {
    let mut guard = STATE.lock().unwrap();
    let state = guard.get_or_insert_with(State::new);

    let now = Instant::now();
    let mut out = HashMap::with_capacity(pids.len());

    for &pid in pids {
        let sample = measure(pid, state, now);
        out.insert(pid, sample);
    }

    // Drop prev entries for pids we didn't touch this round.
    let alive: std::collections::HashSet<u32> = pids.iter().copied().collect();
    state.prev.retain(|pid, _| alive.contains(pid));

    out
}

fn measure(pid: u32, state: &mut State, now: Instant) -> HostSample {
    // pid 0 / 4 can't be opened for times; skip without churning.
    if pid == 0 || pid == 4 {
        return HostSample::default();
    }
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
    };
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
