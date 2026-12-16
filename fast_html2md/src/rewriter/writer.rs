use super::handle::handle_tag;
use super::quotes::rewrite_blockquote_text;
use crate::extended::sifter::SiftSink;
use crate::rewriter::{handle::handle_tag_send, quotes::rewrite_blockquote_text_send};
use lol_html::{
    doc_comments, doc_text, doctype, element, html_content::EndTag, text, RewriteStrSettings,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering},
    Arc,
};
use url::Url;

lazy_static::lazy_static! {
    #[cfg(feature = "ignore_cookies")]
    /// Cookie banner patterns.
    static ref COOKIE_BANNER_SELECTOR: &'static str =
        "body > #onetrust-banner-sdk,#didomi-host,#qc-cmp2-container,#cookie-banner,#__rptl-cookiebanner";
}

/// End tag handler type sync send.
type EndHandler = Box<
    dyn for<'b> FnOnce(
            &mut EndTag<'b>,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>>
        + Send
        + 'static,
>;

/// End tag local handler type sync send.
type LocalEndHandler = Box<
    dyn for<'b> FnOnce(
            &mut EndTag<'b>,
        ) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>>
        + 'static,
>;

// ===== perf helpers =====

#[inline]
fn is_ascii_ws_only(s: &str) -> bool {
    // Equivalent to "trim().is_empty()" for the whitespace you actually see in HTML formatting.
    // Avoids Unicode trim work.
    s.as_bytes()
        .iter()
        .all(|&b| matches!(b, b' ' | b'\n' | b'\r' | b'\t' | 0x0C))
}

/// Estimate the size of the markdown.
fn estimate_markdown(html: &str) -> usize {
    if html.is_empty() {
        0
    } else {
        (html.len() / 2).max(50)
    }
}

// ===== send flags packed into one atomic =====
const F_IN_TABLE: u8 = 1 << 0;
const F_LI_START: u8 = 1 << 1;
/// Inside a `<pre>`: text is code and no tag writes markdown.
const F_IN_PRE: u8 = 1 << 2;
/// Inside a `<code>` or `<samp>` outside a `<pre>`: text is code.
const F_IN_CODE: u8 = 1 << 3;

// ===== text pieces =====

/// Rewrite one piece of a text node with `rewrite`: `code_text_opt` for text
/// in a `<pre>`, `<code>` or `<samp>`, `replace_markdown_chars_opt` for the
/// rest.
///
/// A text node reaches the handler in pieces cut wherever the input was cut,
/// so an entity can straddle two of them. `carry` holds the cut entity, at
/// most nine bytes, until the next piece of the same node. `last` is the
/// node's final piece, which flushes it, so nothing is held past the node.
/// Returns `None` when the piece is already what should be written.
#[inline(always)]
fn text_piece<F: Fn(&str) -> Option<String>>(
    carry: &mut String,
    piece: &str,
    last: bool,
    rewrite: F,
) -> Option<String> {
    if carry.is_empty() {
        let cut = if last {
            0
        } else {
            crate::cut_entity_len(piece)
        };
        if cut == 0 {
            return rewrite(piece);
        }
        let keep = piece.len() - cut;
        let (head, tail) = (piece.get(..keep)?, piece.get(keep..)?);
        carry.push_str(tail);
        return Some(rewrite(head).unwrap_or_else(|| head.to_string()));
    }

    let mut joined = std::mem::take(carry);
    joined.push_str(piece);
    let cut = if last {
        0
    } else {
        crate::cut_entity_len(&joined)
    };
    if cut != 0 {
        let keep = joined.len() - cut;
        carry.push_str(joined.get(keep..).unwrap_or_default());
        joined.truncate(keep);
    }
    Some(rewrite(&joined).unwrap_or(joined))
}

// ===== whitespace of a text node inside a table =====

/// A text node reaches the handler in pieces, cut wherever the input was
/// cut. Inside a table a node that is only whitespace is formatting between
/// cells and is dropped. A piece that is only whitespace is not: it may be
/// the space between two words of a cell. This tells the two apart, so the
/// output does not depend on where the input was cut.
#[derive(Default)]
struct TableSpace {
    /// A piece of the current node held text.
    text_seen: bool,
    /// Whitespace met before the node's first text. It is written, as it
    /// came, when text follows in the same node.
    lead: String,
}

/// Most leading whitespace of a text node kept byte for byte. A longer run
/// is cut to this, which a reader of the markdown cannot tell.
const TABLE_SPACE_MAX: usize = 256;

impl TableSpace {
    /// A piece that is only whitespace. True when the piece is dropped.
    #[inline]
    fn whitespace(&mut self, piece: &str, last: bool) -> bool {
        let drop = !self.text_seen;
        if last {
            self.text_seen = false;
            self.lead.clear();
        } else if drop && self.lead.len() < TABLE_SPACE_MAX {
            self.lead.push_str(piece);
        }
        drop
    }

    /// A piece that holds text. Returns the whitespace to write before it:
    /// none, in all but a node that was cut inside its leading whitespace.
    #[inline]
    fn text(&mut self, last: bool) -> Option<String> {
        self.text_seen = !last;
        if self.lead.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.lead))
        }
    }
}

