//! Everyday-latency benchmarks for the editor loop.
//!
//! These are not correctness tests — every case prints a timing line and
//! passes. They exist so a performance change can be stated as a number
//! instead of a feeling, on the machine that matters (a thin-and-light
//! laptop, not a CI box with a desktop CPU).
//!
//! Each case is one thing a developer does hundreds of times an hour:
//! open the editor, open a real-sized file, type, scroll, and sit on an
//! idle frame. They run through the same production key/render paths the
//! e2e suite uses, so a win here is a win the user feels.
//!
//! Run:
//!
//! ```text
//! cargo test --release --test perf_bench -- --ignored --nocapture --test-threads=1
//! ```
//!
//! `--test-threads=1` matters: these measure wall time, and a 12-thread
//! U-series laptop will happily thermally throttle two benchmarks into
//! each other's numbers.

mod common;

use common::harness::EditorTestHarness;
use crossterm::event::{KeyCode, KeyModifiers};
use std::time::{Duration, Instant};

// ============================ measurement ============================

/// Sorted timings for one case.
struct Samples {
    name: &'static str,
    unit: &'static str,
    times: Vec<Duration>,
}

impl Samples {
    fn new(name: &'static str, unit: &'static str, mut times: Vec<Duration>) -> Self {
        times.sort_unstable();
        Self { name, unit, times }
    }

    fn quantile(&self, q: f64) -> Duration {
        if self.times.is_empty() {
            return Duration::ZERO;
        }
        let last = self.times.len() - 1;
        let idx = ((self.times.len() as f64 - 1.0) * q).round() as usize;
        self.times[idx.min(last)]
    }

    /// One machine-diffable line per case, so before/after runs can be
    /// compared field by field.
    fn report(&self) {
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        println!(
            "PERF {name:<28} n={n:<5} min={min:>9.3}ms  p50={p50:>9.3}ms  p90={p90:>9.3}ms  max={max:>9.3}ms  ({unit})",
            name = self.name,
            n = self.times.len(),
            min = ms(self.quantile(0.0)),
            p50 = ms(self.quantile(0.5)),
            p90 = ms(self.quantile(0.9)),
            max = ms(self.quantile(1.0)),
            unit = self.unit,
        );
    }
}

/// Run `iters` timed iterations after `warmup` untimed ones.
///
/// The warmup exists because the first pass through a code path on a
/// cold branch predictor / cold page cache is not what the user feels on
/// the hundredth keystroke.
fn bench<F: FnMut()>(
    name: &'static str,
    unit: &'static str,
    warmup: usize,
    iters: usize,
    mut body: F,
) {
    for _ in 0..warmup {
        body();
    }

    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let start = Instant::now();
        body();
        times.push(start.elapsed());
    }

    Samples::new(name, unit, times).report();
}

// ============================== fixtures ==============================

/// Deterministic pseudo-random source, so every run — and every build
/// under comparison — sees byte-identical input.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        // Numerical Recipes constants; any full-period LCG will do.
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn pick<'a>(&mut self, options: &[&'a str]) -> &'a str {
        options[(self.next() as usize) % options.len()]
    }
}

/// Rust-shaped source of roughly `lines` lines. Shaped rather than random
/// because the renderer's cost is dominated by syntax highlighting, and
/// highlighting a wall of identical tokens would flatter it.
fn rust_source(lines: usize) -> String {
    const TYPES: &[&str] = &[
        "usize", "u64", "String", "&str", "Duration", "PathBuf", "bool",
    ];
    const NAMES: &[&str] = &[
        "buffer", "viewport", "cursor", "token", "layout", "segment", "offset", "column", "range",
        "frame", "cache", "width", "index", "span", "row", "cell",
    ];
    const VERBS: &[&str] = &[
        "measure", "resolve", "advance", "collect", "render", "clamp",
    ];

    let mut rng = Lcg(0x5eed_1234);
    let mut out = String::with_capacity(lines * 48);

    out.push_str(
        "use std::collections::HashMap;\nuse std::path::PathBuf;\nuse std::time::Duration;\n\n",
    );

    let mut line = out.lines().count();
    while line < lines {
        let name = rng.pick(NAMES);
        let verb = rng.pick(VERBS);
        let ty = rng.pick(TYPES);

        out.push_str(&format!(
            "/// {} the {} before the next frame.\n",
            verb, name
        ));
        out.push_str(&format!(
            "pub fn {}_{}(input: &{}, limit: usize) -> {} {{\n",
            verb, name, ty, ty
        ));
        out.push_str(&format!("    let mut {} = Default::default();\n", name));
        out.push_str("    for (i, item) in input.iter().enumerate() {\n");
        out.push_str(&format!(
            "        if i >= limit || item.is_{}() {{\n",
            rng.pick(NAMES)
        ));
        out.push_str(&format!(
            "            {} = compute(item, \"{}\", {});\n",
            name,
            rng.pick(NAMES),
            rng.next() % 512
        ));
        out.push_str("            break;\n");
        out.push_str("        }\n");
        out.push_str("    }\n");
        out.push_str(&format!("    {}\n", name));
        out.push_str("}\n\n");

        line += 12;
    }

    out
}

