//! PDH wrapper focused on `\GPU Engine(*)\...` and `\NPU Engine(*)\...` counters.
//!
//! PDH instance strings look like:
//!   pid_<PID>_luid_0xHHHHHHHH_0xHHHHHHHH_phys_<n>_eng_<n>_engtype_<Name>
//! and the LUID substring is byte-identical to DXGI's `AdapterLuid` formatted
//! `0x{HighPart:08X}_0x{LowPart:08X}` — that is our join key.

use std::{thread, time::Duration};

use windows::{
    Win32::{
        Foundation::ERROR_SUCCESS,
        System::Performance::{
            PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
            PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhExpandWildCardPathW,
            PdhGetFormattedCounterValue, PdhOpenQueryW,
        },
    },
    core::{PCWSTR, PWSTR},
};

use super::error::BackendError;
use super::wide::{split_multi_sz, to_wide, wide_ptr};

#[derive(Debug, Clone)]
pub struct EnginePath {
    pub luid_hex: Option<String>,
    pub engtype: Option<String>,
}

fn pdh_err(status: u32, context: &str) -> BackendError {
    BackendError::Platform(format!("{context} failed: PDH 0x{status:08X}"))
}

fn extract_instance(full_path: &str) -> String {
    if let (Some(l), Some(r)) = (full_path.find('('), full_path.rfind(')')) {
        if r > l {
            return full_path[l + 1..r].to_string();
        }
    }
    String::new()
}

fn parse_instance(instance: &str) -> (Option<String>, Option<String>) {
    let mut luid = None;
    let mut eng = None;
    if let Some(pos) = instance.find("luid_") {
        let rest = &instance[pos + "luid_".len()..];
        let mut parts = rest.splitn(3, '_');
        if let (Some(hi), Some(lo)) = (parts.next(), parts.next()) {
            if hi.starts_with("0x") && lo.starts_with("0x") {
                luid = Some(format!("{hi}_{lo}"));
            }
        }
    }
    if let Some(pos) = instance.find("engtype_") {
        eng = Some(instance[pos + "engtype_".len()..].to_string());
    }
    (luid, eng)
}

/// PDH status code meaning "the specified object is not on the computer".
/// Raised when a counter class (e.g. NPU Engine) does not exist at all.
const PDH_CSTATUS_NO_OBJECT: u32 = 0xC0000BB8;

pub fn expand_wildcard(pattern: &str) -> Result<Vec<String>, BackendError> {
    let wpat = to_wide(pattern);
    let mut needed: u32 = 0;
    let status =
        unsafe { PdhExpandWildCardPathW(PCWSTR::null(), wide_ptr(&wpat), None, &mut needed, 0) };
    if status == PDH_CSTATUS_NO_OBJECT {
        return Ok(Vec::new());
    }
    if status != PDH_MORE_DATA && status != ERROR_SUCCESS.0 {
        return Err(pdh_err(status, "PdhExpandWildCardPathW(size)"));
    }
    if needed == 0 {
        return Ok(Vec::new());
    }
    let mut buf: Vec<u16> = vec![0u16; needed as usize];
    let status = unsafe {
        PdhExpandWildCardPathW(
            PCWSTR::null(),
            wide_ptr(&wpat),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut needed,
            0,
        )
    };
    if status != ERROR_SUCCESS.0 {
        return Err(pdh_err(status, "PdhExpandWildCardPathW(data)"));
    }
    Ok(split_multi_sz(&buf))
}

/// A persistent query keeps counters primed so successive `sample()` calls
/// return proper rate-counter deltas without re-expanding the wildcard.
pub struct EngineQuery {
    query: PDH_HQUERY,
    counters: Vec<(EnginePath, PDH_HCOUNTER)>,
    primed: bool,
}

// PDH query/counter handles are `*mut c_void`, so not Send by default. PDH is
// documented as thread-safe, and we never share a handle across threads
// without the wrapping Mutex, so moving between threads is fine.
unsafe impl Send for EngineQuery {}

