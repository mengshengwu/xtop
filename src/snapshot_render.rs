//! Headless render path: draw one frame with `TestBackend`, dump the buffer as
//! plain ASCII. Used both by `--render-snapshot` at the CLI and by integration
//! tests. Style bytes are intentionally dropped — text-only snapshots stay
//! readable and diffable.

use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

use crate::backend::Device;
use crate::backend::fixture::{FixtureBackend, Scenario};
use crate::backend::DeviceBackend;
use crate::ui;

pub(crate) fn render_scenario_to_string(
    scenario: Scenario,
    width: u16,
    height: u16,
    top_n: usize,
    warmup: usize,
) -> String {
    let mut devices: Vec<Box<dyn Device>> = FixtureBackend::new(scenario)
        .probe()
        .unwrap_or_default();

    let (mut state, mut app) = ui::make_state(&devices, top_n);

    // Inject deterministic host-side signals so snapshot tests exercise the
    // RAM strip + CPU panel without touching real PDH / MEMORYSTATUSEX.
    app.host_mem.set(
        gib(24),           // ram used
        gib(64),           // ram total
        gib(2),             // swap used
        gib(4),             // swap total
    );
    let cores: Vec<f32> = (0..12)
        .map(|i| 10.0 + (i as f32) * 4.0)
        .collect();
    for t in 0..warmup {
        // Slight drift across warmup frames so the chart isn't flat.
        let total = 25.0 + (t as f32) * 0.5;
        let tick_cores: Vec<f32> = cores
            .iter()
            .enumerate()
            .map(|(i, v)| (*v + (t as f32) * (i as f32 + 1.0) * 0.1) % 100.0)
            .collect();
        app.cpu.push(total.min(100.0), &tick_cores);
    }

    for _ in 0..warmup {
        for (d, s) in devices.iter_mut().zip(state.iter_mut()) {
            let _ = d.refresh();
            ui::push_samples(s, d.as_ref());
        }
    }

    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("TestBackend init");
    terminal
        .draw(|f| ui::render(f, &devices, &state, &app))
        .expect("TestBackend draw");

    buffer_to_string(terminal.backend().buffer())
}

pub(crate) fn buffer_to_string(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = String::with_capacity((area.width as usize + 1) * area.height as usize);
    for y in 0..area.height {
        for x in 0..area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        // Trim trailing spaces per line — makes snapshots much easier to diff
        // when only a sub-region changes.
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('\n');
    }
    out
}

fn gib(n: u64) -> u64 {
    n * (1u64 << 30)
}

pub(crate) fn parse_size(s: &str) -> Option<(u16, u16)> {
    let (w, h) = s.split_once(['x', 'X'])?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(scenario: Scenario, w: u16, h: u16, top_n: usize) -> String {
        render_scenario_to_string(scenario, w, h, top_n, 30)
    }

    #[test]
    fn typical_120x40() {
        insta::assert_snapshot!(render(Scenario::Typical, 120, 40, 5));
    }

    #[test]
    fn typical_80x24() {
        insta::assert_snapshot!(render(Scenario::Typical, 80, 24, 5));
    }

    #[test]
    fn stress_120x40() {
        insta::assert_snapshot!(render(Scenario::Stress, 120, 40, 20));
    }

    #[test]
    fn edge_values_120x40() {
        insta::assert_snapshot!(render(Scenario::EdgeValues, 120, 40, 5));
    }

    #[test]
    fn empty_80x24() {
        insta::assert_snapshot!(render(Scenario::Empty, 80, 24, 5));
    }
}