// ===== table markers =====
//
// The writer marks each `<table>`, `<tr>` and cell, and the elements that
// tell a data table from a layout table. The sift reads the markers and
// writes the pipe table, delimiter row included: it sees the finished lines,
// which a handler here never does.

/// `TABLE_CLOSE` as a str.
const TABLE_CLOSE_STR: &str = "\u{12}";
/// `TABLE_BLOCK` as a str.
const TABLE_BLOCK_STR: &str = "\u{16}";
/// `TABLE_DATA` as a str.
const TABLE_DATA_STR: &str = "\u{17}";
/// `TABLE_HEAD` as a str.
const TABLE_HEAD_STR: &str = "\u{18}";
/// `TABLE_ITEM` as a str.
const TABLE_ITEM_STR: &str = "\u{19}";

/// `TABLE_OPEN` and the hint byte for a `<table>` tag: what its attributes
/// say about the table. A tag with no attribute says nothing.
fn table_open_marker<H: lol_html::HandlerTypes>(
    el: &lol_html::html_content::Element<'_, '_, H>,
) -> &'static str {
    const NONE: &str = "\u{11}n";
    const PRESENTATION: &str = "\u{11}p";
    const LAYOUT: &str = "\u{11}l";
    const DATA: &str = "\u{11}d";
    debug_assert_eq!(
        NONE.as_bytes(),
        [crate::TABLE_OPEN, crate::table_hint::NONE]
    );
    debug_assert_eq!(
        PRESENTATION.as_bytes(),
        [crate::TABLE_OPEN, crate::table_hint::PRESENTATION]
    );
    debug_assert_eq!(
        LAYOUT.as_bytes(),
        [crate::TABLE_OPEN, crate::table_hint::LAYOUT]
    );
    debug_assert_eq!(
        DATA.as_bytes(),
        [crate::TABLE_OPEN, crate::table_hint::DATA]
    );

    if el.attributes().is_empty() {
        return NONE;
    }
    if let Some(role) = el.get_attribute("role") {
        let role = role.trim();
        if role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none") {
            return PRESENTATION;
        }
    }
    // A border the page draws, a summary or rules: a data table.
    let border = el.get_attribute("border");
    let drawn = border
        .as_deref()
        .is_some_and(|b| b.trim().parse::<u32>().map_or(true, |width| width != 0));
    if drawn || el.has_attribute("summary") || el.has_attribute("rules") {
        return DATA;
    }
    // Spacing set on the tag and no border: how layout tables were built.
    if border.is_some() || el.has_attribute("cellpadding") || el.has_attribute("cellspacing") {
        return LAYOUT;
    }
    NONE
}

// How the cells of the current table are closed. A `</td>` may be left out,
// and a table written that way has no cell end for the sift to find a cell
// start from. One end tag handler, on the first cell of each table, tells
// the two kinds apart: if that cell is still open when the second cell
// starts, every cell of the table writes its own start marker.

/// No cell of the current table has started.
const CELLS_NONE: u8 = 0;
/// The first cell is open and watched.
const CELLS_FIRST_OPEN: u8 = 1;
/// The first cell closed: cells end with `</td>`, and a plain cell needs no
/// start marker.
const CELLS_CLOSED: u8 = 2;
/// The first cell never closed: every cell writes its start marker.
const CELLS_UNCLOSED: u8 = 3;

// The table state is one integer, so a conversion allocates one shared cell
// for it, as it did before tables were marked. From the low bits up: the
// cell state above (2 bits); the spans of the cell being started, each less
// one, so 0 is a cell that spans nothing (6 bits of `colspan`, 12 of
// `rowspan`, the most `cell_params` writes); the tables open around the
// current element (12 bits, saturating).

/// The cell state's bits.
const CELLS_MASK: u32 = 0x3;
/// Where the spans start.
const SPANS_SHIFT: u32 = 2;
/// The spans' bits.
const SPANS_MASK: u32 = 0x3FFFF << SPANS_SHIFT;
/// One open table.
const TABLE_DEPTH_ONE: u32 = 1 << 20;

/// A table state with one more table open.
#[inline]
fn table_entered(state: u32) -> u32 {
    state.checked_add(TABLE_DEPTH_ONE).unwrap_or(state)
}

/// A table state with one table fewer open.
#[inline]
fn table_left(state: u32) -> u32 {
    if state >= TABLE_DEPTH_ONE {
        state - TABLE_DEPTH_ONE
    } else {
        state
    }
}

/// A table state that holds a cell's spans.
#[inline]
fn with_spans(state: u32, (colspan, rowspan): (u32, u32)) -> u32 {
    let colspan = colspan.clamp(1, crate::COLSPAN_MAX) - 1;
    let rowspan = rowspan.clamp(1, crate::ROWSPAN_MAX) - 1;
    (state & !SPANS_MASK) | ((colspan | (rowspan << 6)) << SPANS_SHIFT)
}

/// The spans a table state holds, and the state without them.
#[inline]
fn take_spans(state: u32) -> ((u32, u32), u32) {
    let spans = (state & SPANS_MASK) >> SPANS_SHIFT;
    ((1 + (spans & 0x3F), 1 + (spans >> 6)), state & !SPANS_MASK)
}

