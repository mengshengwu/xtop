//! Linux NVIDIA backend via dlopen(libnvidia-ml.so.1).
//!
//! No build-time link dependency on NVML — we dlopen the library at probe
//! and gracefully degrade to `NotAvailable` when it's missing or too old.
//! `nvidia-smi` uses the same NVML library, so numbers should track it
//! within the usual sampling jitter.
//!
//! NVML on Linux does not expose WDDM-style LUIDs; device identity here is
//! just the NVML enumeration index. WSL2 works too: Microsoft's GPU driver
//! ships `libnvidia-ml.so.1` under `/usr/lib/wsl/lib/`.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulonglong, c_void};
use std::sync::Arc;

use super::error::BackendError;
use super::linux_proc;
use super::{Device, DeviceBackend};
use crate::sample::{DeviceKind, DynamicInfo, ProcessEntry, StaticInfo};

// --- libdl FFI --------------------------------------------------------------

const RTLD_NOW: c_int = 2;

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *mut c_char;
}

// --- NVML ABI ---------------------------------------------------------------

type NvmlReturn = c_int;
const NVML_SUCCESS: NvmlReturn = 0;
const NVML_ERROR_INSUFFICIENT_SIZE: NvmlReturn = 7;

type NvmlDevice = *mut c_void;

