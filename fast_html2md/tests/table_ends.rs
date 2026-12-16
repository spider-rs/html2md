//! Where a table ends, what its cells may hold, and how much it may write.
//! Every expected value here is written by hand.
#![cfg(all(feature = "rewriter", feature = "stream"))]

use std::collections::HashSet;

/// Every entry point and piece size gives the same bytes.
async fn md(html: &str) -> String {
    let none: Option<HashSet<String>> = None;
    let want = html2md::rewrite_html(html, false);
    let send = html2md::rewrite_html_custom_with_url_streaming(html, &none, false, &None).await;
    assert_eq!(send, want, "streaming differs: {html:?}");
    for size in [1usize, 3, 7, 64, 251] {
        let cut =
            html2md::rewrite_html_custom_with_url_and_chunk(html, &none, false, &None, size).await;
        assert_eq!(cut, want, "pieces of {size} differ: {html:?}");
    }
    want
}

fn no_marker(out: &str) -> bool {
    !out.bytes()
        .any(|b| matches!(b, 0x02 | 0x03 | 0x0E..=0x19))
}

const ROWS: &str = "<tr><th>a</th><th>b</th></tr><tr><td>1</td><td>2</td></tr>";
const TABLE: &str = "|a|b|\n|---|---|\n|1|2|";

/// A page that leaves `</table>` out. The table ends with the element around
/// it, whichever that is, and what follows is not a cell.
#[tokio::test]
async fn a_table_ends_with_the_element_around_it() {
    let after = "<p>one</p><h2>H</h2><p>two</p>";
    for around in ["div", "section", "article", "span", "center", "main", "form", "b", "li"] {
        let html = format!("<{around}><table>{ROWS}</{around}>{after}");
        let out = md(&html).await;
        let table = out.find("|1|2|").unwrap_or_default();
        let rest = out.get(table + 5..).unwrap_or_default();
        assert!(table != 0 && !rest.contains('|'), "{around}: {out:?}");
        assert!(rest.ends_with("one\n## H\ntwo"), "{around}: {out:?}");
    }
    assert_eq!(
        md(&format!("<div><table>{ROWS}</div>{after}")).await,
        format!("{TABLE}\none\n## H\ntwo")
    );
    // Two elements up, and with the cell and the row left open too.
    assert_eq!(
        md(&format!("<div><p><span><table>{ROWS}</div>{after}")).await,
        format!("{TABLE}\none\n## H\ntwo")
    );
    assert_eq!(
        md(&format!("<div><table>{ROWS}<tr><td>3</div>{after}")).await,
        format!("{TABLE}\n|3|\none\n## H\ntwo")
    );
}

/// Nothing around the table ends it either: the text after the last row is
/// still not part of that row.
#[tokio::test]
async fn text_after_a_row_is_not_a_cell_of_it() {
    assert_eq!(
        md(&format!("<table>{ROWS}<p>one</p><h2>H</h2><p>two</p>")).await,
        format!("{TABLE}\none\n## H\ntwo")
    );
    assert_eq!(
        md("<table><tr><th>a<th>b</tr><tr><td>1<td>2</tr><p>one</p><h2>H</h2>").await,
        format!("{TABLE}\none\n## H")
    );
}

/// The end of an inner table, lost the same way, leaves the outer one as it
/// is, and the next table is one of its own.
#[tokio::test]
async fn only_the_tables_inside_the_element_end() {
    assert_eq!(
        md(&format!("<div><table>{ROWS}</div><table>{ROWS}</table><p>x</p>")).await,
        format!("{TABLE}\n{TABLE}\nx")
    );
    let one = "<tr><td>k</td><td>v</td></tr>";
    assert_eq!(
        md(&format!(
            "<table>{one}{one}<tr><td>in</td><td><div><table>{ROWS}</div></td></tr>{one}</table><p>x</p>"
        ))
        .await,
        md(&format!(
            "<table>{one}{one}<tr><td>in</td><td><div><table>{ROWS}</table></div></td></tr>{one}</table><p>x</p>"
        ))
        .await
    );
    // Tables in content that is not written change nothing.
    for hidden in ["<nav><table><tr><td>n</nav>", "<nav><table><tr><td>n</td></tr></table></nav>"] {
        assert_eq!(
            md(&format!("{hidden}<table>{ROWS}{hidden}<tr><td>3</td><td>4</td></tr></table>x"))
                .await,
            format!("{TABLE}\n|3|4|\nx"),
            "{hidden}"
        );
    }
}

