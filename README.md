# xtop

A simple `top`.

One terminal UI that shows live GPU + NPU telemetry — utilization, memory,
per-process attribution — across vendors and OSes.

## Platform status

| Platform                              | Status                             |
| ------------------------------------- | ---------------------------------- |
| Linux (NVIDIA, incl. WSL2)            | supported                          |
| Windows on ARM — Snapdragon X Elite   | supported                          |
| Linux (AMD / Intel / embedded SoC)    | not yet                            |
| Android (`adb shell`)                 | not yet                            |
| Windows x86-64 (NVIDIA / AMD / Intel) | untested — PDH path may work as-is |

## Install

Requires Rust 1.88+ (edition 2024).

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
