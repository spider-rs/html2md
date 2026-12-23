//! Pipe tables: which tables get a delimiter row, and what a row looks like.
//!
//! A pipe table is only a table to a markdown parser when a delimiter row
//! sits under its first row. Before these tests only a first row of plain
//! `<th>` cells got one, so every table built from `<td>` alone, which is how
//! most pricing and specification tables are written, came out as loose
//! lines of pipes.
#![cfg(all(feature = "rewriter", feature = "stream"))]

use std::collections::HashSet;

/// Every entry point and chunk size gives the same bytes.
async fn all_paths(html: &str, commonmark: bool) -> String {
    let none: Option<HashSet<String>> = None;
    let want = html2md::rewrite_html_custom_with_url(html, &none, commonmark, &None);
    let send = html2md::rewrite_html_custom_with_url_streaming(html, &none, commonmark, &None).await;
    assert_eq!(send, want, "streaming differs");
    for size in [1usize, 2, 3, 5, 7, 16, 61, 251, 4096] {
        let chunked =
            html2md::rewrite_html_custom_with_url_and_chunk(html, &none, commonmark, &None, size)
                .await;
        assert_eq!(chunked, want, "chunk size {size} differs");
    }
    let pieces: Vec<Result<Vec<u8>, std::convert::Infallible>> = html
        .as_bytes()
        .chunks(13)
        .map(|c| Ok(c.to_vec()))
        .collect();
    let stream = futures_util::stream::iter(pieces);
    let streamed = html2md::rewrite_html_stream(stream, commonmark)
        .await
        .unwrap_or_default();
    assert_eq!(streamed, want, "byte stream differs");
    want
}

/// Parse `markdown` the way a GFM parser finds tables: a row of pipes, a
/// delimiter row with as many cells, then the rows under it. Returns each
/// table as rows of cells, the header first.
fn gfm_tables(markdown: &str) -> Vec<Vec<Vec<String>>> {
    fn cells(line: &str) -> Option<Vec<String>> {
        let line = line.trim();
        let inner = line.strip_prefix('|')?;
        let inner = inner.strip_suffix('|').unwrap_or(inner);
        let mut out = vec![String::new()];
        let mut chars = inner.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' && chars.peek() == Some(&'|') {
                chars.next();
                if let Some(cell) = out.last_mut() {
                    cell.push('|');
                }
            } else if c == '|' {
                out.push(String::new());
            } else if let Some(cell) = out.last_mut() {
                cell.push(c);
            }
        }
        Some(out.into_iter().map(|c| c.trim().to_string()).collect())
    }
    fn is_delimiter(row: &[String]) -> bool {
        !row.is_empty()
            && row.iter().all(|c| {
                let dashes = c.trim_matches(':');
                !dashes.is_empty() && dashes.bytes().all(|b| b == b'-')
            })
    }

    let lines: Vec<&str> = markdown.lines().collect();
    let mut tables = Vec::new();
    let mut at = 0usize;
    while at + 1 < lines.len() {
        let header = cells(lines[at]);
        let delimiter = cells(lines[at + 1]);
        match (header, delimiter) {
            (Some(header), Some(delimiter))
                if is_delimiter(&delimiter) && delimiter.len() == header.len() =>
            {
                let mut table = vec![header];
                at += 2;
                while at < lines.len() {
                    match cells(lines[at]) {
                        Some(row) => table.push(row),
                        None => break,
                    }
                    at += 1;
                }
                tables.push(table);
            }
            _ => at += 1,
        }
    }
    tables
}

fn rows(table: &[&[&str]]) -> Vec<Vec<String>> {
    table
        .iter()
        .map(|r| r.iter().map(|c| c.to_string()).collect())
        .collect()
}

// ---------------------------------------------------------------------------
// The fault: a table with no header cells.
// ---------------------------------------------------------------------------

