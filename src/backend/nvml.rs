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
use std::sync::{Arc, Mutex};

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

// --- NVML constants / types -------------------------------------------------

type NvmlReturn = c_int;
const NVML_SUCCESS: NvmlReturn = 0;
const NVML_ERROR_INSUFFICIENT_SIZE: NvmlReturn = 7;

type NvmlDevice = *mut c_void;

const NVML_TEMP_GPU: c_int = 0;
const NVML_CLOCK_GRAPHICS: c_int = 0;
const NVML_DEVICE_NAME_BUFFER_SIZE: usize = 96;
const NVML_DRIVER_BUFFER_SIZE: usize = 80;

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

// NVML is thread-safe per its own docs. The raw library handle is a plain
// dlopen pointer; we only use it for dlclose at drop time.
unsafe impl Send for Nvml {}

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

            let sym = |name: &str| -> Result<*mut c_void, BackendError> {
                let c = CString::new(name).unwrap();
                let p = dlsym(handle, c.as_ptr());
                if p.is_null() {
                    Err(BackendError::NotAvailable(format!(
                        "nvml symbol missing: {name}"
                    )))
                } else {
                    Ok(p)
                }
            };

            let init_p = sym("nvmlInit_v2");
            let resolved: Result<Nvml, BackendError> = (|| {
                Ok(Nvml {
                    handle,
                    shutdown: std::mem::transmute::<*mut c_void, FnShutdown>(sym("nvmlShutdown")?),
                    get_count: std::mem::transmute::<*mut c_void, FnGetCount>(sym(
                        "nvmlDeviceGetCount_v2",
                    )?),
                    get_handle: std::mem::transmute::<*mut c_void, FnGetHandle>(sym(
                        "nvmlDeviceGetHandleByIndex_v2",
                    )?),
                    get_name: std::mem::transmute::<*mut c_void, FnBufQuery>(sym(
                        "nvmlDeviceGetName",
                    )?),
                    get_driver_version: std::mem::transmute::<*mut c_void, FnDriverVersion>(sym(
                        "nvmlSystemGetDriverVersion",
                    )?),
                    get_util: std::mem::transmute::<*mut c_void, FnGetUtilization>(sym(
                        "nvmlDeviceGetUtilizationRates",
                    )?),
                    get_memory: std::mem::transmute::<*mut c_void, FnGetMemory>(sym(
                        "nvmlDeviceGetMemoryInfo",
                    )?),
                    get_temp: std::mem::transmute::<*mut c_void, FnGetTemp>(sym(
                        "nvmlDeviceGetTemperature",
                    )?),
                    get_power: std::mem::transmute::<*mut c_void, FnGetPower>(sym(
                        "nvmlDeviceGetPowerUsage",
                    )?),
                    get_clock: std::mem::transmute::<*mut c_void, FnGetClock>(sym(
                        "nvmlDeviceGetClockInfo",
                    )?),
                    get_max_clock: std::mem::transmute::<*mut c_void, FnGetClock>(sym(
                        "nvmlDeviceGetMaxClockInfo",
                    )?),
                    get_compute_procs: std::mem::transmute::<*mut c_void, FnGetRunningProcs>(sym(
                        "nvmlDeviceGetComputeRunningProcesses_v3",
                    )?),
                    get_graphics_procs: std::mem::transmute::<*mut c_void, FnGetRunningProcs>(
                        sym("nvmlDeviceGetGraphicsRunningProcesses_v3")?,
                    ),
                    get_proc_util: std::mem::transmute::<*mut c_void, FnGetProcUtil>(sym(
                        "nvmlDeviceGetProcessUtilization",
                    )?),
                })
            })();
            let nvml = match resolved {
                Ok(n) => n,
                Err(e) => {
                    dlclose(handle);
                    return Err(e);
                }
            };

            // nvmlInit_v2 is refcounted; safe to call even if another client
            // (nvidia-smi, another xtop instance) has already initialized.
            let init: FnInit = std::mem::transmute::<*mut c_void, FnInit>(init_p?);
            let rc = init();
            if rc != NVML_SUCCESS {
                dlclose(handle);
                return Err(BackendError::NotAvailable(format!(
                    "nvmlInit_v2 rc={rc}"
                )));
            }
            Ok(nvml)
        }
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
        let nvml = Arc::new(Mutex::new(Nvml::open()?));

        let (count, driver) = {
            let g = nvml.lock().unwrap();
            let mut n: c_uint = 0;
            let rc = unsafe { (g.get_count)(&mut n) };
            if rc != NVML_SUCCESS {
                return Err(BackendError::Platform(format!(
                    "nvmlDeviceGetCount_v2 rc={rc}"
                )));
            }
            let mut buf = [0 as c_char; NVML_DRIVER_BUFFER_SIZE];
            let drv = if unsafe { (g.get_driver_version)(buf.as_mut_ptr(), buf.len() as c_uint) }
                == NVML_SUCCESS
            {
                Some(unsafe { cstr_to_string(buf.as_ptr()) })
            } else {
                None
            };
            (n, drv)
        };

        if count == 0 {
            return Err(BackendError::NotAvailable(
                "no NVIDIA devices reported by NVML".into(),
            ));
        }

        let mut devices: Vec<Box<dyn Device>> = Vec::new();
        for idx in 0..count {
            let g = nvml.lock().unwrap();
            let mut h: NvmlDevice = std::ptr::null_mut();
            if unsafe { (g.get_handle)(idx, &mut h) } != NVML_SUCCESS {
                continue;
            }
            let mut nbuf = [0 as c_char; NVML_DEVICE_NAME_BUFFER_SIZE];
            let name = if unsafe { (g.get_name)(h, nbuf.as_mut_ptr(), nbuf.len() as c_uint) }
                == NVML_SUCCESS
            {
                unsafe { cstr_to_string(nbuf.as_ptr()) }
            } else {
                format!("NVIDIA GPU #{idx}")
            };
            drop(g);

            devices.push(Box::new(NvmlDeviceImpl {
                handle: DevHandle(h),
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

// The raw NVML handle is an opaque pointer we only pass back to NVML; it
// isn't dereferenced across threads. Wrap it to make the Device Send-safe.
struct DevHandle(NvmlDevice);
unsafe impl Send for DevHandle {}

struct NvmlDeviceImpl {
    handle: DevHandle,
    static_info: StaticInfo,
    dynamic: DynamicInfo,
    nvml: Arc<Mutex<Nvml>>,
    last_proc_util_ts: c_ulonglong,
}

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
        let h = self.handle.0;
        let mut proc_mem: HashMap<u32, u64> = HashMap::new();
        let mut per_pid_util: HashMap<u32, f32> = HashMap::new();

        {
            let g = self.nvml.lock().unwrap();

            let mut u = NvmlUtilization::default();
            self.dynamic.util_pct = if unsafe { (g.get_util)(h, &mut u) } == NVML_SUCCESS {
                Some(u.gpu as f32)
            } else {
                None
            };
            self.dynamic.util_eff_pct = self.dynamic.util_pct;

            let mut m = NvmlMemory::default();
            if unsafe { (g.get_memory)(h, &mut m) } == NVML_SUCCESS {
                self.dynamic.mem_used = Some(m.used);
                self.dynamic.mem_total = Some(m.total);
            }

            let mut t: c_uint = 0;
            if unsafe { (g.get_temp)(h, NVML_TEMP_GPU, &mut t) } == NVML_SUCCESS {
                self.dynamic.temp_c = Some(t as f32);
            }

            let mut p: c_uint = 0;
            if unsafe { (g.get_power)(h, &mut p) } == NVML_SUCCESS {
                self.dynamic.power_w = Some(p as f32 / 1000.0);
            }

            let mut c: c_uint = 0;
            if unsafe { (g.get_clock)(h, NVML_CLOCK_GRAPHICS, &mut c) } == NVML_SUCCESS {
                self.dynamic.clock_mhz = Some(c);
            }
            let mut mc: c_uint = 0;
            if unsafe { (g.get_max_clock)(h, NVML_CLOCK_GRAPHICS, &mut mc) } == NVML_SUCCESS {
                self.dynamic.clock_max_mhz = Some(mc);
            }

            collect_procs(h, g.get_compute_procs, &mut proc_mem);
            collect_procs(h, g.get_graphics_procs, &mut proc_mem);

            // WSL2 fallback: NVML's process enumeration sees nothing under
            // the dxgkrnl paravirt driver. Every CUDA client still has
            // `/dev/dxg` open, so scan /proc/*/fd for the device nodes. On
            // bare-metal Linux we also try /dev/nvidia* for completeness.
            // fd-scan entries get 0 memory (NVML is the only per-process
            // memory source, and it's empty when this path fires).
            for pid in linux_proc::pids_with_dev_open(&["/dev/dxg", "/dev/nvidia"]) {
                proc_mem.entry(pid).or_insert(0);
            }

            // Per-process SM util. First-sample returns NOT_FOUND since there's
            // no baseline timestamp yet — left as zero, filled in next tick.
            let mut need: c_uint = 0;
            let rc = unsafe {
                (g.get_proc_util)(
                    h,
                    std::ptr::null_mut(),
                    &mut need,
                    self.last_proc_util_ts,
                )
            };
            if (rc == NVML_ERROR_INSUFFICIENT_SIZE || rc == NVML_SUCCESS) && need > 0 {
                let mut buf: Vec<NvmlProcUtilSample> =
                    vec![NvmlProcUtilSample::default(); need as usize];
                let mut got = need;
                let rc2 = unsafe {
                    (g.get_proc_util)(h, buf.as_mut_ptr(), &mut got, self.last_proc_util_ts)
                };
                if rc2 == NVML_SUCCESS {
                    let mut max_ts = self.last_proc_util_ts;
                    for s in buf.iter().take(got as usize) {
                        // Same pid may recur across timestamps; keep the newest.
                        let e = per_pid_util.entry(s.pid).or_insert(0.0);
                        *e = (*e).max(s.sm_util as f32);
                        if s.time_stamp > max_ts {
                            max_ts = s.time_stamp;
                        }
                    }
                    self.last_proc_util_ts = max_ts;
                }
            }
        }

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

fn collect_procs(h: NvmlDevice, getter: FnGetRunningProcs, out: &mut HashMap<u32, u64>) {
    let mut count: c_uint = 0;
    let rc = unsafe { getter(h, &mut count, std::ptr::null_mut()) };
    if rc == NVML_SUCCESS && count == 0 {
        return;
    }
    if rc != NVML_ERROR_INSUFFICIENT_SIZE && rc != NVML_SUCCESS {
        return;
    }
    let cap = count.max(1) as usize;
    let mut buf: Vec<NvmlProcessInfo> = vec![NvmlProcessInfo::default(); cap];
    let mut got = count.max(1);
    let rc2 = unsafe { getter(h, &mut got, buf.as_mut_ptr()) };
    if rc2 != NVML_SUCCESS {
        return;
    }
    for p in buf.iter().take(got as usize) {
        // NVML reports UINT64_MAX for "not applicable" (MIG without access etc).
        let mem = if p.used_gpu_memory == u64::MAX {
            0
        } else {
            p.used_gpu_memory
        };
        let slot = out.entry(p.pid).or_insert(0);
        *slot = (*slot).max(mem);
    }
}

unsafe fn cstr_to_string(p: *const c_char) -> String {
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}