/// Cells that span, matched by the selector engine on the tag's attributes
/// as they were read. Every other cell is left with its attributes unread:
/// reading them makes a list of them, an allocation for a cell with any.
const CHROME_AND_SPAN_CELLS: &str =
    "head, nav, footer, script, noscript, style, td[colspan], td[rowspan], th[colspan], th[rowspan]";

/// The cell state of a table state.
#[inline]
fn cells_of(state: u32) -> u8 {
    (state & CELLS_MASK) as u8
}

/// A table state with its cell state set.
#[inline]
fn with_cells(state: u32, cells: u8) -> u32 {
    (state & !CELLS_MASK) | cells as u32
}

/// What a cell is asked to write: nothing, markers where the sift needs
/// them, or a start marker on every cell.
pub(crate) const MARK_NONE: u8 = 0;
pub(crate) const MARK_CELLS: u8 = 1;
pub(crate) const MARK_EVERY_CELL: u8 = 2;

/// The marker to write before an element inside a table, if it has one.
#[inline]
fn table_child_marker(tag_name: &str) -> Option<&'static str> {
    match tag_name {
        "thead" => Some(TABLE_HEAD_STR),
        "tfoot" | "caption" | "col" | "colgroup" => Some(TABLE_DATA_STR),
        "li" => Some(TABLE_ITEM_STR),
        "blockquote" | "hr" => Some(TABLE_BLOCK_STR),
        _ => None,
    }
}

#[inline]
fn flag_set(flags: &AtomicU8, mask: u8) {
    let _ = flags.fetch_or(mask, Ordering::Relaxed);
}

#[inline]
fn flag_clear(flags: &AtomicU8, mask: u8) {
    let _ = flags.fetch_and(!mask, Ordering::Relaxed);
}