/// A pricing table written with `<td>` only, the first row styled as the
/// header by CSS. Before: lines of pipes and no table. Nothing in the markup
/// says the first row is a header, so the header row is empty and every row
/// of the page is a data row.
#[tokio::test]
async fn td_only_table_gets_a_delimiter_row() {
    let html = "<p>Monthly billing in USD.</p><div class=\"table\"><table>\
<tr><td>Plan</td><td>Price</td><td>Devices</td></tr>\
<tr><td>Starter</td><td>$19</td><td>5</td></tr>\
<tr><td>Team</td><td>$49</td><td>25</td></tr>\
<tr><td>Fleet</td><td>$199</td><td>250</td></tr></table></div><p>After.</p>";
    let out = all_paths(html, false).await;
    assert_eq!(
        out,
        "Monthly billing in USD.\n| | | |\n|---|---|---|\n|Plan|Price|Devices|\n|Starter|$19|5|\n|Team|$49|25|\n|Fleet|$199|250|\nAfter."
    );
    assert_eq!(
        gfm_tables(&out),
        vec![rows(&[
            &["", "", ""],
            &["Plan", "Price", "Devices"],
            &["Starter", "$19", "5"],
            &["Team", "$49", "25"],
            &["Fleet", "$199", "250"],
        ])]
    );
    // CommonMark output has no `<th>` to make bold here: the same bytes.
    assert_eq!(all_paths(html, true).await, out);
}

/// A two column specification table.
#[tokio::test]
async fn two_column_specification_table() {
    let html = "<h2>Specifications</h2><table><tr><td>weight</td><td>566 g</td></tr>\
<tr><td>accuracy</td><td>3 ppm</td></tr><tr><td>voltage</td><td>11 V</td></tr></table>";
    let out = all_paths(html, false).await;
    assert_eq!(
        out,
        "## Specifications\n| | |\n|---|---|\n|weight|566 g|\n|accuracy|3 ppm|\n|voltage|11 V|"
    );
    assert_eq!(gfm_tables(&out).len(), 1);
}

/// What had a delimiter row before keeps its bytes.
#[tokio::test]
async fn th_header_table_is_unchanged() {
    let html = "<table>\n <thead>\n  <tr>\n   <th>A</th>\n   <th>B</th>\n  </tr>\n </thead>\n <tbody>\n  <tr>\n   <td>1</td>\n   <td>2</td>\n  </tr>\n </tbody>\n</table>";
    assert_eq!(all_paths(html, false).await, "|A|B|\n|---|---|\n|1|2|");
    assert_eq!(all_paths(html, true).await, "|** A**|** B**|\n|---|---|\n|1|2|");
    // One header row and nothing else.
    assert_eq!(
        all_paths("<table><tr><th>A</th><th>B</th></tr></table>", false).await,
        "|A|B|\n|---|---|"
    );
    // A single header cell.
    assert_eq!(
        all_paths("<table><tr><th>A</th></tr><tr><td>1</td></tr></table>", false).await,
        "|A|\n|---|\n|1|"
    );
}

/// `<thead>` rows written with `<td>`, and a row header column.
#[tokio::test]
async fn thead_and_row_headers_make_a_data_table() {
    let html = "<table><thead><tr><td>Name</td><td>Qty</td></tr></thead>\
<tbody><tr><td>Bolt</td><td>4</td></tr></tbody></table>";
    assert_eq!(all_paths(html, false).await, "|Name|Qty|\n|---|---|\n|Bolt|4|");

    // A `<th>` at the start of each row names the row, not the columns.
    let html = "<table><tr><th>Weight</th><td>566 g</td></tr><tr><th>Voltage</th><td>11 V</td></tr></table>";
    assert_eq!(
        all_paths(html, false).await,
        "| | |\n|---|---|\n|Weight|566 g|\n|Voltage|11 V|"
    );
}

// ---------------------------------------------------------------------------
// Cells.
// ---------------------------------------------------------------------------

/// A pipe in a cell is escaped, or it would start a new cell.
#[tokio::test]
async fn pipe_in_a_cell_is_escaped() {
    let html = "<table><tr><td>Flag</td><td>Meaning</td></tr>\
<tr><td><code>a | b</code></td><td>either | or <a href=\"https://e.example/?q=a|b\">link</a></td></tr></table>";
    let out = all_paths(html, false).await;
    assert_eq!(
        out,
        "| | |\n|---|---|\n|Flag|Meaning|\n|`a \\| b`|either \\| or [link](https://e.example/?q=a\\|b)|"
    );
    assert_eq!(
        gfm_tables(&out),
        vec![rows(&[
            &["", ""],
            &["Flag", "Meaning"],
            &["`a | b`", "either | or [link](https://e.example/?q=a|b)"],
        ])]
    );
}

