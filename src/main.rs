mod backend;
mod sample;
mod snapshot;
#[cfg(feature = "fixture")]
mod snapshot_render;
mod ui;

use std::time::Duration;

use clap::{Parser, ValueEnum};

#[derive(Copy, Clone, Debug, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
    Csv,
}

#[derive(Parser, Debug)]
#[command(
    name = "xtop",
    about = "A simple top for GPU and NPU.",
    version
)]
struct Args {
    /// Print a single snapshot and exit instead of the TUI.
    #[arg(long)]
    once: bool,

    /// Output format for snapshot mode.
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,

    /// JSON snapshot shortcut (equivalent to --once --format json).
    #[arg(long)]
    json: bool,

    /// CSV snapshot shortcut (equivalent to --once --format csv).
    #[arg(long)]
    csv: bool,

    /// TUI refresh interval in milliseconds. Clamped to [100, 99900].
    #[arg(short = 'd', long = "interval", default_value_t = 1000)]
    interval_ms: u64,

    /// Render one frame against a synthetic scenario and print it as ASCII.
    /// Scenarios: empty | typical | stress | edge.
    #[cfg(feature = "fixture")]
    #[arg(long, value_name = "SCENARIO")]
    render_snapshot: Option<String>,

    /// Terminal size for --render-snapshot (WxH).
    #[cfg(feature = "fixture")]
    #[arg(long, value_name = "WxH", default_value = "120x40")]
    size: String,

    /// Process-table row count for --render-snapshot.
    #[cfg(feature = "fixture")]
    #[arg(long, default_value_t = 5)]
    snapshot_top_n: usize,

    /// Dump raw `\GPU Engine(*)\Utilization Percentage` rows for N ticks
    /// and the computed per-device util, then exit. For diagnosing why the
    /// TUI shows unexpected values.
    #[arg(long, value_name = "TICKS")]
    debug_engines: Option<usize>,
}

fn main() -> anyhow::Result<()> {
    let mut args = Args::parse();
    if args.json {
        args.once = true;
        args.format = OutputFormat::Json;
    } else if args.csv {
        args.once = true;
        args.format = OutputFormat::Csv;
    }

    #[cfg(feature = "fixture")]
    if let Some(scn) = args.render_snapshot.as_deref() {
        let scenario = backend::fixture::Scenario::parse(scn).ok_or_else(|| {
            anyhow::anyhow!("unknown scenario '{scn}' (expected empty|typical|stress|edge)")
        })?;
        let (w, h) = snapshot_render::parse_size(&args.size)
            .ok_or_else(|| anyhow::anyhow!("invalid --size '{}' (expected WxH)", args.size))?;
        // 30 warm-up frames populate the sparkline without filling the whole
        // 120-sample history — keeps snapshots visually interesting.
        let out = snapshot_render::render_scenario_to_string(
            scenario,
            w,
            h,
            args.snapshot_top_n,
            30,
        );
        print!("{out}");
        return Ok(());
    }

    let mut devices = backend::probe_all();
    for d in devices.iter_mut() {
        let _ = d.refresh();
    }

    if let Some(ticks) = args.debug_engines {
        return run_debug_engines(&mut devices, ticks.max(1));
    }

    if args.once {
        // Rate counters need two samples separated in time. probe()'s
        // initial collect + refresh()'s second collect are only milliseconds
        // apart, which yields zero util. Sleep briefly and refresh again.
        std::thread::sleep(Duration::from_millis(500));
        for d in devices.iter_mut() {
            let _ = d.refresh();
        }
        match args.format {
            OutputFormat::Text => snapshot::print_text(&devices),
            OutputFormat::Json => snapshot::print_json(&devices),
            OutputFormat::Csv => snapshot::print_csv(&devices),
        }
        return Ok(());
    }

    let ms = args.interval_ms.clamp(100, 99_900);
    ui::run(devices, Duration::from_millis(ms))?;
    Ok(())
}

#[cfg(windows)]
fn run_debug_engines(
    devices: &mut [Box<dyn backend::Device>],
    ticks: usize,
) -> anyhow::Result<()> {
    use backend::pdh::EngineUtilQuery;
    use std::collections::BTreeMap;

    println!("Detected devices:");
    for (i, d) in devices.iter().enumerate() {
        let s = d.static_info();
        println!(
            "  [{i}] kind={:?}  name={}  luid={}",
            d.kind(),
            s.device_name,
            s.adapter_luid.as_deref().unwrap_or("-"),
        );
    }
    println!();

    let mut q = EngineUtilQuery::open()?;
    // Prime; first sample returns zeros but warms up the rate counters.
    let _ = q.sample();

    for t in 0..ticks {
        std::thread::sleep(Duration::from_millis(500));
        let rows = q.sample().unwrap_or_default();

        // Aggregate per (luid, engtype) so the output stays compact.
        let mut sums: BTreeMap<(String, String), f64> = BTreeMap::new();
        let mut nonzero = 0usize;
        for (meta, v) in &rows {
            if *v <= 0.0 {
                continue;
            }
            nonzero += 1;
            let key = (
                meta.luid.clone().unwrap_or_else(|| "-".into()),
                meta.engtype.clone().unwrap_or_else(|| "-".into()),
            );
            *sums.entry(key).or_insert(0.0) += v;
        }

        println!(
            "tick {t}: {} rows, {} non-zero",
            rows.len(),
            nonzero
        );
        for ((luid, engtype), sum) in &sums {
            println!("  luid={luid}  engtype={engtype:<16}  sum={sum:>6.2}%");
        }

        // Also run the normal refresh() so the computed device util can be
        // compared against the raw aggregation above.
        for (i, d) in devices.iter_mut().enumerate() {
            let _ = d.refresh();
            println!(
                "  device[{i}] computed util = {:>6.2}%",
                d.dynamic().util_pct.unwrap_or(0.0)
            );
        }
        println!();
    }
    Ok(())
}

#[cfg(not(windows))]
fn run_debug_engines(
    _devices: &mut [Box<dyn backend::Device>],
    _ticks: usize,
) -> anyhow::Result<()> {
    anyhow::bail!("--debug-engines is only supported on Windows");
}
