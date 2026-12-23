//! What this version changes against the release before it, and proof that
//! it changes nothing else.
//!
//! `html2md_released` is fast_html2md 0.0.66 from crates.io, a dev
//! dependency. Every fixture in `test-samples/` and every case below is
//! converted by both. A page listed in [`CHANGED`] must differ, and it must
//! keep every word. Every other page must match byte for byte.
//!
//! After a release, point `html2md_released` at it and empty [`CHANGED`].
#![cfg(all(feature = "rewriter", feature = "stream"))]

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

/// Fixtures whose markdown differs from the release, and why.
const CHANGED: &[(&str, &str)] = &[
    ("dybr-bug-with-tables-2-masked.html", "table"),
    ("en-wikipedia-org_wiki_Angolan_kusimanse.html", "table, heading, quote"),
    ("en-wikipedia-org_wiki_Aspartic_acid.html", "heading, quote"),
    ("en-wikipedia-org_wiki_Cat.html", "table, heading, quote"),
    ("en-wikipedia-org_wiki_Donskoy_cat.html", "table, heading, quote"),
    ("en-wikipedia-org_wiki_Languages_of_Africa.html", "table, heading, quote"),
    ("en-wikipedia-org_wiki_Preadaptation.html", "heading, quote"),
    ("en-wikipedia-org_wiki_Small-toothed_palm_civet.html", "table, heading, quote"),
    ("en-wikipedia-org_wiki_The_New_York_Times.html", "table, heading, quote"),
    ("marcfs-readme.html", "list"),
    ("markdown-cheatsheet.html", "list, quote"),
    ("md-syntax-sample.html", "list, quote"),
    ("post-conflict.html", "list, icon"),
    ("real-world-1.html", "heading"),
    ("real-world-ja-1.html", "heading"),
    ("spider-cloud.html", "heading"),
];

fn fixtures() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../test-samples");
    let mut found = Vec::new();
    for dir in [root.clone(), root.join("wiki")] {
        for entry in std::fs::read_dir(&dir).expect("fixture directory").flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "html") {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let bytes = std::fs::read(&path).expect("fixture file");
                found.push((name, String::from_utf8_lossy(&bytes).into_owned()));
            }
        }
    }
    found.sort();
    found
}

/// Both converters, every option set, the input written whole (`chunk` is
/// `None`: the plain call and the streaming call) or cut into pieces of
/// `chunk` bytes. Returns true when every output agrees with the release.
async fn same_as_release(html: &str, chunk: Option<usize>) -> bool {
    let ignore: Option<HashSet<String>> = Some(HashSet::from(["aside".to_string()]));
    let base = url::Url::parse("https://example.com/docs/page").ok();
    let mut same = true;
    for commonmark in [false, true] {
        for url in [None, base.clone()] {
            for custom in [None, ignore.clone()] {
                let Some(size) = chunk else {
                    let old = html2md_released::rewrite_html_custom_with_url(
                        html, &custom, commonmark, &url,
                    );
                    let new =
                        html2md::rewrite_html_custom_with_url(html, &custom, commonmark, &url);
                    same &= old == new;

                    let old = html2md_released::rewrite_html_custom_with_url_streaming(
                        html, &custom, commonmark, &url,
                    )
                    .await;
                    let new = html2md::rewrite_html_custom_with_url_streaming(
                        html, &custom, commonmark, &url,
                    )
                    .await;
                    same &= old == new;
                    continue;
                };
                let old = html2md_released::rewrite_html_custom_with_url_and_chunk(
                    html, &custom, commonmark, &url, size,
                )
                .await;
                let new = html2md::rewrite_html_custom_with_url_and_chunk(
                    html, &custom, commonmark, &url, size,
                )
                .await;
                same &= old == new;
            }
        }
    }
    same
}

/// A line the release never wrote: a delimiter row.
fn is_delimiter_row(line: &str) -> bool {
    line.len() >= 5
        && line.starts_with("|---|")
        && line.ends_with('|')
        && line.bytes().all(|b| b == b'|' || b == b'-')
}

/// The fixtures that differ from the release are exactly the listed ones.
#[tokio::test]
async fn only_the_listed_fixtures_differ() {
    let mut differing = BTreeSet::new();
    for (name, html) in fixtures() {
        if !same_as_release(&html, None).await {
            differing.insert(name);
        }
    }
    let listed: BTreeSet<String> = CHANGED.iter().map(|(name, _)| name.to_string()).collect();
    assert_eq!(differing, listed);
}

/// Cut into small pieces, the same fixtures differ and no other.
#[tokio::test]
async fn small_pieces_change_only_the_listed_fixtures() {
    let mut differing = BTreeSet::new();
    for (name, html) in fixtures() {
        if !same_as_release(&html, Some(251)).await {
            differing.insert(name);
        }
    }
    let listed: BTreeSet<String> = CHANGED.iter().map(|(name, _)| name.to_string()).collect();
    assert_eq!(differing, listed);
}

