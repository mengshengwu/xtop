# xtop

A simple `top`.

One terminal UI that shows live GPU + NPU telemetry — utilization, memory,
per-process attribution — across vendors and OSes. Numbers are sourced from
the same counters Task Manager / `nvidia-smi` read, so they line up 1:1.

```
┌ xtop ──────────────────────────────────────────────────────────────────────────────┐
│RAM[|||||||||||||         10.06Gi / 15.44Gi]  SWP[|              0.01Gi / 4.00Gi]   │
│┌CPU────────────────────────────────────────────┐┌────────────┐                     │
││100%│⠄⡐⠢⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤⠤│ │CPU   Use   │                     │
││    └────────────────────────────────────────── │All    6%   │                     │
│└────────────────────────────────────────────────┘└────────────┘                     │
│GPU 0 [NVIDIA GeForce RTX 5070 Ti] NVIDIA                                            │
│CLK 420MHz  TEMP 49°C  POW 35.5 W  PROCS 3  DRV 595.79                               │
│GPU[||                2%(eff 2%)]  MEM[||||||||||||         8.64Gi / 15.92Gi]        │
│...                                                                                  │
│ PID↓  CPU%  HOST MEM  GPU%  GPU MEM  NPU%  NPU MEM  Command                         │
│ 4242  12.4   1.50Gi   18.3    768Mi     -        -  chrome                          │
└─────────────────────────────────────────────────────────────────────────────────────┘
```

## Platform status

| Platform                                  | Status                            |
| ----------------------------------------- | --------------------------------- |
| Windows on ARM — Snapdragon X Elite       | primary target, verified          |
| Windows on ARM — Snapdragon X2 Elite      | planned                           |
| Linux (NVIDIA, incl. WSL2)                | supported                         |
| Linux (AMD / Intel / embedded SoC)        | not yet                           |
| Android (`adb shell`)                     | not yet                           |
| Windows x86-64 (NVIDIA / AMD / Intel)     | untested — PDH path may work as-is |

## Install

Rust 1.88+, edition 2024.

```sh
cargo install --path .
# or
cargo build --release
./target/release/xtop
```

No system-level NVIDIA driver dependency at build time: the Linux backend
`dlopen`s `libnvidia-ml.so.1` at runtime and degrades cleanly if it's
missing.

## Usage

```sh
xtop                     # TUI
xtop --once              # one-shot text snapshot
xtop --once --json       # one-shot JSON snapshot
xtop --once --csv        # one-shot CSV snapshot
xtop -d 500              # TUI, 500 ms refresh
```

Keybindings (TUI):

| Key       | Action                                    |
| --------- | ----------------------------------------- |
| `q`, Esc  | quit                                      |
| `+` / `-` | grow / shrink the process-table row count |
| `F6`      | cycle sort column                         |
| click     | click a column header or CPU-legend row   |

## Data sources

**Windows (PDH counters).** Same data source as Task Manager:
`\GPU Engine(*)\Utilization Percentage`,
`\GPU Adapter Memory(*)\{Shared,Dedicated} Usage`,
`\GPU Process Memory(*)\{Shared,Dedicated} Usage`, and
`IDXGIAdapter4::GetDesc3` for friendly names. Device classification —
GPU vs NPU — is inferred from the engine types present for each adapter
LUID (`3D` → GPU, `Compute`-only → NPU). Task Manager agreement is the
correctness bar; `CLAUDE.md` has the non-obvious facts about
Windows-on-ARM adapter enumeration.

**Linux (NVML).** `libnvidia-ml.so.1` is `dlopen`ed at probe time. For each
NVIDIA GPU we pull utilization, memory, temperature, power, clock, and
per-process CUDA / graphics processes. Under WSL2 NVML's process
enumeration returns empty (Microsoft's `dxgkrnl` paravirt driver doesn't
plumb it through), so xtop falls back to scanning `/proc/*/fd/` for
handles on `/dev/dxg` (and `/dev/nvidia*` on bare metal).

## Repo layout

```
src/
├── main.rs                 CLI + dispatch
├── sample.rs               DeviceKind | StaticInfo | DynamicInfo | ProcessEntry
├── snapshot.rs             --once text / JSON / CSV
├── snapshot_render.rs      headless render for insta tests
├── backend/
│   ├── mod.rs              Device + DeviceBackend traits, all_backends()
│   ├── error.rs            BackendError
│   ├── pdh.rs              Windows PDH wildcard wrapper
│   ├── win_wddm.rs         Windows WDDM/MCDM backend (GPU + NPU)
│   ├── host_proc.rs        Windows per-process CPU%/RSS
│   ├── host_mem.rs         Windows RAM/commit
│   ├── process_name.rs     Windows PID → basename cache
│   ├── wide.rs             UTF-16 helpers
│   ├── nvml.rs             Linux NVIDIA backend (dlopen NVML)
│   ├── linux_proc.rs       Linux per-process /proc sampler
│   ├── linux_host.rs       Linux /proc/meminfo + /proc/stat samplers
│   └── fixture.rs          Synthetic backend (feature-gated, tests only)
└── ui/
    ├── mod.rs              event loop + top-level render orchestration
    ├── state.rs            AppState / SortState / ClickMap / CpuUi / DeviceUi
    ├── widgets.rs          bracket_bar + fmt_gi + palette
    ├── device.rs           per-device title/stats/bars/chart
    ├── host.rs             RAM/SWP strip + CPU chart/legend
    └── process_table.rs    unified process table + sort
```

Add a new platform or vendor by dropping a module into `backend/` that
implements `trait DeviceBackend` and registering it in
`backend::all_backends()` under the right `#[cfg]` gate. UI, sample, and
snapshot code stay unchanged.

## Testing

```sh
cargo test --features fixture
```

23 tests run: 5 ratatui snapshot tests (via `insta`) rendering the TUI
against a synthetic backend in four scenarios (`empty | typical | stress |
edge`), plus unit tests for `/proc` parsing, CPU% math, and the
process-table sort.

To iterate on the TUI from a headless environment:

```sh
cargo run --features fixture -- --render-snapshot typical --size 120x40
INSTA_UPDATE=always cargo test --features fixture  # accept intended changes
```

## License

Dual-licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE)
at your option. Contributions are accepted under the same terms.
