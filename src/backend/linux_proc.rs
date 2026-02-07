//! Linux per-process sampler: CPU% + RSS + command name via /proc.
//!
//! Parallel to the Windows `host_proc` module. CPU% is computed from
//! `(utime+stime)` deltas in clock ticks, normalized across all logical
//! cores to 0..=100 to match Task Manager / `top`'s "Irix off" view.
//!
//! Sampled values are cached in a shared STATE so one sample per tick feeds
//! every device's refresh, and stale entries age out by timestamp.

use std::collections::HashMap;
use std::fs;
use std::sync::Mutex;
use std::time::{Duration, Instant};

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
        let clk = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64;
        let cores = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as f64;
        Self {
            prev: HashMap::new(),
            clk_tck: clk,
            page_size: page,
            logical_cores: cores,
        }
    }
}

#[derive(Default, Clone)]
pub(crate) struct HostSample {
    pub(crate) cpu_pct: Option<f32>,
    pub(crate) host_mem_bytes: Option<u64>,
    pub(crate) name: Option<String>,
}

pub(crate) fn sample_batch(pids: &[u32]) -> HashMap<u32, HostSample> {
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

    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s,
        Err(_) => return s,
    };
    let parsed = match parse_pid_stat(&stat) {
        Some(p) => p,
        None => return s,
    };

    if let Some(prev) = state.prev.get(&pid) {
        let elapsed = now.saturating_duration_since(prev.at).as_secs_f64();
        if elapsed > 0.0 {
            let delta = parsed.cpu_ticks.saturating_sub(prev.cpu_ticks) as f64;
            let secs = delta / state.clk_tck;
            let pct = secs / elapsed / state.logical_cores * 100.0;
            s.cpu_pct = Some(pct.clamp(0.0, 100.0) as f32);
        }
    }
    state.prev.insert(
        pid,
        Prev {
            at: now,
            cpu_ticks: parsed.cpu_ticks,
        },
    );

    s.host_mem_bytes = Some(parsed.rss_pages * state.page_size);
    s.name = resolve_name(pid);
    s
}

struct PidStat {
    cpu_ticks: u64,
    rss_pages: u64,
}

/// Parse the relevant fields out of `/proc/<pid>/stat`.
///
/// Format is `pid (comm) state ppid ...`. comm may itself contain spaces and
/// parens, so we split everything after the last ')'. Per `man 5 proc`:
///   fields[0] = state, [11] = utime, [12] = stime, [21] = rss (in pages).
fn parse_pid_stat(text: &str) -> Option<PidStat> {
    let close = text.rfind(')')?;
    let rest = &text[close + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if fields.len() < 22 {
        return None;
    }
    let utime: u64 = fields[11].parse().ok()?;
    let stime: u64 = fields[12].parse().ok()?;
    let rss_pages: u64 = fields[21].parse().ok()?;
    Some(PidStat {
        cpu_ticks: utime + stime,
        rss_pages,
    })
}

/// Scan `/proc/*/fd` for processes holding any of the given device nodes
/// open. Used as a fallback GPU-process list when NVML's process API is
/// blind — notably on WSL2, where NVML always returns empty but every CUDA
/// client still has `/dev/dxg` open.
pub(crate) fn pids_with_dev_open(dev_paths: &[&str]) -> Vec<u32> {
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
    // Kernel threads and zygotes have empty cmdline; fall back to comm.
    if let Ok(raw) = fs::read(format!("/proc/{pid}/cmdline"))
        && let Some(name) = basename_of_cmdline(&raw)
    {
        return Some(name);
    }
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim_end().to_string())
        .filter(|s| !s.is_empty())
}

/// argv[0] basename from a NUL-separated `/proc/<pid>/cmdline` blob.
/// Returns `None` for empty cmdline (kernel threads).
fn basename_of_cmdline(raw: &[u8]) -> Option<String> {
    let end = raw.iter().position(|&b| b == 0)?;
    let argv0 = &raw[..end];
    if argv0.is_empty() {
        return None;
    }
    let s = String::from_utf8_lossy(argv0);
    let base = s.rsplit('/').next().unwrap_or(&s);
    if base.is_empty() {
        None
    } else {
        Some(base.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_typical_pid_stat() {
        // Fields pulled from a real /proc/self/stat; truncated at field 24.
        let text = "1234 (bash) S 1 1234 1234 34816 1234 4194304 500 100 0 0 \
                    11 22 0 0 20 0 1 0 99999 12345678 4096 \
                    18446744073709551615 1 1 0 0";
        let p = parse_pid_stat(text).expect("should parse");
        // utime=11, stime=22 → cpu_ticks=33; rss (field 21, 0-indexed after comm) = 4096
        assert_eq!(p.cpu_ticks, 33);
        assert_eq!(p.rss_pages, 4096);
    }

    #[test]
    fn handles_comm_with_spaces_and_parens() {
        // comm = "weird ) name" — rfind(')') must pick the *last* one.
        let text = "42 (weird ) name) S 1 42 42 0 -1 0 0 0 0 0 \
                    7 3 0 0 20 0 1 0 0 999 555 \
                    0 0 0 0 0 0";
        let p = parse_pid_stat(text).expect("should parse past last ')'");
        assert_eq!(p.cpu_ticks, 10);
        assert_eq!(p.rss_pages, 555);
    }

    #[test]
    fn truncated_stat_returns_none() {
        assert!(parse_pid_stat("1 (short) R 1 1 1 1 1").is_none());
        assert!(parse_pid_stat("no parens at all").is_none());
    }

    #[test]
    fn basename_strips_path() {
        // argv[0] = "/usr/bin/python3", then NUL, then args…
        let raw = b"/usr/bin/python3\0-c\0print(1)\0";
        assert_eq!(basename_of_cmdline(raw).as_deref(), Some("python3"));
    }

    #[test]
    fn basename_plain_name() {
        let raw = b"xtop\0--once\0";
        assert_eq!(basename_of_cmdline(raw).as_deref(), Some("xtop"));
    }

    #[test]
    fn basename_empty_cmdline_is_none() {
        assert_eq!(basename_of_cmdline(b""), None);
        assert_eq!(basename_of_cmdline(b"\0"), None);
    }
}
