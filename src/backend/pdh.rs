//! Thin PDH wrapper using wildcard counter paths.
//!
//! We rely on `PdhAddEnglishCounterW` accepting a wildcard path directly
//! (e.g. `\GPU Engine(*)\Utilization Percentage`). The query keeps a single
//! long-lived counter handle; each tick `PdhGetFormattedCounterArrayW`
//! returns a fresh list of instances with their current values. Rate
//! counters (Utilization Percentage) work because the query object keeps
//! the previous collection internally.
//!
//! Instance name parsing covers three shapes we see on Windows:
//!   1. `pid_<PID>_luid_0xH_0xL_phys_N_eng_N_engtype_<Name>` — GPU Engine
//!   2. `pid_<PID>_luid_0xH_0xL_phys_N`                     — GPU Process Memory
//!   3. `luid_0xH_0xL_phys_N`                               — GPU Adapter Memory
//!
//! The LUID key `0xH_0xL` is byte-identical to DXGI's
//! `format!("0x{HighPart:08X}_0x{LowPart:08X}", AdapterLuid)`.

use std::collections::HashMap;

use windows::{
    Win32::{
        Foundation::ERROR_SUCCESS,
        System::Performance::{
            PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
            PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
            PdhGetFormattedCounterArrayW, PdhOpenQueryW,
        },
    },
    core::PCWSTR,
};

use super::error::BackendError;
use super::wide::{to_wide, wide_ptr, wide_to_string};

fn pdh_err(status: u32, context: &str) -> BackendError {
    BackendError::Platform(format!("{context} failed: PDH 0x{status:08X}"))
}

/// PDH status code "the specified object is not on the computer".
const PDH_CSTATUS_NO_OBJECT: u32 = 0xC0000BB8;

// ---------------------------------------------------------------------------
// Instance name parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct EngineInstance {
    pub(crate) pid: Option<u32>,
    pub(crate) luid: Option<String>,
    pub(crate) engtype: Option<String>,
}

pub(crate) fn parse_engine_instance(instance: &str) -> EngineInstance {
    let mut out = EngineInstance::default();
    let mut rest = instance;
    if let Some(body) = rest.strip_prefix("pid_") {
        if let Some(end) = body.find('_') {
            if let Ok(pid) = body[..end].parse::<u32>() {
                out.pid = Some(pid);
            }
            rest = &body[end + 1..];
        }
    }
    if let Some(pos) = rest.find("luid_") {
        let body = &rest[pos + "luid_".len()..];
        let mut parts = body.splitn(3, '_');
        if let (Some(hi), Some(lo)) = (parts.next(), parts.next()) {
            if hi.starts_with("0x") && lo.starts_with("0x") {
                out.luid = Some(format!("{hi}_{lo}"));
            }
        }
    }
    if let Some(pos) = rest.find("engtype_") {
        out.engtype = Some(rest[pos + "engtype_".len()..].to_string());
    }
    out
}

// ---------------------------------------------------------------------------
// WildcardCounter — single counter handle with a wildcard instance path
// ---------------------------------------------------------------------------

/// A single PDH counter whose path is a wildcard; samples via
/// `PdhGetFormattedCounterArrayW` and returns per-instance values.
pub(crate) struct WildcardCounter {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    primed: bool,
    /// Scratch buffer reused across sample() calls, in bytes.
    buf: Vec<u8>,
}

// Raw pointers inside the handles — safe to move between threads as long as
// access is synchronized by the Arc<Mutex> the caller wraps us in.
unsafe impl Send for WildcardCounter {}

impl WildcardCounter {
    pub(crate) fn open(path: &str) -> Result<Self, BackendError> {
        let mut query = PDH_HQUERY::default();
        let rc = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if rc != ERROR_SUCCESS.0 {
            return Err(pdh_err(rc, "PdhOpenQueryW"));
        }
        let wp = to_wide(path);
        let mut h = PDH_HCOUNTER::default();
        let rc = unsafe { PdhAddEnglishCounterW(query, wide_ptr(&wp), 0, &mut h) };
        if rc == PDH_CSTATUS_NO_OBJECT {
            unsafe {
                let _ = PdhCloseQuery(query);
            }
            return Err(BackendError::NotAvailable(format!(
                "counter class not present: {path}"
            )));
        }
        if rc != ERROR_SUCCESS.0 {
            unsafe {
                let _ = PdhCloseQuery(query);
            }
            return Err(pdh_err(rc, "PdhAddEnglishCounterW"));
        }
        Ok(Self {
            query,
            counter: h,
            primed: false,
            buf: Vec::new(),
        })
    }

