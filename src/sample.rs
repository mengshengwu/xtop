use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
#[allow(dead_code)] // Npu only emitted by the Windows backend
pub(crate) enum DeviceKind {
    Gpu = 0,
    Npu = 1,
}

#[derive(Debug, Clone, Serialize, Default)]
pub(crate) struct StaticInfo {
    pub(crate) device_name: String,
    pub(crate) vendor: String,
    pub(crate) adapter_luid: Option<String>,
    pub(crate) driver_version: Option<String>,
    pub(crate) is_integrated: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct DynamicInfo {
    pub(crate) util_pct: Option<f32>,
    /// "Effective" utilization: the most-loaded single engine's percentage,
    /// i.e. what Task Manager shows as "GPU %". `util_pct` sums across
    /// engines and can exceed this when multiple pipelines are active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) util_eff_pct: Option<f32>,
    pub(crate) mem_used: Option<u64>,
    pub(crate) mem_total: Option<u64>,
    pub(crate) clock_mhz: Option<u32>,
    pub(crate) clock_max_mhz: Option<u32>,
    pub(crate) temp_c: Option<f32>,
    pub(crate) power_w: Option<f32>,
    /// Processes currently holding GPU/NPU resources on this device,
    /// sorted by util_pct descending.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) processes: Vec<ProcessEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ProcessEntry {
    pub(crate) pid: u32,
    pub(crate) name: String,
    pub(crate) util_pct: f32,
    pub(crate) mem_shared: u64,
    pub(crate) mem_dedicated: u64,
    /// Host CPU usage percentage (0..=100 * logical core count normalized to 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cpu_pct: Option<f32>,
    /// Host working-set (RAM) in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) host_mem_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DeviceSnapshot {
    pub(crate) kind: DeviceKind,
    pub(crate) static_info: StaticInfo,
    pub(crate) dynamic: DynamicInfo,
}