/// A row is one line: `<br>`, `<p>`, `<div>` and source newlines in a cell
/// become spaces.
#[tokio::test]
async fn line_breaks_in_a_cell_stay_on_the_row() {
    let html = "<table><tr><td>Step</td><td>What to do</td></tr>\
<tr><td><p>One</p></td><td>Unplug it.<br>Wait\n   ten seconds.<div>Plug it in.</div><p>Done.</p></td></tr>\
<tr><td>\n  Two\n  </td><td><ul><li>first</li><li>second</li></ul></td></tr></table>";
    let out = all_paths(html, false).await;
    assert_eq!(
        out,
        "| | |\n|---|---|\n|Step|What to do|\n|One|Unplug it. Wait ten seconds. Plug it in. Done.|\n|Two|* first * second|"
    );
    assert_eq!(gfm_tables(&out)[0].len(), 4);
}

/// A `<pre>` in a cell is a code span on the row, not a fence across it.
#[tokio::test]
async fn pre_in_a_cell_is_a_code_span() {
    let html = "<table><tr><td>OS</td><td>Command</td></tr>\
<tr><td>Linux</td><td><pre><code>curl -fsSL x | sh\n</code></pre></td></tr></table>";
    assert_eq!(
        all_paths(html, false).await,
        "| | |\n|---|---|\n|OS|Command|\n|Linux|`curl -fsSL x \\| sh`|"
    );
}

/// A cell that spans columns in the first two rows, the rows the table is
/// judged from, leaves an empty cell for each further column, so the cells
/// after it stay in their columns. A later row is written one cell per cell,
/// as 0.0.66 wrote every row: its spans are not read.
#[tokio::test]
async fn colspan_keeps_columns_aligned() {
    let html = "<table><tr><th colspan=\"2\">Size</th><th>Price</th></tr>\
<tr><td colspan=\"2\">W x H</td><td>USD</td></tr>\
<tr><td colspan=\"2\">any</td><td>9</td></tr></table>";
    let out = all_paths(html, false).await;
    assert_eq!(out, "|Size||Price|\n|---|---|---|\n|W x H||USD|\n|any|9|");
    assert_eq!(
        gfm_tables(&out),
        vec![rows(&[&["Size", "", "Price"], &["W x H", "", "USD"], &["any", "9"]])]
    );
}

/// A cell that spans rows leaves an empty cell in each row it covers.
#[tokio::test]
async fn rowspan_keeps_columns_aligned() {
    let html = "<table><tr><td>Group</td><td>Item</td><td>Qty</td></tr>\
<tr><td rowspan=\"3\">Bolts</td><td>M3</td><td>10</td></tr>\
<tr><td>M4</td><td>20</td></tr>\
<tr><td>M5</td><td rowspan=\"2\">30</td></tr>\
<tr><td>Nuts</td><td>M3</td></tr></table>";
    let out = all_paths(html, false).await;
    assert_eq!(
        out,
        "| | | |\n|---|---|---|\n|Group|Item|Qty|\n|Bolts|M3|10|\n||M4|20|\n||M5|30|\n|Nuts|M3|"
    );
}

/// A table inside a cell makes the outer table page layout, whichever row
/// it is in. The outer table keeps its old lines and the inner one is judged
/// on its own.
#[tokio::test]
async fn table_inside_a_cell_makes_the_outer_table_layout() {
    let html = "<table><tr><td>Name</td><td>Detail</td></tr>\
<tr><td>Kit</td><td><table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table></td></tr>\
<tr><td>Next</td><td>row</td></tr></table>";
    let out = all_paths(html, false).await;
    assert_eq!(
        gfm_tables(&out),
        vec![rows(&[&["", ""], &["a", "b"], &["c", "d"]])]
    );
    assert!(out.starts_with("|Name|Detail|\n|Kit|"), "{out}");
    // An empty line ends the inner table, so the outer table's own pipe
    // after it is not read as one more row.
    assert!(out.contains("| | |\n|---|---|\n|a|b|\n|c|d|\n\n|"), "{out}");
    assert!(out.contains("Next") && out.ends_with("row|"), "{out}");
}

