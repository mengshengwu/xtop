use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
#[allow(dead_code)] // Npu only emitted by the Windows backend
pub enum DeviceKind {
    Gpu = 0,
    Npu = 1,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct StaticInfo {
    pub device_name: String,
    pub vendor: String,
    pub adapter_luid: Option<String>,
    pub driver_version: Option<String>,
    pub is_integrated: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DynamicInfo {
    pub util_pct: Option<f32>,
    /// "Effective" utilization: the most-loaded single engine's percentage,
    /// i.e. what Task Manager shows as "GPU %". `util_pct` sums across
    /// engines and can exceed this when multiple pipelines are active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub util_eff_pct: Option<f32>,
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
    pub clock_mhz: Option<u32>,
    pub clock_max_mhz: Option<u32>,
    pub temp_c: Option<f32>,
    pub power_w: Option<f32>,
    /// Processes currently holding GPU/NPU resources on this device,
    /// sorted by util_pct descending.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub processes: Vec<ProcessEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessEntry {
    pub pid: u32,
    pub name: String,
    pub util_pct: f32,
    pub mem_shared: u64,
    pub mem_dedicated: u64,
    /// Host CPU usage percentage (0..=100 * logical core count normalized to 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<f32>,
    /// Host working-set (RAM) in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_mem_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceSnapshot {
    pub kind: DeviceKind,
    pub static_info: StaticInfo,
    pub dynamic: DynamicInfo,
}
