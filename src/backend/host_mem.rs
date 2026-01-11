//! System-wide RAM / swap snapshot via `GlobalMemoryStatusEx`. Cheap enough
//! to call every tick — it's a single syscall that reads kernel-maintained
//! counters.

use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

#[derive(Default, Clone, Copy, Debug)]
pub struct HostMem {
    pub ram_used: u64,
    pub ram_total: u64,
    /// Windows "commit charge": total pagefile+physical commit limit.
    pub commit_used: u64,
    pub commit_total: u64,
}

pub fn sample() -> Option<HostMem> {
    let mut s = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut s).ok()? };
    Some(HostMem {
        ram_used: s.ullTotalPhys.saturating_sub(s.ullAvailPhys),
        ram_total: s.ullTotalPhys,
        commit_used: s.ullTotalPageFile.saturating_sub(s.ullAvailPageFile),
        commit_total: s.ullTotalPageFile,
    })
}