/// A later row that is not something a table row can hold ends the pipe
/// table at the byte where that shows. The rows before it stay a table,
/// nothing is written for the end, no word is cut and none is lost: from
/// that byte on the page comes out as the release before wrote it.
#[tokio::test]
async fn a_row_that_is_not_a_table_row_ends_the_table() {
    let head = "<table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr>";
    let tail = "<tr><td>e</td><td>f</td></tr></table><p>after</p>";
    let table = "| | |\n|---|---|\n|a|b|\n|c|d|\n";

    // A list of forty links: the row holds the first eight items, then the
    // list goes on as a list.
    let mut row = String::from("<tr><td>menu</td><td><ul>");
    let mut items = Vec::new();
    for n in 0..40 {
        row.push_str(&format!("<li><a href=\"/page/{n}\">Page {n}</a></li>"));
        items.push(format!("* [Page {n}](/page/{n})"));
    }
    row.push_str("</ul></td></tr>");
    let want = format!(
        "{table}|menu|{}\n{}|\n|e|f|\nafter",
        items[..8].join(" "),
        items[8..].join("\n")
    );
    assert_eq!(all_paths(&format!("{head}{row}{tail}"), false).await, want);

    // A cell of 13 KB of words: the cell stops being a cell 8 KiB in. The
    // words are on one line in the page, so they still are.
    let words: Vec<String> = (0..1_500).map(|n| format!("word{n}")).collect();
    let row = format!("<tr><td>text</td><td>{} </td></tr>", words.join(" "));
    let want = format!("{table}|text|{} |\n|e|f|\nafter", words.join(" "));
    assert_eq!(all_paths(&format!("{head}{row}{tail}"), false).await, want);

    // A rule in a cell: the table ends there and the rule is a rule.
    let row = "<tr><td>x</td><td>y<hr>z</td></tr>";
    let want = format!("{table}|x|y\nz|\n|e|f|\nafter");
    assert_eq!(all_paths(&format!("{head}{row}{tail}"), false).await, want);

    // A table inside a later cell: the outer table ends there and the inner
    // one is a table of its own.
    let row = "<tr><td>x</td><td><table><tr><td>1</td><td>2</td></tr><tr><td>3</td><td>4</td></tr></table></td></tr>";
    let out = all_paths(&format!("{head}{row}{tail}"), false).await;
    assert!(out.starts_with(&format!("{table}|x|\n| | |\n|---|---|\n|1|2|\n|3|4|\n\n|")), "{out}");
    // After a table inside it, the rewriter no longer counts the outer
    // table as open, as before: its last row has no leading pipe.
    assert!(out.ends_with("|3|4|\n\n|\ne|f|\nafter"), "{out}");
}

/// A heading in a cell of a later row is the cell's text: the row stays a
/// row. (In one of the first two rows it makes the table page layout.)
#[tokio::test]
async fn heading_in_a_later_row_is_cell_text() {
    let html = "<table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr>\
<tr><td><h3>Section</h3></td><td>x</td></tr></table>";
    assert_eq!(
        all_paths(html, false).await,
        "| | |\n|---|---|\n|a|b|\n|c|d|\n|### Section|x|"
    );
}

/// A short list in a cell is written on the cell's line.
#[tokio::test]
async fn short_list_in_a_cell_stays_in_the_table() {
    let html = "<table><tr><th>Plan</th><th>Includes</th></tr>\
<tr><td>Team</td><td><ul><li>SSO</li><li>Audit log</li><li>Support</li></ul></td></tr></table>";
    assert_eq!(
        all_paths(html, false).await,
        "|Plan|Includes|\n|---|---|\n|Team|* SSO * Audit log * Support|"
    );
}

/// A caption is a line above the table.
#[tokio::test]
async fn caption_sits_above_the_table() {
    let html = "<p>Intro</p><table><caption>Table 1. Prices</caption>\
<tr><td>Plan</td><td>Price</td></tr><tr><td>Solo</td><td>$5</td></tr></table>";
    assert_eq!(
        all_paths(html, false).await,
        "Intro\nTable 1. Prices\n| | |\n|---|---|\n|Plan|Price|\n|Solo|$5|"
    );
}

/// Text right before a `<table>` does not share a line with its first row.
#[tokio::test]
async fn text_before_a_table_ends_its_line() {
    let html = "<span>Prices</span><table><tr><td>Plan</td><td>Price</td></tr><tr><td>Solo</td><td>$5</td></tr></table>";
    assert_eq!(
        all_paths(html, false).await,
        "Prices\n| | |\n|---|---|\n|Plan|Price|\n|Solo|$5|"
    );
}

