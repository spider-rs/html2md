use super::anchors::{rewrite_anchor_element, rewrite_anchor_element_send};
use super::iframes::{handle_iframe, handle_iframe_send};
use super::images::{rewrite_image_element, rewrite_image_element_send};
use super::lists::{handle_list_or_item, handle_list_or_item_send, LocalList, SendList};
use super::quotes::{rewrite_blockquote_element, rewrite_blockquote_element_send};
use super::styles::{rewrite_style_element, rewrite_style_element_send, Styles};
use super::{
    insert_newline_after, insert_newline_after_send, insert_newline_before,
    insert_newline_before_send,
};
use lol_html::html_content::{
    ContentType::{Html, Text},
    Element,
};
use std::rc::Rc;
use std::sync::{atomic::AtomicUsize, Arc};
use url::Url;

/// Handle the lol_html tag (sync).
///
/// NOTE:
/// - `element_name` is the lowercase tag name, read once by the caller.
/// - `in_table` tracks whether we're inside a <table>.
/// - `table_row_start` tracks start-of-row so we can emit a leading '|' once per row.
/// - `list_item_start` is set by list.rs when "* " / "N. " is emitted; used to avoid "*\nText".
#[inline]
pub fn handle_tag(
    element: &mut Element,
    element_name: &str,
    commonmark: bool,
    url: &Option<Url>,
    list: &Rc<LocalList>,
    quote_depth: &Rc<AtomicUsize>,
    styles: &Arc<Styles>,
    in_table: &mut bool,
    table_row_start: &mut bool,
    list_item_start: &mut bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let remove_attrs = commonmark && (element_name == "sub" || element_name == "sup");

    // check common mark includes.
    if remove_attrs {
        let attrs = element
            .attributes()
            .iter()
            .map(|f| f.name())
            .collect::<Vec<String>>();

        for attr in attrs.iter() {
            element.remove_attribute(attr);
        }
    } else {
        element.remove_and_keep_content();
    }

    // Add the markdown equivalents before/after the element.
    match element_name {
        "h1" => {
            element.before("\u{10}# ", Html);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }
        "h2" => {
            element.before("\u{10}## ", Text);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }
        "h3" => {
            element.before("\u{10}### ", Text);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }
        "h4" => {
            element.before("\u{10}#### ", Text);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }
        "h5" => {
            element.before("\u{10}##### ", Text);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }
        "h6" => {
            element.before("\u{10}###### ", Text);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }

        // KEY FIX FOR LISTS:
        // If list.rs just emitted "* " or "N. ", do NOT insert a newline before the first <p>.
        "p" => {
            if !*list_item_start {
                insert_newline_before(element);
            }
            insert_newline_after(element);
        }

        "hr" => {
            insert_newline_before(element);
            element.append("---", Text);
            insert_newline_after(element);
        }
        "br" => insert_newline_after(element),

        "a" => {
            let _ = rewrite_anchor_element(element, commonmark, url);
        }
        "img" => {
            let _ = rewrite_image_element(element, commonmark, url);
        }

        // TABLES (minimal pipe rendering support)
        "table" => {
            *in_table = true;
            *table_row_start = false;
        }
        "tr" => {
            if *in_table {
                *table_row_start = true;
            }
            insert_newline_after(element);
        }
        "th" | "td" => {
            if *in_table && *table_row_start {
                element.before("|", Html);
                *table_row_start = false;
            }

            if element_name == "th" && commonmark {
                element.before("** ", Html);
                element.after("**|", Html);
            } else {
                element.after("|", Html);
            }
        }

        "iframe" => {
            let _ = handle_iframe(element);
        }
        "b" | "i" | "s" | "strong" | "em" | "del" => {
            rewrite_style_element(element, element_name, styles);
        }

        // LISTS: list.rs sets list_item_start=true when it emits a marker.
        "ol" | "ul" | "menu" | "li" => {
            let _ = handle_list_or_item(
                element,
                element_name,
                list,
                list_item_start,
            );
            // What follows a list is not part of its last item.
            if element_name != "li" && !*in_table {
                insert_newline_after(element);
            }
        }

        "q" | "cite" | "blockquote" => {
            let _ = rewrite_blockquote_element(element, quote_depth);
        }

        "div" | "section" | "header" | "footer" => {
            if !*list_item_start {
                insert_newline_before(element);
            }
            insert_newline_after(element);
        }
        // The other tags a browser gives a line of their own. Without the
        // break their text ran into the text next to it. In a cell they add
        // none, so a row stays in one piece, and the first of an item stays
        // beside the item's marker.
        "address" | "article" | "aside" | "dd" | "details" | "dialog" | "dl" | "dt" | "fieldset"
        | "figcaption" | "figure" | "form" | "hgroup" | "legend" | "main" | "optgroup"
        | "option" | "search" | "summary"
            if !*in_table =>
        {
            if !*list_item_start {
                insert_newline_before(element);
            }
            insert_newline_after(element);
        }
        // The sift writes the fences and keeps what is between the markers
        // byte for byte. The writer handles every tag inside a `<pre>`, so
        // none of them reaches this function.
        "pre" => {
            element.before(crate::CODE_BLOCK_OPEN_STR, Html);
            element.after(crate::CODE_BLOCK_CLOSE_STR, Html);
        }
        "code" | "samp" => {
            element.before("`", Html);
            element.after("`", Html);
        }
        _ => (),
    }

    Ok(())
}