/// Get the HTML rewriter settings to convert to markdown.
pub fn get_rewriter_settings(
    commonmark: bool,
    custom: &Option<std::collections::HashSet<String>>,
    url: Option<Url>,
) -> RewriteStrSettings<'static, 'static> {
    let mut list_type: Option<&'static str> = None;
    let mut order_counter = 0usize;

    let quote_depth = Rc::new(AtomicUsize::new(0));
    let quote_depth1 = quote_depth.clone();

    let repaired_head = Rc::new(std::sync::OnceLock::new());

    // flags (non-send) are already fast
    let list_item_start_flag = Rc::new(Cell::new(false));
    let in_table_flag = Rc::new(Cell::new(false));
    // true inside `<pre>`, `<code>` and `<samp>`: text is code
    let in_code_flag = Rc::new(Cell::new(false));
    // true inside `<pre>`: no tag writes markdown
    let in_pre_flag = Rc::new(Cell::new(false));
    // true once the text handler has seen the current text chunk (see
    // `strip_unseen_markers`)
    let text_seen = Rc::new(Cell::new(false));
    // tables open and how their cells close (see `TABLE_DEPTH_ONE`)
    let table_state = Rc::new(Cell::new(0u32));

    // state passed into handle_tag
    let mut in_table = false;
    let mut table_row_start = false;
    let mut list_item_start = false;

    let mut element_content_handlers = Vec::with_capacity(
        4 + custom
            .as_ref()
            .map_or(0, |c| if c.is_empty() { 0 } else { 1 })
            + {
                #[cfg(feature = "ignore_cookies")]
                {
                    1
                }
                #[cfg(not(feature = "ignore_cookies"))]
                {
                    0
                }
            },
    );

    #[cfg(feature = "ignore_cookies")]
    {
        element_content_handlers.push(lol_html::element!(COOKIE_BANNER_SELECTOR, |el| {
            el.remove();
            Ok(())
        }));
    }

    // Code inside a quote keeps its lines: the quote prefix would join them.
    let in_code_flag_quote = in_code_flag.clone();
    element_content_handlers.push(text!("blockquote, q, cite", move |el| {
        if !in_code_flag_quote.get() {
            let _ = rewrite_blockquote_text(el, &quote_depth1);
        }
        Ok(())
    }));

    // TEXT HANDLER: drop whitespace-only nodes inside tables + at list item start
    let list_item_start_flag_text = list_item_start_flag.clone();
    let in_table_flag_text = in_table_flag.clone();
    let in_code_flag_text = in_code_flag.clone();
    let text_seen_text = text_seen.clone();
    let mut text_carry = String::new();
    let mut table_space = TableSpace::default();
    element_content_handlers.push(text!(
        "*:not(script):not(head):not(style):not(svg)",
        move |el| {
            text_seen_text.set(true);
            // code: every byte is kept, nothing is escaped
            if in_code_flag_text.get() {
                // code is real text: it ends the list marker fix below
                if list_item_start_flag_text.get() && !is_ascii_ws_only(el.as_str()) {
                    list_item_start_flag_text.set(false);
                }
                let last = el.last_in_text_node();
                if let Some(code) =
                    text_piece(&mut text_carry, el.as_str(), last, crate::code_text_opt)
                {
                    *el.as_mut_str() = code;
                }
                return Ok(());
            }

            let s = el.as_str();

            // inside table: ignore formatting whitespace between cells
            // A held entity is text, so the piece after it is never dropped.
            let held = !text_carry.is_empty();

            let in_table_now = in_table_flag_text.get();
            if in_table_now && !held && is_ascii_ws_only(s) {
                if table_space.whitespace(s, el.last_in_text_node()) {
                    *el.as_mut_str() = String::new();
                }
                return Ok(());
            }

            // list marker fix: swallow whitespace-only nodes until first real text
            if list_item_start_flag_text.get() {
                if !held && is_ascii_ws_only(s) {
                    *el.as_mut_str() = String::new();
                    return Ok(());
                }
                list_item_start_flag_text.set(false);
            }

            // Only allocate if escaping is actually needed
            let last = el.last_in_text_node();
            let escaped = text_piece(&mut text_carry, s, last, crate::replace_markdown_chars_opt);
            // Outside a table this is the one test the table code adds.
            if in_table_now {
                if let Some(lead) = table_space.text(last) {
                    let text = escaped.as_deref().unwrap_or(s);
                    let mut led = String::with_capacity(lead.len() + text.len());
                    led.push_str(&lead);
                    led.push_str(text);
                    *el.as_mut_str() = led;
                    return Ok(());
                }
            }
            if let Some(escaped) = escaped {
                *el.as_mut_str() = escaped;
            }
            Ok(())
        }
    ));

    // The same handler reads the spans of a cell that has them, for the
    // element handler below, which runs after it.
    let table_state_spans = table_state.clone();
    element_content_handlers.push(element!(CHROME_AND_SPAN_CELLS, move |el| {
        let tag_name = el.tag_name();
        if tag_name == "td" || tag_name == "th" {
            let spans = super::handle::cell_spans(el);
            table_state_spans.set(with_spans(table_state_spans.get(), spans));
            return Ok(());
        }
        let repaired_head_element: bool = repaired_head.get().is_some();
        let head_element = tag_name == "head";
        if head_element && !repaired_head_element {
            if let Some(hvec) = el.end_tag_handlers() {
                let repaired_head = repaired_head.clone();
                let h1: LocalEndHandler =
                    Box::new(move |end: &mut lol_html::html_content::EndTag<'_>| {
                        let repaired_element = repaired_head.get().is_some();
                        if end.name() == "html" && !repaired_element {
                            let _ = repaired_head.set(true);
                            end.after("</head>", lol_html::html_content::ContentType::Html);
                        } else {
                            end.remove();
                        }
                        Ok(())
                    });
                hvec.push(h1);
            }
        } else {
            el.remove();
        }
        Ok(())
    }));

    // ELEMENT HANDLER: manage flags + call handle_tag
    let list_item_start_flag_el = list_item_start_flag.clone();
    let in_table_flag_el = in_table_flag.clone();
    let in_code_flag_el = in_code_flag.clone();
    let in_pre_flag_el = in_pre_flag.clone();
    let table_state_el = table_state.clone();

    element_content_handlers.push(element!("*", move |el| {
        // The tag name is an allocation, so it is read once per element.
        let tag_name = el.tag_name();

        // The spans the handler above read for this cell, if it is one, and
        // nothing left behind for the next.
        let is_cell = tag_name == "td" || tag_name == "th";
        let mut spans = (1, 1);
        if is_cell {
            let (cell_spans, state) = take_spans(table_state_el.get());
            spans = cell_spans;
            table_state_el.set(state);
        }

        // Inside a `<pre>` a tag is highlighting or a line wrapper. It
        // writes no markdown; only its text is kept, and a `<br>` is a line
        // break.
        if in_pre_flag_el.get() {
            el.remove_and_keep_content();
            if tag_name == "br" {
                el.after("\n", lol_html::html_content::ContentType::Text);
            }
            return Ok(());
        }

        // Code start: text is code until the end tag. A `<pre>` with no end
        // tag runs to the end of the page, as it does in a browser.
        let is_pre = tag_name == "pre";
        if is_pre || ((tag_name == "code" || tag_name == "samp") && !in_code_flag_el.get()) {
            if let Some(hvec) = el.end_tag_handlers() {
                in_code_flag_el.set(true);
                in_pre_flag_el.set(is_pre);
                let in_code_flag_end = in_code_flag_el.clone();
                let in_pre_flag_end = in_pre_flag_el.clone();
                let h: LocalEndHandler =
                    Box::new(move |_end: &mut lol_html::html_content::EndTag<'_>| {
                        in_code_flag_end.set(false);
                        in_pre_flag_end.set(false);
                        Ok(())
                    });
                hvec.push(h);
            }
        }

        // Table start: enable flag and add end-tag handler to disable.
        if tag_name == "table" {
            in_table_flag_el.set(true);
            table_state_el.set(with_cells(table_state_el.get(), CELLS_NONE));
            el.before(
                table_open_marker(el),
                lol_html::html_content::ContentType::Html,
            );
            if let Some(hvec) = el.end_tag_handlers() {
                table_state_el.set(table_entered(table_state_el.get()));
                let in_table_flag_end = in_table_flag_el.clone();
                let table_state_end = table_state_el.clone();
                let h: LocalEndHandler =
                    Box::new(move |end: &mut lol_html::html_content::EndTag<'_>| {
                        in_table_flag_end.set(false);
                        table_state_end.set(table_left(table_state_end.get()));
                        end.before(TABLE_CLOSE_STR, lol_html::html_content::ContentType::Html);
                        Ok(())
                    });
                hvec.push(h);
            } else {
                // A `<table/>` holds nothing.
                el.after(TABLE_CLOSE_STR, lol_html::html_content::ContentType::Html);
            }
        }
        let mut mark_table = MARK_NONE;
        if table_state_el.get() >= TABLE_DEPTH_ONE {
            mark_table = MARK_CELLS;
            if tag_name != "table" {
                if let Some(marker) = table_child_marker(&tag_name) {
                    el.before(marker, lol_html::html_content::ContentType::Html);
                }
            }
            if is_cell {
                let state = table_state_el.get();
                match cells_of(state) {
                    CELLS_NONE => {
                        // Watch the first cell of the table for its end.
                        if let Some(hvec) = el.end_tag_handlers() {
                            table_state_el.set(with_cells(state, CELLS_FIRST_OPEN));
                            let table_state_end = table_state_el.clone();
                            let h: LocalEndHandler =
                                Box::new(move |_end: &mut lol_html::html_content::EndTag<'_>| {
                                    let state = table_state_end.get();
                                    if cells_of(state) == CELLS_FIRST_OPEN {
                                        table_state_end.set(with_cells(state, CELLS_CLOSED));
                                    }
                                    Ok(())
                                });
                            hvec.push(h);
                        } else {
                            table_state_el.set(with_cells(state, CELLS_CLOSED));
                        }
                    }
                    CELLS_FIRST_OPEN => {
                        table_state_el.set(with_cells(state, CELLS_UNCLOSED));
                        mark_table = MARK_EVERY_CELL;
                    }
                    CELLS_UNCLOSED => mark_table = MARK_EVERY_CELL,
                    _ => {}
                }
            }
        }

        // sync state from flags
        in_table = in_table_flag_el.get();
        list_item_start = list_item_start_flag_el.get();

        let _ = handle_tag(
            el,
            &tag_name,
            commonmark,
            &url,
            &mut list_type,
            &mut order_counter,
            &quote_depth,
            &mut in_table,
            &mut table_row_start,
            &mut list_item_start,
            mark_table,
            spans,
        );

        // mirror list flag for text handler
        list_item_start_flag_el.set(list_item_start);

        Ok(())
    }));

    if let Some(ignore) = custom {
        if !ignore.is_empty() {
            let ignore_handler = element!(
                ignore.iter().cloned().collect::<Vec<String>>().join(","),
                |el| {
                    el.remove();
                    Ok(())
                }
            );
            element_content_handlers.push(ignore_handler);
        }
    }

    RewriteStrSettings {
        document_content_handlers: vec![
            doc_text!(move |c| {
                if !text_seen.replace(false) {
                    strip_unseen_markers(c);
                }
                Ok(())
            }),
            doc_comments!(|c| {
                c.remove();
                Ok(())
            }),
            doctype!(|c| {
                c.remove();
                Ok(())
            }),
        ],
        element_content_handlers,
        ..RewriteStrSettings::default()
    }
}