/// Rows with no cell, and rows shorter or longer than the header.
#[tokio::test]
async fn uneven_rows() {
    let html = "<table><tr></tr><tr><td>A</td><td>B</td></tr><tr class=\"spacer\"></tr>\
<tr><td>1</td></tr><tr><td>1</td><td>2</td><td>3</td></tr></table>";
    assert_eq!(
        all_paths(html, false).await,
        "| | |\n|---|---|\n|A|B|\n|1|\n|1|2|3|"
    );
}

/// Cells the page never closed.
#[tokio::test]
async fn unclosed_cells_and_rows() {
    let html = "<table><tr><td>A<td>B<tr><td>1<td>2</table><p>after</p>";
    assert_eq!(all_paths(html, false).await, "| | |\n|---|---|\n|A|B|\n|1|2|\nafter");
}

/// A space between two words of a cell survives every cut of the input: a
/// piece of a text node that is only whitespace is not formatting between
/// cells. Before, a cut on each side of the space dropped it.
#[tokio::test]
async fn space_inside_cell_text_survives_any_cut() {
    let html = "<table><tr><th>First name</th><th>Last name</th></tr>\n <tr>\n  <td> Ada  May </td>\n  <td>a <b>b</b> c</td>\n </tr>\n</table>";
    assert_eq!(
        all_paths(html, false).await,
        "|First name|Last name|\n|---|---|\n|Ada May|a **b** c|"
    );
    // The same in a layout table, which keeps its lines.
    let html = "<table><tr><td>one two\n three</td></tr></table>";
    assert_eq!(all_paths(html, false).await, "|one two\nthree|");
}

// ---------------------------------------------------------------------------
// Layout tables keep the bytes they always had.
// ---------------------------------------------------------------------------

const LAYOUT_CASES: &[&str] = &[
    // One row: a two column page layout.
    "<table><tr><td><img src=\"a.png\" alt=\"logo\"></td><td>Acme Corp</td></tr></table>",
    // One column.
    "<table><tr><td>one</td></tr><tr><td>two</td></tr><tr><td>three</td></tr></table>",
    // The role says so.
    "<table role=\"presentation\"><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table>",
    "<table role=\"none\"><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table>",
    // The attributes layout tables were built with.
    "<table border=\"0\" cellpadding=\"0\" cellspacing=\"0\"><tr><td>1.</td><td><a href=\"/x\">Story</a></td></tr><tr><td></td><td>12 points</td></tr></table>",
    "<table cellspacing=\"4\"><tr><td>left</td><td>right</td></tr><tr><td>l2</td><td>r2</td></tr></table>",
    // A table in the first row: the outer one is page layout.
    "<table><tr><td><table><tr><td>in</td></tr></table></td><td>side</td></tr><tr><td>x</td><td>y</td></tr></table>",
    // Blocks in the first row.
    "<table><tr><td>News</td><td><ul><li>a</li><li>b</li></ul></td></tr><tr><td>x</td><td>y</td></tr></table>",
    "<table><tr><td><pre>code</pre></td><td>b</td></tr><tr><td>x</td><td>y</td></tr></table>",
    "<table><tr><td><blockquote>q</blockquote></td><td>b</td></tr><tr><td>x</td><td>y</td></tr></table>",
    // Blocks in the second row.
    "<table><tr><td>a</td><td>b</td></tr><tr><td><blockquote>q</blockquote></td><td>y</td></tr></table>",
    "<table><tr><td>a</td><td>b</td></tr><tr><td>x<hr>z</td><td>y</td></tr></table>",
    // A spacer first row.
    "<table><tr><td></td><td> </td></tr><tr><td>x</td><td>y</td></tr></table>",
    // Header cells that span, in a table that ends there.
    "<table><tr><th colspan=\"2\">Title</th></tr></table>",
    // No cells at all.
    "<table><tr></tr></table>",
    "<table></table>",
    "<table>loose text</table>",
];

