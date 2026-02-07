//! PID → executable basename, with a time-bounded cache.
//!
//! Uses `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` +
//! `QueryFullProcessImageNameW` — these work for most processes without
//! admin rights. If the lookup fails (process exited, protected, ...), we
//! cache a synthesized `"pid-NNN"` so we don't retry every tick.
//!
//! Entries expire after `ENTRY_TTL`. This matters for long-running sessions:
//! Windows recycles PIDs, so a stale "pid-1234 → chrome.exe" entry would
//! stick a wrong name on the next process that takes PID 1234.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, MAX_PATH},
    System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    },
};

use super::wide::wide_to_string;

/// How long a name can stay cached before we re-query. Long enough to amortize
/// OpenProcess over many TUI ticks, short enough that a PID recycled within
/// a minute gets re-resolved the next time we look at it.
const ENTRY_TTL: Duration = Duration::from_secs(60);

struct Entry {
    name: String,
    at: Instant,
}

static CACHE: Mutex<Option<HashMap<u32, Entry>>> = Mutex::new(None);

pub(crate) fn resolve(pid: u32) -> String {
    // Well-known: pid 0 is the idle process, pid 4 is the kernel.
    match pid {
        0 => return "System Idle".into(),
        4 => return "System".into(),
        _ => {}
    }
    let mut guard = CACHE.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    if let Some(e) = map.get(&pid) {
        if now.saturating_duration_since(e.at) < ENTRY_TTL {
            return e.name.clone();
        }
    }
    let name = query_basename(pid).unwrap_or_else(|| format!("pid-{pid}"));
    map.insert(
        pid,
        Entry {
            name: name.clone(),
            at: now,
        },
    );
    // Age out expired entries opportunistically. Cheap O(n) sweep and only
    // runs when we already hold the lock.
    map.retain(|_, e| now.saturating_duration_since(e.at) < ENTRY_TTL);
    name
}

fn query_basename(pid: u32) -> Option<String> {
    unsafe {
        let handle: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        if handle.is_invalid() {
            return None;
        }
        let mut buf: Vec<u16> = vec![0u16; MAX_PATH as usize];
        let mut size: u32 = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return None;
        }
        buf.truncate(size as usize);
        let full = wide_to_string(&buf);
        let base = full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string();
        if base.is_empty() { None } else { Some(base) }
    }
}