impl EngineQuery {
    pub fn open(pattern: &str) -> Result<Self, BackendError> {
        let paths = expand_wildcard(pattern)?;
        if paths.is_empty() {
            return Err(BackendError::NotAvailable(format!(
                "no counters matched pattern {pattern}"
            )));
        }
        let mut query = PDH_HQUERY::default();
        let rc = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if rc != ERROR_SUCCESS.0 {
            return Err(pdh_err(rc, "PdhOpenQueryW"));
        }
        let mut counters = Vec::with_capacity(paths.len());
        for p in paths {
            let wp = to_wide(&p);
            let mut h = PDH_HCOUNTER::default();
            let rc = unsafe { PdhAddEnglishCounterW(query, wide_ptr(&wp), 0, &mut h) };
            if rc != ERROR_SUCCESS.0 {
                continue;
            }
            let instance = extract_instance(&p);
            let (luid_hex, engtype) = parse_instance(&instance);
            let _ = p;
            counters.push((EnginePath { luid_hex, engtype }, h));
        }
        if counters.is_empty() {
            unsafe {
                let _ = PdhCloseQuery(query);
            }
            return Err(BackendError::NotAvailable(
                "no counters could be added".into(),
            ));
        }
        Ok(Self {
            query,
            counters,
            primed: false,
        })
    }

    /// Map LUID → set of distinct engine-type strings observed.
    pub fn engine_types_by_luid(
        &self,
    ) -> std::collections::HashMap<String, std::collections::HashSet<String>> {
        let mut m: std::collections::HashMap<String, std::collections::HashSet<String>> =
            std::collections::HashMap::new();
        for (meta, _) in &self.counters {
            if let (Some(luid), Some(eng)) = (meta.luid_hex.clone(), meta.engtype.clone()) {
                m.entry(luid).or_default().insert(eng);
            }
        }
        m
    }

    /// Reads all counters. On first call, primes the query with a second
    /// collection ~100 ms apart (rate counters need two samples). On later
    /// calls, a single CollectQueryData is enough because the previous
    /// sample is already in PDH's buffer.
    pub fn sample(&mut self) -> Result<Vec<(EnginePath, f64)>, BackendError> {
        let rc = unsafe { PdhCollectQueryData(self.query) };
        if rc != ERROR_SUCCESS.0 {
            return Err(pdh_err(rc, "PdhCollectQueryData"));
        }
        if !self.primed {
            thread::sleep(Duration::from_millis(100));
            let rc = unsafe { PdhCollectQueryData(self.query) };
            if rc != ERROR_SUCCESS.0 {
                return Err(pdh_err(rc, "PdhCollectQueryData(prime)"));
            }
            self.primed = true;
        }

        let mut out = Vec::with_capacity(self.counters.len());
        for (meta, h) in &self.counters {
            let mut val = PDH_FMT_COUNTERVALUE::default();
            let rc =
                unsafe { PdhGetFormattedCounterValue(*h, PDH_FMT_DOUBLE, None, &mut val) };
            if rc != ERROR_SUCCESS.0 {
                continue;
            }
            let v = unsafe { val.Anonymous.doubleValue };
            out.push((meta.clone(), v));
        }
        Ok(out)
    }
}