/// One line, no newline at all — the shape that historically pinned a core
/// (see `scripts/gen-single-line-bench.py`).
fn single_line(bytes: usize) -> String {
    const WORDS: &[&str] = &[
        "fresh", "buffer", "token", "render", "viewport", "cursor", "piece", "tree", "wrap",
        "grapheme", "layout", "segment", "offset", "column", "insert", "delete", "scroll",
    ];

    let mut rng = Lcg(0xfeed_9876);
    let mut out = String::with_capacity(bytes + 16);
    while out.len() < bytes {
        out.push_str(rng.pick(WORDS));
        out.push(' ');
    }
    out
}

/// 120x40 is a maximised terminal on a 14" laptop — the size the numbers
/// should describe.
const COLS: u16 = 120;
const ROWS: u16 = 40;

fn harness_with(
    filename: &'static str,
    content: &str,
) -> (EditorTestHarness, common::fixtures::TestFixture) {
    let mut harness = EditorTestHarness::new(COLS, ROWS).expect("harness");
    let fixture = harness
        .load_buffer_from_text_named(filename, content)
        .expect("load fixture");
    (harness, fixture)
}

// ============================== benchmarks ==============================

/// Cold editor construction — everything between process start and the
/// first frame, minus plugin loading (the harness isolates that out).
#[test]
#[ignore = "performance benchmark"]
fn perf_editor_startup() {
    bench("editor_startup", "per startup", 2, 20, || {
        let mut harness = EditorTestHarness::new(COLS, ROWS).expect("harness");
        harness.render().expect("render");
    });
}

/// Opening a real-sized source file: read, detect language, highlight,
/// lay out, and paint the first frame.
#[test]
#[ignore = "performance benchmark"]
fn perf_open_20k_line_file() {
    let source = rust_source(20_000);
    println!(
        "PERF fixture: {} bytes, {} lines",
        source.len(),
        source.lines().count()
    );

    let fixture = common::fixtures::TestFixture::new("bench_open.rs", &source).expect("fixture");

    bench("open_20k_line_file", "per open", 1, 10, || {
        let mut harness = EditorTestHarness::new(COLS, ROWS).expect("harness");
        harness.open_file(&fixture.path).expect("open");
    });
}

/// The number that decides whether an editor feels alive: one keypress,
/// through the production key handler, to a painted frame.
#[test]
#[ignore = "performance benchmark"]
fn perf_keystroke_latency() {
    let (mut harness, _fixture) = harness_with("bench_type.rs", &rust_source(20_000));

    // Type in the middle of the file, not at the top — the interesting
    // costs (re-highlight, re-wrap, viewport math) scale with what is
    // above the cursor.
    for _ in 0..400 {
        harness
            .send_key(KeyCode::Down, KeyModifiers::NONE)
            .expect("down");
    }

    let mut ch = 'a';
    bench("keystroke_latency", "per keystroke", 50, 400, || {
        harness
            .send_key(KeyCode::Char(ch), KeyModifiers::NONE)
            .expect("key");
        ch = if ch == 'z' {
            'a'
        } else {
            (ch as u8 + 1) as char
        };
    });
}

/// Held-PageDown: the whole viewport turns over every frame, so nothing
/// can be reused from the previous one.
#[test]
#[ignore = "performance benchmark"]
fn perf_page_down_scroll() {
    let (mut harness, _fixture) = harness_with("bench_scroll.rs", &rust_source(20_000));

    bench("page_down_scroll", "per page", 10, 200, || {
        harness
            .send_key(KeyCode::PageDown, KeyModifiers::NONE)
            .expect("pagedown");
    });
}

/// Mouse-wheel scrolling, which moves by a few lines rather than a page
/// and therefore reveals per-frame fixed costs more clearly.
#[test]
#[ignore = "performance benchmark"]
fn perf_wheel_scroll() {
    let (mut harness, _fixture) = harness_with("bench_wheel.rs", &rust_source(20_000));

    bench("wheel_scroll", "per wheel tick", 10, 300, || {
        harness.mouse_scroll_down(10, 10).expect("wheel");
    });
}

/// An idle frame. The editor repaints on a timer even when nothing
/// changed, so this is the floor under everything else — and on a laptop
/// it is also the battery cost of leaving the editor open.
#[test]
#[ignore = "performance benchmark"]
fn perf_idle_render() {
    let (mut harness, _fixture) = harness_with("bench_idle.rs", &rust_source(20_000));

    bench("idle_render", "per frame", 20, 300, || {
        harness.render().expect("render");
    });
}

/// 500 KB on a single line with no newline — minified JS, a pasted log
/// line, a base64 blob. Historically the worst shape for a text editor.
#[test]
#[ignore = "performance benchmark"]
fn perf_long_single_line() {
    let (mut harness, _fixture) = harness_with("bench_long.txt", &single_line(500_000));

    bench("long_line_arrow_right", "per keypress", 20, 200, || {
        harness
            .send_key(KeyCode::Right, KeyModifiers::NONE)
            .expect("right");
    });
}
