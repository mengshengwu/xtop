//! Windows WDDM/MCDM backend.
//!
//! Discovery is driven entirely by PDH `\GPU Engine(*)` counter instances.
//! Every distinct LUID in that counter set corresponds to a real WDDM or
//! MCDM adapter that the kernel is tracking. This is the same data source
//! Task Manager uses, so we get 1:1 agreement with its GPU/NPU panels.
//!
//! Classification rule for a LUID:
//! - If any `engtype_3D` engine is present → GPU (Adreno, discrete NV/AMD, ...)
//! - Otherwise, if `engtype_Compute` is the only engine type → NPU
//! - Otherwise (rare): GPU, conservative default
//!
//! DXGI is used only to resolve a friendly device name per LUID. If DXGI
//! doesn't know a LUID (common for MCDM-only NPU adapters enumerated by
//! WDDM but not by DXGI), we fall back to a synthesized name.
//!
//! Memory comes from `\GPU Adapter Memory(*)` (system-wide totals) for the
//! device panel, and `\GPU Process Memory(*)` (per-pid) for the process
//! table — both match Task Manager's equivalent columns.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_NOT_FOUND, DXGI_GPU_PREFERENCE_UNSPECIFIED, IDXGIAdapter1,
    IDXGIAdapter4, IDXGIFactory6,
};
use windows::core::Interface;

use super::error::BackendError;
use super::host_proc;
use super::pdh::{AdapterMemoryQuery, EngineUtilQuery, ProcessMemoryQuery};
use super::process_name;
use super::wide::wide_to_string;
use super::{Device, DeviceBackend};
use crate::sample::{DeviceKind, DynamicInfo, ProcessEntry, StaticInfo};

pub struct WddmBackend;

impl WddmBackend {
    pub fn new() -> Self {
        Self
    }
}

impl DeviceBackend for WddmBackend {
    fn name(&self) -> &'static str {
        "win-wddm"
    }

    fn probe(&mut self) -> Result<Vec<Box<dyn Device>>, BackendError> {
        let mut engine_query = EngineUtilQuery::open().map_err(|e| {
            BackendError::NotAvailable(format!(
                "GPU Engine counters unavailable — is the perflib GPU provider enabled? ({e})"
            ))
        })?;
        // Initial sample to discover LUIDs and engine types. This also
        // primes the query for rate counters.
        let rows = engine_query.sample().unwrap_or_default();
        let mut engines_by_luid: HashMap<String, HashSet<String>> = HashMap::new();
        for (meta, _) in &rows {
            if let (Some(luid), Some(eng)) = (&meta.luid, &meta.engtype) {
                engines_by_luid
                    .entry(luid.clone())
                    .or_default()
                    .insert(eng.clone());
            }
        }

        let mem_query = AdapterMemoryQuery::open().ok();
        let proc_mem_query = ProcessMemoryQuery::open().ok();
        let dxgi_names = enumerate_dxgi_names().unwrap_or_default();

        let shared_engine = Arc::new(Mutex::new(engine_query));
        let shared_mem = mem_query.map(|q| Arc::new(Mutex::new(q)));
        let shared_proc_mem = proc_mem_query.map(|q| Arc::new(Mutex::new(q)));

        let mut devices: Vec<Box<dyn Device>> = Vec::new();
        for (luid, engines) in engines_by_luid {
            let kind = classify(&engines);
            let (name, is_software) = resolve_name(&luid, kind, &dxgi_names);
            if is_software {
                continue;
            }
            devices.push(Box::new(WddmDevice {
                static_info: StaticInfo {
                    device_name: name,
                    vendor: vendor_from_name(&dxgi_names, &luid),
                    adapter_luid: Some(luid.clone()),
                    driver_version: None,
                    is_integrated: true,
                },
                dynamic: DynamicInfo::default(),
                kind,
                luid,
                engine_types_of_interest: engines_of_interest(kind, &engines),
                engine_query: shared_engine.clone(),
                mem_query: shared_mem.clone(),
                proc_mem_query: shared_proc_mem.clone(),
            }));
        }

        devices.sort_by(|a, b| {
            (a.kind() as u8, a.static_info().device_name.clone()).cmp(&(
                b.kind() as u8,
                b.static_info().device_name.clone(),
            ))
        });

        if devices.is_empty() {
            return Err(BackendError::NotAvailable(
                "no WDDM adapters classified".into(),
            ));
        }
        Ok(devices)
    }
}

fn classify(engines: &HashSet<String>) -> DeviceKind {
    if engines.iter().any(|e| e == "3D") {
        DeviceKind::Gpu
    } else if engines.iter().any(|e| e == "Compute") && engines.len() == 1 {
        DeviceKind::Npu
    } else {
        DeviceKind::Gpu
    }
}