/// A pipe is text wherever a cell holds it, also when it is all the cell
/// holds.
#[tokio::test]
async fn a_cell_that_is_one_pipe() {
    let two = "<tr><td>a</td><td>b</td></tr>";
    let head = "| | |\n|---|---|\n|a|b|";
    for (cells, want) in [
        ("<td>OR</td><td>|</td>", "|OR|\\||"),
        ("<td>|</td><td>OR</td>", "|\\||OR|"),
        ("<td>|</td><td>|</td>", "|\\||\\||"),
        ("<td>x</td><td>||</td>", "|x|\\|\\||"),
        ("<td>x</td><td> | </td>", "|x|\\||"),
        ("<td>x</td><td><b>|</b></td>", "|x|**\\|**|"),
        ("<td>x</td><td>|<br>y</td>", "|x|\\| y|"),
        ("<td>x</td><td></td>", "|x||"),
    ] {
        // As the second row, which is held, and as a later one.
        assert_eq!(
            md(&format!("<table>{two}<tr>{cells}</tr></table>")).await,
            format!("{head}\n{want}"),
            "{cells}"
        );
        assert_eq!(
            md(&format!("<table>{two}{two}<tr>{cells}</tr>{two}</table>")).await,
            format!("{head}\n|a|b|\n{want}\n|a|b|"),
            "{cells}"
        );
    }
    // With `</tr>` left out the next row's own pipe is not text.
    assert_eq!(
        md("<table><tr><td>a</td><td>b</td><tr><td>c</td><td>d</td><tr><td>e</td><td>|</td></table>")
            .await,
        format!("{head}\n|c|d|\n|e|\\||")
    );
}

/// Marker bytes in an end tag that closes nothing, or in a tag the input ends
/// in, are the page's and not markers.
#[tokio::test]
async fn marker_bytes_in_stray_tags_do_nothing() {
    let rest = format!("<table>{ROWS}</table><p>one</p><p>two</p>");
    let clean = md(&format!("<p>x</p></b >{rest}")).await;
    assert!(clean.ends_with(&format!("{TABLE}\none\ntwo")), "{clean:?}");
    for b in [0x02u8, 0x03, 0x0E, 0x0F, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x19] {
        let b = char::from(b);
        assert_eq!(md(&format!("<p>x</p></b {b}>{rest}")).await, clean, "{b:?}");
        assert!(no_marker(&md(&format!("{rest}<td {b}")).await), "{b:?}");
    }
}

/// A span is a few bytes of the page and can ask for hundreds of cells on
/// every row after it. The output stays within a small multiple of the page.
#[tokio::test]
async fn spans_cannot_blow_up_the_output() {
    let wide = "<td colspan=63 rowspan=4095>a";
    let span = format!("<table><tr>{}<tr><td>", wide.repeat(4));
    let cases = [
        ("one tall span", format!("{span}{}", "<tr><td>".repeat(60_000))),
        (
            "many tall spans",
            format!("{span}{}</table>", "<tr><td>".repeat(4094)).repeat(12),
        ),
        (
            "many wide headers",
            format!("<table><tr>{}<tr><td></table>", "<td colspan=63>a".repeat(4)).repeat(4_000),
        ),
        (
            "many wide th headers",
            format!("<table><tr>{}<tr><td></table>", "<th colspan=63>a".repeat(4)).repeat(4_000),
        ),
        (
            "wide second rows",
            format!("<table><tr><th>a<tr>{}</table>", "<td colspan=63>".repeat(60)).repeat(300),
        ),
        (
            "tall second rows",
            format!(
                "<table><tr><td>a<td>b<tr>{}{}</table>",
                "<td rowspan=4095>".repeat(250),
                "<tr><td>".repeat(2_000)
            )
            .repeat(4),
        ),
        ("empty tables", "<table><tr><td><td><tr><td></table>".repeat(10_000)),
    ];
    for (name, html) in cases {
        let out = html2md::rewrite_html(&html, false);
        assert!(
            out.len() <= html.len() * 3 + 16 * 1024,
            "{name}: {} bytes in, {} out",
            html.len(),
            out.len()
        );
    }
}

