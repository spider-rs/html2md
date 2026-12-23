//! A conversion gives back every byte it took, and the markdown it returns
//! holds little more than its own length.
//!
//! A counting allocator stands in for the system one. The one test here
//! converts each input up to a thousand times through every rewriter entry point
//! and compares the bytes live before and after: a handler that kept a
//! reference to itself, or state left behind by input that ends inside a
//! table, a code block, a link label or an entity, would show as bytes that
//! never come back.
//!
//! Only the thread that runs the test is counted, so what the test harness
//! allocates on its own thread, to report a slow test for one, is left out.
#![cfg(all(feature = "rewriter", feature = "stream"))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, Ordering};

struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    /// True on the thread whose bytes are counted.
    static COUNTED: Cell<bool> = const { Cell::new(false) };
}

/// Add to the live bytes, on the counted thread only. A thread that is
/// ending has no flag left to read and is not counted.
fn live(bytes: isize) {
    if COUNTED.try_with(Cell::get).unwrap_or(false) {
        LIVE.fetch_add(bytes, Ordering::Relaxed);
    }
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        live(layout.size() as isize);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        live(-(layout.size() as isize));
        System.dealloc(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        live(new_size as isize - layout.size() as isize);
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Conversions per input and entry point, for an input of up to
/// [`ROUNDS_BYTES`] bytes.
const ROUNDS: usize = 1_000;

/// A longer input is converted fewer times, so the test reads about this
/// many bytes per input and entry point, and never fewer than
/// [`ROUNDS_MIN`] times. Bytes kept by a conversion show after two.
const ROUNDS_BYTES: usize = 16 * 1024;
const ROUNDS_MIN: usize = 8;

fn rounds(html: &str) -> usize {
    (ROUNDS * ROUNDS_BYTES / html.len().max(1)).clamp(ROUNDS_MIN, ROUNDS)
}

/// Spare bytes a returned markdown may hold: a quarter of its length and a
/// few bytes for a short one.
fn spare_allowed(len: usize) -> usize {
    len / 4 + 64
}

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../test-samples")
        .join(name);
    let bytes = std::fs::read(&path).expect("fixture");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The inputs: three pages, and input that ends inside each state the
/// converter carries from one piece to the next.
fn inputs() -> Vec<(&'static str, String)> {
    let mut rows = String::from("<table><tr><th>Name</th><th>Value</th></tr>");
    for n in 0..40 {
        rows.push_str(&format!("<tr><td>row {n}</td><td>{n} &amp; more</td></tr>"));
    }
    vec![
        ("spider-cloud", fixture("spider-cloud.html")),
        ("real-world-1", fixture("real-world-1.html")),
        (
            "wiki-cat",
            fixture("wiki/en-wikipedia-org_wiki_Cat.html"),
        ),
        ("ends in a table", format!("<p>Before</p>{rows}<tr><td>open")),
        (
            "ends in a pre",
            "<p>Before</p><pre><code>let a = 1;\n    let b = `two`;\n".repeat(20),
        ),
        (
            "ends in a link label",
            format!("{}<a href=\"/x\">a label\nthat never", "<p>Text <b>bold</b></p>".repeat(30)),
        ),
        (
            "ends in an entity",
            format!("{}<p>fish &amp", "<blockquote><p>quoted <i>text</i></p></blockquote>".repeat(30)),
        ),
        (
            "unclosed marks and lists",
            "<ul><li><b>one<ol><li><i>two<li>three<h2>head <a href='#'>link".repeat(25),
        ),
    ]
}

/// One conversion through the numbered entry point. Returns the markdown.
fn convert(
    runtime: &tokio::runtime::Runtime,
    entry: usize,
    html: &str,
    ignore: &Option<HashSet<String>>,
    url: &Option<url::Url>,
) -> String {
    match entry {
        0 => html2md::rewrite_html(html, false),
        1 => html2md::rewrite_html_custom_with_url(html, ignore, true, url),
        2 => runtime.block_on(html2md::rewrite_html_custom_with_url_streaming(
            html, ignore, false, url,
        )),
        3 => runtime.block_on(html2md::rewrite_html_custom_with_url_and_chunk(
            html, ignore, true, url, 251,
        )),
        _ => {
            let chunks = html
                .as_bytes()
                .chunks(1_000)
                .map(Ok::<&[u8], std::convert::Infallible>);
            runtime
                .block_on(html2md::rewrite_html_stream(
                    futures_util::stream::iter(chunks),
                    false,
                ))
                .unwrap_or_default()
        }
    }
}

const ENTRIES: [&str; 5] = [
    "rewrite_html",
    "rewrite_html_custom_with_url",
    "rewrite_html_custom_with_url_streaming",
    "rewrite_html_custom_with_url_and_chunk",
    "rewrite_html_stream",
];

#[test]
fn conversions_return_their_memory_and_trim_their_output() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let ignore: Option<HashSet<String>> = Some(HashSet::from(["svg".to_string()]));
    let url = url::Url::parse("https://example.com/docs/page").ok();
    let inputs = inputs();

    // What is made once and kept: lazy statics and the like.
    for (_, html) in &inputs {
        for entry in 0..ENTRIES.len() {
            drop(convert(&runtime, entry, html, &ignore, &url));
        }
    }

    // Failures are counted here and reported after the last measurement, so
    // no message is built while bytes are counted.
    let mut leaks: Vec<(usize, usize, isize)> = Vec::with_capacity(inputs.len() * ENTRIES.len());
    let mut loose: Vec<(usize, usize, usize, usize)> =
        Vec::with_capacity(inputs.len() * ENTRIES.len());

    COUNTED.with(|counted| counted.set(true));
    for (at, (_, html)) in inputs.iter().enumerate() {
        for entry in 0..ENTRIES.len() {
            let before = LIVE.load(Ordering::Relaxed);
            let mut len = 0;
            let mut capacity = 0;
            for _ in 0..rounds(html) {
                let out = convert(&runtime, entry, html, &ignore, &url);
                len = out.len();
                capacity = out.capacity();
            }
            let after = LIVE.load(Ordering::Relaxed);
            if after != before {
                leaks.push((at, entry, after - before));
            }
            if capacity > len + spare_allowed(len) {
                loose.push((at, entry, len, capacity));
            }
        }
    }

    COUNTED.with(|counted| counted.set(false));

    let name = |at: usize| inputs.get(at).map_or("", |(name, _)| *name);
    let entry_name = |entry: usize| ENTRIES.get(entry).copied().unwrap_or_default();
    for (at, entry, bytes) in &leaks {
        eprintln!(
            "{} through {}: {bytes} bytes still held after its conversions",
            name(*at),
            entry_name(*entry)
        );
    }
    for (at, entry, len, capacity) in &loose {
        eprintln!(
            "{} through {}: {len} bytes of markdown in a buffer of {capacity}",
            name(*at),
            entry_name(*entry)
        );
    }
    assert!(leaks.is_empty(), "conversions kept memory");
    assert!(loose.is_empty(), "returned markdown holds too much spare capacity");
}