fn engines_of_interest(kind: DeviceKind, engines: &HashSet<String>) -> Vec<String> {
    match kind {
        DeviceKind::Gpu => {
            let mut v: Vec<String> = ["3D", "Compute", "Graphics_1"]
                .iter()
                .filter(|e| engines.contains(**e))
                .map(|s| s.to_string())
                .collect();
            if v.is_empty() {
                v = engines.iter().cloned().collect();
            }
            v
        }
        DeviceKind::Npu => engines.iter().cloned().collect(),
    }
}

struct DxgiName {
    description: String,
    vendor_id: u32,
}

fn enumerate_dxgi_names() -> Result<HashMap<String, DxgiName>, BackendError> {
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory1()?;
        let mut out = HashMap::new();
        let mut i: u32 = 0;
        loop {
            let adapter: IDXGIAdapter1 = match factory
                .EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_UNSPECIFIED)
            {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            i += 1;
            let adapter4: IDXGIAdapter4 = adapter.cast()?;
            let desc = adapter4.GetDesc3()?;
            let luid = format_luid(&desc.AdapterLuid);
            out.insert(
                luid,
                DxgiName {
                    description: wide_to_string(&desc.Description),
                    vendor_id: desc.VendorId,
                },
            );
        }
        Ok(out)
    }
}

fn format_luid(luid: &LUID) -> String {
    format!("0x{:08X}_0x{:08X}", luid.HighPart as u32, luid.LowPart)
}

fn resolve_name(luid: &str, kind: DeviceKind, names: &HashMap<String, DxgiName>) -> (String, bool) {
    if let Some(n) = names.get(luid) {
        let is_software = n.description.contains("Microsoft Basic Render")
            || n.vendor_id == 0x1414;
        return (n.description.clone(), is_software);
    }
    let any_qcom = names
        .values()
        .any(|n| matches!(n.vendor_id, 0x4D4F4351 | 0x5143));
    let synthesized = match (kind, any_qcom) {
        (DeviceKind::Npu, true) => "Qualcomm Hexagon NPU".to_string(),
        (DeviceKind::Npu, false) => format!("NPU ({luid})"),
        (DeviceKind::Gpu, _) => format!("GPU ({luid})"),
    };
    (synthesized, false)
}

fn vendor_from_name(names: &HashMap<String, DxgiName>, luid: &str) -> String {
    if let Some(n) = names.get(luid) {
        return vendor_from_id(n.vendor_id);
    }
    if names
        .values()
        .any(|n| matches!(n.vendor_id, 0x4D4F4351 | 0x5143))
    {
        return "Qualcomm".into();
    }
    "Unknown".into()
}

fn vendor_from_id(v: u32) -> String {
    match v {
        0x4D4F4351 | 0x5143 => "Qualcomm".into(),
        0x10DE => "NVIDIA".into(),
        0x1002 => "AMD".into(),
        0x8086 => "Intel".into(),
        other => format!("0x{other:04X}"),
    }
}

struct WddmDevice {
    static_info: StaticInfo,
    dynamic: DynamicInfo,
    kind: DeviceKind,
    luid: String,
    engine_types_of_interest: Vec<String>,
    engine_query: Arc<Mutex<EngineUtilQuery>>,
    mem_query: Option<Arc<Mutex<AdapterMemoryQuery>>>,
    proc_mem_query: Option<Arc<Mutex<ProcessMemoryQuery>>>,
}

