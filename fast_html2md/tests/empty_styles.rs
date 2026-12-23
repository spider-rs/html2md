//! A bold, italic or struck tag that holds nothing writes nothing.
//!
//! An icon is such a tag, `<i class="icon-cart"></i>`, and each one left a
//! stray `**` in the markdown.
#![cfg(all(feature = "rewriter", feature = "stream"))]

use std::collections::HashSet;

async fn every_way(html: &str, ignore: &[&str]) -> String {
    let ignore = Some(ignore.iter().map(|s| s.to_string()).collect::<HashSet<_>>());
    let want = html2md::rewrite_html_custom_with_url(html, &ignore, false, &None);
    for size in [1usize, 3, 7, 61, 8192] {
        let cut =
            html2md::rewrite_html_custom_with_url_and_chunk(html, &ignore, false, &None, size).await;
        assert_eq!(cut, want, "chunk size {size} differs for {html}");
    }
    want
}

#[tokio::test]
async fn an_empty_tag_writes_no_mark() {
    for tag in ["b", "strong", "i", "em", "s", "del"] {
        for (html, want) in [
            (format!("<p>a<{tag} class=\"icon\"></{tag}>c</p>"), "ac"),
            (format!("<h3><{tag}></{tag}> Peru</h3>"), "### Peru"),
            (format!("<p>a</p><p><{tag}></{tag}><{tag}></{tag}></p><p>c</p>"), "a\nc"),
        ] {
            assert_eq!(every_way(&html, &[]).await, want, "{html}");
        }
    }
    for html in [
        "<p>a<i><!-- icon --></i>c</p>",
        "<p>a<i><span></span></i>c</p>",
        "<p>a<i><svg viewBox=\"0 0 1 1\"><path d=\"M0 0\"></path></svg></i>c</p>",
        "<p>a<b><i></i></b>c</p>",
        "<p>a<b><i><s></i></b>c</p>",
        "<p>a<i><script>x()</script></i>c</p>",
    ] {
        assert_eq!(every_way(html, &[]).await, "ac", "{html}");
    }
}

#[tokio::test]
async fn a_tag_that_holds_something_keeps_both_marks() {
    for (html, want) in [
        ("<p><b>a</b></p>", "**a**"),
        ("<p><b><i>a</i></b></p>", "***a***"),
        ("<p><b><i></i>a</b></p>", "**a**"),
        ("<p><b>a<i></i></b>c</p>", "**a**c"),
        ("<p><b><i></i><s>a</s></b></p>", "**~~a~~**"),
        ("<p><b><span>a</span></b></p>", "**a**"),
        ("<p><b><a href=\"/x\">a</a></b></p>", "**[a](/x)**"),
        ("<p><b><img src=\"/x.png\" alt=\"a\"></b></p>", "**![a](/x.png)**"),
        ("<p><b><code>a</code></b></p>", "**`a`**"),
        ("<p><i>&amp;</i></p>", "*&*"),
        ("<ul><li><i></i><b>a</b></li></ul>", "* **a**"),
        ("<p>a<i>b</p><p>c</p>", "a*b\nc"),
    ] {
        assert_eq!(every_way(html, &[]).await, want, "{html}");
    }
}

#[tokio::test]
async fn many_open_tags_keep_every_mark() {
    let html = format!("<p>{}a{}</p>", "<i>".repeat(100), "</i>".repeat(100));
    let out = every_way(&html, &[]).await;
    assert_eq!(out, format!("{0}a{0}", "*".repeat(100)));
    let html = format!("<p>a{}{}c</p>", "<i>".repeat(20), "</i>".repeat(20));
    assert_eq!(every_way(&html, &[]).await, "ac");
}

#[tokio::test]
async fn removed_content_is_nothing() {
    for (html, want) in [
        ("<p>a<b><span>ad</span></b>c</p>", "ac"),
        ("<p><b><span>ad</span>c</b></p>", "**c**"),
        ("<p><b><i>x<span>ad</span></i></b></p>", "***x***"),
        ("<p><b><noscript>ad</noscript>c</b></p>", "**c**"),
    ] {
        assert_eq!(every_way(html, &["span"]).await, want, "{html}");
    }
    assert_eq!(every_way("<p>a<b>ad</b>c<b>ad</b></p>", &["b"]).await, "ac");
}
