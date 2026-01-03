mod backend;
mod sample;
mod snapshot;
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
    about = "nvtop-like GPU/NPU monitor (Snapdragon X Elite first)",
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