/// Get the HTML rewriter settings to convert to markdown sync send.
pub fn get_rewriter_settings_send(
    commonmark: bool,
    custom: &Option<std::collections::HashSet<String>>,
    url: Option<Url>,
) -> lol_html::send::Settings<'static, 'static> {
    let mut list_type: Option<&'static str> = None;
    let mut order_counter = 0usize;

    let quote_depth = Arc::new(AtomicUsize::new(0));
    let quote_depth1 = quote_depth.clone();

    let repaired_head = Arc::new(std::sync::OnceLock::new());

    // packed flags (single atomic load per handler call)
    let flags = Arc::new(AtomicU8::new(0));
    // true once the text handler has seen the current text chunk (see
    // `strip_unseen_markers`)
    let text_seen = Arc::new(AtomicBool::new(false));
    // tables open and how their cells close (see `TABLE_DEPTH_ONE`)
    let table_state = Arc::new(AtomicU32::new(0));

    // state passed into handle_tag_send
    let mut in_table = false;
    let mut table_row_start = false;
    let mut list_item_start = false;

    let mut element_content_handlers = Vec::with_capacity(
        4 + custom
            .as_ref()
            .map_or(0, |c| if c.is_empty() { 0 } else { 1 })
            + {
                #[cfg(feature = "ignore_cookies")]
                {
                    1
                }
                #[cfg(not(feature = "ignore_cookies"))]
                {
                    0
                }
            },
    );

    #[cfg(feature = "ignore_cookies")]
    {
        element_content_handlers.push(lol_html::element!(COOKIE_BANNER_SELECTOR, |el| {
            el.remove();
            Ok(())
        }));
    }

    // Code inside a quote keeps its lines: the quote prefix would join them.
    let flags_quote = flags.clone();
    element_content_handlers.push(text!("blockquote, q, cite", move |el| {
        if flags_quote.load(Ordering::Relaxed) & (F_IN_PRE | F_IN_CODE) == 0 {
            let _ = rewrite_blockquote_text_send(el, &quote_depth);
        }
        Ok(())
    }));

    // TEXT HANDLER (send): single atomic load + ASCII whitespace scan
    let flags_text = flags.clone();
    let text_seen_text = text_seen.clone();
    let mut text_carry = String::new();
    let mut table_space = TableSpace::default();
    element_content_handlers.push(text!(
        "*:not(script):not(head):not(style):not(svg)",
        move |el| {
            text_seen_text.store(true, Ordering::Relaxed);
            let f = flags_text.load(Ordering::Relaxed);
            let in_table_now = (f & F_IN_TABLE) != 0;
            let li_start_now = (f & F_LI_START) != 0;

            // code: every byte is kept, nothing is escaped
            if (f & (F_IN_PRE | F_IN_CODE)) != 0 {
                // code is real text: it ends the list marker fix below
                if li_start_now && !is_ascii_ws_only(el.as_str()) {
                    flag_clear(&*flags_text, F_LI_START);
                }
                let last = el.last_in_text_node();
                if let Some(code) =
                    text_piece(&mut text_carry, el.as_str(), last, crate::code_text_opt)
                {
                    *el.as_mut_str() = code;
                }
                return Ok(());
            }

            let s = el.as_str();

            // A held entity is text, so the piece after it is never dropped.
            let held = !text_carry.is_empty();

            if in_table_now && !held && is_ascii_ws_only(s) {
                if table_space.whitespace(s, el.last_in_text_node()) {
                    *el.as_mut_str() = String::new();
                }
                return Ok(());
            }

            if li_start_now {
                if !held && is_ascii_ws_only(s) {
                    *el.as_mut_str() = String::new();
                    return Ok(());
                }
                // clear li-start
                flag_clear(&*flags_text, F_LI_START);
            }

            // Only allocate if escaping is actually needed
            let last = el.last_in_text_node();
            let escaped = text_piece(&mut text_carry, s, last, crate::replace_markdown_chars_opt);
            // Outside a table this is the one test the table code adds.
            if in_table_now {
                if let Some(lead) = table_space.text(last) {
                    let text = escaped.as_deref().unwrap_or(s);
                    let mut led = String::with_capacity(lead.len() + text.len());
                    led.push_str(&lead);
                    led.push_str(text);
                    *el.as_mut_str() = led;
                    return Ok(());
                }
            }
            if let Some(escaped) = escaped {
                *el.as_mut_str() = escaped;
            }
            Ok(())
        }
    ));

    // The same handler reads the spans of a cell that has them, for the
    // element handler below, which runs after it.
    let table_state_spans = table_state.clone();
    element_content_handlers.push(element!(CHROME_AND_SPAN_CELLS, move |el| {
        let tag_name = el.tag_name();
        if tag_name == "td" || tag_name == "th" {
            let spans = super::handle::cell_spans(el);
            let state = table_state_spans.load(Ordering::Relaxed);
            table_state_spans.store(with_spans(state, spans), Ordering::Relaxed);
            return Ok(());
        }
        let repaired_head_element: bool = repaired_head.get().is_some();
        let head_element = tag_name == "head";
        if head_element && !repaired_head_element {
            if let Some(hvec) = el.end_tag_handlers() {
                let repaired_head = repaired_head.clone();
                let h1: EndHandler =
                    Box::new(move |end: &mut lol_html::html_content::EndTag<'_>| {
                        let repaired_element = repaired_head.get().is_some();
                        if end.name() == "html" && !repaired_element {
                            let _ = repaired_head.set(true);
                            end.after("</head>", lol_html::html_content::ContentType::Html);
                        } else {
                            end.remove();
                        }
                        Ok(())
                    });
                hvec.push(h1);
            }
        } else {
            el.remove();
        }
        Ok(())
    }));

    // ELEMENT HANDLER (send): set/clear packed flags + call handle_tag_send
    let flags_el = flags.clone();
    let table_state_el = table_state.clone();
    element_content_handlers.push(element!("*", move |el| {
        // The tag name is an allocation, so it is read once per element.
        let tag_name = el.tag_name();

        // The spans the handler above read for this cell, if it is one, and
        // nothing left behind for the next.
        let is_cell = tag_name == "td" || tag_name == "th";
        let mut spans = (1, 1);
        if is_cell {
            let (cell_spans, state) = take_spans(table_state_el.load(Ordering::Relaxed));
            spans = cell_spans;
            table_state_el.store(state, Ordering::Relaxed);
        }

        let f = flags_el.load(Ordering::Relaxed);

        // Inside a `<pre>` a tag is highlighting or a line wrapper. It
        // writes no markdown; only its text is kept, and a `<br>` is a line
        // break.
        if (f & F_IN_PRE) != 0 {
            el.remove_and_keep_content();
            if tag_name == "br" {
                el.after("\n", lol_html::html_content::ContentType::Text);
            }
            return Ok(());
        }

        // Code start: text is code until the end tag. A `<pre>` with no end
        // tag runs to the end of the page, as it does in a browser.
        let is_pre = tag_name == "pre";
        if is_pre || ((tag_name == "code" || tag_name == "samp") && (f & F_IN_CODE) == 0) {
            if let Some(hvec) = el.end_tag_handlers() {
                flag_set(&*flags_el, if is_pre { F_IN_PRE } else { F_IN_CODE });
                let flags_end = flags_el.clone();
                let h: EndHandler =
                    Box::new(move |_end: &mut lol_html::html_content::EndTag<'_>| {
                        flag_clear(&*flags_end, F_IN_PRE | F_IN_CODE);
                        Ok(())
                    });
                hvec.push(h);
            }
        }

        // table start
        if tag_name == "table" {
            flag_set(&*flags_el, F_IN_TABLE);
            // Handlers of one rewriter never run at the same time, so a
            // load and a store are enough.
            let state = with_cells(table_state_el.load(Ordering::Relaxed), CELLS_NONE);
            table_state_el.store(state, Ordering::Relaxed);
            el.before(
                table_open_marker(el),
                lol_html::html_content::ContentType::Html,
            );

            if let Some(hvec) = el.end_tag_handlers() {
                table_state_el.store(table_entered(state), Ordering::Relaxed);
                let flags_end = flags_el.clone();
                let table_state_end = table_state_el.clone();
                let h: EndHandler =
                    Box::new(move |end: &mut lol_html::html_content::EndTag<'_>| {
                        flag_clear(&*flags_end, F_IN_TABLE);
                        let state = table_state_end.load(Ordering::Relaxed);
                        table_state_end.store(table_left(state), Ordering::Relaxed);
                        end.before(TABLE_CLOSE_STR, lol_html::html_content::ContentType::Html);
                        Ok(())
                    });
                hvec.push(h);
            } else {
                // A `<table/>` holds nothing.
                el.after(TABLE_CLOSE_STR, lol_html::html_content::ContentType::Html);
            }
        }
        let mut mark_table = MARK_NONE;
        if table_state_el.load(Ordering::Relaxed) >= TABLE_DEPTH_ONE {
            mark_table = MARK_CELLS;
            if tag_name != "table" {
                if let Some(marker) = table_child_marker(&tag_name) {
                    el.before(marker, lol_html::html_content::ContentType::Html);
                }
            }
            if is_cell {
                let state = table_state_el.load(Ordering::Relaxed);
                match cells_of(state) {
                    CELLS_NONE => {
                        // Watch the first cell of the table for its end.
                        if let Some(hvec) = el.end_tag_handlers() {
                            table_state_el
                                .store(with_cells(state, CELLS_FIRST_OPEN), Ordering::Relaxed);
                            let table_state_end = table_state_el.clone();
                            let h: EndHandler =
                                Box::new(move |_end: &mut lol_html::html_content::EndTag<'_>| {
                                    let state = table_state_end.load(Ordering::Relaxed);
                                    if cells_of(state) == CELLS_FIRST_OPEN {
                                        table_state_end.store(
                                            with_cells(state, CELLS_CLOSED),
                                            Ordering::Relaxed,
                                        );
                                    }
                                    Ok(())
                                });
                            hvec.push(h);
                        } else {
                            table_state_el
                                .store(with_cells(state, CELLS_CLOSED), Ordering::Relaxed);
                        }
                    }
                    CELLS_FIRST_OPEN => {
                        table_state_el.store(with_cells(state, CELLS_UNCLOSED), Ordering::Relaxed);
                        mark_table = MARK_EVERY_CELL;
                    }
                    CELLS_UNCLOSED => mark_table = MARK_EVERY_CELL,
                    _ => {}
                }
            }
        }

        // local bools for handle_tag_send
        let f = flags_el.load(Ordering::Relaxed);
        in_table = (f & F_IN_TABLE) != 0;
        list_item_start = (f & F_LI_START) != 0;

        let _ = handle_tag_send(
            el,
            &tag_name,
            commonmark,
            &url,
            &mut list_type,
            &mut order_counter,
            &quote_depth1,
            &mut in_table,
            &mut table_row_start,
            &mut list_item_start,
            mark_table,
            spans,
        );

        // mirror li-start back into packed flags
        if list_item_start {
            flag_set(&*flags_el, F_LI_START);
        } else {
            flag_clear(&*flags_el, F_LI_START);
        }

        Ok(())
    }));

    if let Some(ignore) = custom {
        if !ignore.is_empty() {
            let ignore_handler = element!(
                ignore.iter().cloned().collect::<Vec<String>>().join(","),
                |el| {
                    el.remove();
                    Ok(())
                }
            );
            element_content_handlers.push(ignore_handler);
        }
    }

    lol_html::send::Settings {
        document_content_handlers: vec![
            doc_text!(move |c| {
                if !text_seen.swap(false, Ordering::Relaxed) {
                    strip_unseen_markers(c);
                }
                Ok(())
            }),
            doc_comments!(|c| {
                c.remove();
                Ok(())
            }),
            doctype!(|c| {
                c.remove();
                Ok(())
            }),
        ],
        element_content_handlers,
        ..lol_html::send::Settings::new_send()
    }
}