const NVML_TEMP_GPU: c_int = 0;
const NVML_CLOCK_GRAPHICS: c_int = 0;
// Per NVIDIA nvml.h: NVML_DEVICE_NAME_V2_BUFFER_SIZE = 96.
const NVML_DEVICE_NAME_BUF: usize = 96;
// Per NVIDIA nvml.h: NVML_SYSTEM_DRIVER_VERSION_BUFFER_SIZE = 80.
const NVML_DRIVER_BUF: usize = 80;

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlProcessInfo {
    pid: c_uint,
    used_gpu_memory: c_ulonglong,
    gpu_instance_id: c_uint,
    compute_instance_id: c_uint,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlProcUtilSample {
    pid: c_uint,
    time_stamp: c_ulonglong,
    sm_util: c_uint,
    mem_util: c_uint,
    enc_util: c_uint,
    dec_util: c_uint,
}

type FnInit = unsafe extern "C" fn() -> NvmlReturn;
type FnShutdown = unsafe extern "C" fn() -> NvmlReturn;
type FnGetCount = unsafe extern "C" fn(*mut c_uint) -> NvmlReturn;
type FnGetHandle = unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn;
type FnBufQuery = unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn;
type FnDriverVersion = unsafe extern "C" fn(*mut c_char, c_uint) -> NvmlReturn;
type FnGetUtilization = unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn;
type FnGetMemory = unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn;
type FnGetTemp = unsafe extern "C" fn(NvmlDevice, c_int, *mut c_uint) -> NvmlReturn;
type FnGetPower = unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn;
type FnGetClock = unsafe extern "C" fn(NvmlDevice, c_int, *mut c_uint) -> NvmlReturn;
type FnGetRunningProcs =
    unsafe extern "C" fn(NvmlDevice, *mut c_uint, *mut NvmlProcessInfo) -> NvmlReturn;
type FnGetProcUtil = unsafe extern "C" fn(
    NvmlDevice,
    *mut NvmlProcUtilSample,
    *mut c_uint,
    c_ulonglong,
) -> NvmlReturn;

/// Resolve a required NVML symbol via `dlsym`, transmute to `$t`, or return
/// `NotAvailable` so probing a driver without this function degrades cleanly.
macro_rules! load {
    ($handle:expr, $name:expr, $t:ty) => {{
        let c = CString::new($name).unwrap();
        let p = dlsym($handle, c.as_ptr());
        if p.is_null() {
            return Err(BackendError::NotAvailable(format!(
                "nvml symbol missing: {}",
                $name
            )));
        }
        std::mem::transmute::<*mut c_void, $t>(p)
    }};
}

struct Nvml {
    handle: *mut c_void,
    shutdown: FnShutdown,
    get_count: FnGetCount,
    get_handle: FnGetHandle,
    get_name: FnBufQuery,
    get_driver_version: FnDriverVersion,
    get_util: FnGetUtilization,
    get_memory: FnGetMemory,
    get_temp: FnGetTemp,
    get_power: FnGetPower,
    get_clock: FnGetClock,
    get_max_clock: FnGetClock,
    get_compute_procs: FnGetRunningProcs,
    get_graphics_procs: FnGetRunningProcs,
    get_proc_util: FnGetProcUtil,
}

// NVML is thread-safe per its own docs, and every field here is either a
// function pointer or an opaque dlopen handle we only touch at Drop. Readers
// never dereference `handle` directly.
unsafe impl Send for Nvml {}
unsafe impl Sync for Nvml {}

impl Nvml {
    fn open() -> Result<Self, BackendError> {
        unsafe {
            let so = CString::new("libnvidia-ml.so.1").unwrap();
            let handle = dlopen(so.as_ptr(), RTLD_NOW);
            if handle.is_null() {
                let err = dlerror();
                let msg = if err.is_null() {
                    String::from("unknown dlopen error")
                } else {
                    CStr::from_ptr(err).to_string_lossy().into_owned()
                };
                return Err(BackendError::NotAvailable(format!(
                    "libnvidia-ml.so.1: {msg}"
                )));
            }

            // If any symbol resolution fails, dlclose before returning.
            match Self::bind_symbols(handle) {
                Ok(nvml) => {
                    let rc = (nvml.init_fn()?)();
                    if rc != NVML_SUCCESS {
                        dlclose(handle);
                        return Err(BackendError::NotAvailable(format!(
                            "nvmlInit_v2 rc={rc}"
                        )));
                    }
                    Ok(nvml)
                }
                Err(e) => {
                    dlclose(handle);
                    Err(e)
                }
            }
        }
    }

    unsafe fn bind_symbols(handle: *mut c_void) -> Result<Self, BackendError> {
        unsafe {
            Ok(Nvml {
                handle,
                shutdown: load!(handle, "nvmlShutdown", FnShutdown),
                get_count: load!(handle, "nvmlDeviceGetCount_v2", FnGetCount),
                get_handle: load!(handle, "nvmlDeviceGetHandleByIndex_v2", FnGetHandle),
                get_name: load!(handle, "nvmlDeviceGetName", FnBufQuery),
                get_driver_version: load!(
                    handle,
                    "nvmlSystemGetDriverVersion",
                    FnDriverVersion
                ),
                get_util: load!(handle, "nvmlDeviceGetUtilizationRates", FnGetUtilization),
                get_memory: load!(handle, "nvmlDeviceGetMemoryInfo", FnGetMemory),
                get_temp: load!(handle, "nvmlDeviceGetTemperature", FnGetTemp),
                get_power: load!(handle, "nvmlDeviceGetPowerUsage", FnGetPower),
                get_clock: load!(handle, "nvmlDeviceGetClockInfo", FnGetClock),
                get_max_clock: load!(handle, "nvmlDeviceGetMaxClockInfo", FnGetClock),
                get_compute_procs: load!(
                    handle,
                    "nvmlDeviceGetComputeRunningProcesses_v3",
                    FnGetRunningProcs
                ),
                get_graphics_procs: load!(
                    handle,
                    "nvmlDeviceGetGraphicsRunningProcesses_v3",
                    FnGetRunningProcs
                ),
                get_proc_util: load!(
                    handle,
                    "nvmlDeviceGetProcessUtilization",
                    FnGetProcUtil
                ),
            })
        }
    }

    unsafe fn init_fn(&self) -> Result<FnInit, BackendError> {
        // nvmlInit_v2 is refcounted; safe even if another client already
        // initialized the library.
        unsafe { Ok(load!(self.handle, "nvmlInit_v2", FnInit)) }
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.shutdown)();
            dlclose(self.handle);
        }
    }
}

// --- DeviceBackend ----------------------------------------------------------

pub struct NvmlBackend;

impl NvmlBackend {
    pub fn new() -> Self {
        Self
    }
}

