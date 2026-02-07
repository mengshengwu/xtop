//! Linux host counters: RAM/Swap totals from /proc/meminfo, plus a /proc/stat
//! CPU sampler (total + per-core ticks) that mirrors the shape of the Windows
//! PDH CpuQuery result the TUI already understands.

use std::fs;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HostMem {
    pub(crate) ram_used: u64,
    pub(crate) ram_total: u64,
    pub(crate) swap_used: u64,
    pub(crate) swap_total: u64,
}

pub(crate) fn sample_mem() -> Option<HostMem> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    parse_meminfo(&text)
}

fn parse_meminfo(text: &str) -> Option<HostMem> {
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

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Ticks {
    total: u64,
    idle: u64,
}

pub(crate) struct CpuSampler {
    total_prev: Ticks,
    per_core_prev: Vec<Ticks>,
    last: (f32, Vec<f32>),
}

impl CpuSampler {
    pub(crate) fn new() -> Self {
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
    pub(crate) fn sample(&mut self) -> (f32, Vec<f32>) {
        let text = match fs::read_to_string("/proc/stat") {
            Ok(s) => s,
            Err(_) => return self.last.clone(),
        };
        let (total_now, cores_now) = parse_proc_stat(&text);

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

fn parse_proc_stat(text: &str) -> (Ticks, Vec<Ticks>) {
    let mut total = Ticks::default();
    let mut cores: Vec<Ticks> = Vec::new();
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
        let t = Ticks {
            total: nums.iter().sum(),
            idle,
        };
        if label == "cpu" {
            total = t;
        } else {
            cores.push(t);
        }
    }
    (total, cores)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_meminfo() {
        let text = "\
MemTotal:       16000000 kB
MemFree:         4000000 kB
MemAvailable:    6000000 kB
SwapTotal:       2000000 kB
SwapFree:         500000 kB
";
        let m = parse_meminfo(text).unwrap();
        assert_eq!(m.ram_total, 16_000_000 * 1024);
        // used = total - available
        assert_eq!(m.ram_used, (16_000_000 - 6_000_000) * 1024);
        assert_eq!(m.swap_total, 2_000_000 * 1024);
        assert_eq!(m.swap_used, (2_000_000 - 500_000) * 1024);
    }

    #[test]
    fn meminfo_missing_total_is_none() {
        assert!(parse_meminfo("").is_none());
        assert!(parse_meminfo("Buffers: 1024 kB\n").is_none());
    }

    #[test]
    fn meminfo_clamps_avail_above_total() {
        // Shouldn't underflow when MemAvailable > MemTotal (rare, but seen
        // briefly during boot on some kernels).
        let text = "MemTotal: 1000 kB\nMemAvailable: 9999 kB\n";
        let m = parse_meminfo(text).unwrap();
        assert_eq!(m.ram_used, 0);
        assert_eq!(m.ram_total, 1000 * 1024);
    }

    #[test]
    fn parses_proc_stat() {
        let text = "\
cpu  100 0 50 800 50 0 0 0 0 0
cpu0 40 0 20 300 20 0 0 0 0 0
cpu1 60 0 30 500 30 0 0 0 0 0
intr 12345
";
        let (total, cores) = parse_proc_stat(text);
        // total.total = 100+0+50+800+50 = 1000; idle = 800+50 = 850
        assert_eq!(total.total, 1000);
        assert_eq!(total.idle, 850);
        assert_eq!(cores.len(), 2);
        assert_eq!(cores[0].total, 380);
        assert_eq!(cores[0].idle, 320);
        assert_eq!(cores[1].total, 620);
        assert_eq!(cores[1].idle, 530);
    }

    #[test]
    fn cpu_pct_busy_fraction() {
        let prev = Ticks {
            total: 1000,
            idle: 800,
        };
        let now = Ticks {
            total: 2000,
            idle: 1500,
        };
        // dt=1000, di=700, busy=300 -> 30%
        let p = pct(&prev, &now);
        assert!((p - 30.0).abs() < 0.001);
    }

    #[test]
    fn cpu_pct_zero_elapsed_returns_zero() {
        let t = Ticks {
            total: 1000,
            idle: 800,
        };
        assert_eq!(pct(&t, &t), 0.0);
    }
}