/// Drop marker bytes from a text chunk the text handler never saw: text
/// outside every element, or inside one its selector skips. Text the handler
/// sees has its markers dropped there, so this looks at the other text only,
/// and only text that holds a marker byte is copied.
fn strip_unseen_markers(chunk: &mut lol_html::html_content::TextChunk<'_>) {
    if let std::borrow::Cow::Owned(kept) = crate::strip_sift_markers(chunk.as_str()) {
        *chunk.as_mut_str() = kept;
    }
}

/// Rewrite the HTML and sift the markdown as the rewriter writes it, so the
/// output is produced in one pass.
pub(crate) fn rewrite_str<'h, 's, H: lol_html::HandlerTypes>(
    html: &str,
    settings: impl Into<lol_html::Settings<'h, 's, H>>,
) -> Result<String, lol_html::errors::RewritingError> {
    let mut sink = SiftSink::with_capacity(estimate_markdown(html));

    let mut rewriter = lol_html::HtmlRewriter::new(settings.into(), |c: &[u8]| {
        sink.push(c);
    });

    rewriter.write(html.as_bytes())?;
    rewriter.end()?;

    Ok(sink.finish())
}

/// Convert to markdown streaming re-writer
pub(crate) fn convert_html_to_markdown(
    html: &str,
    custom: &Option<std::collections::HashSet<String>>,
    commonmark: bool,
    url: &Option<Url>,
) -> Result<String, Box<dyn std::error::Error>> {
    let settings = get_rewriter_settings(commonmark, custom, url.clone());

    match rewrite_str(html, settings) {
        Ok(markdown) => Ok(markdown),
        Err(e) => Err(e.into()),
    }
}

