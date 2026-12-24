//! Cookie banners are dropped by id, with all they hold, and nothing else is.
//!
//! Four of the ids are matched in the element handler and one by a selector.
//! Every page here converts to the bytes the release gives, on every entry
//! point.

#![cfg(all(feature = "ignore_cookies", feature = "rewriter", feature = "stream"))]

use std::collections::HashSet;

async fn all_paths(html: &str) -> String {
    let none: Option<HashSet<String>> = None;
    let want = html2md::rewrite_html_custom_with_url(html, &none, false, &None);
    let send = html2md::rewrite_html_custom_with_url_streaming(html, &none, false, &None).await;
    assert_eq!(send, want, "streaming differs: {html}");
    for size in [1usize, 7, 61, 4096] {
        let chunked =
            html2md::rewrite_html_custom_with_url_and_chunk(html, &none, false, &None, size).await;
        assert_eq!(chunked, want, "chunk size {size} differs: {html}");
    }
    want
}

const IDS: &[&str] = &[
    "onetrust-banner-sdk",
    "didomi-host",
    "qc-cmp2-container",
    "cookie-banner",
    "__rptl-cookiebanner",
];

fn pages() -> Vec<String> {
    let mut pages = Vec::new();
    for id in IDS {
        // A child of the body.
        pages.push(format!(
            "<html><body><p>before</p><div id=\"{id}\"><p>We use <b>cookies</b></p><a href=\"/ok\">Accept</a></div><p>after</p></body></html>"
        ));
        // Deeper in the page.
        pages.push(format!(
            "<html><body><main><section><div id=\"{id}\"><p>We use cookies</p></div><p>kept</p></section></main></body></html>"
        ));
        // Other attributes first, single quotes, no quotes.
        pages.push(format!(
            "<body><div class=\"x\" data-a=\"1\" id='{id}'><p>banner</p></div><span id={id}>inline</span><p>kept</p></body>"
        ));
        // Inside a list and a table.
        pages.push(format!(
            "<body><ul><li>one</li><li id=\"{id}\">banner</li><li>two</li></ul><table><tr><td>a</td><td id=\"{id}\">b</td></tr></table></body>"
        ));
        // An id that only looks like it is kept.
        pages.push(format!(
            "<body><div id=\"{id}-2\"><p>kept one</p></div><div id=\"x{id}\"><p>kept two</p></div><div id=\"{}\"><p>kept three</p></div><div class=\"{id}\"><p>kept four</p></div></body>",
            id.to_uppercase()
        ));
        // A banner that never closes, and one that holds a dropped tag.
        pages.push(format!("<body><p>before</p><div id=\"{id}\"><p>open"));
        pages.push(format!(
            "<body><div id=\"{id}\"><nav>menu</nav><script>x()</script><b>bold</b></div><i>kept</i></body>"
        ));
        // A void element and a second id on one tag.
        pages.push(format!(
            "<body><img id=\"{id}\" src=\"/a.png\" alt=\"a\"><p id=\"keep\" id=\"{id}\">first id wins</p><br id=\"{id}\">tail</body>"
        ));
        // No body tag at all.
        pages.push(format!("<div id=\"{id}\">banner</div><p>kept</p>"));
    }
    pages
}

#[tokio::test]
async fn cookie_banners_convert_as_the_release_does() {
    for html in pages() {
        let out = all_paths(&html).await;
        let released = html2md_released::rewrite_html(&html, false);
        assert_eq!(out, released, "{html}");
    }
}

#[tokio::test]
async fn a_banner_is_dropped_and_its_neighbours_are_kept() {
    for id in IDS {
        let html = format!(
            "<html><body><p>before</p><div id=\"{id}\"><p>We use cookies</p></div><p>after</p></body></html>"
        );
        let out = all_paths(&html).await;
        assert!(!out.contains("cookies"), "{id}: {out}");
        assert!(out.contains("before") && out.contains("after"), "{id}: {out}");
    }
}
