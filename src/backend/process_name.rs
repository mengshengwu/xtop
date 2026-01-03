//! PID → executable basename, with an in-process cache.
//!
//! Uses `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` +
//! `QueryFullProcessImageNameW` — these work for most processes without
//! admin rights. If the lookup fails (process exited, protected, ...), we
//! cache a synthesized `"pid-NNN"` so we don't retry on every tick.

use std::collections::HashMap;
use std::sync::Mutex;

use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, MAX_PATH},
    System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    },
};

use super::wide::wide_to_string;

static CACHE: Mutex<Option<HashMap<u32, String>>> = Mutex::new(None);

pub fn resolve(pid: u32) -> String {
    // Well-known: pid 0 is the idle process, pid 4 is the kernel.
    match pid {
        0 => return "System Idle".into(),
        4 => return "System".into(),
        _ => {}
    }
    let mut guard = CACHE.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(name) = map.get(&pid) {
        return name.clone();
    }
    let name = query_basename(pid).unwrap_or_else(|| format!("pid-{pid}"));
    map.insert(pid, name.clone());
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
        let base = full
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&full)
            .to_string();
        if base.is_empty() { None } else { Some(base) }
    }
}
