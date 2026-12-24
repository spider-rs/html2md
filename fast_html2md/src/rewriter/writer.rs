use super::lists::{LocalList, SendList};
use super::handle::handle_tag;
use super::quotes::rewrite_blockquote_text;
use super::styles::{removed_element, removed_element_send, Styles};
use crate::extended::sifter::{SiftSink, TableEnds};
use crate::rewriter::{handle::handle_tag_send, quotes::rewrite_blockquote_text_send};
use lol_html::{doc_comments, doc_text, doctype, element, html_content::EndTag, RewriteStrSettings};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering},
    Arc,
};
use url::Url;

/// Parse a selector this file wrote. One that does not parse matches nothing.
fn fixed_selector(selector: &str) -> lol_html::Selector {
    selector
        .parse()
        .or_else(|_| ":not(*)".parse())
        .expect("a selector written in this file parses")
}

// The selectors every conversion uses, parsed once. A rewriter borrows them,
// so a conversion parses only the caller's ignore set.
lazy_static::lazy_static! {
    #[cfg(feature = "ignore_cookies")]
    /// Cookie banner patterns.
    static ref COOKIE_BANNER_SELECTOR: lol_html::Selector =
        fixed_selector("body > #onetrust-banner-sdk");
    /// Text inside a quote.
    static ref QUOTE_TEXT_SELECTOR: lol_html::Selector = fixed_selector("blockquote, q, cite");
    /// Text that is written.
    static ref TEXT_SELECTOR: lol_html::Selector =
        fixed_selector("*:not(script):not(head):not(style):not(svg)");
    /// Every element.
    static ref ANY_SELECTOR: lol_html::Selector = fixed_selector("*");
}

/// An element handler on a selector parsed once: what `lol_html::element!`
/// builds, without the parse.
macro_rules! element_on {
    ($selector:expr, $handler:expr) => {{
        #[inline(always)]
        const fn type_hint<'h, T, H: lol_html::HandlerTypes>(h: T) -> T
        where
            T: FnMut(&mut lol_html::html_content::Element<'_, '_, H>) -> lol_html::HandlerResult + 'h,
        {
            h
        }
        let selector: &'static lol_html::Selector = &$selector;
        (
            std::borrow::Cow::Borrowed(selector),
            lol_html::ElementContentHandlers::default().element(type_hint($handler)),
        )
    }};
}

/// A text handler on a selector parsed once: what `lol_html::text!` builds,
/// without the parse.
macro_rules! text_on {
    ($selector:expr, $handler:expr) => {{
        #[inline(always)]
        fn type_hint<T>(h: T) -> T
        where
            T: FnMut(&mut lol_html::html_content::TextChunk) -> lol_html::HandlerResult,
        {
            h
        }
        let selector: &'static lol_html::Selector = &$selector;
        (
            std::borrow::Cow::Borrowed(selector),
            lol_html::ElementContentHandlers::default().text(type_hint($handler)),
        )
    }};
}

/// Drop a cookie banner known by its id, wherever it sits in the page.
///
/// These were `#id` selectors. An id selector anywhere in the set makes the
/// rewriter ask for the attributes of every element before it can match, and
/// box two closures to do it. Here only an element that has an id pays, and
/// the selector that is left asks only for the children of `<body>`.
#[cfg(feature = "ignore_cookies")]
macro_rules! drop_cookie_banner {
    ($el:expr) => {
        if let Some(id) = $el.get_attribute("id") {
            if matches!(
                id.as_str(),
                "didomi-host" | "qc-cmp2-container" | "cookie-banner" | "__rptl-cookiebanner"
            ) {
                $el.remove();
            }
        }
    };
}