/// Handle the lol_html tag (send).
#[inline]
pub fn handle_tag_send(
    element: &mut lol_html::send::Element,
    element_name: &str,
    commonmark: bool,
    url: &Option<Url>,
    list: &Arc<SendList>,
    quote_depth: &Arc<AtomicUsize>,
    styles: &Arc<Styles>,
    in_table: &mut bool,
    table_row_start: &mut bool,
    list_item_start: &mut bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>> {
    let remove_attrs = commonmark && (element_name == "sub" || element_name == "sup");

    // check common mark includes.
    if remove_attrs {
        let attrs = element
            .attributes()
            .iter()
            .map(|f| f.name())
            .collect::<Vec<String>>();

        for attr in attrs.iter() {
            element.remove_attribute(attr);
        }
    } else {
        element.remove_and_keep_content();
    }

    match element_name {
        "h1" => {
            element.before("\u{10}# ", Html);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }
        "h2" => {
            element.before("\u{10}## ", Text);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }
        "h3" => {
            element.before("\u{10}### ", Text);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }
        "h4" => {
            element.before("\u{10}#### ", Text);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }
        "h5" => {
            element.before("\u{10}##### ", Text);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }
        "h6" => {
            element.before("\u{10}###### ", Text);
            element.after(crate::HEADING_CLOSE_STR, Text);
        }

        // KEY FIX FOR LISTS
        "p" => {
            if !*list_item_start {
                insert_newline_before_send(element);
            }
            insert_newline_after_send(element);
        }

        "hr" => {
            insert_newline_before_send(element);
            element.append("---", Text);
            insert_newline_after_send(element);
        }
        "br" => insert_newline_after_send(element),

        "a" => {
            let _ = rewrite_anchor_element_send(element, commonmark, url);
        }
        "img" => {
            let _ = rewrite_image_element_send(element, commonmark, url);
        }

        // TABLES
        "table" => {
            *in_table = true;
            *table_row_start = false;
        }
        "tr" => {
            if *in_table {
                *table_row_start = true;
            }
            insert_newline_after_send(element);
        }
        "th" | "td" => {
            if *in_table && *table_row_start {
                element.before("|", Html);
                *table_row_start = false;
            }

            if element_name == "th" && commonmark {
                element.before("** ", Html);
                element.after("**|", Html);
            } else {
                element.after("|", Html);
            }
        }

        "iframe" => {
            let _ = handle_iframe_send(element);
        }
        "b" | "i" | "s" | "strong" | "em" | "del" => {
            rewrite_style_element_send(element, element_name, styles);
        }

        // LISTS
        "ol" | "ul" | "menu" | "li" => {
            let _ = handle_list_or_item_send(
                element,
                element_name,
                list,
                list_item_start,
            );
            // What follows a list is not part of its last item.
            if element_name != "li" && !*in_table {
                insert_newline_after_send(element);
            }
        }

        "q" | "cite" | "blockquote" => {
            let _ = rewrite_blockquote_element_send(element, quote_depth);
        }

        "div" | "section" | "header" | "footer" => {
            if !*list_item_start {
                insert_newline_before_send(element);
            }
            insert_newline_after_send(element);
        }
        // The other tags a browser gives a line of their own. Without the
        // break their text ran into the text next to it. In a cell they add
        // none, so a row stays in one piece, and the first of an item stays
        // beside the item's marker.
        "address" | "article" | "aside" | "dd" | "details" | "dialog" | "dl" | "dt" | "fieldset"
        | "figcaption" | "figure" | "form" | "hgroup" | "legend" | "main" | "optgroup"
        | "option" | "search" | "summary"
            if !*in_table =>
        {
            if !*list_item_start {
                insert_newline_before_send(element);
            }
            insert_newline_after_send(element);
        }
        // The sift writes the fences and keeps what is between the markers
        // byte for byte. The writer handles every tag inside a `<pre>`, so
        // none of them reaches this function.
        "pre" => {
            element.before(crate::CODE_BLOCK_OPEN_STR, Html);
            element.after(crate::CODE_BLOCK_CLOSE_STR, Html);
        }
        "code" | "samp" => {
            element.before("`", Html);
            element.after("`", Html);
        }
        _ => (),
    }

    Ok(())
}
