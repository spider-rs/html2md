//! A heading starts a line.
//!
//! The rewriter wrote `# ` where the `<h1>` tag stood and never ended the line
//! before it. `<h1>` after a `<div>` or a `<p>` was fine, those end their own
//! line. After inline content it was not: `<aside>`, `<main>`, `<article>`,
//! `<span>` and a bare link write no newline, so the page title came out as
//! `...[Docs](/docs)# Title`, in the middle of a line, where no markdown
//! parser reads a heading.
#![cfg(all(feature = "rewriter", feature = "stream"))]

use std::collections::HashSet;

async fn all_paths(html: &str, commonmark: bool) -> String {
    let none: Option<HashSet<String>> = None;
    let want = html2md::rewrite_html_custom_with_url(html, &none, commonmark, &None);
    let send = html2md::rewrite_html_custom_with_url_streaming(html, &none, commonmark, &None).await;
    assert_eq!(send, want, "streaming differs");
    for size in [1usize, 2, 3, 7, 61, 251] {
        let chunked =
            html2md::rewrite_html_custom_with_url_and_chunk(html, &none, commonmark, &None, size)
                .await;
        assert_eq!(chunked, want, "chunk size {size} differs");
    }
    want
}

/// Lines that are ATX headings, as `(level, text)`.
fn headings(markdown: &str) -> Vec<(usize, String)> {
    markdown
        .lines()
        .filter_map(|line| {
            let level = line.bytes().take_while(|b| *b == b'#').count();
            let rest = line.get(level..)?;
            ((1..=6).contains(&level) && rest.starts_with(' '))
                .then(|| (level, rest.trim().to_string()))
        })
        .collect()
}

/// The shape that lost the title: a sidebar of links, then `<main><h1>`.
#[tokio::test]
async fn h1_after_inline_content_starts_a_line() {
    let html = "<body><div class=\"layout\"><aside class=\"rail\"><a href=\"/\">Overview</a><a href=\"/docs\">Docs</a></aside>\
<main><h1>Getting started</h1><p>Version 4.2</p></main></div></body>";
    let out = all_paths(html, false).await;
    assert_eq!(
        out,
        "[Overview](/)[Docs](/docs)\n# Getting started\nVersion 4.2"
    );
    assert_eq!(headings(&out), vec![(1, "Getting started".to_string())]);
    assert_eq!(all_paths(html, true).await, out);
}

#[tokio::test]
async fn every_level_after_text_starts_a_line() {
    for level in 1..=6usize {
        let hashes = "#".repeat(level);
        let html = format!("<span>lead text</span><h{level}>Title</h{level}><span>tail</span>");
        let out = all_paths(&html, false).await;
        assert_eq!(out, format!("lead text\n{hashes} Title\ntail"), "h{level}");
    }
    // A trailing space before the heading does not survive as a line end.
    assert_eq!(
        all_paths("<b>bold</b> <h2>T</h2>", false).await,
        "**bold**\n## T"
    );
    // Text right after an image or a link.
    assert_eq!(
        all_paths("<img src=\"a.png\" alt=\"a\"><h1>T</h1>", false).await,
        "![a](a.png)\n# T"
    );
}

/// A heading that already started a line gets no extra line.
#[tokio::test]
async fn heading_at_line_start_is_unchanged() {
    for (html, want) in [
        ("<h1>T</h1><p>p</p>", "# T\np"),
        ("<p>p</p><h2>T</h2>", "p\n## T"),
        ("<div>d</div><h3>T</h3>", "d\n### T"),
        ("<div><h1>A</h1><h2>B</h2></div>", "# A\n## B"),
        ("text<br><h4>T</h4>", "text\n#### T"),
    ] {
        assert_eq!(all_paths(html, false).await, want, "{html}");
    }
}

/// A heading is the first block of a list item or a quote: it stays on the
/// marker's line.
#[tokio::test]
async fn heading_after_a_list_or_quote_marker_stays() {
    for (html, want) in [
        ("<ul><li><h3>Item</h3><p>text</p></li></ul>", "* ### Item\ntext"),
        (
            "<ol><li><h3>One</h3></li><li><h3>Two</h3></li></ol>",
            "1. ### One\n2. ### Two",
        ),
        // Text in the item first: the heading gets its own line.
        ("<ul><li>Intro <h3>Item</h3></li></ul>", "* Intro\n### Item"),
    ] {
        assert_eq!(all_paths(html, false).await, want, "{html}");
    }
    // A number that is text, not a list marker.
    assert_eq!(
        all_paths("<span>2024</span><h2>Report</h2>", false).await,
        "2024\n## Report"
    );
    assert_eq!(
        all_paths("<span>3.</span><h2>Report</h2>", false).await,
        "3.\n## Report"
    );
}

/// A heading inside a link is the link's label, on one line as before.
#[tokio::test]
async fn heading_inside_a_link_label_is_unchanged() {
    let html = "<a href=\"/post\"><img src=\"t.png\" alt=\"\"><h3>Card title</h3><p>Summary</p></a>";
    assert_eq!(
        all_paths(html, false).await,
        "[![](t.png)### Card title Summary](/post)"
    );
}