/// A heading in a cell makes the table layout too. The heading starts a
/// line of its own, after the cell's pipe: the one line break that makes it
/// a heading. The rest is written as the release writes it.
#[tokio::test]
async fn heading_in_a_cell_makes_the_table_layout() {
    for (html, heading) in [
        (
            "<table><tr><td><h2>News</h2></td><td>b</td></tr><tr><td>x</td><td>y</td></tr></table>",
            "|\n## News\n",
        ),
        (
            "<table><tr><td>a</td><td>b</td></tr><tr><td><h3>x</h3></td><td>y</td></tr></table>",
            "|\n### x\n",
        ),
    ] {
        let out = all_paths(html, false).await;
        assert!(gfm_tables(&out).is_empty(), "{html}: {out}");
        assert!(out.contains(heading), "{html}: {out}");
        let released = html2md_released::rewrite_html(html, false);
        assert_eq!(out, released, "{html}");
    }
}

/// A layout table comes out as fast_html2md 0.0.66 wrote it, the release
/// before the sift knew about tables, and with no delimiter row. Quoted
/// text is compared on the whole input only: the release writes the quote
/// mark before every piece of it.
#[tokio::test]
async fn layout_tables_keep_their_bytes() {
    for html in LAYOUT_CASES {
        for commonmark in [false, true] {
            let out = if html.contains("<blockquote>") {
                html2md::rewrite_html(html, commonmark)
            } else {
                all_paths(html, commonmark).await
            };
            let released = html2md_released::rewrite_html(html, commonmark);
            assert_eq!(out, released, "{html}");
            assert!(gfm_tables(&out).is_empty(), "no delimiter row: {html}");
        }
    }
}

// ---------------------------------------------------------------------------
// Limits.
// ---------------------------------------------------------------------------

fn no_marker(out: &str) -> bool {
    !out.bytes()
        .any(|b| matches!(b, 0x02 | 0x03 | 0x0E | 0x0F | 0x10..=0x19))
}

/// A table of 200,000 rows is written as it arrives, in time that grows with
/// its size and not faster.
#[tokio::test]
async fn large_table_is_linear() {
    fn table(rows: usize) -> String {
        let mut html = String::with_capacity(rows * 64);
        html.push_str("<table><tr><td>id</td><td>name</td><td>value</td></tr>");
        for n in 0..rows {
            html.push_str("<tr><td>");
            html.push_str(&n.to_string());
            html.push_str("</td><td>row | name</td><td>v<br>w</td></tr>");
        }
        html.push_str("</table>");
        html
    }
    let small = table(20_000);
    let large = table(200_000);

    let time = |html: &str| {
        let mut best = std::time::Duration::MAX;
        for _ in 0..3 {
            let start = std::time::Instant::now();
            let out = html2md::rewrite_html(html, false);
            best = best.min(start.elapsed());
            assert!(no_marker(&out));
        }
        best
    };
    let t_small = time(&small);
    let t_large = time(&large);
    // Ten times the rows. Quadratic work would be a hundred times the time.
    assert!(
        t_large < t_small * 40,
        "20k rows {t_small:?}, 200k rows {t_large:?}"
    );

    let out = html2md::rewrite_html(&large, false);
    assert_eq!(out.lines().count(), 200_003);
    assert!(out.starts_with("| | | |\n|---|---|---|\n|id|name|value|\n|0|row \\| name|v w|\n"));
    assert!(out.ends_with("|199999|row \\| name|v w|"));
}

/// A first row too long to be a row of a data table: the table is written
/// the old way, whole, and the memory held for it is bounded.
#[tokio::test]
async fn huge_first_row_is_written_the_old_way() {
    let mut html = String::from("<table><tr><td>");
    for _ in 0..20_000 {
        html.push_str("layout text ");
    }
    html.push_str("</td><td>b</td></tr><tr><td>x</td><td>y</td></tr></table>");
    let out = all_paths(&html, false).await;
    assert!(gfm_tables(&out).is_empty());
    assert!(out.ends_with("|b|\n|x|y|"));
}

/// A second row whose cell holds a page: the table is page layout, and it
/// comes out as the release before wrote it.
#[tokio::test]
async fn huge_cell_in_the_second_row_is_page_layout() {
    let mut html = String::from("<table><tr><td>a</td><td>b</td></tr><tr><td>");
    for n in 0..4_000 {
        html.push_str("<p>paragraph ");
        html.push_str(&n.to_string());
        html.push_str("</p>");
    }
    html.push_str("</td><td>z</td></tr></table><p>after</p>");
    let out = all_paths(&html, false).await;
    assert_eq!(out, html2md_released::rewrite_html(&html, false));
    assert!(gfm_tables(&out).is_empty());
    assert!(out.lines().count() > 4_000);
}