impl Device for WddmDevice {
    fn kind(&self) -> DeviceKind {
        self.kind
    }
    fn static_info(&self) -> &StaticInfo {
        &self.static_info
    }
    fn dynamic(&self) -> &DynamicInfo {
        &self.dynamic
    }
    fn refresh(&mut self) -> Result<(), BackendError> {
        // Grab engine utilization rows for this tick. A single sample covers
        // every device, so ideally we'd share the result across all devices;
        // for simplicity we let each device sample independently. PDH
        // internally caches within the same tick, so the cost is small.
        let engine_rows = self
            .engine_query
            .lock()
            .ok()
            .and_then(|mut q| q.sample().ok())
            .unwrap_or_default();

        // Device-level util: sum engines-of-interest across every process on
        // this LUID. Also track per-engtype totals so we can surface the
        // most-loaded engine (Task Manager's "GPU %" definition).
        let mut device_util: f64 = 0.0;
        let mut per_engtype: HashMap<String, f64> = HashMap::new();
        let mut per_pid_util: HashMap<u32, f64> = HashMap::new();
        for (meta, v) in &engine_rows {
            if meta.luid.as_deref() != Some(self.luid.as_str()) {
                continue;
            }
            let engtype = match &meta.engtype {
                Some(e) if self.engine_types_of_interest.iter().any(|w| w == e) => e,
                _ => continue,
            };
            device_util += v;
            *per_engtype.entry(engtype.clone()).or_insert(0.0) += v;
            if let Some(pid) = meta.pid {
                *per_pid_util.entry(pid).or_insert(0.0) += v;
            }
        }
        self.dynamic.util_pct = Some((device_util.clamp(0.0, 100.0)) as f32);
        self.dynamic.util_eff_pct = per_engtype
            .values()
            .copied()
            .fold(None, |acc: Option<f64>, v| {
                Some(acc.map_or(v, |a| a.max(v)))
            })
            .map(|v| v.clamp(0.0, 100.0) as f32);

        // Device-level memory.
        if let Some(m) = &self.mem_query {
            if let Ok(mut q) = m.lock() {
                if let Ok(map) = q.sample() {
                    if let Some((shared, dedicated)) = map.get(&self.luid) {
                        self.dynamic.mem_used = Some(shared + dedicated);
                    }
                }
            }
        }
        if let Ok(total) = query_total_budget(&self.luid) {
            self.dynamic.mem_total = Some(total);
        } else {
            self.dynamic.mem_total = shared_memory_ceiling();
        }

        // Per-process memory for this LUID.
        let mut per_pid_mem: HashMap<u32, (u64, u64)> = HashMap::new();
        if let Some(pm) = &self.proc_mem_query {
            if let Ok(mut q) = pm.lock() {
                if let Ok(map) = q.sample() {
                    for ((pid, luid), sample) in map {
                        if luid == self.luid {
                            per_pid_mem.insert(pid, (sample.shared, sample.dedicated));
                        }
                    }
                }
            }
        }

        // Merge util + mem into ProcessEntry.
        let mut all_pids: HashSet<u32> =
            per_pid_util.keys().copied().collect();
        all_pids.extend(per_pid_mem.keys().copied());
        let pid_vec: Vec<u32> = all_pids.iter().copied().collect();
        let host = host_proc::sample_batch(&pid_vec);
        let mut entries: Vec<ProcessEntry> = all_pids
            .into_iter()
            .map(|pid| {
                let util = per_pid_util.get(&pid).copied().unwrap_or(0.0) as f32;
                let (shared, dedicated) =
                    per_pid_mem.get(&pid).copied().unwrap_or((0, 0));
                let h = host.get(&pid).copied().unwrap_or_default();
                ProcessEntry {
                    pid,
                    name: process_name::resolve(pid),
                    util_pct: util.clamp(0.0, 100.0),
                    mem_shared: shared,
                    mem_dedicated: dedicated,
                    cpu_pct: h.cpu_pct,
                    host_mem_bytes: h.host_mem_bytes,
                }
            })
            // Drop rows that contribute no signal.
            .filter(|e| e.util_pct > 0.0 || e.mem_shared > 0 || e.mem_dedicated > 0)
            .collect();
        entries.sort_by(|a, b| {
            b.util_pct
                .partial_cmp(&a.util_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.mem_shared.cmp(&a.mem_shared))
        });
        self.dynamic.processes = entries;

        Ok(())
    }
}

fn shared_memory_ceiling() -> Option<u64> {
    use windows::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory;
    let mut kib: u64 = 0;
    let ok = unsafe { GetPhysicallyInstalledSystemMemory(&mut kib).is_ok() };
    if !ok {
        return None;
    }
    Some((kib * 1024) / 2)
}

fn query_total_budget(target_luid: &str) -> Result<u64, BackendError> {
    use windows::Win32::Graphics::Dxgi::{
        DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
        DXGI_QUERY_VIDEO_MEMORY_INFO,
    };
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory1()?;
        let mut i: u32 = 0;
        loop {
            let adapter: IDXGIAdapter1 = match factory
                .EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_UNSPECIFIED)
            {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            i += 1;
            let adapter4: IDXGIAdapter4 = adapter.cast()?;
            let desc = adapter4.GetDesc3()?;
            if format_luid(&desc.AdapterLuid) == target_luid {
                let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                adapter4.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local)?;
                let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                adapter4.QueryVideoMemoryInfo(
                    0,
                    DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
                    &mut non_local,
                )?;
                return Ok(local.Budget + non_local.Budget);
            }
        }
        Err(BackendError::NotAvailable(format!(
            "LUID {target_luid} not found in DXGI"
        )))
    }
}