impl DeviceBackend for NvmlBackend {
    fn name(&self) -> &'static str {
        "linux-nvml"
    }

    fn probe(&mut self) -> Result<Vec<Box<dyn Device>>, BackendError> {
        let nvml = Arc::new(Nvml::open()?);

        let mut count: c_uint = 0;
        let rc = unsafe { (nvml.get_count)(&mut count) };
        if rc != NVML_SUCCESS {
            return Err(BackendError::Platform(format!(
                "nvmlDeviceGetCount_v2 rc={rc}"
            )));
        }
        if count == 0 {
            return Err(BackendError::NotAvailable(
                "no NVIDIA devices reported by NVML".into(),
            ));
        }

        let mut driver_buf = [0 as c_char; NVML_DRIVER_BUF];
        let driver = (unsafe {
            (nvml.get_driver_version)(driver_buf.as_mut_ptr(), driver_buf.len() as c_uint)
        } == NVML_SUCCESS)
            .then(|| unsafe { cstr_to_string(driver_buf.as_ptr()) });

        let mut devices: Vec<Box<dyn Device>> = Vec::new();
        for idx in 0..count {
            let mut h: NvmlDevice = std::ptr::null_mut();
            if unsafe { (nvml.get_handle)(idx, &mut h) } != NVML_SUCCESS {
                continue;
            }
            let mut name_buf = [0 as c_char; NVML_DEVICE_NAME_BUF];
            let name = if unsafe {
                (nvml.get_name)(h, name_buf.as_mut_ptr(), name_buf.len() as c_uint)
            } == NVML_SUCCESS
            {
                unsafe { cstr_to_string(name_buf.as_ptr()) }
            } else {
                format!("NVIDIA GPU #{idx}")
            };

            devices.push(Box::new(NvmlDeviceImpl {
                handle: h,
                static_info: StaticInfo {
                    device_name: name,
                    vendor: "NVIDIA".into(),
                    adapter_luid: None,
                    driver_version: driver.clone(),
                    is_integrated: false,
                },
                dynamic: DynamicInfo::default(),
                nvml: nvml.clone(),
                last_proc_util_ts: 0,
            }));
        }
        Ok(devices)
    }
}

/// NVML's opaque device handle is only ever round-tripped back to NVML; we
/// never dereference it. Arc<Nvml> keeps the library loaded for as long as
/// any `NvmlDeviceImpl` holds one of these handles.
struct NvmlDeviceImpl {
    handle: NvmlDevice,
    static_info: StaticInfo,
    dynamic: DynamicInfo,
    nvml: Arc<Nvml>,
    last_proc_util_ts: c_ulonglong,
}

unsafe impl Send for NvmlDeviceImpl {}

impl Device for NvmlDeviceImpl {
    fn kind(&self) -> DeviceKind {
        DeviceKind::Gpu
    }
    fn static_info(&self) -> &StaticInfo {
        &self.static_info
    }
    fn dynamic(&self) -> &DynamicInfo {
        &self.dynamic
    }

    fn refresh(&mut self) -> Result<(), BackendError> {
        let n = &*self.nvml;
        let h = self.handle;

        let mut u = NvmlUtilization::default();
        self.dynamic.util_pct = (unsafe { (n.get_util)(h, &mut u) } == NVML_SUCCESS)
            .then_some(u.gpu as f32);
        self.dynamic.util_eff_pct = self.dynamic.util_pct;

        let mut m = NvmlMemory::default();
        if unsafe { (n.get_memory)(h, &mut m) } == NVML_SUCCESS {
            self.dynamic.mem_used = Some(m.used);
            self.dynamic.mem_total = Some(m.total);
        }

        let mut t: c_uint = 0;
        if unsafe { (n.get_temp)(h, NVML_TEMP_GPU, &mut t) } == NVML_SUCCESS {
            self.dynamic.temp_c = Some(t as f32);
        }

        let mut p: c_uint = 0;
        if unsafe { (n.get_power)(h, &mut p) } == NVML_SUCCESS {
            self.dynamic.power_w = Some(p as f32 / 1000.0);
        }

        let mut c: c_uint = 0;
        if unsafe { (n.get_clock)(h, NVML_CLOCK_GRAPHICS, &mut c) } == NVML_SUCCESS {
            self.dynamic.clock_mhz = Some(c);
        }
        let mut mc: c_uint = 0;
        if unsafe { (n.get_max_clock)(h, NVML_CLOCK_GRAPHICS, &mut mc) } == NVML_SUCCESS {
            self.dynamic.clock_max_mhz = Some(mc);
        }

        let mut proc_mem: HashMap<u32, u64> = HashMap::new();
        collect_procs(h, n.get_compute_procs, &mut proc_mem);
        collect_procs(h, n.get_graphics_procs, &mut proc_mem);

        // WSL2 fallback: NVML's process enumeration is blind under the
        // dxgkrnl paravirt driver. CUDA clients still have `/dev/dxg` open,
        // so scan /proc/*/fd. Skip it when NVML already reported something
        // (bare-metal NVIDIA Linux), where the scan would just be noise.
        if proc_mem.is_empty() {
            for pid in linux_proc::pids_with_dev_open(&["/dev/dxg", "/dev/nvidia"]) {
                proc_mem.insert(pid, 0);
            }
        }

        let per_pid_util = self.sample_proc_util();

        let pids: Vec<u32> = proc_mem.keys().copied().collect();
        let host = linux_proc::sample_batch(&pids);
        let mut entries: Vec<ProcessEntry> = proc_mem
            .iter()
            .map(|(&pid, &mem)| {
                let util = per_pid_util.get(&pid).copied().unwrap_or(0.0);
                let h = host.get(&pid).cloned().unwrap_or_default();
                ProcessEntry {
                    pid,
                    name: h.name.unwrap_or_else(|| format!("pid-{pid}")),
                    util_pct: util.clamp(0.0, 100.0),
                    mem_shared: 0,
                    mem_dedicated: mem,
                    cpu_pct: h.cpu_pct,
                    host_mem_bytes: h.host_mem_bytes,
                }
            })
            .collect();
        entries.sort_by(|a, b| {
            b.util_pct
                .partial_cmp(&a.util_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.mem_dedicated.cmp(&a.mem_dedicated))
                .then_with(|| a.pid.cmp(&b.pid))
        });
        self.dynamic.processes = entries;

        Ok(())
    }
}

