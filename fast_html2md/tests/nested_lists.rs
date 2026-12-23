//! A list inside a list leaves the outer one as it was.
//!
//! The rewriter kept one list for the whole page, so the first nested list
//! replaced the one around it: step 2 of a numbered list came out as a bullet
//! when step 1 held bullets, and as step 3 when step 1 held a numbered list
//! of two.
#![cfg(all(feature = "rewriter", feature = "stream"))]

use std::collections::HashSet;

async fn all_paths(html: &str) -> String {
    let none: Option<HashSet<String>> = None;
    let want = html2md::rewrite_html_custom_with_url(html, &none, false, &None);
    for size in [1usize, 3, 7, 61, 8192] {
        let chunked =
            html2md::rewrite_html_custom_with_url_and_chunk(html, &none, false, &None, size).await;
        assert_eq!(chunked, want, "chunk size {size} differs");
    }
    want
}

#[tokio::test]
async fn an_outer_list_goes_on_after_a_nested_one() {
    for (html, want) in [
        (
            "<ol><li>a<ul><li>x</li></ul></li><li>b</li></ol>",
            "1. a\n* x\n2. b",
        ),
        (
            "<ol><li>a<ol><li>x</li><li>y</li></ol></li><li>b</li></ol>",
            "1. a\n1. x\n2. y\n2. b",
        ),
        (
            "<ul><li>a<ol><li>x</li></ol></li><li>b</li></ul>",
            "* a\n1. x\n* b",
        ),
        (
            "<ol><li>a<ul><li>b<ol><li>c</li><li>d</li></ol></li><li>e</li></ul></li><li>f</li></ol>",
            "1. a\n* b\n1. c\n2. d\n* e\n2. f",
        ),
        // Two lists side by side are two lists.
        ("<ol><li>a</li></ol><ol><li>b</li></ol>", "1. a\n1. b"),
    ] {
        assert_eq!(all_paths(html).await, want, "{html}");
    }
}

/// `start` is the first number, as a browser shows it. Markdown has no way to
/// write a negative one.
#[tokio::test]
async fn a_list_starts_where_the_page_says() {
    for (start, first) in [("4", "4"), (" 12 ", "12"), ("0", "0"), ("-3", "1"), ("x", "1"), ("9999999999", "1")] {
        let html = format!("<ol start=\"{start}\"><li>a</li></ol>");
        assert_eq!(all_paths(&html).await, format!("{first}. a"), "{start}");
    }
}