/// Convert to markdown streaming re-writer with chunk size.
#[cfg(feature = "stream")]
pub async fn convert_html_to_markdown_send_with_size(
    html: &str,
    custom: &Option<std::collections::HashSet<String>>,
    commonmark: bool,
    url: &Option<Url>,
    chunk_size: usize,
) -> Result<String, Box<dyn std::error::Error>> {
    let settings = get_rewriter_settings_send(commonmark, custom, url.clone());
    // The rewriter writes into the sift, so the markdown is cleaned as it is
    // produced and the output is written once.
    let mut sink = SiftSink::with_capacity(estimate_markdown(html));

    {
        let mut rewriter = lol_html::send::HtmlRewriter::new(settings.into(), |c: &[u8]| {
            sink.push(c);
        });

        // Process in chunks without async overhead for in-memory data.
        // `chunks` panics on a size of 0, so a 0 is read as 1.
        let mut wrote_error = false;
        for chunk in html.as_bytes().chunks(chunk_size.max(1)) {
            if rewriter.write(chunk).is_err() {
                wrote_error = true;
                break;
            }
        }

        if !wrote_error {
            let _ = rewriter.end();
        }
    }

    Ok(sink.finish())
}

/// Convert to markdown streaming re-writer
#[cfg(feature = "stream")]
pub async fn convert_html_to_markdown_send(
    html: &str,
    custom: &Option<std::collections::HashSet<String>>,
    commonmark: bool,
    url: &Option<Url>,
) -> Result<String, Box<dyn std::error::Error>> {
    convert_html_to_markdown_send_with_size(html, custom, commonmark, url, 8192).await
}

