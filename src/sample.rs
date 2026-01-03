use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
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
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
    pub clock_mhz: Option<u32>,
    pub clock_max_mhz: Option<u32>,
    pub temp_c: Option<f32>,
    pub power_w: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceSnapshot {
    pub kind: DeviceKind,
    pub static_info: StaticInfo,
    pub dynamic: DynamicInfo,
}