impl NvmlDeviceImpl {
    /// Sample per-process SM utilization. The NVML API wants a "last
    /// timestamp" baseline; the first call returns NOT_FOUND since we have
    /// no baseline yet, which we treat as "all zeros".
    fn sample_proc_util(&mut self) -> HashMap<u32, f32> {
        let n = &*self.nvml;
        let mut out = HashMap::new();
        let mut need: c_uint = 0;
        let rc = unsafe {
            (n.get_proc_util)(self.handle, std::ptr::null_mut(), &mut need, self.last_proc_util_ts)
        };
        if need == 0 || (rc != NVML_SUCCESS && rc != NVML_ERROR_INSUFFICIENT_SIZE) {
            return out;
        }
        let mut buf = vec![NvmlProcUtilSample::default(); need as usize];
        let mut got = need;
        let rc2 = unsafe {
            (n.get_proc_util)(self.handle, buf.as_mut_ptr(), &mut got, self.last_proc_util_ts)
        };
        if rc2 != NVML_SUCCESS {
            return out;
        }
        let mut max_ts = self.last_proc_util_ts;
        for s in buf.iter().take(got as usize) {
            // A pid may recur across timestamps; keep the peak.
            let e = out.entry(s.pid).or_insert(0.0);
            *e = f32::max(*e, s.sm_util as f32);
            max_ts = max_ts.max(s.time_stamp);
        }
        self.last_proc_util_ts = max_ts;
        out
    }
}

/// Call an NVML `GetXRunningProcesses` function and merge into `out`.
///
/// Uses the standard NVML retry pattern: size call returns the required
/// buffer length, second call fills it. If the second call comes back with
/// INSUFFICIENT_SIZE (new process appeared between calls), try once more.
fn collect_procs(h: NvmlDevice, getter: FnGetRunningProcs, out: &mut HashMap<u32, u64>) {
    let mut count: c_uint = 0;
    let rc = unsafe { getter(h, &mut count, std::ptr::null_mut()) };
    if count == 0 || (rc != NVML_SUCCESS && rc != NVML_ERROR_INSUFFICIENT_SIZE) {
        return;
    }

    for _ in 0..2 {
        let mut buf = vec![NvmlProcessInfo::default(); count as usize];
        let mut got = count;
        let rc = unsafe { getter(h, &mut got, buf.as_mut_ptr()) };
        match rc {
            NVML_SUCCESS => {
                for p in buf.iter().take(got as usize) {
                    // UINT64_MAX means "not applicable" (MIG without access).
                    let mem = if p.used_gpu_memory == u64::MAX {
                        0
                    } else {
                        p.used_gpu_memory
                    };
                    let slot = out.entry(p.pid).or_insert(0);
                    *slot = (*slot).max(mem);
                }
                return;
            }
            NVML_ERROR_INSUFFICIENT_SIZE => {
                // `got` has been updated with the new required size.
                count = got;
            }
            _ => return,
        }
    }
}

unsafe fn cstr_to_string(p: *const c_char) -> String {
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}
