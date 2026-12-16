//! This build against the previous release, in one process, on the same
//! inputs.
//!
//! Each input is converted by both through three entry points: the plain
//! call, the streaming call with a page URL and an ignore set (8 KiB pieces,
//! what a crawler runs), and the streaming call fed 251 byte pieces. The two
//! builds take turns sample by sample, so whatever else the machine does
//! lands on both. A third column times the release against itself the same
//! way: that difference is the noise of the run, and a difference between
//! the builds that is not larger than it says nothing.
//!
//! A counting allocator reports, for one conversion, how many allocations it
//! made and the most bytes it held at once.
//!
//! Run with `cargo bench --bench against_release`. Set `AGAINST_RELEASE_MS`
//! to the time spent per input and entry point, in milliseconds (default
//! 1500).
//!
//! Wall time on a shared machine moves by a few percent with nothing
//! changed, and so does the same code laid out at other addresses. For a
//! measure that does not, `instructions.sh` runs single conversions under
//! callgrind and prints the instructions each build executes:
//! `against_release --count <release|this> <entry> <input> <n>` converts the
//! input `n` times and prints nothing.
//!
//! The converter returns its output in one piece when the input ends, in the
//! release and in this build alike, so there is no first output byte to time.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        System.dealloc(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        if new_size >= layout.size() {
            let live = LIVE.fetch_add(new_size - layout.size(), Ordering::Relaxed) + new_size
                - layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        } else {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[derive(Clone, Copy, PartialEq)]
enum Build {
    Release,
    This,
}

#[derive(Clone, Copy)]
enum Entry {
    Plain,
    Streaming,
    SmallPieces,
}

impl Entry {
    fn name(self) -> &'static str {
        match self {
            Entry::Plain => "plain",
            Entry::Streaming => "streaming-8k",
            Entry::SmallPieces => "streaming-251",
        }
    }
}

struct Options {
    url: Option<url::Url>,
    ignore: Option<HashSet<String>>,
}

fn convert(runtime: &tokio::runtime::Runtime, build: Build, entry: Entry, html: &str, o: &Options) -> String {
    match (build, entry) {
        (Build::Release, Entry::Plain) => {
            html2md_released::rewrite_html_custom_with_url(html, &o.ignore, false, &o.url)
        }
        (Build::This, Entry::Plain) => {
            html2md::rewrite_html_custom_with_url(html, &o.ignore, false, &o.url)
        }
        (Build::Release, Entry::Streaming) => runtime.block_on(
            html2md_released::rewrite_html_custom_with_url_streaming(html, &o.ignore, false, &o.url),
        ),
        (Build::This, Entry::Streaming) => runtime.block_on(
            html2md::rewrite_html_custom_with_url_streaming(html, &o.ignore, false, &o.url),
        ),
        (Build::Release, Entry::SmallPieces) => runtime.block_on(
            html2md_released::rewrite_html_custom_with_url_and_chunk(html, &o.ignore, false, &o.url, 251),
        ),
        (Build::This, Entry::SmallPieces) => runtime.block_on(
            html2md::rewrite_html_custom_with_url_and_chunk(html, &o.ignore, false, &o.url, 251),
        ),
    }
}

// ---------------------------------------------------------------------------
// Inputs.
// ---------------------------------------------------------------------------

