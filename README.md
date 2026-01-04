# xtop

A simple top for GPU and NPU — one `top`-style view that covers both at once, with per-process attribution.

```
┌ xtop — q/Esc quit   +/- procs (5) ────────────────────────────────┐
│ ┌ GPU: Qualcomm(R) Adreno(TM) X1-85 GPU [Qualcomm] ─────────────┐ │
│ │ util  [████░░░░░░░░░░░░░░░░]  18.4%                          │ │
│ │ mem   [██░░░░░░░░░░░░░░░░░░]  0.82 / 15.04 GiB               │ │
│ │ luid 0x00000000_0x0000F15B   17 procs                        │ │
│ │ ▁▂▅█▇▅▃▂▁▂▄▇█▆▄                                              │ │
│ │  PID  Name                   Util    Shared    Dedic.        │ │
│ │ 16416 Code.exe              12.3%   315 MiB    0 MiB         │ │
│ │ 17104 msedgewebview2.exe     4.1%    62 MiB    0 MiB         │ │
│ │  ...                                                         │ │
│ ├ NPU: Qualcomm Hexagon NPU [Qualcomm] ─────────────────────────┤ │
│ │ util  [█░░░░░░░░░░░░░░░░░░░]   3.2%                          │ │
│ │ mem   [░░░░░░░░░░░░░░░░░░░░]  0 MiB / 16 GiB                 │ │
│ │  ...                                                         │ │
│ └──────────────────────────────────────────────────────────────┘ │
└──────────────────────────────────────────────────────────────────┘
```

## Status

| Platform | GPU | NPU | Notes |
|---|---|---|---|
| Windows on ARM — Snapdragon X Elite | ✅ | ✅ | first-class target; matches Task Manager 1:1 |
| Windows on ARM — Snapdragon X2 Elite | 🚧 | 🚧 | planned; same PDH path should work |
| Linux (Snapdragon IoT / embedded) | 🚧 | 🚧 | planned, via DRM fdinfo + devfreq/sysfs |
| Android (adb shell) | 🚧 | 🚧 | planned, via `/proc` + vendor sysfs |
| Windows x86-64 (NVIDIA / AMD / Intel iGPU) | 🚧 | — | PDH counters likely work as-is for GPUs; unverified |

## Usage

```
xtop                       # interactive TUI, refresh every second
xtop -d 500                # 500 ms refresh (range 100–99900)
xtop --once                # one-shot text snapshot
xtop --once --format json  # or: xtop --json
xtop --once --format csv   # or: xtop --csv
```

TUI keys:

- `q` / `Esc` — quit
- `+` / `-` — grow / shrink the per-device process table (0..20 rows)

## Build

```
cargo build --release
```

Requires Rust 1.88+ (edition 2024).

## Data sources

Everything comes from public Windows performance counters — the same ones Task Manager uses — so you can trust the numbers line up.

- `\GPU Engine(*)\Utilization Percentage` — per-(process, adapter, engine) utilization
- `\GPU Adapter Memory(*)\{Shared,Dedicated} Usage` — system-wide memory per adapter
- `\GPU Process Memory(*)\{Shared,Dedicated} Usage` — per-process memory
- `IDXGIAdapter4::GetDesc3` — friendly device names

Device classification by engine-type set: `3D` present → GPU, `Compute`-only → NPU.

## Roadmap

- Snapdragon X2 Elite (should work with current Windows backend; just needs verification)
- Linux backend via DRM `fdinfo` (Mesa/panfrost-style) for Snapdragon-based IoT boards
- Android backend for `adb shell xtop`, reading vendor sysfs
- NVIDIA / AMD / Intel GPU coverage on Windows x86-64 — mostly a matter of testing; NVML for extra fields

## License

TBD.
