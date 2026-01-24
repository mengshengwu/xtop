use crate::sample::{DeviceKind, DynamicInfo, StaticInfo};

pub mod error;
pub use error::BackendError;

#[cfg(windows)]
pub mod host_mem;
#[cfg(windows)]
mod host_proc;
#[cfg(windows)]
pub mod pdh;
#[cfg(windows)]
mod process_name;
#[cfg(windows)]
mod wide;
#[cfg(windows)]
pub mod win_wddm;

#[cfg(target_os = "linux")]
pub mod linux_host;
#[cfg(target_os = "linux")]
mod linux_proc;
#[cfg(target_os = "linux")]
pub mod nvml;

#[cfg(feature = "fixture")]
pub mod fixture;

pub trait Device: Send {
    fn kind(&self) -> DeviceKind;
    fn static_info(&self) -> &StaticInfo;
    fn refresh(&mut self) -> Result<(), BackendError>;
    fn dynamic(&self) -> &DynamicInfo;
}

pub trait DeviceBackend: Send {
    fn name(&self) -> &'static str;
    fn probe(&mut self) -> Result<Vec<Box<dyn Device>>, BackendError>;
}

pub fn all_backends() -> Vec<Box<dyn DeviceBackend>> {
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

pub fn probe_all() -> Vec<Box<dyn Device>> {
    let mut devices = Vec::new();
    for mut backend in all_backends() {
        match backend.probe() {
            Ok(mut ds) => devices.append(&mut ds),
            Err(e) => eprintln!("backend {} probe failed: {}", backend.name(), e),
        }
    }
    devices
}
