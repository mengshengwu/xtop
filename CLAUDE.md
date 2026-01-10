# xtop — Claude context

A simple top for GPU and NPU. This file is context for Claude Code (and other
AI coding assistants) working in this repo. Keep it short and accurate.

## Project aim

Ship one terminal UI that shows live GPU + NPU telemetry — utilization,
memory, per-process attribution — across vendors and OSes. Start with what
we can verify on this machine; grow outwards.

## Current scope

| Platform | Status |
|---|---|
| Windows on ARM — Snapdragon X Elite | primary target; verified |
| Windows on ARM — Snapdragon X2 Elite | planned; same PDH path expected |
| Linux (Snapdragon IoT / embedded) | planned; DRM fdinfo + devfreq |
| Android (`adb shell`) | planned; vendor sysfs |
| Windows x86-64 (NVIDIA / AMD / Intel) | untested; PDH may work as-is |

## Architecture

```
src/
├── main.rs               CLI + event loop
├── sample.rs             DeviceKind | StaticInfo | DynamicInfo | ProcessEntry
├── snapshot.rs           --once text / json / csv
├── ui/mod.rs             ratatui TUI (gauges + sparkline + process table)
└── backend/
    ├── mod.rs            trait DeviceBackend { probe() -> Vec<Box<dyn Device>> }
    ├── error.rs          BackendError
    ├── pdh.rs            Windows PDH wildcard wrappers
    ├── process_name.rs   OpenProcess + QueryFullProcessImageNameW, cached
    ├── wide.rs           UTF-16 helpers
    └── win_wddm.rs       Windows WDDM/MCDM backend (GPU + NPU on one adapter set)
```

Traits: `DeviceBackend` has `probe()`; `Device` has `refresh() / static_info() /
dynamic() / kind()`. Backends gated by `cfg(target_os)` + Cargo features.
Every new platform is a new `backend/` module implementing the same traits.

## Windows data sources (the important part)

Everything in `win_wddm.rs` comes from public Windows performance counters —
the same ones Task Manager uses, so output aligns 1:1 with Task Manager.

| Counter | Used for |
|---|---|
| `\GPU Engine(*)\Utilization Percentage` | device util + per-process util |
| `\GPU Adapter Memory(*)\{Shared,Dedicated} Usage` | system-wide memory per adapter |
| `\GPU Process Memory(*)\{Shared,Dedicated} Usage` | per-process memory |
| `IDXGIAdapter4::GetDesc3` | friendly adapter name |

PDH instance naming:
- `pid_<PID>_luid_0xH_0xL_phys_N_eng_N_engtype_<Name>`  (GPU Engine)
- `pid_<PID>_luid_0xH_0xL_phys_N`                       (GPU Process Memory)
- `luid_0xH_0xL_phys_N`                                 (GPU Adapter Memory)

Device classification by engine-type set for a given LUID:
- contains `3D` → GPU
- only `Compute` → NPU
- else → GPU (conservative)

## Non-obvious facts worth knowing

- **Qualcomm DXGI VendorId on Windows on ARM is ASCII fourcc `"QCOM"` = `0x4D4F4351`**, not the PCI id `0x5143`. Match both.
- **NPU LUID is `0x0000FCEB` on X Elite**; GPU LUID is `0x0000F15B`. Don't hardcode — discover from PDH engine instances. These are the observed values, but they may change per boot or per device.
- **`\NPU Engine(*)` does NOT exist** on current X Elite drivers (30.0.220.3000). The NPU shows up as a `compute-only` entry under `\GPU Engine(*)` — that's the real source of truth.
- **DXGI does not enumerate the NPU LUID**: the Hexagon NPU appears in PDH but not in `IDXGIFactory::EnumAdapters`. `resolve_name()` handles this by synthesizing "Qualcomm Hexagon NPU" when it sees a QCOM-platform LUID that's PDH-only.
- **Memory `QueryVideoMemoryInfo` is per-process**, not system-wide. Use `\GPU Adapter Memory(*)` for the Task-Manager-matching system totals.
- **Protected processes** (PPL, some system workers) cannot be opened with `PROCESS_QUERY_LIMITED_INFORMATION`. We cache `"pid-NNN"` fallbacks so we don't retry every tick. Don't try to escalate — Windows will not let us.
- **Wildcard PDH needs `buf_size = 0` on the sizing call**. Passing a stale non-zero size returns `ERROR_SUCCESS` with zero items and silently drops data. See `WildcardCounter::sample()`.
- **Rate counters need two samples**. `--once` snapshot mode sleeps 500 ms between `probe()` and `refresh()` so the second PDH collect produces non-zero util.

## What NOT to do

- **Don't pull in Qualcomm SDKs for telemetry**. OpenCL SDK (`cl_ext_qcom.h`) exposes no HW counters. Hexagon SDK is entirely DSP-side (runs *on* Hexagon, not on host); Windows has no FastRPC shipping anyway. Hexagon Tools is just the LLVM toolchain.
- **Don't write a `\NPU Engine` probe path** — the counter class doesn't exist on current drivers. NPU discovery goes through `\GPU Engine` + Compute-only classification.
- **Don't add D3DKMT FFI** unless you have a real gap. PDH covers every number Task Manager shows.
- **Don't hardcode vendor names from DXGI description string**. Match vendor id numerically (`0x4D4F4351 | 0x5143 = Qualcomm`, `0x10DE = NVIDIA`, `0x1002 = AMD`, `0x8086 = Intel`).

## Build and run

```
cargo build --release
cargo run -- --help
cargo run -- --once            # text snapshot
cargo run -- --once --json     # JSON
cargo run                      # TUI (q/Esc to quit, +/- resize proc table)
```

MSRV: Rust 1.88, edition 2024.

## Verification

The ground-truth comparison is **Windows Task Manager**:
1. `Performance` tab — GPU / NPU util%, shared/dedicated memory.
2. `Details` tab — right-click header → add GPU, GPU engine, Dedicated GPU memory, Shared GPU memory columns.
3. xtop's numbers should track within a few percent (different sampling windows cause small jitter).

To force NPU load for testing: enable Windows Studio Effects on the camera, or toggle Live Captions (`Win+Ctrl+L`) on a Copilot+ PC.

## TUI iteration (Claude-facing)

The TUI cannot be "seen" from inside Claude. Use the `fixture` feature to
render a deterministic frame against a synthetic backend and capture it as
ASCII text — both for manual inspection and for insta snapshot tests.

Scenarios live in `src/backend/fixture.rs` (`empty | typical | stress | edge`).
`TestBackend` render path + text dump is in `src/snapshot_render.rs`.
Snapshots are checked into `src/snapshots/`.

```
# Print one frame to stdout (for eyeballing):
cargo run --features fixture -- --render-snapshot typical --size 120x40
cargo run --features fixture -- --render-snapshot stress  --size 140x50 --snapshot-top-n 20

# Iterate: change ui/mod.rs, re-run the snapshot suite, read the diff:
cargo test --features fixture
INSTA_UPDATE=always cargo test --features fixture   # accept intended changes
```

The `fixture` feature is dev-only; no synthetic data is compiled into the
default binary. The production `cargo run` / `cargo run -- --once` paths are
untouched.

## Conventions

- All user-facing text / code / comments / commit messages are English.
- Commit at natural milestones (device-level, per-process, docs, ...). Not every WIP step.
- Avoid comments that restate the code; keep comments for "why" / non-obvious facts (see this file for the kinds of facts that belong in code comments vs. here).
