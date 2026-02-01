use crate::sample::{DeviceKind, DynamicInfo, StaticInfo};

pub(crate) mod error;
pub(crate) use error::BackendError;

#[cfg(windows)]
pub(crate) mod host_mem;
#[cfg(windows)]
mod host_proc;
#[cfg(windows)]
pub(crate) mod pdh;
#[cfg(windows)]
mod process_name;
#[cfg(windows)]
mod wide;
#[cfg(windows)]
pub(crate) mod win_wddm;

#[cfg(target_os = "linux")]
pub(crate) mod linux_host;
#[cfg(target_os = "linux")]
mod linux_proc;
#[cfg(target_os = "linux")]
pub(crate) mod nvml;

#[cfg(feature = "fixture")]
pub(crate) mod fixture;

pub(crate) trait Device: Send {
    fn kind(&self) -> DeviceKind;
    fn static_info(&self) -> &StaticInfo;
    fn refresh(&mut self) -> Result<(), BackendError>;
    fn dynamic(&self) -> &DynamicInfo;
}

pub(crate) trait DeviceBackend: Send {
    fn name(&self) -> &'static str;
    fn probe(&mut self) -> Result<Vec<Box<dyn Device>>, BackendError>;
}

fn all_backends() -> Vec<Box<dyn DeviceBackend>> {
    let mut v: Vec<Box<dyn DeviceBackend>> = Vec::new();
    #[cfg(windows)]
    {
        v.push(Box::new(win_wddm::WddmBackend::new()));
    }
    #[cfg(target_os = "linux")]
    {
        v.push(Box::new(nvml::NvmlBackend::new()));
    }
    v
}

pub(crate) fn probe_all() -> Vec<Box<dyn Device>> {
    let mut devices = Vec::new();
    for mut backend in all_backends() {
        match backend.probe() {
            Ok(mut ds) => devices.append(&mut ds),
            Err(e) => eprintln!("backend {} probe failed: {}", backend.name(), e),
        }
    }
    devices
}
