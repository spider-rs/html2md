use super::anchors::{rewrite_anchor_element, rewrite_anchor_element_send};
use super::iframes::{handle_iframe, handle_iframe_send};
use super::images::{rewrite_image_element, rewrite_image_element_send};
use super::lists::{handle_list_or_item, handle_list_or_item_send};
use super::quotes::{rewrite_blockquote_element, rewrite_blockquote_element_send};
use super::styles::{rewrite_style_element, rewrite_style_element_send};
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
/// - `mark_table` is `MARK_NONE` outside a `<table>`. Inside one a cell writes
///   the markers the sift reads: `MARK_CELLS` where the sift needs them,
///   `MARK_EVERY_CELL` a start marker on every cell.
#[inline]
pub fn handle_tag(
    element: &mut Element,
    element_name: &str,
    commonmark: bool,
    url: &Option<Url>,
    list_type: &mut Option<&'static str>,
    order_counter: &mut usize,
    quote_depth: &Rc<AtomicUsize>,
    in_table: &mut bool,
    table_row_start: &mut bool,
    list_item_start: &mut bool,
    mark_table: u8,
    read_spans: bool,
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
            insert_newline_after(element);
        }
        "h2" => {
            element.before("\u{10}## ", Text);
            insert_newline_after(element);
        }
        "h3" => {
            element.before("\u{10}### ", Text);
            insert_newline_after(element);
        }
        "h4" => {
            element.before("\u{10}#### ", Text);
            insert_newline_after(element);
        }
        "h5" => {
            element.before("\u{10}##### ", Text);
            insert_newline_after(element);
        }
        "h6" => {
            element.before("\u{10}###### ", Text);
            insert_newline_after(element);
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
            let row_start = *in_table && *table_row_start;
            if row_start {
                *table_row_start = false;
            }
            let bold = element_name == "th" && commonmark;
            if mark_table != super::writer::MARK_NONE {
                // The sift reads the cell from its markers. The pipes stay
                // where they always were, outside them. A plain `<td>` after
                // the first cell of its row writes no start marker: the sift
                // finds its start, and the cell costs one insert, as before.
                // In a table whose cells have no end tag every cell writes
                // one.
                let (colspan, rowspan) = if read_spans { cell_spans(element) } else { (1, 1) };
                let is_th = element_name == "th";
                if row_start
                    || is_th
                    || colspan != 1
                    || rowspan != 1
                    || mark_table == super::writer::MARK_EVERY_CELL
                {
                    let params = crate::cell_params(is_th, row_start, colspan, rowspan);
                    let mut before = [0u8; 2 + crate::CELL_PARAMS + 3];
                    let mut len = 0usize;
                    let mut put = |bytes: &[u8]| {
                        if let Some(slot) = before.get_mut(len..len + bytes.len()) {
                            slot.copy_from_slice(bytes);
                            len += bytes.len();
                        }
                    };
                    if row_start {
                        put(b"|");
                    }
                    put(&[crate::CELL_OPEN]);
                    put(&params);
                    if bold {
                        put(b"** ");
                    }
                    element.before(
                        std::str::from_utf8(&before[..len]).unwrap_or_default(),
                        Html,
                    );
                }
                element.after(if bold { "**\u{15}|" } else { "\u{15}|" }, Html);
            } else {
                if row_start {
                    element.before("|", Html);
                }
                if bold {
                    element.before("** ", Html);
                    element.after("**|", Html);
                } else {
                    element.after("|", Html);
                }
            }
        }

        "iframe" => {
            let _ = handle_iframe(element);
        }
        "b" | "i" | "s" | "strong" | "em" | "del" => {
            let _ = rewrite_style_element(element, element_name);
        }

        // LISTS: list.rs sets list_item_start=true when it emits a marker.
        "ol" | "ul" | "menu" | "li" => {
            let _ = handle_list_or_item(
                element,
                element_name,
                list_type,
                order_counter,
                list_item_start,
            );
        }

        "q" | "cite" | "blockquote" => {
            let _ = rewrite_blockquote_element(element, quote_depth);
        }

        "div" | "section" | "header" | "footer" => {
            insert_newline_before(element);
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
    list_type: &mut Option<&'static str>,
    order_counter: &mut usize,
    quote_depth: &Arc<AtomicUsize>,
    in_table: &mut bool,
    table_row_start: &mut bool,
    list_item_start: &mut bool,
    mark_table: u8,
    read_spans: bool,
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
            insert_newline_after_send(element);
        }
        "h2" => {
            element.before("\u{10}## ", Text);
            insert_newline_after_send(element);
        }
        "h3" => {
            element.before("\u{10}### ", Text);
            insert_newline_after_send(element);
        }
        "h4" => {
            element.before("\u{10}#### ", Text);
            insert_newline_after_send(element);
        }
        "h5" => {
            element.before("\u{10}##### ", Text);
            insert_newline_after_send(element);
        }
        "h6" => {
            element.before("\u{10}###### ", Text);
            insert_newline_after_send(element);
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
            let row_start = *in_table && *table_row_start;
            if row_start {
                *table_row_start = false;
            }
            let bold = element_name == "th" && commonmark;
            if mark_table != super::writer::MARK_NONE {
                // The sift reads the cell from its markers. The pipes stay
                // where they always were, outside them. A plain `<td>` after
                // the first cell of its row writes no start marker: the sift
                // finds its start, and the cell costs one insert, as before.
                // In a table whose cells have no end tag every cell writes
                // one.
                let (colspan, rowspan) = if read_spans { cell_spans(element) } else { (1, 1) };
                let is_th = element_name == "th";
                if row_start
                    || is_th
                    || colspan != 1
                    || rowspan != 1
                    || mark_table == super::writer::MARK_EVERY_CELL
                {
                    let params = crate::cell_params(is_th, row_start, colspan, rowspan);
                    let mut before = [0u8; 2 + crate::CELL_PARAMS + 3];
                    let mut len = 0usize;
                    let mut put = |bytes: &[u8]| {
                        if let Some(slot) = before.get_mut(len..len + bytes.len()) {
                            slot.copy_from_slice(bytes);
                            len += bytes.len();
                        }
                    };
                    if row_start {
                        put(b"|");
                    }
                    put(&[crate::CELL_OPEN]);
                    put(&params);
                    if bold {
                        put(b"** ");
                    }
                    element.before(
                        std::str::from_utf8(&before[..len]).unwrap_or_default(),
                        Html,
                    );
                }
                element.after(if bold { "**\u{15}|" } else { "\u{15}|" }, Html);
            } else {
                if row_start {
                    element.before("|", Html);
                }
                if bold {
                    element.before("** ", Html);
                    element.after("**|", Html);
                } else {
                    element.after("|", Html);
                }
            }
        }

        "iframe" => {
            let _ = handle_iframe_send(element);
        }
        "b" | "i" | "s" | "strong" | "em" | "del" => {
            let _ = rewrite_style_element_send(element, element_name);
        }

        // LISTS
        "ol" | "ul" | "menu" | "li" => {
            let _ = handle_list_or_item_send(
                element,
                element_name,
                list_type,
                order_counter,
                list_item_start,
            );
        }

        "q" | "cite" | "blockquote" => {
            let _ = rewrite_blockquote_element_send(element, quote_depth);
        }

        "div" | "section" | "header" | "footer" => {
            insert_newline_before_send(element);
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

/// The `colspan` and `rowspan` of a cell, 1 where the attribute is absent or
/// is not a number above 0. Most cells carry no attribute at all, and those
/// cost nothing here.
///
/// One walk over the attributes: `get_attribute` lowercases the name it is
/// given and makes a string of every attribute name it compares, so two
/// calls cost a cell with two attributes six allocations. Here each name is
/// made once and only a span's value is read.
#[inline]
fn cell_spans<H: lol_html::HandlerTypes>(element: &Element<'_, '_, H>) -> (u32, u32) {
    let attributes = element.attributes();
    if attributes.is_empty() {
        return (1, 1);
    }
    let span = |value: String| {
        value
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|n| *n != 0)
            .unwrap_or(1)
    };
    let (mut colspan, mut rowspan) = (None, None);
    for attribute in attributes {
        // HTML takes the first of two attributes with one name.
        match attribute.name().as_str() {
            "colspan" if colspan.is_none() => colspan = Some(span(attribute.value())),
            "rowspan" if rowspan.is_none() => rowspan = Some(span(attribute.value())),
            _ => {}
        }
    }
    (colspan.unwrap_or(1), rowspan.unwrap_or(1))
}