/// Error type for stream-based conversion.
#[cfg(feature = "stream")]
#[derive(Debug)]
pub enum StreamConvertError<E> {
    /// The input stream yielded an error.
    Stream(E),
    /// lol_html rewriting failed.
    Rewrite(lol_html::errors::RewritingError),
}

#[cfg(feature = "stream")]
impl<E: std::fmt::Display> std::fmt::Display for StreamConvertError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stream(e) => write!(f, "stream error: {e}"),
            Self::Rewrite(e) => write!(f, "rewrite error: {e}"),
        }
    }
}

#[cfg(feature = "stream")]
impl<E: std::error::Error + 'static> std::error::Error for StreamConvertError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Stream(e) => Some(e),
            Self::Rewrite(e) => Some(e),
        }
    }
}

/// Convert an async byte stream of HTML into markdown.
///
/// Genuinely async — yields to the executor between input chunks via `stream.next().await`.
/// Uses `lol_html::send::HtmlRewriter` which handles chunk-boundary splitting internally.
#[cfg(feature = "stream")]
pub async fn convert_html_stream_to_markdown<S, B, E>(
    stream: S,
    custom: &Option<std::collections::HashSet<String>>,
    commonmark: bool,
    url: &Option<Url>,
) -> Result<String, StreamConvertError<E>>
where
    S: futures_util::Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
{
    use futures_util::StreamExt;

    let settings = get_rewriter_settings_send(commonmark, custom, url.clone());
    let mut sink = SiftSink::with_capacity(4096);

    let mut rewriter = lol_html::send::HtmlRewriter::new(settings.into(), |c: &[u8]| {
        sink.push(c);
    });

    futures_util::pin_mut!(stream);

    while let Some(chunk_result) = stream.next().await {
        let chunk = chunk_result.map_err(StreamConvertError::Stream)?;
        rewriter
            .write(chunk.as_ref())
            .map_err(StreamConvertError::Rewrite)?;
    }

    rewriter.end().map_err(StreamConvertError::Rewrite)?;

    Ok(sink.finish())
}