    /// Collects the query once; the first call also primes so that rate
    /// counters have two samples before being formatted.
    pub(crate) fn sample(&mut self) -> Result<Vec<(String, f64)>, BackendError> {
        let rc = unsafe { PdhCollectQueryData(self.query) };
        if rc != ERROR_SUCCESS.0 {
            return Err(pdh_err(rc, "PdhCollectQueryData"));
        }
        if !self.primed {
            // Single-threaded prime: collect once more so rate counters
            // have two data points. 100 ms is enough for GPU engine
            // counters; shorter values risk returning PDH_INVALID_DATA.
            std::thread::sleep(std::time::Duration::from_millis(100));
            let rc = unsafe { PdhCollectQueryData(self.query) };
            if rc != ERROR_SUCCESS.0 {
                return Err(pdh_err(rc, "PdhCollectQueryData(prime)"));
            }
            self.primed = true;
        }

        // Two-call pattern: first sizes the buffer (must pass size=0 and
        // buffer=None to get PDH_MORE_DATA with the required size), second
        // fills it.
        let mut buf_size: u32 = 0;
        let mut item_count: u32 = 0;
        let rc = unsafe {
            PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                None,
            )
        };
        if rc == ERROR_SUCCESS.0 && buf_size == 0 {
            return Ok(Vec::new());
        }
        if rc != PDH_MORE_DATA {
            return Err(pdh_err(rc, "PdhGetFormattedCounterArrayW(size)"));
        }
        if buf_size as usize > self.buf.len() {
            self.buf.resize(buf_size as usize, 0);
        }
        let rc = unsafe {
            PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                Some(self.buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W),
            )
        };
        if rc != ERROR_SUCCESS.0 {
            return Err(pdh_err(rc, "PdhGetFormattedCounterArrayW(data)"));
        }

        let items = unsafe {
            std::slice::from_raw_parts(
                self.buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
                item_count as usize,
            )
        };
        let mut out = Vec::with_capacity(item_count as usize);
        for item in items {
            let name = unsafe { wstr_to_string(item.szName.0) };
            let v = unsafe { item.FmtValue.Anonymous.doubleValue };
            out.push((name, v));
        }
        Ok(out)
    }
}

impl Drop for WildcardCounter {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

/// Read a null-terminated UTF-16 string from a raw pointer. Safety: caller
/// guarantees the pointer is non-null and terminated.
unsafe fn wstr_to_string(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(p, len);
        wide_to_string(slice)
    }
}

// ---------------------------------------------------------------------------
// Convenience wrappers tailored to the three counter classes we use
// ---------------------------------------------------------------------------

/// `\GPU Engine(*)\Utilization Percentage`
pub(crate) struct EngineUtilQuery(pub(crate) WildcardCounter);

impl EngineUtilQuery {
    pub(crate) fn open() -> Result<Self, BackendError> {
        Ok(Self(WildcardCounter::open(
            r"\GPU Engine(*)\Utilization Percentage",
        )?))
    }

    pub(crate) fn sample(&mut self) -> Result<Vec<(EngineInstance, f64)>, BackendError> {
        let rows = self.0.sample()?;
        Ok(rows
            .into_iter()
            .map(|(name, v)| (parse_engine_instance(&name), v))
            .collect())
    }
}

/// `\GPU Adapter Memory(*)` — system-wide, keyed by LUID.
pub(crate) struct AdapterMemoryQuery {
    shared: WildcardCounter,
    dedicated: WildcardCounter,
}

impl AdapterMemoryQuery {
    pub(crate) fn open() -> Result<Self, BackendError> {
        Ok(Self {
            shared: WildcardCounter::open(r"\GPU Adapter Memory(*)\Shared Usage")?,
            dedicated: WildcardCounter::open(r"\GPU Adapter Memory(*)\Dedicated Usage")?,
        })
    }

