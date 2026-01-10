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