/// In a fixture that differs, no word is lost or added: the text outside
/// pipes, delimiter rows and line breaks is the release's text.
#[tokio::test]
async fn changed_fixtures_keep_every_word() {
    fn words(markdown: &str) -> Vec<String> {
        markdown
            .lines()
            .filter(|line| !is_delimiter_row(line))
            .flat_map(|line| {
                line.split(|c: char| c.is_whitespace() || c == '|' || c == '\\')
                    .filter(|w| !w.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect()
    }
    for (name, html) in fixtures() {
        let Some((_, why)) = CHANGED.iter().find(|(listed, _)| *listed == name) else {
            continue;
        };
        let old = html2md_released::rewrite_html(&html, false);
        let new = html2md::rewrite_html(&html, false);
        // A heading that was glued to the text before it is now a word of
        // its own: `text##` and `Title` became `text`, `##`, `Title`. Compare
        // with the hashes split off.
        let split = |all: Vec<String>| -> Vec<String> {
            all.into_iter()
                .flat_map(|w| {
                    let text = w.trim_end_matches('#');
                    let hashes = &w[text.len()..];
                    let mut parts = Vec::new();
                    if !text.is_empty() {
                        parts.push(text.to_string());
                    }
                    if !hashes.is_empty() {
                        parts.push(hashes.to_string());
                    }
                    parts
                })
                .collect()
        };
        let (old, new) = (split(words(&old)), split(words(&new)));
        // A code span that held a fence in a cell is the one rewrite of
        // text: compare with backticks dropped.
        let plain = |all: &[String]| -> Vec<String> {
            all.iter()
                .map(|w| w.replace('`', ""))
                .filter(|w| !w.is_empty())
                .collect()
        };
        let (mut old, mut new) = (plain(&old), plain(&new));
        // Where an outer list goes on after a nested one, its item markers
        // are what changed: compare every other word.
        if why.contains("list") {
            for words in [&mut old, &mut new] {
                words.retain(|w| {
                    let number = w.strip_suffix('.').unwrap_or_default();
                    w != "*" && (number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()))
                });
            }
        }
        // Where an empty icon tag left a stray mark, compare without marks.
        if why.contains("icon") {
            for words in [&mut old, &mut new] {
                for w in words.iter_mut() {
                    w.retain(|c| c != '*');
                }
                words.retain(|w| !w.is_empty());
            }
        }
        // A line break inside a quote joined two words and put a quote mark
        // in the middle of a line. Compare what is left without marks and
        // spaces: every other character, in order.
        if why.contains("quote") {
            for words in [&mut old, &mut new] {
                *words = vec![words.concat().replace('>', "")];
            }
        }
        if old != new {
            // The lists run to tens of thousands of words: show where they
            // part.
            let at = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
            let from = at.saturating_sub(6);
            panic!(
                "{name}: words differ at {at} of {} and {}\nrelease: {:?}\nnow:     {:?}",
                old.len(),
                new.len(),
                old.get(from..(at + 10).min(old.len())),
                new.get(from..(at + 10).min(new.len())),
            );
        }
    }
}

/// Shapes with no table and no heading after inline content.
const UNCHANGED_CASES: &[&str] = &[
    "",
    "plain text",
    "<p>one</p><p>two</p>",
    "<h1>Title</h1><p>Text with <b>bold</b>, <i>italic</i> and <a href=\"/l\">a link</a>.</p>",
    "<div><h2>Section</h2><ul><li>a</li><li>b<ul><li>c</li></ul></li></ul></div>",
    "<ol><li><p>first</p></li><li><h3>Second</h3><p>text</p></li></ol>",
    "<blockquote><p>quoted</p><h2>Heading in a quote</h2></blockquote>",
    "<pre><code>fn main() {\n    println!(\"|\");\n}\n</code></pre>",
    "<p>a | b</p><p>C# and F#</p><p># not a heading</p>",
    "<a href=\"/card\"><h3>Card</h3><p>Summary</p></a>",
    "<nav><a href=\"/\">Home</a></nav><main><p>Body</p></main><footer>foot</footer>",
    "<td>cell outside a table</td><th>head</th>",
    "<img src=\"/a b.png\" alt=\"x\" title=\"t\"><iframe src=\"https://www.youtube.com/embed/abc\"></iframe>",
    "<p>caf\u{e9}&nbsp;\u{65e5}\u{672c}&amp;&lt;tag&gt; &#8212; \u{a0}x</p>",
    "<span>a</span>\n<span>b</span>\r\n<div>c</div>",
    // Tables the release already wrote with a delimiter row.
    "<table><thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>1</td><td>2</td></tr><tr><td>3</td><td>4</td></tr></tbody></table>",
    "<table><tr><th>A</th><th>B</th><th>C</th></tr><tr><td>1</td><td>2</td></tr></table>",
    "<table><tr><th>A</th></tr></table>",
    // Layout tables.
    "<table><tr><td>one</td></tr><tr><td>two</td></tr></table>",
    "<table><tr><td>a</td><td>b</td></tr></table>",
    "<table role=\"presentation\"><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table>",
    "<table border=\"0\" cellpadding=\"0\" cellspacing=\"0\"><tr><td>1.</td><td><a href=\"/x\">Story</a></td></tr><tr><td></td><td>12 points</td></tr></table>",
    "<table><tr><td><table><tr><td>in</td></tr></table></td><td>side</td></tr><tr><td>x</td><td>y</td></tr></table>",
    "<table><tr><td><ul><li>a</li><li>b</li></ul></td><td>b</td></tr><tr><td>x</td><td>y</td></tr></table>",
    "<table><tr><td><pre>code</pre></td><td>b</td></tr><tr><td>x</td><td>y</td></tr></table>",
    "<table><tr><td></td><td> </td></tr><tr><td>x</td><td>y</td></tr></table>",
    "<table><tr><th colspan=\"2\">Title</th></tr></table>",
    "<table></table><table><tr></tr></table><table>loose text</table>",
];

#[tokio::test]
async fn shapes_without_the_two_faults_match_the_release() {
    for html in UNCHANGED_CASES {
        let old = html2md_released::rewrite_html(html, false);
        let new = html2md::rewrite_html(html, false);
        assert_eq!(new, old, "{html}");
        assert!(same_as_release(html, None).await, "{html}");
    }
}