/// The elements dropped with all they hold. `<head>` is kept open until it
/// is known to end, see the handler.
#[inline]
fn is_dropped_tag(tag_name: &str) -> bool {
    matches!(
        tag_name,
        "head" | "nav" | "footer" | "script" | "noscript" | "style"
    )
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

/// The bytes the output starts with. The markdown of a page from the web is
/// 3 to 25 percent of its HTML, so an eighth holds most pages with at most
/// one growth, and a page that is nearly all text grows a few times more.
/// Half of the HTML, the start before, was held to the end by every page and
/// handed to the caller with the markdown.
fn estimate_markdown(html: &str) -> usize {
    if html.is_empty() {
        0
    } else {
        (html.len() / 8).max(64)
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
    #[inline(never)]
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

    /// A piece that holds text. True when whitespace has to be written
    /// before it: never, but for a node that was cut inside its leading
    /// whitespace.
    #[inline]
    fn text(&mut self, last: bool) -> bool {
        self.text_seen = !last;
        !self.lead.is_empty()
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
#[inline(never)]
fn table_open_marker<H: lol_html::HandlerTypes>(
    el: &lol_html::html_content::Element<'_, '_, H>,
) -> &'static str {
    const NONE: &str = "\u{11}n";
    const PRESENTATION: &str = "\u{11}p";
    const LAYOUT: &str = "\u{11}l";
    const DATA: &str = "\u{11}d";
    debug_assert_eq!(NONE.as_bytes(), [crate::TABLE_OPEN, crate::table_hint::NONE]);
    debug_assert_eq!(
        PRESENTATION.as_bytes(),
        [crate::TABLE_OPEN, crate::table_hint::PRESENTATION]
    );
    debug_assert_eq!(LAYOUT.as_bytes(), [crate::TABLE_OPEN, crate::table_hint::LAYOUT]);
    debug_assert_eq!(DATA.as_bytes(), [crate::TABLE_OPEN, crate::table_hint::DATA]);

    let attributes = el.attributes();
    if attributes.is_empty() {
        return NONE;
    }
    // One walk: `get_attribute` and `has_attribute` each make a string of
    // every attribute name they compare.
    let (mut role, mut border) = (None, None);
    let (mut described, mut spaced) = (false, false);
    for attribute in attributes {
        match attribute.name().as_str() {
            "role" if role.is_none() => role = Some(attribute.value()),
            "border" if border.is_none() => border = Some(attribute.value()),
            "summary" | "rules" => described = true,
            "cellpadding" | "cellspacing" => spaced = true,
            _ => {}
        }
    }
    if let Some(role) = role {
        let role = role.trim();
        if role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none") {
            return PRESENTATION;
        }
    }
    // A border the page draws, a summary or rules: a data table.
    let drawn = border
        .as_deref()
        .is_some_and(|b| b.trim().parse::<u32>().map_or(true, |width| width != 0));
    if drawn || described {
        return DATA;
    }
    // Spacing set on the tag and no border: how layout tables were built.
    if border.is_some() || spaced {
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
// for it, as it did before tables were marked: the cell state above in the
// low two bits, the rows of the current table seen so far in the next two,
// the tables open around the current element from bit 8 up.

/// The cell state's bits.
const CELLS_MASK: u32 = 0x3;
/// The `<tr>` start tags of the current table, saturating at 3.
const ROWS_MASK: u32 = 0x3 << 2;
/// One row more.
const ROWS_ONE: u32 = 1 << 2;
/// One open table.
const TABLE_DEPTH_ONE: u32 = 1 << 8;

/// A table state for a table that just opened: no cell and no row yet.
#[inline]
fn table_fresh(state: u32) -> u32 {
    state & !(CELLS_MASK | ROWS_MASK)
}

/// A table state with one more `<tr>` seen.
#[inline]
fn with_row(state: u32) -> u32 {
    if state & ROWS_MASK == ROWS_MASK {
        state
    } else {
        state + ROWS_ONE
    }
}

/// True while the cells of the current table belong to its first two rows,
/// the rows the sift decides the table from: only their spans are read.
/// Later rows are written one cell per cell, as 0.0.66 wrote every row, and
/// reading a cell's attributes through lol_html allocates.
#[inline]
fn spans_wanted(state: u32) -> bool {
    state & ROWS_MASK <= 2 * ROWS_ONE
}

/// What the handlers of one rewriter know of its tables, and its sink reads.
#[derive(Default)]
pub(crate) struct LocalTables {
    /// The table state above.
    state: Cell<u32>,
    /// One more than the fewest tables open at an end tag since the sink
    /// last looked, 0 when no table ended.
    low: Cell<u32>,
    /// The `<pre>` elements, see [`code_started`].
    code: Cell<u32>,
    /// What the open `<pre>` holds a cell for, see [`cell_ends_pre`].
    pre: Cell<u8>,
}

/// [`LocalTables`] for the rewriter that can move between threads. Handlers
/// and sink of one rewriter never run at the same time, so a load and a store
/// are enough.
#[derive(Default)]
pub(crate) struct SendTables {
    state: AtomicU32,
    low: AtomicU32,
    code: AtomicU32,
    pre: AtomicU8,
}

/// The next number for a `<pre>` that opens: odd while it is open, even once
/// it has ended, and never one used before.
#[inline]
fn code_started(code: u32) -> u32 {
    (code | 1).wrapping_add(2)
}

/// The number once the `<pre>` has ended.
#[inline]
fn code_ended(code: u32) -> u32 {
    code & !1
}

/// The open `<pre>` is not inside a table.
const PRE_ALONE: u8 = 0;
/// It opened inside a table, so the table's next cell or row ends it.
const PRE_IN_TABLE: u8 = 1;
/// A table opened inside it, and cells may be that table's.
const PRE_HOLDS_TABLE: u8 = 2;

/// Does this start tag end the `<pre>` it stands in? A cell, a row or a part
/// of a table does, when the table is around the `<pre>`: that is where a
/// browser ends it.
#[inline]
fn cell_ends_pre(pre: u8, tag_name: &str) -> bool {
    pre == PRE_IN_TABLE
        && matches!(
            tag_name,
            "td" | "th" | "tr" | "tbody" | "thead" | "tfoot" | "caption" | "col" | "colgroup"
        )
}

/// The state and the low mark once a table has ended.
#[inline]
fn table_ended(state: u32, low: u32) -> (u32, u32) {
    let state = state.saturating_sub(TABLE_DEPTH_ONE);
    let open = state / TABLE_DEPTH_ONE + 1;
    (state, if low == 0 { open } else { low.min(open) })
}

impl TableEnds for Rc<LocalTables> {
    const LIVE: bool = true;
    #[inline(always)]
    fn depth(&self) -> u32 {
        self.state.get() / TABLE_DEPTH_ONE
    }
    #[inline(always)]
    fn take_low(&self) -> Option<u32> {
        let low = self.low.get().checked_sub(1)?;
        self.low.set(0);
        Some(low)
    }
    #[inline(always)]
    fn code(&self) -> u32 {
        self.code.get()
    }
}

impl TableEnds for Arc<SendTables> {
    const LIVE: bool = true;
    #[inline(always)]
    fn depth(&self) -> u32 {
        self.state.load(Ordering::Relaxed) / TABLE_DEPTH_ONE
    }
    #[inline(always)]
    fn take_low(&self) -> Option<u32> {
        let low = self.low.load(Ordering::Relaxed).checked_sub(1)?;
        self.low.store(0, Ordering::Relaxed);
        Some(low)
    }
    #[inline(always)]
    fn code(&self) -> u32 {
        self.code.load(Ordering::Relaxed)
    }
}

/// A piece of the rewriter's output, into the sift. What starts with a `<`
/// is the page's own bytes, an end tag with nothing to close or a tag the
/// input ends in: no handler saw it, so marker bytes in it are dropped here.
#[inline(always)]
fn push_output<E: TableEnds>(sink: &mut SiftSink<E>, piece: &[u8]) {
    if piece.first() == Some(&b'<') {
        push_page_bytes(sink, piece);
    } else {
        sink.push(piece);
    }
}

#[cold]
#[inline(never)]
fn push_page_bytes<E: TableEnds>(sink: &mut SiftSink<E>, piece: &[u8]) {
    if piece.iter().any(|&b| crate::is_sift_marker(b)) {
        let kept: Vec<u8> = piece.iter().copied().filter(|&b| !crate::is_sift_marker(b)).collect();
        sink.push(&kept);
    } else {
        sink.push(piece);
    }
}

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

/// The `colspan` and `rowspan` of a cell, 1 where the attribute is absent or
/// is not a number above 0. Most cells carry no attribute at all, and those
/// cost nothing here.
///
/// One walk over the attributes: `get_attribute` lowercases the name it is
/// given and makes a string of every attribute name it compares, so two
/// calls cost a cell with two attributes six allocations. Here each name is
/// made once and only a span's value is read.
#[inline]
fn cell_spans<H: lol_html::HandlerTypes>(element: &lol_html::html_content::Element<'_, '_, H>) -> (u32, u32) {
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

/// What an element inside a table adds. True when the element was a row or
/// a cell and is written: nothing is left to do for it. Every element of a table
/// comes through here and no other element does, so a page with no table
/// pays for one test per element.
macro_rules! table_element_fn {
    ($name:ident, $element:ty, $handler:ty, $shared:ty, $get:expr, $set:expr) => {
        #[inline(never)]
        fn $name(
            el: &mut $element,
            tag_name: &str,
            shared: &$shared,
            commonmark: bool,
            in_table: bool,
            table_row_start: &mut bool,
        ) -> bool {
            use lol_html::html_content::ContentType::Html;

            let state = $get(shared);
            let is_th = match tag_name {
                "td" => false,
                "th" => true,
                "tr" => {
                    $set(shared, with_row(state));
                    *table_row_start = true;
                    el.remove_and_keep_content();
                    // `ROW_CLOSE` and the newline a row always ended with.
                    el.after("\u{13}\n", Html);
                    return true;
                }
                _ => {
                    if let Some(marker) = table_child_marker(tag_name) {
                        el.before(marker, Html);
                    }
                    return false;
                }
            };

            let mut every_cell = false;
            match cells_of(state) {
                CELLS_CLOSED => {}
                CELLS_NONE => {
                    // Watch the first cell of the table for its end.
                    if let Some(hvec) = el.end_tag_handlers() {
                        $set(shared, with_cells(state, CELLS_FIRST_OPEN));
                        let shared_end = shared.clone();
                        let h: $handler = Box::new(move |_end: &mut EndTag<'_>| {
                            let state = $get(&shared_end);
                            if cells_of(state) == CELLS_FIRST_OPEN {
                                $set(&shared_end, with_cells(state, CELLS_CLOSED));
                            }
                            Ok(())
                        });
                        hvec.push(h);
                    } else {
                        $set(shared, with_cells(state, CELLS_CLOSED));
                    }
                }
                CELLS_FIRST_OPEN => {
                    $set(shared, with_cells(state, CELLS_UNCLOSED));
                    every_cell = true;
                }
                _ => every_cell = true,
            }

            el.remove_and_keep_content();

            // The sift is told of every row. The pipe in front is written as
            // it always was: not once a table inside this one has ended.
            let row_start = std::mem::take(table_row_start);
            let bold = is_th && commonmark;
            let (colspan, rowspan) = if spans_wanted(state) {
                cell_spans(el)
            } else {
                (1, 1)
            };
            // The sift reads the cell from its markers. The pipes stay where
            // they always were, outside them. A plain `<td>` after the first
            // cell of its row writes no start marker: the sift finds its
            // start, and the cell costs one insert, as before. In a table
            // whose cells have no end tag every cell writes one.
            if row_start || is_th || colspan != 1 || rowspan != 1 || every_cell {
                let params = crate::cell_params(is_th, row_start, colspan, rowspan);
                let mut before = [0u8; 2 + crate::CELL_PARAMS + 3];
                let mut len = 0usize;
                let mut put = |bytes: &[u8]| {
                    if let Some(slot) = before.get_mut(len..len + bytes.len()) {
                        slot.copy_from_slice(bytes);
                        len += bytes.len();
                    }
                };
                if row_start && in_table {
                    put(b"|");
                }
                put(&[crate::CELL_OPEN]);
                put(&params);
                if bold {
                    put(b"** ");
                }
                let before = before.get(..len).unwrap_or_default();
                el.before(std::str::from_utf8(before).unwrap_or_default(), Html);
            }
            el.after(if bold { "**\u{15}|" } else { "\u{15}|" }, Html);
            true
        }
    };
}

table_element_fn!(
    table_element,
    lol_html::html_content::Element<'_, '_>,
    LocalEndHandler,
    Rc<LocalTables>,
    |shared: &Rc<LocalTables>| shared.state.get(),
    |shared: &Rc<LocalTables>, state: u32| shared.state.set(state)
);

// Handlers of one rewriter never run at the same time, so a load and a store
// are enough.
table_element_fn!(
    table_element_send,
    lol_html::send::Element<'_, '_>,
    EndHandler,
    Arc<SendTables>,
    |shared: &Arc<SendTables>| shared.state.load(Ordering::Relaxed),
    |shared: &Arc<SendTables>, state: u32| shared.state.store(state, Ordering::Relaxed)
);

/// A text piece with the whitespace owed before it in a table.
#[inline(never)]
fn led_text(lead: &mut String, carry: &mut String, piece: &str, last: bool) -> String {
    let escaped = text_piece(carry, piece, last, crate::replace_markdown_chars_opt);
    let text = escaped.as_deref().unwrap_or(piece);
    let mut led = String::with_capacity(lead.len() + text.len());
    led.push_str(lead);
    led.push_str(text);
    // Kept for the next node, so a page of tables allocates it once.
    lead.clear();
    led
}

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
    rewriter_settings(commonmark, custom, url, Rc::new(LocalTables::default()))
}

/// [`get_rewriter_settings`], with the table count its sink reads.
fn rewriter_settings(
    commonmark: bool,
    custom: &Option<std::collections::HashSet<String>>,
    url: Option<Url>,
    table_state: Rc<LocalTables>,
) -> RewriteStrSettings<'static, 'static> {
    let list = Rc::new(LocalList::default());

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

    let styles = Arc::new(Styles::default());

    // state passed into handle_tag
    let mut in_table = false;
    let mut table_row_start = false;
    let mut list_item_start = false;

    let mut element_content_handlers = Vec::with_capacity(
        3 + custom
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
        element_content_handlers.push(element_on!(*COOKIE_BANNER_SELECTOR, |el| {
            el.remove();
            Ok(())
        }));
    }

    // Code inside a quote keeps its lines: the quote prefix would join them.
    let in_code_flag_quote = in_code_flag.clone();
    let styles_quote = styles.clone();
    let mut quote_open = false;
    element_content_handlers.push(text_on!(*QUOTE_TEXT_SELECTOR, move |el| {
        styles_quote.before_text(el);
        if !in_code_flag_quote.get() {
            let _ = rewrite_blockquote_text(el, &quote_depth1, &mut quote_open);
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
    let styles_text = styles.clone();
    element_content_handlers.push(text_on!(
        *TEXT_SELECTOR,
        move |el| {
            text_seen_text.set(true);
            // code: every byte is kept, nothing is escaped
            if in_code_flag_text.get() {
                // code is real text: it ends the list marker fix below
                if list_item_start_flag_text.get() && !is_ascii_ws_only(el.as_str()) {
                    list_item_start_flag_text.set(false);
                }
                styles_text.before_text(el);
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

            styles_text.before_text(el);
            let s = el.as_str();
            // Only allocate if escaping is actually needed
            let last = el.last_in_text_node();
            // Outside a table this is the one test the table code adds.
            if in_table_now {
                if table_space.text(last) {
                    *el.as_mut_str() = led_text(&mut table_space.lead, &mut text_carry, s, last);
                    return Ok(());
                }
            }
            if let Some(escaped) =
                text_piece(&mut text_carry, s, last, crate::replace_markdown_chars_opt)
            {
                *el.as_mut_str() = escaped;
            }
            Ok(())
        }
    ));

    // ELEMENT HANDLER: manage flags + call handle_tag
    let list_item_start_flag_el = list_item_start_flag.clone();
    let in_table_flag_el = in_table_flag.clone();
    let in_code_flag_el = in_code_flag.clone();
    let in_pre_flag_el = in_pre_flag.clone();
    let table_state_el = table_state.clone();
    let styles_el = styles.clone();

    element_content_handlers.push(element_on!(*ANY_SELECTOR, move |el| {
        #[cfg(feature = "ignore_cookies")]
        drop_cookie_banner!(el);

        // The tag name is an allocation, so it is read once per element.
        let tag_name = el.tag_name();

        // Page chrome and scripts are dropped with all they hold. This ran
        // as a handler of its own, on its own selector, and read the tag
        // name a second time.
        if is_dropped_tag(&tag_name) {
            if tag_name == "head" && repaired_head.get().is_none() {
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
        }

        if el.removed() {
            removed_element(el, &styles_el);
        } else {
            styles_el.before_element(el, &tag_name);
        }

        // Inside a `<pre>` a tag is highlighting or a line wrapper. It
        // writes no markdown; only its text is kept, and a `<br>` is a line
        // break.
        if in_pre_flag_el.get() {
            if !cell_ends_pre(table_state_el.pre.get(), &tag_name) {
                el.remove_and_keep_content();
                if tag_name == "br" {
                    el.after("\n", lol_html::html_content::ContentType::Text);
                } else if tag_name == "table" {
                    table_state_el.pre.set(PRE_HOLDS_TABLE);
                }
                return Ok(());
            }
            in_code_flag_el.set(false);
            in_pre_flag_el.set(false);
            table_state_el.code.set(code_ended(table_state_el.code.get()));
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
                let mut tables_end = None;
                if is_pre {
                    let tables = &table_state_el;
                    tables.code.set(code_started(tables.code.get()));
                    let in_table = tables.state.get() >= TABLE_DEPTH_ONE;
                    tables.pre.set(if in_table { PRE_IN_TABLE } else { PRE_ALONE });
                    tables_end = Some(tables.clone());
                }
                let h: LocalEndHandler =
                    Box::new(move |_end: &mut lol_html::html_content::EndTag<'_>| {
                        in_code_flag_end.set(false);
                        in_pre_flag_end.set(false);
                        if let Some(tables) = tables_end {
                            tables.code.set(code_ended(tables.code.get()));
                        }
                        Ok(())
                    });
                hvec.push(h);
            }
        }

        // Table start: enable flag and add end-tag handler to disable.
        if tag_name == "table" {
            in_table_flag_el.set(true);
            table_state_el.state.set(table_fresh(table_state_el.state.get()));
            if el.can_have_content() {
                el.before(table_open_marker(el), lol_html::html_content::ContentType::Html);
            }
            if let Some(hvec) = el.end_tag_handlers() {
                let state = table_state_el.state.get();
                table_state_el.state.set(state.saturating_add(TABLE_DEPTH_ONE));
                let in_table_flag_end = in_table_flag_el.clone();
                let table_state_end = table_state_el.clone();
                let h: LocalEndHandler =
                    Box::new(move |end: &mut lol_html::html_content::EndTag<'_>| {
                        in_table_flag_end.set(false);
                        let (state, low) =
                            table_ended(table_state_end.state.get(), table_state_end.low.get());
                        table_state_end.state.set(state);
                        table_state_end.low.set(low);
                        // For readers of the raw output, and lost when the
                        // end tag is not the table's own. This crate's sink
                        // reads the count above.
                        end.before(TABLE_CLOSE_STR, lol_html::html_content::ContentType::Html);
                        Ok(())
                    });
                hvec.push(h);
            }
        }
        // sync state from flags
        in_table = in_table_flag_el.get();
        if table_state_el.state.get() >= TABLE_DEPTH_ONE
            && table_element(
                el,
                &tag_name,
                &table_state_el,
                commonmark,
                in_table,
                &mut table_row_start,
            )
        {
            return Ok(());
        }
        list_item_start = list_item_start_flag_el.get();

        let _ = handle_tag(
            el,
            &tag_name,
            commonmark,
            &url,
            &list,
            &quote_depth,
            &styles_el,
            &mut in_table,
            &mut table_row_start,
            &mut list_item_start,
        );

        // mirror list flag for text handler
        list_item_start_flag_el.set(list_item_start);

        Ok(())
    }));

    if let Some(ignore) = custom {
        if !ignore.is_empty() {
            let ignore_handler = element!(
                ignore.iter().cloned().collect::<Vec<String>>().join(","),
                move |el| {
                    removed_element(el, &styles);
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
    rewriter_settings_send(commonmark, custom, url, Arc::new(SendTables::default()))
}

/// [`get_rewriter_settings_send`], with the table count its sink reads.
fn rewriter_settings_send(
    commonmark: bool,
    custom: &Option<std::collections::HashSet<String>>,
    url: Option<Url>,
    table_state: Arc<SendTables>,
) -> lol_html::send::Settings<'static, 'static> {
    let list = Arc::new(SendList::default());

    let quote_depth = Arc::new(AtomicUsize::new(0));
    let quote_depth1 = quote_depth.clone();

    let repaired_head = Arc::new(std::sync::OnceLock::new());

    // packed flags (single atomic load per handler call)
    let flags = Arc::new(AtomicU8::new(0));
    // true once the text handler has seen the current text chunk (see
    // `strip_unseen_markers`)
    let text_seen = Arc::new(AtomicBool::new(false));

    let styles = Arc::new(Styles::default());

    // state passed into handle_tag_send
    let mut in_table = false;
    let mut table_row_start = false;
    let mut list_item_start = false;

    let mut element_content_handlers = Vec::with_capacity(
        3 + custom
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
        element_content_handlers.push(element_on!(*COOKIE_BANNER_SELECTOR, |el| {
            el.remove();
            Ok(())
        }));
    }

    // Code inside a quote keeps its lines: the quote prefix would join them.
    let flags_quote = flags.clone();
    let styles_quote = styles.clone();
    let mut quote_open = false;
    element_content_handlers.push(text_on!(*QUOTE_TEXT_SELECTOR, move |el| {
        styles_quote.before_text(el);
        if flags_quote.load(Ordering::Relaxed) & (F_IN_PRE | F_IN_CODE) == 0 {
            let _ = rewrite_blockquote_text_send(el, &quote_depth, &mut quote_open);
        }
        Ok(())
    }));

    // TEXT HANDLER (send): single atomic load + ASCII whitespace scan
    let flags_text = flags.clone();
    let text_seen_text = text_seen.clone();
    let mut text_carry = String::new();
    let mut table_space = TableSpace::default();
    let styles_text = styles.clone();
    element_content_handlers.push(text_on!(
        *TEXT_SELECTOR,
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
                styles_text.before_text(el);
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

            styles_text.before_text(el);
            let s = el.as_str();
            // Only allocate if escaping is actually needed
            let last = el.last_in_text_node();
            // Outside a table this is the one test the table code adds.
            if in_table_now {
                if table_space.text(last) {
                    *el.as_mut_str() = led_text(&mut table_space.lead, &mut text_carry, s, last);
                    return Ok(());
                }
            }
            if let Some(escaped) =
                text_piece(&mut text_carry, s, last, crate::replace_markdown_chars_opt)
            {
                *el.as_mut_str() = escaped;
            }
            Ok(())
        }
    ));

    // ELEMENT HANDLER (send): set/clear packed flags + call handle_tag_send
    let flags_el = flags.clone();
    let table_state_el = table_state.clone();
    let styles_el = styles.clone();
    element_content_handlers.push(element_on!(*ANY_SELECTOR, move |el| {
        #[cfg(feature = "ignore_cookies")]
        drop_cookie_banner!(el);

        // The tag name is an allocation, so it is read once per element.
        let tag_name = el.tag_name();

        // Page chrome and scripts are dropped with all they hold. This ran
        // as a handler of its own, on its own selector, and read the tag
        // name a second time.
        if is_dropped_tag(&tag_name) {
            if tag_name == "head" && repaired_head.get().is_none() {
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
        }

        if el.removed() {
            removed_element_send(el, &styles_el);
        } else {
            styles_el.before_element(el, &tag_name);
        }

        let f = flags_el.load(Ordering::Relaxed);

        // Inside a `<pre>` a tag is highlighting or a line wrapper. It
        // writes no markdown; only its text is kept, and a `<br>` is a line
        // break.
        if (f & F_IN_PRE) != 0 {
            if !cell_ends_pre(table_state_el.pre.load(Ordering::Relaxed), &tag_name) {
                el.remove_and_keep_content();
                if tag_name == "br" {
                    el.after("\n", lol_html::html_content::ContentType::Text);
                } else if tag_name == "table" {
                    table_state_el.pre.store(PRE_HOLDS_TABLE, Ordering::Relaxed);
                }
                return Ok(());
            }
            flag_clear(&*flags_el, F_IN_PRE | F_IN_CODE);
            let code = code_ended(table_state_el.code.load(Ordering::Relaxed));
            table_state_el.code.store(code, Ordering::Relaxed);
        }

        // Code start: text is code until the end tag. A `<pre>` with no end
        // tag runs to the end of the page, as it does in a browser.
        let is_pre = tag_name == "pre";
        if is_pre || ((tag_name == "code" || tag_name == "samp") && (f & F_IN_CODE) == 0) {
            if let Some(hvec) = el.end_tag_handlers() {
                flag_set(&*flags_el, if is_pre { F_IN_PRE } else { F_IN_CODE });
                let flags_end = flags_el.clone();
                let mut tables_end = None;
                if is_pre {
                    let tables = &table_state_el;
                    let code = code_started(tables.code.load(Ordering::Relaxed));
                    tables.code.store(code, Ordering::Relaxed);
                    let in_table = tables.state.load(Ordering::Relaxed) >= TABLE_DEPTH_ONE;
                    let pre = if in_table { PRE_IN_TABLE } else { PRE_ALONE };
                    tables.pre.store(pre, Ordering::Relaxed);
                    tables_end = Some(tables.clone());
                }
                let h: EndHandler =
                    Box::new(move |_end: &mut lol_html::html_content::EndTag<'_>| {
                        flag_clear(&*flags_end, F_IN_PRE | F_IN_CODE);
                        if let Some(tables) = tables_end {
                            let code = code_ended(tables.code.load(Ordering::Relaxed));
                            tables.code.store(code, Ordering::Relaxed);
                        }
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
            let state = table_fresh(table_state_el.state.load(Ordering::Relaxed));
            table_state_el.state.store(state, Ordering::Relaxed);
            if el.can_have_content() {
                el.before(table_open_marker(el), lol_html::html_content::ContentType::Html);
            }

            if let Some(hvec) = el.end_tag_handlers() {
                let state = state.saturating_add(TABLE_DEPTH_ONE);
                table_state_el.state.store(state, Ordering::Relaxed);
                let flags_end = flags_el.clone();
                let table_state_end = table_state_el.clone();
                let h: EndHandler =
                    Box::new(move |end: &mut lol_html::html_content::EndTag<'_>| {
                        flag_clear(&*flags_end, F_IN_TABLE);
                        let (state, low) = table_ended(
                            table_state_end.state.load(Ordering::Relaxed),
                            table_state_end.low.load(Ordering::Relaxed),
                        );
                        table_state_end.state.store(state, Ordering::Relaxed);
                        table_state_end.low.store(low, Ordering::Relaxed);
                        // For readers of the raw output, and lost when the
                        // end tag is not the table's own. This crate's sink
                        // reads the count above.
                        end.before(TABLE_CLOSE_STR, lol_html::html_content::ContentType::Html);
                        Ok(())
                    });
                hvec.push(h);
            }
        }
        // local bools for handle_tag_send
        let f = flags_el.load(Ordering::Relaxed);
        in_table = (f & F_IN_TABLE) != 0;
        if table_state_el.state.load(Ordering::Relaxed) >= TABLE_DEPTH_ONE
            && table_element_send(
                el,
                &tag_name,
                &table_state_el,
                commonmark,
                in_table,
                &mut table_row_start,
            )
        {
            return Ok(());
        }
        list_item_start = (f & F_LI_START) != 0;

        let _ = handle_tag_send(
            el,
            &tag_name,
            commonmark,
            &url,
            &list,
            &quote_depth1,
            &styles_el,
            &mut in_table,
            &mut table_row_start,
            &mut list_item_start,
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
                move |el| {
                    removed_element_send(el, &styles);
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
    tables: impl TableEnds,
) -> Result<String, lol_html::errors::RewritingError> {
    let mut sink = SiftSink::with_ends(estimate_markdown(html), tables);

    let mut rewriter = lol_html::HtmlRewriter::new(settings.into(), |c: &[u8]| {
        push_output(&mut sink, c);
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
    let tables = Rc::new(LocalTables::default());
    let settings = rewriter_settings(commonmark, custom, url.clone(), tables.clone());

    match rewrite_str(html, settings, tables) {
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
    let tables = Arc::new(SendTables::default());
    let settings = rewriter_settings_send(commonmark, custom, url.clone(), tables.clone());
    // The rewriter writes into the sift, so the markdown is cleaned as it is
    // produced and the output is written once.
    let mut sink = SiftSink::with_ends(estimate_markdown(html), tables);

    {
        let mut rewriter = lol_html::send::HtmlRewriter::new(settings.into(), |c: &[u8]| {
            push_output(&mut sink, c);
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

    let tables = Arc::new(SendTables::default());
    let settings = rewriter_settings_send(commonmark, custom, url.clone(), tables.clone());
    let mut sink = SiftSink::with_ends(4096, tables);

    let mut rewriter = lol_html::send::HtmlRewriter::new(settings.into(), |c: &[u8]| {
        push_output(&mut sink, c);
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