/// The same page with spans a real table has keeps every one of them.
#[tokio::test]
async fn ordinary_spans_are_kept() {
    let mut html = String::new();
    let mut want = String::new();
    for _ in 0..400 {
        html.push_str(
            "<table><tr><th>Group</th><th colspan=2>Sizes in stock</th></tr>\
<tr><td rowspan=3>Hex bolts</td><td>M3 x 10</td><td>1200</td></tr>\
<tr><td>M4 x 12</td><td>800</td></tr><tr><td>M5 x 16</td><td>400</td></tr></table>",
        );
        want.push_str(
            "|Group|Sizes in stock||\n|---|---|---|\n|Hex bolts|M3 x 10|1200|\n\
||M4 x 12|800|\n||M5 x 16|400|\n",
        );
    }
    assert_eq!(html2md::rewrite_html(&html, false), want.trim_end());
}

/// A `<pre>` ends with the element around it. The fence used to run to the
/// end of the page.
#[tokio::test]
async fn code_ends_with_the_element_around_it() {
    for around in ["div", "section", "span", "li", "article"] {
        let out = md(&format!("<{around}><pre>x\n  y</{around}><p>a_b</p><h2>H</h2>")).await;
        assert!(
            out.ends_with("```\nx\n  y\n```\na\\_b\n## H"),
            "{around}: {out:?}"
        );
    }
    // The next block is one of its own.
    assert_eq!(
        md("<div><pre>x</div><pre>y</pre><p>z</p>").await,
        "```\nx\n```\n```\ny\n```\nz"
    );
    // With no element around it, it runs to the end, as in a browser.
    assert_eq!(md("<pre>x<p>y</p>").await, "```\nxy\n```");
    // In a cell, in the rows that are held and in a later one.
    let row = "<tr><td>a</td><td>b</td></tr>";
    let open = "<tr><td>c</td><td><pre>x\ny</td></tr>";
    assert_eq!(
        md(&format!("<table>{row}{row}{open}{row}</table><p>z</p>")).await,
        "| | |\n|---|---|\n|a|b|\n|a|b|\n|c|`x y`|\n|a|b|\nz"
    );
    let first = md(&format!("<table>{open}{row}</table><p>z</p>")).await;
    assert!(first.contains("```\nx\ny\n```") && first.ends_with("|a|b|\nz"), "{first:?}");
}

/// A table after code that was never closed is a table, and the bytes that
/// go with its markers are not text.
#[tokio::test]
async fn a_table_after_open_code() {
    assert_eq!(
        md("<div><pre>x</div><table><tr><td>c").await,
        "```\nx\n```\n|c"
    );
    assert_eq!(
        md(&format!("<div><pre>x</div><table>{ROWS}</table><p>z</p>")).await,
        format!("```\nx\n```\n{TABLE}\nz")
    );
    for tag in ["<table>", "<table border=1>", "<table role=none>"] {
        let out = md(&format!("<pre>x{tag}<tr><td colspan=2>c</td></tr></table>")).await;
        assert_eq!(out, "```\nxc\n```", "{tag}");
    }
}

/// A cell ends a `<pre>` the page left open in the table around it.
#[tokio::test]
async fn a_cell_ends_open_code() {
    let out = md("<table border=1><pre>A<td></td>B</table>").await;
    assert!(!out.contains("AB"), "{out:?}");
    let out = md("<table><tr><td><pre>A<td>B</td></tr></table><p>z</p>").await;
    assert!(!out.contains("AB") && out.ends_with("\nz"), "{out:?}");
    // The cells of a table inside the code do not.
    assert_eq!(
        md("<pre>a<table><tr><td>b</td></tr></table>c</pre><p>z</p>").await,
        "```\nabc\n```\nz"
    );
}

/// Text between the last row and the end of the table has its own line, also
/// on the side of what follows the table.
#[tokio::test]
async fn text_before_the_end_of_a_table() {
    assert_eq!(
        md(&format!("<table>{ROWS}Source: X</table>Next")).await,
        format!("{TABLE}\nSource: X\nNext")
    );
    assert_eq!(
        md(&format!("<div><table>{ROWS}Source: X</div>Next")).await,
        format!("{TABLE}\nSource: X\nNext")
    );
    assert_eq!(
        md(&format!("<table>{ROWS}</table>Next")).await,
        format!("{TABLE}\nNext")
    );
}