/// Tables nested 5,000 deep, never closed.
#[tokio::test]
async fn deep_unclosed_nesting_returns() {
    let mut html = String::new();
    for n in 0..5_000 {
        html.push_str("<table><tr><td>c");
        html.push_str(&n.to_string());
        html.push_str("<td>d<tr><td>e<td>");
    }
    let start = std::time::Instant::now();
    let out = all_paths(&html, false).await;
    assert!(start.elapsed() < std::time::Duration::from_secs(20));
    assert!(no_marker(&out));
    assert!(out.contains("c4999"));
}

/// Tags cut short, tables closed twice, cells outside any table, marker
/// bytes typed into the page.
#[tokio::test]
async fn malformed_tables_return_and_leak_no_marker() {
    let cases = [
        "<table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td",
        "<table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table></table></table><p>x</p>",
        "<td>a</td><td>b</td><tr><td>c</td></tr>",
        "<table><tr><td>a\u{11}n\u{13}\u{14}AAAA</td><td>\u{15}b\u{12}</td></tr><tr><td>\u{10}c</td><td>\u{16}\u{17}d</td></tr></table>",
        "<table><tr><td title=\"\u{14}\">a</td><td><a href=\"/\u{12}x\">l\u{13}</a><img alt=\"\u{11}\" src=\"\u{15}.png\"></td></tr><tr><td>c</td><td>d</td></tr></table>",
        "<table><tr><td><pre>never closed</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table><p>tail</p>",
        "<table><tr><td>a</td><td>b</td></tr><tr><td><a href=\"/u\">open label</td><td>d</td></tr><tr><td>e</td><td>f</td></tr></table>",
        "<table><tr><td>caf\u{e9}</td><td>\u{65e5}\u{672c}</td></tr><tr><td>\u{1f600}|\u{a0}x</td><td>y</td></tr></table>",
        "<table><caption>cap<tr><td>a<td>b<tr><td>c<td>d",
        "<table><tr><td colspan=\"0\">a</td><td rowspan=\"99999999999\">b</td><td colspan=\"-3\">c</td></tr><tr><td colspan=\"5000\">d</td></tr></table>",
    ];
    for html in cases {
        for commonmark in [false, true] {
            let out = all_paths(html, commonmark).await;
            assert!(no_marker(&out), "{html:?} -> {out:?}");
        }
    }
}

/// Seeded random table markup, cut at every chunk size: every path gives the
/// same bytes and none holds a marker.
#[tokio::test]
async fn random_table_markup_is_stable() {
    const PARTS: &[&str] = &[
        "<table>", "</table>", "<table border=1>", "<table cellpadding=0>", "<tr>", "</tr>",
        "<td>", "</td>", "<th>", "</th>", "<td colspan=2>", "<td rowspan=3>", "<thead>",
        "</thead>", "<tbody>", "<caption>", "</caption>", "<p>", "</p>", "<br>", "<li>",
        "<h2>", "</h2>", "<pre>", "</pre>", "<a href=\"/l\">", "</a>", "<code>", "</code>",
        "text", " | ", "\n", "  ", "caf\u{e9}", "\u{a0}", "&amp;", "&nbsp;", "\u{11}", "\u{14}",
        "\u{12}", "<b>", "</b>", "<div>", "</div>", "x_y*z",
    ];
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for round in 0..400 {
        let parts = 5 + (next() % 120) as usize;
        let mut html = String::new();
        for _ in 0..parts {
            html.push_str(PARTS[(next() % PARTS.len() as u64) as usize]);
        }
        let commonmark = round % 2 == 0;
        // The release's own output moves with the size of the pieces on
        // some of this markup (quoted text, list starts). Where it does
        // not, this build's must not either.
        let none: Option<HashSet<String>> = None;
        let released = html2md_released::rewrite_html(&html, commonmark);
        let mut release_is_stable = true;
        for size in [1usize, 7, 251] {
            release_is_stable &= html2md_released::rewrite_html_custom_with_url_and_chunk(
                &html, &none, commonmark, &None, size,
            )
            .await
                == released;
        }
        let out = if release_is_stable {
            all_paths(&html, commonmark).await
        } else {
            html2md::rewrite_html(&html, commonmark)
        };
        assert!(no_marker(&out), "round {round}: {html:?} -> {out:?}");
    }
}