fn fixture(name: &str) -> Option<String> {
    let bytes = std::fs::read(format!("../test-samples/{name}")).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Prose, links and lists. No table, and every heading after a block.
fn no_tables() -> String {
    let mut html = String::from("<html><body><main><h1>Field guide</h1>");
    for n in 0..1_200 {
        html.push_str(&format!(
            "<section><h2>Chapter {n}</h2><p>Check the enclosure, the wiring and the seals, then record the \
condition in the <a href=\"/log/{n}\">service log</a> with <strong>today's</strong> date and <em>your</em> initials.</p>\
<ul><li>Disconnect the instrument</li><li>Wait ten seconds</li><li>Restore power</li></ul></section>"
        ));
    }
    html.push_str("</main></body></html>");
    html
}

/// Two thousand tables of three columns and five rows, written with `<td>`.
fn many_small_tables() -> String {
    let mut html = String::from("<html><body>");
    for n in 0..2_000 {
        html.push_str(&format!("<h3>Plan group {n}</h3><table><tr><td>Plan</td><td>Price</td><td>Devices</td></tr>"));
        for row in 0..4 {
            html.push_str(&format!("<tr><td>Tier {row}</td><td>{} USD</td><td>{}</td></tr>", 19 + row * 30, 5 * (row + 1)));
        }
        html.push_str("</table>");
    }
    html.push_str("</body></html>");
    html
}

/// One table of sixty thousand rows with a `<th>` header.
fn huge_table() -> String {
    let mut html = String::from("<html><body><table><thead><tr><th>Id</th><th>Name</th><th>Value</th><th>Note</th></tr></thead><tbody>");
    for n in 0..60_000 {
        html.push_str(&format!(
            "<tr><td>{n}</td><td>row {n}</td><td>{}</td><td>checked <a href=\"/r/{n}\">ok</a></td></tr>",
            n * 7 % 1000
        ));
    }
    html.push_str("</tbody></table></body></html>");
    html
}

/// Twenty thousand headings, half of them right after inline content.
fn heading_dense() -> String {
    let mut html = String::from("<html><body><main>");
    for n in 0..10_000 {
        html.push_str(&format!(
            "<h2>Procedure {n}</h2><p>Check the seals.</p><a href=\"/p/{n}\">permalink</a><h3>Step {n}</h3><span>Done.</span>"
        ));
    }
    html.push_str("</main></body></html>");
    html
}

/// A page laid out with nested tables, the way old sites and mail are.
fn layout_tables() -> String {
    let mut html = String::from("<html><body><table border=\"0\" cellpadding=\"0\" cellspacing=\"0\" width=\"85%\"><tr><td><table border=\"0\" cellpadding=\"0\" cellspacing=\"0\">");
    for n in 0..6_000 {
        html.push_str(&format!(
            "<tr><td align=\"right\" valign=\"top\">{n}.</td><td><a href=\"/vote/{n}\">up</a></td><td><a href=\"https://example.com/story/{n}\">Story number {n} about instruments</a> (example.com)</td></tr>\
<tr><td colspan=\"2\"></td><td>{} points by user{n} 3 hours ago | <a href=\"/item/{n}\">42 comments</a></td></tr><tr style=\"height:5px\"></tr>",
            n % 500
        ));
    }
    html.push_str("</table></td></tr></table></body></html>");
    html
}

/// A real article repeated until it is over three megabytes.
fn large_page() -> Option<String> {
    let article = fixture("wiki/en-wikipedia-org_wiki_Cat.html")?;
    let mut html = String::with_capacity(4 * 1024 * 1024);
    while html.len() < 3 * 1024 * 1024 {
        html.push_str(&article);
    }
    Some(html)
}

const INPUTS: [&str; 12] = [
    "no-tables",
    "many-small-tables",
    "huge-table",
    "heading-dense",
    "layout-tables",
    "large-page-3mb",
    "spider-cloud",
    "real-world-1",
    "real-world-ja",
    "wiki-cat",
    "wiki-languages",
    "wiki-nytimes",
];

fn input(name: &str) -> Option<String> {
    match name {
        "no-tables" => Some(no_tables()),
        "many-small-tables" => Some(many_small_tables()),
        "huge-table" => Some(huge_table()),
        "heading-dense" => Some(heading_dense()),
        "layout-tables" => Some(layout_tables()),
        "large-page-3mb" => large_page(),
        "spider-cloud" => fixture("spider-cloud.html"),
        "real-world-1" => fixture("real-world-1.html"),
        "real-world-ja" => fixture("real-world-ja-1.html"),
        "wiki-cat" => fixture("wiki/en-wikipedia-org_wiki_Cat.html"),
        "wiki-languages" => fixture("wiki/en-wikipedia-org_wiki_Languages_of_Africa.html"),
        "wiki-nytimes" => fixture("wiki/en-wikipedia-org_wiki_The_New_York_Times.html"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Measuring.
// ---------------------------------------------------------------------------

struct Samples(Vec<Duration>);

impl Samples {
    fn sorted(mut self) -> Self {
        self.0.sort();
        self
    }

    fn at(&self, percent: usize) -> Duration {
        let index = (self.0.len() * percent / 100).min(self.0.len().saturating_sub(1));
        self.0.get(index).copied().unwrap_or_default()
    }
}

fn percent_change(from: Duration, to: Duration) -> f64 {
    if from.is_zero() {
        return 0.0;
    }
    (to.as_secs_f64() / from.as_secs_f64() - 1.0) * 100.0
}

/// Allocations and peak bytes of one conversion.
fn allocations(runtime: &tokio::runtime::Runtime, build: Build, entry: Entry, html: &str, o: &Options) -> (usize, usize) {
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let out = convert(runtime, build, entry, html, o);
    let made = ALLOCATIONS.load(Ordering::Relaxed) - before;
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(base);
    std::hint::black_box(out);
    (made, peak)
}

/// `--count <release|this> <entry> <input> <n>`: convert one input `n` times
/// with one build and stop. Run under an instruction counter with two values
/// of `n`, the difference is the conversions alone.
fn count(args: &[String]) {
    let [build, entry, name, n] = args else {
        return;
    };
    let build = if build == "release" { Build::Release } else { Build::This };
    let entry = match entry.as_str() {
        "plain" => Entry::Plain,
        "streaming-8k" => Entry::Streaming,
        _ => Entry::SmallPieces,
    };
    let (Some(html), Ok(n)) = (input(name), n.parse::<usize>()) else {
        return;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().build() else {
        return;
    };
    // A fixed ignore set of one name: the same hashing in every run.
    let options = Options {
        url: url::Url::parse("https://example.com/docs/page").ok(),
        ignore: Some(HashSet::from(["svg".to_string()])),
    };
    for _ in 0..n {
        std::hint::black_box(convert(&runtime, build, entry, &html, &options));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(at) = args.iter().position(|a| a == "--count") {
        count(args.get(at + 1..at + 5).unwrap_or_default());
        return;
    }
    // `cargo bench` passes `--bench`; `cargo test --benches` passes nothing
    // of the kind and should not sit here for minutes.
    if !args.iter().any(|a| a == "--bench") {
        return;
    }
    let budget = std::env::var("AGAINST_RELEASE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(Duration::from_millis(1500), Duration::from_millis);

    let runtime = match tokio::runtime::Builder::new_current_thread().build() {
        Ok(runtime) => runtime,
        Err(_) => return,
    };
    let options = Options {
        url: url::Url::parse("https://example.com/docs/page").ok(),
        ignore: Some(HashSet::from(["svg".to_string()])),
    };

    let inputs: Vec<(&str, String)> = INPUTS
        .iter()
        .filter_map(|&name| Some((name, input(name)?)))
        .collect();

    println!("against_release: fast_html2md 0.0.66 (release) and this build, {} ms per row", budget.as_millis());
    println!(
        "{:<18} {:<14} {:>8} {:>6} | {:>10} {:>10} {:>7} | {:>10} {:>10} {:>7} | {:>7} | {:>9} {:>9} | {:>10} {:>10} | {:>8}",
        "input", "entry", "kb", "n", "rel p50", "this p50", "p50 %", "rel p99", "this p99", "p99 %", "noise %",
        "rel mb/s", "this mb/s", "rel allocs", "this alloc", "peak %"
    );

    for (name, html) in &inputs {
        for entry in [Entry::Plain, Entry::Streaming, Entry::SmallPieces] {
            // Warm up and size the run.
            let start = Instant::now();
            let same = convert(&runtime, Build::Release, entry, html, &options)
                == convert(&runtime, Build::This, entry, html, &options);
            let pair = start.elapsed().max(Duration::from_micros(1));
            // Three conversions a round: release, this build, release again.
            let rounds = ((budget.as_secs_f64() / (pair.as_secs_f64() * 1.5)) as usize).clamp(20, 400);

            let mut release = Vec::with_capacity(rounds);
            let mut this = Vec::with_capacity(rounds);
            let mut release_again = Vec::with_capacity(rounds);
            for round in 0..rounds {
                // The order turns each round, so no build always runs first.
                let order = match round % 3 {
                    0 => [0usize, 1, 2],
                    1 => [1, 2, 0],
                    _ => [2, 0, 1],
                };
                for which in order {
                    let build = if which == 1 { Build::This } else { Build::Release };
                    let start = Instant::now();
                    let out = convert(&runtime, build, entry, html, &options);
                    let took = start.elapsed();
                    std::hint::black_box(out);
                    match which {
                        0 => release.push(took),
                        1 => this.push(took),
                        _ => release_again.push(took),
                    }
                }
            }
            let release = Samples(release).sorted();
            let this = Samples(this).sorted();
            let release_again = Samples(release_again).sorted();

            let (release_allocs, release_peak) = allocations(&runtime, Build::Release, entry, html, &options);
            let (this_allocs, this_peak) = allocations(&runtime, Build::This, entry, html, &options);

            let mb = html.len() as f64 / 1e6;
            println!(
                "{:<18} {:<14} {:>8} {:>6} | {:>10.1?} {:>10.1?} {:>+7.1} | {:>10.1?} {:>10.1?} {:>+7.1} | {:>7.1} | {:>9.1} {:>9.1} | {:>10} {:>10} | {:>+8.1}{}",
                name,
                entry.name(),
                html.len() / 1024,
                rounds,
                release.at(50),
                this.at(50),
                percent_change(release.at(50), this.at(50)),
                release.at(99),
                this.at(99),
                percent_change(release.at(99), this.at(99)),
                percent_change(release.at(50), release_again.at(50)).abs(),
                mb / release.at(50).as_secs_f64(),
                mb / this.at(50).as_secs_f64(),
                release_allocs,
                this_allocs,
                (this_peak as f64 / release_peak.max(1) as f64 - 1.0) * 100.0,
                if same { "" } else { "  (output differs)" },
            );
        }
    }
}