/// Seeded random tables, half of them broken: end tags left out or in the
/// wrong place, tables ended by the element around them, hidden tables,
/// marker bytes and lone pipes. Every entry point and piece size gives the
/// same bytes, no marker gets out, no text after the last table is a cell,
/// and the output stays within a small multiple of the page.
#[tokio::test]
async fn broken_tables_are_stable_and_end() {
    const TEXT: &[&str] = &[
        "a", "one two", " lead", "tail ", "x | y", "|", "caf\u{e9}", "\u{a0}", "<b>b</b>",
        "<a href=\"/u|v\">l k</a>", "<p>p</p>", "<br>", "\n", "a\n b", "&lt;", "<code>c|d</code>",
        "<h3>H</h3>", "<div>d</div>", "<i>", "</b>", "<p>", "", "<sup>2</sup>", "&amp;|",
    ];
    const BLOCKS: &[&str] = &[
        "<ul><li>x</li><li>y</li></ul>", "<hr>", "<table><tr><td>i</td><td>j</td></tr></table>",
        "<nav>n</nav>", "<nav><table><tr><td>n</nav>", "<img src=/i alt='a|b'>", "</td>", "</tr>",
        "<div>", "</div>", "</span>", "<section>", "</section>", "<table>", "</table>", "<table/>",
        "</x \u{14}\u{11}n>", "</x \u{e}>", "</b \u{12}>", "\u{15}|", "\u{13}", "<!-- \u{11}n -->",
        "<style>x</style>", "<svg><td/></svg>", "<thead>", "<tbody>", "</tbody>", "<caption>c",
        "<pre>p\n q</pre>", "<pre>open", "<div><pre>open</div>",
    ];
    const TABLES: &[&str] = &[
        "<table>", "<table>", "<table>", "<table border=1>", "<table cellpadding=0>",
        "<table role=none>", "<table class=x>",
    ];
    const SPANS: &[&str] = &[
        "", "", "", "", "", "", "", "", " colspan=2", " rowspan=2", " rowspan=3 colspan=2",
        " colspan=999", " rowspan=70", " class=a",
    ];
    // `TABLE_SEED` and `TABLE_ROUNDS` for a longer run by hand.
    let var = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let mut state: u64 = 0x1234_5678_9123_4567 ^ var("TABLE_SEED").unwrap_or(0);
    let mut next = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    for round in 0..var("TABLE_ROUNDS").unwrap_or(1_500) {
        let broken = round % 2 == 0;
        let odd = if broken { 8 } else { usize::MAX };
        let mut html = String::from("<main>");
        for _ in 0..1 + next(3) {
            html.push_str("<div>");
            html.push_str(TABLES[next(TABLES.len())]);
            for row in 0..next(6) {
                html.push_str("<tr>");
                for _ in 0..next(5) {
                    let tag = if row == 0 && next(2) == 0 { "th" } else { "td" };
                    html.push_str(&format!("<{tag}{}>", SPANS[next(SPANS.len())]));
                    for _ in 0..next(3) {
                        html.push_str(TEXT[next(TEXT.len())]);
                    }
                    if next(odd) == 1 {
                        html.push_str(BLOCKS[next(BLOCKS.len())]);
                    }
                    if next(odd) != 1 {
                        html.push_str(&format!("</{tag}>"));
                    }
                }
                if next(odd) != 1 {
                    html.push_str("</tr>");
                }
                if next(odd) == 1 {
                    html.push_str(TEXT[next(TEXT.len())]);
                }
            }
            if next(odd) != 1 {
                html.push_str("</table>");
            }
            let out_of_both = next(odd) == 1;
            html.push_str(if out_of_both { "</main><main>" } else { "</div>" });
            html.push_str("<p>between</p>");
        }
        html.push_str("</main><p>after one</p><p>after two</p>");

        let out = md(&html).await;
        assert!(no_marker(&out), "round {round}: {html:?} -> {out:?}");
        assert!(
            out.ends_with("\nafter one\nafter two") || html.contains("<i>"),
            "round {round}: {html:?} -> {out:?}"
        );
        assert!(
            out.len() <= html.len() * 3 + 16 * 1024,
            "round {round}: {} in, {} out",
            html.len(),
            out.len()
        );
    }
}
