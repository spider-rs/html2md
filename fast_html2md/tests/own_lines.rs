//! A tag that a browser gives a line of its own does not run into the text
//! next to it, and adds no line where one would break a list item or a row.
#![cfg(all(feature = "rewriter", feature = "stream"))]

use std::collections::HashSet;

const OWN_LINE: &[&str] = &[
    "address", "article", "aside", "dd", "details", "dialog", "dl", "dt", "fieldset", "figcaption",
    "figure", "form", "hgroup", "legend", "main", "optgroup", "option", "search", "summary",
];

async fn every_way(html: &str) -> String {
    let none: Option<HashSet<String>> = None;
    let want = html2md::rewrite_html_custom_with_url(html, &none, false, &None);
    for size in [1usize, 3, 7, 61, 8192] {
        let cut = html2md::rewrite_html_custom_with_url_and_chunk(html, &none, false, &None, size).await;
        assert_eq!(cut, want, "chunk size {size} differs");
    }
    want
}

#[tokio::test]
async fn a_block_has_a_line_of_its_own() {
    for tag in OWN_LINE {
        let html = format!("<p>a</p>zero<{tag}>one</{tag}><{tag}>two</{tag}>three");
        assert_eq!(every_way(&html).await, "a\nzero\none\ntwo\nthree", "{tag}");
    }
}

#[tokio::test]
async fn text_after_a_list_is_not_in_its_last_item() {
    for (html, want) in [
        ("<ul><li>one</li></ul>two", "* one\ntwo"),
        ("<ol><li>one</li></ol>two", "1. one\ntwo"),
        ("<menu><li>one</li></menu>two", "* one\ntwo"),
        ("<ol><li>a<ul><li>b</li></ul></li><li>c</li></ol>d", "1. a\n* b\n2. c\nd"),
    ] {
        assert_eq!(every_way(html).await, want, "{html}");
    }
}

#[tokio::test]
async fn a_block_first_in_an_item_stays_beside_the_marker() {
    let html = "<ul><li><dl><dt>gateway</dt><dd>a server</dd></dl></li><li><figure>two</figure></li></ul>";
    assert_eq!(every_way(html).await, "* gateway\na server\n* two");
    for tag in ["div", "section", "header"] {
        for (html, want) in [
            (format!("<ul><li><{tag}>one</{tag}></li><li>two</li></ul>"), "* one\n* two"),
            (format!("<ol><li>\n <{tag}><{tag}>one</{tag}></{tag}></li></ol>"), "1. one"),
            (format!("<ul><li><{tag}><h3>one</h3></{tag}><{tag}>two</{tag}></li></ul>"), "* ### one\ntwo"),
            (format!("<ul><li>one<{tag}>two</{tag}></li></ul>"), "* one\ntwo"),
        ] {
            assert_eq!(every_way(&html).await, want, "{html}");
        }
    }
}

#[tokio::test]
async fn a_block_in_a_cell_leaves_the_row_in_one_piece() {
    let html = "<table><tr><th>A</th><th>B</th></tr><tr><td><figure>one</figure></td><td><ul><li>two</li></ul></td></tr></table>";
    let out = every_way(html).await;
    let row = out.lines().find(|l| l.contains("one")).unwrap();
    assert!(row.contains("two") && row.starts_with('|') && row.ends_with('|'), "{out}");
}