    /// Returns LUID -> (shared_bytes, dedicated_bytes).
    pub(crate) fn sample(&mut self) -> Result<HashMap<String, (u64, u64)>, BackendError> {
        let s = self.shared.sample()?;
        let d = self.dedicated.sample()?;
        let mut out: HashMap<String, (u64, u64)> = HashMap::new();
        for (name, v) in s {
            if let Some(luid) = luid_from_instance(&name) {
                out.entry(luid).or_default().0 = v.max(0.0) as u64;
            }
        }
        for (name, v) in d {
            if let Some(luid) = luid_from_instance(&name) {
                out.entry(luid).or_default().1 = v.max(0.0) as u64;
            }
        }
        Ok(out)
    }
}

/// `\GPU Process Memory(*)` — per-process, keyed by (pid, LUID).
pub(crate) struct ProcessMemoryQuery {
    shared: WildcardCounter,
    dedicated: WildcardCounter,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ProcessMemSample {
    pub(crate) shared: u64,
    pub(crate) dedicated: u64,
}

impl ProcessMemoryQuery {
    pub(crate) fn open() -> Result<Self, BackendError> {
        Ok(Self {
            shared: WildcardCounter::open(r"\GPU Process Memory(*)\Shared Usage")?,
            dedicated: WildcardCounter::open(r"\GPU Process Memory(*)\Dedicated Usage")?,
        })
    }

    pub(crate) fn sample(
        &mut self,
    ) -> Result<HashMap<(u32, String), ProcessMemSample>, BackendError> {
        let s = self.shared.sample()?;
        let d = self.dedicated.sample()?;
        let mut out: HashMap<(u32, String), ProcessMemSample> = HashMap::new();
        for (name, v) in s {
            if let Some(key) = pid_luid_from_instance(&name) {
                out.entry(key).or_default().shared = v.max(0.0) as u64;
            }
        }
        for (name, v) in d {
            if let Some(key) = pid_luid_from_instance(&name) {
                out.entry(key).or_default().dedicated = v.max(0.0) as u64;
            }
        }
        Ok(out)
    }
}

/// `\Processor Information(*)\% Processor Time` — per-logical-core CPU usage.
///
/// PDH instance names look like `"0,0"` / `"0,1"` / ... / `"_Total"` and
/// one `"<NUMA node>,_Total"` per group. We expose the raw (name, value)
/// rows and leave classification to the caller.
pub(crate) struct CpuQuery(pub(crate) WildcardCounter);

impl CpuQuery {
    pub(crate) fn open() -> Result<Self, BackendError> {
        Ok(Self(WildcardCounter::open(
            r"\Processor Information(*)\% Processor Time",
        )?))
    }

    pub(crate) fn sample(&mut self) -> Result<Vec<(String, f64)>, BackendError> {
        self.0.sample()
    }
}

fn luid_from_instance(name: &str) -> Option<String> {
    parse_engine_instance(name).luid
}

fn pid_luid_from_instance(name: &str) -> Option<(u32, String)> {
    let i = parse_engine_instance(name);
    Some((i.pid?, i.luid?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_engine() {
        let i = parse_engine_instance(
            "pid_1234_luid_0x00000000_0x0000F15B_phys_0_eng_4_engtype_Compute",
        );
        assert_eq!(i.pid, Some(1234));
        assert_eq!(i.luid.as_deref(), Some("0x00000000_0x0000F15B"));
        assert_eq!(i.engtype.as_deref(), Some("Compute"));
    }

    #[test]
    fn parses_adapter_memory() {
        let i = parse_engine_instance("luid_0x00000000_0x0000FCEB_phys_0");
        assert_eq!(i.pid, None);
        assert_eq!(i.luid.as_deref(), Some("0x00000000_0x0000FCEB"));
    }

    #[test]
    fn parses_process_memory() {
        let i = parse_engine_instance("pid_5678_luid_0x00000000_0x0000F15B_phys_0");
        assert_eq!(i.pid, Some(5678));
        assert_eq!(i.luid.as_deref(), Some("0x00000000_0x0000F15B"));
    }
}