/// In a layout table the cell's pipe no longer swallows the heading.
#[tokio::test]
async fn heading_in_a_layout_table_cell_starts_a_line() {
    let html = "<table><tr><td><h1>Old site</h1><p>Welcome</p></td></tr></table>";
    let out = all_paths(html, false).await;
    assert_eq!(headings(&out), vec![(1, "Old site".to_string())]);
    assert_eq!(out, "|\n# Old site\nWelcome\n|");
}

/// A `#` the page wrote is text and gets no line of its own.
#[tokio::test]
async fn hash_in_text_is_not_a_heading() {
    assert_eq!(
        all_paths("<p>Use C# or F# here</p><span>issue</span> <span># 12</span>", false).await,
        "Use C# or F# here\nissue # 12"
    );
}

/// Four hundred sections, each a heading after a paragraph, all found.
#[tokio::test]
async fn long_page_keeps_every_heading() {
    let mut html = String::from("<main><h1>Manual</h1>");
    for n in 1..=400 {
        html.push_str(&format!("<section><h2>Procedure {n}</h2><p>Check the seals.</p></section>"));
    }
    html.push_str("</main>");
    let out = all_paths(&html, false).await;
    let found = headings(&out);
    assert_eq!(found.len(), 401);
    assert_eq!(found[0], (1, "Manual".to_string()));
    assert_eq!(found[400], (2, "Procedure 400".to_string()));
}

/// A million headings glued to text: linear, and the look back for list
/// markers stays bounded.
#[tokio::test]
async fn glued_headings_are_linear() {
    fn page(n: usize) -> String {
        let mut html = String::with_capacity(n * 40);
        html.push_str("<span>");
        html.push_str(&"* ".repeat(5_000));
        html.push_str("</span>");
        for _ in 0..n {
            html.push_str("<span>word 12. * </span><h2>T</h2>");
        }
        html
    }
    let time = |html: &str| {
        let mut best = std::time::Duration::MAX;
        for _ in 0..3 {
            let start = std::time::Instant::now();
            std::hint::black_box(html2md::rewrite_html(html, false));
            best = best.min(start.elapsed());
        }
        best
    };
    let small = time(&page(10_000));
    let large = time(&page(100_000));
    assert!(large < small * 40, "10k {small:?}, 100k {large:?}");
}

/// An `<h1>` the page never closes.
#[tokio::test]
async fn unclosed_heading_returns() {
    let out = all_paths("<span>a</span><h1>Title<p>para<h2>Next<div>x", false).await;
    assert_eq!(out, "a\n# Title\npara\n## Next\nx");
}

/// Line breaks in the source never leave a heading's marker alone on its
/// line. Pages are written this way more often than not.
#[tokio::test]
async fn heading_text_stays_on_the_markers_line() {
    for (html, want) in [
        ("<h1>\n  <a href=\"/x\">T</a>\n</h1><p>p</p>", "# [T](/x)\np"),
        ("<h2>\n  T\n</h2>text", "## T\ntext"),
        ("<h3><div>T</div></h3><p>p</p>", "### T\np"),
        ("<h3><p>T</p></h3><p>p</p>", "### T\np"),
        ("<h2>\n<span>1.</span>\n<span>T</span>\n</h2><p>p</p>", "## 1. T\np"),
        ("<h1>A<br>B</h1><p>p</p>", "# A B\np"),
        ("<ul><li><h3>\n T\n</h3>text</li></ul>", "* ### T\ntext"),
    ] {
        assert_eq!(all_paths(html, false).await, want, "{html}");
        assert_eq!(all_paths(html, true).await, want, "{html}");
    }
}

/// A heading with no text takes nothing from what follows it, and one the
/// page never closed, or that holds code or a table, keeps its lines.
#[tokio::test]
async fn empty_and_unclosed_headings_keep_to_themselves() {
    for (html, want) in [
        ("<h2></h2><p>p</p>", "##\np"),
        ("<h2>\n</h2>\n<p>p</p>", "##\np"),
        ("<h2>T\n<pre>a\n  b</pre><p>p</p>", "## T\n```\na\n  b\n```\np"),
        ("<h2>A\n<h3>\nB\n</h3><p>p</p>", "## A\n### B\np"),
        ("<div><h2>T<p>p</p></div><p>q</p>", "## T\np\nq"),
        (
            "<table><h2>a<br>b<table><tr><td>c</td><td>d</td></tr><tr><td>c</td><td>d</td></tr></table></h2></table>",
            "## a\nb\n| | |\n|---|---|\n|c|d|\n|c|d|\n",
        ),
    ] {
        assert_eq!(all_paths(html, false).await, want, "{html}");
    }
    let html = format!("<h2>{}</h2>", "<p>line of text</p>".repeat(400));
    assert!(all_paths(&html, false).await.lines().count() > 200);
}
