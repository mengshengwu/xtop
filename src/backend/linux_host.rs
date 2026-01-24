//! Linux host counters: RAM/Swap totals from /proc/meminfo, plus a /proc/stat
//! CPU sampler (total + per-core ticks) that mirrors the shape of the Windows
//! PDH CpuQuery result the TUI already understands.

use std::fs;

#[derive(Default, Clone, Copy, Debug)]
pub struct HostMem {
    pub ram_used: u64,
    pub ram_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
}

pub fn sample_mem() -> Option<HostMem> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    let mut swap_total_kb = 0u64;
    let mut swap_free_kb = 0u64;
    for line in text.lines() {
        let (key, rest) = match line.split_once(':') {
            Some(x) => x,
            None => continue,
        };
        let val = rest
            .trim()
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        match key {
            "MemTotal" => total_kb = val,
            "MemAvailable" => avail_kb = val,
            "SwapTotal" => swap_total_kb = val,
            "SwapFree" => swap_free_kb = val,
            _ => {}
        }
    }
    if total_kb == 0 {
        return None;
    }
    Some(HostMem {
        ram_used: (total_kb - avail_kb.min(total_kb)) * 1024,
        ram_total: total_kb * 1024,
        swap_used: (swap_total_kb - swap_free_kb.min(swap_total_kb)) * 1024,
        swap_total: swap_total_kb * 1024,
    })
}

// --- /proc/stat CPU sampler -------------------------------------------------
//
// `cat /proc/stat` lines:
//   cpu  user nice system idle iowait irq softirq steal guest guest_nice
//   cpu0 ...
// Util% per interval = 1 - (idle_delta + iowait_delta) / total_delta.

#[derive(Default, Clone, Copy)]
struct Ticks {
    total: u64,
    idle: u64,
}

pub struct CpuSampler {
    total_prev: Ticks,
    per_core_prev: Vec<Ticks>,
    last: (f32, Vec<f32>),
}

impl CpuSampler {
    pub fn new() -> Self {
        let mut s = Self {
            total_prev: Ticks::default(),
            per_core_prev: Vec::new(),
            last: (0.0, Vec::new()),
        };
        // Prime with a first read so the next `sample()` has a baseline.
        let _ = s.sample();
        s
    }

    /// Returns (total%, per-core%). Both are 0..=100.
    pub fn sample(&mut self) -> (f32, Vec<f32>) {
        let text = match fs::read_to_string("/proc/stat") {
            Ok(s) => s,
            Err(_) => return self.last.clone(),
        };

        let mut total_now = Ticks::default();
        let mut cores_now: Vec<Ticks> = Vec::new();
        for line in text.lines() {
            if !line.starts_with("cpu") {
                break;
            }
            let mut it = line.split_whitespace();
            let label = match it.next() {
                Some(s) => s,
                None => continue,
            };
            let nums: Vec<u64> = it.filter_map(|s| s.parse::<u64>().ok()).collect();
            if nums.len() < 4 {
                continue;
            }
            // user(0) nice(1) system(2) idle(3) iowait(4) irq(5) softirq(6) steal(7) ...
            let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
            let total: u64 = nums.iter().sum();
            let t = Ticks { total, idle };
            if label == "cpu" {
                total_now = t;
            } else {
                cores_now.push(t);
            }
        }

        let total_pct = pct(&self.total_prev, &total_now);
        if self.per_core_prev.len() != cores_now.len() {
            self.per_core_prev = vec![Ticks::default(); cores_now.len()];
        }
        let cores_pct: Vec<f32> = self
            .per_core_prev
            .iter()
            .zip(cores_now.iter())
            .map(|(p, n)| pct(p, n))
            .collect();

        self.total_prev = total_now;
        self.per_core_prev = cores_now;
        self.last = (total_pct, cores_pct.clone());
        (total_pct, cores_pct)
    }
}

fn pct(prev: &Ticks, now: &Ticks) -> f32 {
    let dt = now.total.saturating_sub(prev.total);
    let di = now.idle.saturating_sub(prev.idle);
    if dt == 0 {
        return 0.0;
    }
    let busy = dt.saturating_sub(di);
    ((busy as f64 / dt as f64) * 100.0).clamp(0.0, 100.0) as f32
}
