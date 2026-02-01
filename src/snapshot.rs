use crate::backend::Device;
use crate::sample::{DeviceKind, DeviceSnapshot};

fn snap(devices: &[Box<dyn Device>]) -> Vec<DeviceSnapshot> {
    devices
        .iter()
        .map(|d| DeviceSnapshot {
            kind: d.kind(),
            static_info: d.static_info().clone(),
            dynamic: d.dynamic().clone(),
        })
        .collect()
}

fn fmt_mb(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.2} GiB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.0} MiB", bytes as f64 / (1u64 << 20) as f64)
    }
}

const TOP_N_PROCS: usize = 5;

pub(crate) fn print_text(devices: &[Box<dyn Device>]) {
    let snaps = snap(devices);
    if snaps.is_empty() {
        println!("(no devices detected)");
        return;
    }
    for s in &snaps {
        let kind = match s.kind {
            DeviceKind::Gpu => "GPU",
            DeviceKind::Npu => "NPU",
        };
        let name = &s.static_info.device_name;
        let vendor = &s.static_info.vendor;
        let util = s
            .dynamic
            .util_pct
            .map(|v| format!("{v:.1}%"))
            .unwrap_or_else(|| "N/A".into());
        let mem = match (s.dynamic.mem_used, s.dynamic.mem_total) {
            (Some(u), Some(t)) => format!("{} / {}", fmt_mb(u), fmt_mb(t)),
            _ => "N/A".into(),
        };
        let luid = s.static_info.adapter_luid.as_deref().unwrap_or("-");
        println!("[{kind}] {name} ({vendor}, luid={luid})  util={util}  mem={mem}");
        if !s.dynamic.processes.is_empty() {
            // Column order matches the TUI: CPU | Host | accel | accel-mem.
            println!(
                "  {:>6}  {:>6}  {:>10}  {:>6}  {:>10}  {:<30}",
                "PID", "CPU%", "HOST MEM", "GPU%", "GPU MEM", "Command",
            );
            for p in s.dynamic.processes.iter().take(TOP_N_PROCS) {
                let cpu = p
                    .cpu_pct
                    .map(|v| format!("{v:>5.1}%"))
                    .unwrap_or_else(|| "     -".into());
                let host = p
                    .host_mem_bytes
                    .map(fmt_mb)
                    .unwrap_or_else(|| "-".into());
                println!(
                    "  {:>6}  {:>6}  {:>10}  {:>5.1}%  {:>10}  {:<30}",
                    p.pid,
                    cpu,
                    host,
                    p.util_pct,
                    fmt_mb(p.mem_shared + p.mem_dedicated),
                    truncate(&p.name, 30),
                );
            }
        }
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub(crate) fn print_json(devices: &[Box<dyn Device>]) {
    let snaps = snap(devices);
    match serde_json::to_string_pretty(&snaps) {
        Ok(s) => println!("{s}"),
        Err(e) => eprintln!("json error: {e}"),
    }
}

pub(crate) fn print_csv(devices: &[Box<dyn Device>]) {
    println!("kind,name,vendor,util_pct,mem_used_bytes,mem_total_bytes,temp_c,power_w,clock_mhz");
    for d in devices {
        let k = match d.kind() {
            DeviceKind::Gpu => "gpu",
            DeviceKind::Npu => "npu",
        };
        let s = d.static_info();
        let dn = d.dynamic();
        let f = |o: Option<f32>| o.map(|v| format!("{v}")).unwrap_or_default();
        let u = |o: Option<u64>| o.map(|v| v.to_string()).unwrap_or_default();
        let u32f = |o: Option<u32>| o.map(|v| v.to_string()).unwrap_or_default();
        println!(
            "{k},\"{}\",\"{}\",{},{},{},{},{},{}",
            s.device_name.replace('"', "'"),
            s.vendor.replace('"', "'"),
            f(dn.util_pct),
            u(dn.mem_used),
            u(dn.mem_total),
            f(dn.temp_c),
            f(dn.power_w),
            u32f(dn.clock_mhz),
        );
    }
}