impl Drop for EngineQuery {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

/// `\GPU Adapter Memory(*)` has instances of the form
/// `luid_0xHHHHHHHH_0xHHHHHHHH_phys_N` (no pid, shared across all processes
/// on that adapter — i.e. the system-wide total that Task Manager shows).
pub fn parse_adapter_memory_instance(instance: &str) -> Option<String> {
    let pos = instance.find("luid_")?;
    let rest = &instance[pos + "luid_".len()..];
    let mut parts = rest.splitn(3, '_');
    let hi = parts.next()?;
    let lo = parts.next()?;
    if hi.starts_with("0x") && lo.starts_with("0x") {
        Some(format!("{hi}_{lo}"))
    } else {
        None
    }
}

pub struct AdapterMemoryQuery {
    query: PDH_HQUERY,
    /// For each adapter LUID, (shared_counter, dedicated_counter).
    counters: Vec<(String, PDH_HCOUNTER, PDH_HCOUNTER)>,
}

unsafe impl Send for AdapterMemoryQuery {}

impl AdapterMemoryQuery {
    pub fn open() -> Result<Self, BackendError> {
        let shared_paths = expand_wildcard(r"\GPU Adapter Memory(*)\Shared Usage")?;
        let dedicated_paths = expand_wildcard(r"\GPU Adapter Memory(*)\Dedicated Usage")?;
        if shared_paths.is_empty() && dedicated_paths.is_empty() {
            return Err(BackendError::NotAvailable(
                "GPU Adapter Memory counters unavailable".into(),
            ));
        }

        let mut query = PDH_HQUERY::default();
        let rc = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if rc != ERROR_SUCCESS.0 {
            return Err(pdh_err(rc, "PdhOpenQueryW(AdapterMemory)"));
        }

        let mut by_luid: std::collections::HashMap<String, (Option<PDH_HCOUNTER>, Option<PDH_HCOUNTER>)> =
            std::collections::HashMap::new();

        let add = |query: PDH_HQUERY, p: &str| -> Option<PDH_HCOUNTER> {
            let wp = to_wide(p);
            let mut h = PDH_HCOUNTER::default();
            let rc = unsafe { PdhAddEnglishCounterW(query, wide_ptr(&wp), 0, &mut h) };
            if rc == ERROR_SUCCESS.0 { Some(h) } else { None }
        };

        for p in shared_paths {
            let inst = extract_instance(&p);
            if let Some(luid) = parse_adapter_memory_instance(&inst) {
                if let Some(h) = add(query, &p) {
                    by_luid.entry(luid).or_default().0 = Some(h);
                }
            }
        }
        for p in dedicated_paths {
            let inst = extract_instance(&p);
            if let Some(luid) = parse_adapter_memory_instance(&inst) {
                if let Some(h) = add(query, &p) {
                    by_luid.entry(luid).or_default().1 = Some(h);
                }
            }
        }

        let counters: Vec<(String, PDH_HCOUNTER, PDH_HCOUNTER)> = by_luid
            .into_iter()
            .filter_map(|(luid, (s, d))| match (s, d) {
                (Some(s), Some(d)) => Some((luid, s, d)),
                _ => None,
            })
            .collect();

        if counters.is_empty() {
            unsafe {
                let _ = PdhCloseQuery(query);
            }
            return Err(BackendError::NotAvailable(
                "no adapter memory counters could be paired".into(),
            ));
        }
        // Prime once — these are raw counters so one collection is enough,
        // but calling twice never hurts.
        unsafe {
            let _ = PdhCollectQueryData(query);
        }
        Ok(Self { query, counters })
    }

    /// Returns a map LUID → (shared_bytes, dedicated_bytes).
    pub fn sample(&mut self) -> Result<std::collections::HashMap<String, (u64, u64)>, BackendError> {
        let rc = unsafe { PdhCollectQueryData(self.query) };
        if rc != ERROR_SUCCESS.0 {
            return Err(pdh_err(rc, "PdhCollectQueryData(AdapterMemory)"));
        }
        let mut out = std::collections::HashMap::new();
        let read = |h: PDH_HCOUNTER| -> u64 {
            let mut val = PDH_FMT_COUNTERVALUE::default();
            let rc = unsafe {
                PdhGetFormattedCounterValue(h, PDH_FMT_DOUBLE, None, &mut val)
            };
            if rc != ERROR_SUCCESS.0 {
                return 0;
            }
            unsafe { val.Anonymous.doubleValue.max(0.0) as u64 }
        };
        for (luid, s, d) in &self.counters {
            out.insert(luid.clone(), (read(*s), read(*d)));
        }
        Ok(out)
    }
}

impl Drop for AdapterMemoryQuery {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}
