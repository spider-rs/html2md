use crate::{
    is_link_label_marker, is_table_marker, CELL_OPEN, CELL_PARAMS, CODE_BLOCK_CLOSE, CODE_BLOCK_OPEN, HEADING,
    HEADING_CLOSE,
    LINK_LABEL_CLOSE, LINK_LABEL_OPEN, TABLE_CLOSE, TABLE_OPEN,
};
use auto_encoder::auto_encode_bytes;

mod table;

/// Character handling bytes.
enum Character {
    SingleByte { data: u8 },
    MultiByte { len: usize },
}

/// A trait containing all `string` whitespace-sifting functions.
pub trait WhitespaceSifter: AsRef<str> {
    /// Removes duplicate ASCII whitespaces (collapses runs).
    /// NOTE: This mode does NOT preserve newlines.
    #[must_use]
    fn sift(&self) -> String {
        let input: &str = self.as_ref();
        let mut out: String = String::with_capacity(input.len());
        sift_preallocated(input.as_bytes(), &mut out);
        out
    }

    /// Removes duplicate ASCII whitespaces but preserves deduplicated newlines,
    /// trims spaces before newlines, and applies markdown post-fixes:
    /// - join bare list markers: "*\nText" -> "* Text", "1.\nText" -> "1. Text"
    /// - join table cell fragments: "|A|\nB|\nC|" -> "|A|B|C|"
    /// - ensure table rows start with '|': "a|b|c|" -> "|a|b|c|"
    #[must_use]
    fn sift_preserve_newlines(&self) -> String {
        let bytes = self.as_ref().as_bytes();
        let mut sink = SiftSink::with_capacity(bytes.len());
        sink.push(bytes);
        sink.finish()
    }
}

/// A trait containing all `Vec<u8>` whitespace-sifting functions.
pub trait WhitespaceSifterBytes: AsRef<[u8]> {
    /// Removes duplicate ASCII whitespaces (collapses runs).
    #[must_use]
    fn sift_bytes(&self) -> String {
        let input = self.as_ref();
        let mut out: String = String::with_capacity(input.len());
        sift_preallocated(input, &mut out);
        out
    }

    /// Removes duplicate ASCII whitespaces but preserves deduplicated newlines,
    /// trims spaces before newlines, and applies markdown post-fixes:
    /// - join bare list markers: "*\nText" -> "* Text", "1.\nText" -> "1. Text"
    /// - join table cell fragments: "|A|\nB|\nC|" -> "|A|B|C|"
    /// - ensure table rows start with '|': "a|b|c|" -> "|a|b|c|"
    #[must_use]
    fn sift_bytes_preserve_newlines(&self) -> String {
        let bytes = self.as_ref();
        let mut sink = SiftSink::with_capacity(bytes.len());
        sink.push(bytes);
        sink.finish()
    }
}

impl<T: AsRef<str>> WhitespaceSifter for T {}
impl<T: AsRef<[u8]>> WhitespaceSifterBytes for T {}

/// A custom implementation of `str::trim_start` (ASCII whitespace only).
fn sift_trim_start(bytes: &[u8], ind: &mut usize, out: &mut String) {
    while *ind < bytes.len() {
        match get_char_metadata(bytes[*ind]) {
            Character::SingleByte { data } => {
                *ind += 1;
                if !is_ascii_whitespace(data) {
                    out.push(data as char);
                    break;
                }
            }
            Character::MultiByte { len } => {
                // Multi-byte char is not ASCII whitespace; emit and stop trimming.
                let _ = extend_from_bytes_with_len(bytes, ind, out, len);
                break;
            }
        }
    }
}

/// A custom implementation for `str::trim_end` (removes one trailing ASCII space if pending).
fn sift_trim_end(out: &mut String, is_last_whitespace: bool) {
    if is_last_whitespace {
        out.pop();
    }
}

/// Write one multibyte sequence, `slice`, whose length came from its first byte.
/// Returns `true` if the sequence was normalized as whitespace (e.g., NBSP -> ' ').
///
/// A well formed character is copied as it is. The byte order mark and any
/// malformed sequence go through the encoding detector, which drops the mark
/// and repairs the rest, as this sift has always done.
#[inline]
fn push_sequence(slice: &[u8], out: &mut String) -> bool {
    match slice {
        // NBSP U+00A0, narrow NBSP U+202F, thin space U+2009.
        [0xC2, 0xA0] | [0xE2, 0x80, 0xAF] | [0xE2, 0x80, 0x89] => {
            out.push(' ');
            true
        }
        BYTE_ORDER_MARK => {
            out.push_str(&auto_encode_bytes(slice));
            false
        }
        _ => {
            match core::str::from_utf8(slice) {
                Ok(text) => out.push_str(text),
                Err(_) => out.push_str(&auto_encode_bytes(slice)),
            }
            false
        }
    }
}

/// U+FEFF in UTF-8.
const BYTE_ORDER_MARK: &[u8] = &[0xEF, 0xBB, 0xBF];

/// Extend bytes for a multibyte UTF-8 sequence.
/// Returns `true` if the sequence was normalized as whitespace (e.g., NBSP -> ' ').
#[inline]
fn extend_from_bytes_with_len(bytes: &[u8], ind: &mut usize, out: &mut String, len: usize) -> bool {
    let end = ind.saturating_add(len);

    // A sequence cut off by the end of the input writes nothing.
    let was_whitespace = match bytes.get(*ind..end) {
        Some(slice) => push_sequence(slice, out),
        None => false,
    };

    *ind = end;
    was_whitespace
}

#[inline]
const fn is_newline(codepoint: u8) -> bool {
    matches!(codepoint, LINE_FEED | CARRIAGE_RETURN)
}

/// Sift preallocated safe strings (collapses ASCII whitespace runs).
fn sift_preallocated(bytes: &[u8], out: &mut String) {
    if bytes.is_empty() {
        return;
    }

    let mut ind: usize = 0;
    sift_trim_start(bytes, &mut ind, out);

    let mut is_last_whitespace: bool = false;
    let mut is_last_carriage_return: bool = false;

    while ind < bytes.len() {
        match get_char_metadata(bytes[ind]) {
            Character::SingleByte { data } => {
                ind += 1;

                if is_ascii_whitespace(data) {
                    // CRLF special-case (legacy)
                    if data == LINE_FEED && is_last_carriage_return {
                        out.push('\n');
                        is_last_carriage_return = false;
                        is_last_whitespace = false;
                        continue;
                    }

                    if is_last_whitespace {
                        is_last_carriage_return = data == CARRIAGE_RETURN;
                        continue;
                    }

                    is_last_whitespace = true;
                    is_last_carriage_return = data == CARRIAGE_RETURN;
                    out.push(data as char);
                } else {
                    is_last_whitespace = false;
                    is_last_carriage_return = false;
                    out.push(data as char);
                }
            }
            Character::MultiByte { len } => {
                let was_ws = extend_from_bytes_with_len(bytes, &mut ind, out, len);
                is_last_whitespace = was_ws;
                is_last_carriage_return = false;
            }
        }
    }

    sift_trim_end(out, is_last_whitespace);
}

/// Check if byte is a "regular" ASCII char (not whitespace, not high bit set).
#[inline]
const fn is_regular_ascii(b: u8) -> bool {
    b > 0x20 && b < 0x7F // printable ASCII excluding space
}

/// Spare bytes the returned markdown may keep on top of a quarter of its
/// length, see [`SiftSink::finish`].
const SPARE_KEPT: usize = 64;

/// Longest link label, in output bytes, that the sift folds onto one line.
/// Past this the label is treated as unclosed (an `<a>` the page never ends)
/// and newlines are kept again, so a stray marker cannot flatten a page.
const LINK_LABEL_MAX: usize = 4096;

/// A heading longer than this holds more than a title, and keeps its lines.
const HEADING_MAX: usize = 1024;

const fn is_line_break(c: char) -> bool {
    c == '\n' || c == '\r'
}

/// First bytes whose sequences need a look at the whole character: U+00A0
/// starts with `C2`, U+2009 and U+202F with `E2`, and U+FEFF with `EF`. A run
/// of plain multibyte text stops at any of them.
#[inline]
const fn is_checked_lead(b: u8) -> bool {
    matches!(b, 0xC2 | 0xE2 | 0xEF)
}

/// The newline-preserving sift as a sink: bytes go in through [`SiftSink::push`]
/// in pieces of any size, cut at any byte, and the sifted markdown comes out of
/// [`SiftSink::finish`]. The rewriter writes straight into it, so the markdown
/// is cleaned as it is produced and never scanned a second time.
///
/// What it does to the bytes:
/// - drops whitespace and link label markers at the start of each line, which
///   also folds a run of newlines into one;
/// - folds each run of spaces, tabs and form feeds into one space, and drops
///   that space before a newline and at the end of the input;
/// - turns U+00A0, U+202F and U+2009 into a space;
/// - drops one trailing newline.
///
/// Link labels: the rewriter writes `[` plus `LINK_LABEL_OPEN` before an
/// anchor and `LINK_LABEL_CLOSE` plus `](url)` after it. Between the two, every
/// whitespace run, newlines included, becomes one space, and the label is
/// trimmed at both ends, the way a browser renders inline anchor text. Both
/// markers are dropped.
/// A label that opens inside an open one restarts it: anchors do
/// not nest, so the open one was never closed.
///
/// Code blocks: the rewriter writes `CODE_BLOCK_OPEN` before a `<pre>` and
/// `CODE_BLOCK_CLOSE` after it. The sink writes the two fences itself, each on
/// its own line, and copies the bytes between the markers untouched, so
/// indentation, blank lines and runs of spaces survive. It drops the one
/// newline HTML ignores right after `<pre>` and the whitespace before the
/// closing fence. A code block ends any open link label. Input that ends
/// inside a code block still gets its closing fence.
///
/// Headings: the rewriter writes `HEADING` before a heading's `#` run. A
/// heading that lands in the middle of a line would not be a heading, so the
/// sink ends that line first. A line that so far holds only list or quote
/// markers is left alone, and so is a heading inside a link label or a table
/// cell. At `HEADING_CLOSE` the lines written since are joined into one, as a
/// browser shows them: a page that puts the text on the line after `<h2>`
/// would otherwise get a `##` with nothing on it. A heading the page never
/// closed, or that holds a code block or a table, is left as it was written.
///
/// Tables: the rewriter marks each `<table>`, `<tr>` and cell. The `table`
/// module reads the markers and writes a data table as a pipe table with a
/// delimiter row, and any other table the way this sink always wrote it.
///
/// Outside a link label, a code block, a heading and a table no state survives
/// a newline, so input cut at such a newline and sifted piece by piece gives
/// the same lines.
///
/// `E` tells the sink which tables have ended, see [`TableEnds`].
pub(crate) struct SiftSink<E: TableEnds = ()> {
    out: String,
    /// True until the first kept byte of the current line.
    line_start: bool,
    /// True when the last byte written is a folded space that a newline, a
    /// label close or the end of the input would remove.
    last_whitespace: bool,
    last_carriage_return: bool,
    /// Open link labels; 0 outside any label.
    label_depth: u32,
    /// `out.len()` where the outermost open label started.
    label_start: usize,
    /// True right after a label opens, until its first non-whitespace byte.
    label_trim: bool,
    /// `out.len()` where the open heading started, plus one; 0 outside a
    /// heading.
    heading: usize,
    /// True between `CODE_BLOCK_OPEN` and `CODE_BLOCK_CLOSE`.
    in_code: bool,
    /// `out.len()` right after the opening fence of the open code block.
    code_start: usize,
    /// True until the first byte of the code block has been looked at.
    code_first: bool,
    /// `out.len()` right after the last code byte that is not whitespace.
    code_kept: usize,
    /// Backticks at the end of the code written so far.
    tick_run: u32,
    /// The longest run of backticks in the open code block.
    tick_max: u32,
    /// The first bytes of a multibyte sequence cut by the end of a piece.
    carry: [u8; 4],
    carry_len: usize,
    /// True inside a cell of a pipe table: every whitespace run, newlines
    /// included, is one space, and nothing starts a new line.
    cell: bool,
    /// True after a `<pre>` opened inside such a cell, until it closes. The
    /// code is written as a code span.
    cell_code: bool,
    /// The tables that are open.
    tables: table::Tables,
    /// True while a table is open: the next piece goes to the table code.
    table_mode: bool,
    /// True while `push_tables` runs: `text` stops at a table marker and
    /// returns, rather than handing the rest of its piece to `push_tables`.
    in_tables: bool,
    /// [`TableEnds::code`] when the open code block or code span opened.
    code_id: u32,
    /// Bytes still to drop inside code: the parameters of a table marker
    /// that was dropped there.
    code_skip: usize,
    ends: E,
}

/// How the sink learns that a table has ended.
///
/// A `TABLE_CLOSE` marker in the input is enough when `</table>` is there.
/// When the end tag of an element around the table ends it, lol_html runs the
/// table's end tag handler first and then that element's, which replaces
/// everything written so far. The marker is lost, and the rest of the page
/// would be a cell. So the rewriter keeps the count of open tables where the
/// sink can read it. lol_html writes all that comes before an end tag before
/// it runs the handlers, so reading the count ahead of each piece places the
/// end exactly.
pub(crate) trait TableEnds {
    /// False when the markers are all there is.
    const LIVE: bool;
    /// Tables open in the rewriter now.
    fn depth(&self) -> u32;
    /// The fewest tables open at any end tag since the last call, if one
    /// ended.
    fn take_low(&self) -> Option<u32>;
    /// A number that changes when a `<pre>` opens and when it ends. Its end
    /// marker is lost the same way, and the sink asks only inside code.
    fn code(&self) -> u32;
}

impl TableEnds for () {
    const LIVE: bool = false;
    #[inline(always)]
    fn depth(&self) -> u32 {
        0
    }
    #[inline(always)]
    fn take_low(&self) -> Option<u32> {
        None
    }
    #[inline(always)]
    fn code(&self) -> u32 {
        0
    }
}

impl SiftSink {
    /// A sink whose output buffer holds `capacity` bytes before it grows.
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self::with_ends(capacity, ())
    }
}

impl<E: TableEnds> SiftSink<E> {
    /// A sink that reads the ends of tables from `ends`.
    pub(crate) fn with_ends(capacity: usize, ends: E) -> Self {
        Self {
            out: String::with_capacity(capacity),
            line_start: true,
            last_whitespace: false,
            last_carriage_return: false,
            label_depth: 0,
            label_start: 0,
            label_trim: false,
            heading: 0,
            in_code: false,
            code_start: 0,
            code_first: false,
            code_kept: 0,
            tick_run: 0,
            tick_max: 0,
            carry: [0; 4],
            carry_len: 0,
            cell: false,
            cell_code: false,
            tables: table::Tables::default(),
            table_mode: false,
            in_tables: false,
            code_id: 0,
            code_skip: 0,
            ends,
        }
    }

    /// Sift the next piece of input.
    #[inline]
    pub(crate) fn push(&mut self, piece: &[u8]) {
        // Outside a table this is one test more than the sift made before
        // it knew about tables, and the rewriter calls it for every token.
        // A table marker in the piece hands the rest to `push_tables` from
        // inside `text`, so there is nothing to test after it.
        if !self.table_mode {
            let _ = self.text(piece);
            return;
        }
        if let Some(low) = self.ends.take_low() {
            self.close_tables_above(low);
        }
        if !self.table_mode {
            let _ = self.text(piece);
        } else if self.tables.plain_only() {
            self.push_plain(piece);
        } else {
            self.push_row(piece);
        }
    }

    /// A piece that arrives while every open table is written the old way:
    /// text is sifted as it is outside them, and only a marker goes to the
    /// table code. Not inside a `<pre>`, whose copy loop would swallow a
    /// marker, and not after a character cut short, which a marker ends.
    #[inline(never)]
    fn push_plain(&mut self, piece: &[u8]) {
        if self.in_code || self.carry_len != 0 {
            self.push_tables(piece);
        } else {
            let _ = self.text(piece);
        }
    }

    /// A piece that arrives while a table is read or is written as a pipe
    /// table.
    #[inline(never)]
    fn push_row(&mut self, piece: &[u8]) {
        if !self.written_row_piece(piece) {
            self.push_tables(piece);
        }
    }

    /// The rest of a piece from its first table marker on, or a piece that
    /// arrives while a table is open.
    #[inline(never)]
    fn push_tables(&mut self, piece: &[u8]) {
        if E::LIVE && (self.in_code || self.cell_code || self.tables.held_code) {
            self.sync_code();
        }
        let outer = std::mem::replace(&mut self.in_tables, true);
        let mut rest = piece;
        while !rest.is_empty() {
            let used = if self.tables.active() || rest.first().is_some_and(|&b| is_table_marker(b))
            {
                self.table_run(rest)
            } else {
                rest.len() - self.text(rest)
            };
            rest = rest.get(used..).unwrap_or_default();
        }
        self.table_mode = self.tables.active();
        self.in_tables = outer;
    }

    /// Inside code: end it when its `<pre>` has ended, however it did.
    #[cold]
    #[inline(never)]
    fn sync_code(&mut self) {
        let code = self.ends.code();
        if self.code_id == code {
            return;
        }
        self.code_id = code;
        if self.tables.held_code {
            self.hold_code_end();
            return;
        }
        let outer = std::mem::replace(&mut self.in_tables, true);
        let _ = self.text(&[CODE_BLOCK_CLOSE]);
        self.in_tables = outer;
    }

    /// Sift text that holds no table marker, or up to the first one. Returns
    /// the bytes left: none, or those from that marker on. Outside
    /// `push_tables`, the call made for a piece outside every table, the
    /// rest of the piece goes to `push_tables` from here and none is left.
    fn text(&mut self, piece: &[u8]) -> usize {
        let piece = if self.in_code {
            if E::LIVE {
                self.sync_code();
            }
            if self.in_code && self.carry_len != 0 {
                self.finish_code_carry(piece)
            } else {
                piece
            }
        } else {
            piece
        };
        let bytes = self.finish_carry(piece);
        let len = bytes.len();
        // A piece that starts inside a code block copies it first. Code is
        // entered and left only through `code_runs`, so the prose loop below
        // never tests for it.
        let mut ind = if self.in_code {
            self.code_runs(bytes, 0)
        } else {
            0
        };

        while ind < len {
            let b = bytes[ind];

            if b >= 0x80 {
                let end = ind + sequence_len(b);
                if end > len {
                    // The piece ends inside this sequence. Keep its first
                    // bytes for the next piece.
                    self.start_carry(&bytes[ind..]);
                    return 0;
                }

                if is_checked_lead(b) {
                    self.sequence(&bytes[ind..end]);
                    ind = end;
                } else {
                    ind = self.multibyte_run(bytes, ind, end);
                }
                continue;
            }

            if self.line_start {
                // Whitespace and every marker sit at or under the space, so
                // the first byte of a line of text takes one test here.
                if b <= SPACE {
                    if is_ascii_whitespace(b)
                        || is_link_label_marker(b)
                        || b == CODE_BLOCK_CLOSE
                        || b == HEADING
                        || b == HEADING_CLOSE
                    {
                        if b == HEADING {
                            self.open_heading();
                        } else if b == HEADING_CLOSE {
                            self.close_heading();
                        }
                        ind += 1;
                        continue;
                    }
                    if b == CODE_BLOCK_OPEN {
                        self.open_code();
                        ind = self.code_runs(bytes, ind + 1);
                        continue;
                    }
                    if is_table_marker(b) {
                        let skip = self.plain_marker(bytes, ind);
                        if skip != 0 {
                            ind += skip;
                            continue;
                        }
                        return self.text_stop(bytes, ind);
                    }
                }
                // The first kept byte of the line. Every flag is clear here,
                // so the cases below write it as it is.
                self.line_start = false;
            }

            if is_regular_ascii(b) {
                ind = self.ascii_run(bytes, ind);
                continue;
            }

            ind += 1;

            if is_ascii_whitespace(b) {
                self.whitespace(b);
            } else if b == LINK_LABEL_OPEN {
                // A label that opens inside an open one restarts it. Anchors
                // do not nest in HTML, so the open one is an `<a>` the page
                // never closed, and counting it would fold the rest of the
                // page onto its line.
                self.label_start = self.out.len();
                self.label_depth = 1;
                self.label_trim = true;
                // The `[` before the marker is never a space, so this is
                // already false. Keep the close-side pop label-local.
                self.last_whitespace = false;
                self.last_carriage_return = false;
            } else if b == LINK_LABEL_CLOSE {
                if self.label_depth > 0 {
                    // Trim the label's trailing space.
                    if self.last_whitespace {
                        self.out.pop();
                        self.last_whitespace = false;
                    }
                    self.label_depth -= 1;
                }
                self.label_trim = false;
                self.last_carriage_return = false;
            } else if b == CODE_BLOCK_OPEN {
                if self.cell {
                    // A fence cannot sit in a table cell. The code is
                    // written as a code span on the cell's line.
                    self.cell_code = true;
                    self.code_id = self.ends.code();
                    self.write_str("`");
                } else {
                    self.open_code();
                    ind = self.code_runs(bytes, ind);
                }
            } else if b == CODE_BLOCK_CLOSE {
                // A close with no open block has nothing to end.
                if self.cell_code {
                    self.cell_code = false;
                    if self.last_whitespace {
                        self.out.pop();
                    }
                    self.write_str("`");
                }
            } else if b == HEADING {
                self.heading_break();
                self.open_heading();
            } else if b == HEADING_CLOSE {
                self.close_heading();
            } else if is_table_marker(b) {
                let skip = self.plain_marker(bytes, ind - 1);
                if skip == 0 {
                    return self.text_stop(bytes, ind - 1);
                }
                ind += skip - 1;
            } else {
                self.last_whitespace = false;
                self.last_carriage_return = false;
                self.label_trim = false;
                self.out.push(b as char);
            }
        }

        0
    }

    /// `text` met a table marker at `at`. Returns the bytes left from there,
    /// or, outside `push_tables`, hands them to it.
    #[cold]
    #[inline(never)]
    fn text_stop(&mut self, bytes: &[u8], at: usize) -> usize {
        let rest = bytes.get(at..).unwrap_or_default();
        if self.in_tables {
            return rest.len();
        }
        self.push_tables(rest);
        0
    }

    /// The table marker at `at` while every open table is written the old
    /// way: handled here as the table code would handle it, without a call
    /// there, so a layout table costs about what it did before tables were
    /// marked. Returns the bytes it takes, or 0 for a marker the table code
    /// has to see: a table's start, or a cell start whose parameters this
    /// piece does not hold whole.
    #[inline(never)]
    fn plain_marker(&mut self, bytes: &[u8], at: usize) -> usize {
        if !self.table_mode || !self.tables.plain_only() {
            return 0;
        }
        match bytes.get(at).copied() {
            Some(TABLE_OPEN) | None => 0,
            Some(TABLE_CLOSE) => {
                if !E::LIVE && self.tables.plain_close() {
                    self.table_mode = false;
                }
                1
            }
            Some(CELL_OPEN) => match bytes.get(at + 1..at + 1 + CELL_PARAMS) {
                // A cell of a table written the old way: nothing to do.
                Some(params) if params.iter().all(|&p| p & 0xC0 == 0x40) => 1 + CELL_PARAMS,
                _ => 0,
            },
            // A cell end, a row of a quote or a list item, a data element:
            // nothing in a table written the old way.
            Some(_) => 1,
        }
    }

    /// Write text of the sink's own, which is never whitespace, in the body
    /// of a line.
    #[inline]
    fn write_str(&mut self, text: &str) {
        self.out.push_str(text);
        self.line_start = false;
        self.last_whitespace = false;
        self.last_carriage_return = false;
        self.label_trim = false;
    }

    /// End the current line, if it holds anything, so the next byte starts
    /// one.
    #[inline]
    fn end_line(&mut self) {
        if self.line_start {
            return;
        }
        if self.last_whitespace {
            self.out.pop();
        }
        self.out.push('\n');
        self.line_start = true;
        self.last_whitespace = false;
        self.last_carriage_return = false;
    }

    /// A heading starts here, in the middle of a line. End the line, unless
    /// the heading belongs on it.
    fn heading_break(&mut self) {
        if self.label_depth > 0 || self.cell || self.line_is_block_prefix() {
            return;
        }
        self.end_line();
    }

    /// A heading starts here. Inside a link label or a table cell newlines
    /// are folded already.
    #[inline]
    fn open_heading(&mut self) {
        self.heading = if self.label_depth == 0 && !self.cell {
            self.out.len() + 1
        } else {
            0
        };
    }

    /// The heading ends here: join its lines. No line in `out` ends or starts
    /// with a space, so each newline becomes one.
    fn close_heading(&mut self) {
        let Some(from) = std::mem::take(&mut self.heading).checked_sub(1) else {
            return;
        };
        let Some(text) = self.out.get(from..) else {
            return;
        };
        if self.label_depth > 0 || text.len() > HEADING_MAX || !text.contains(is_line_break) {
            return;
        }
        let joined = text.replace("\r\n", " ").replace(is_line_break, " ");
        self.out.truncate(from);
        self.out.push_str(&joined);
        // A newline that was last is now the space the next one drops.
        self.line_start = false;
        self.last_whitespace = joined.ends_with(' ');
        self.last_carriage_return = false;
    }

    /// True when the current line holds only list and quote markers: `* `,
    /// `12. ` and `>`. A heading written after them is still a heading, the
    /// first block of the item or the quote.
    fn line_is_block_prefix(&self) -> bool {
        let bytes = self.out.as_bytes();
        // A run of markers ends with a marker's space or a `>`, so a line
        // that ends with anything else is text, without a look back.
        if !matches!(
            bytes.last(),
            None | Some(&SPACE) | Some(&b'>') | Some(&LINE_FEED)
        ) {
            return false;
        }
        let from = bytes.len().saturating_sub(BLOCK_PREFIX_MAX);
        let tail = bytes.get(from..).unwrap_or_default();
        let line = match tail.iter().rposition(|&b| b == LINE_FEED) {
            Some(at) => tail.get(at + 1..).unwrap_or_default(),
            None if from == 0 => tail,
            // The line is longer than any run of markers.
            None => return false,
        };

        let mut at = 0usize;
        loop {
            while line.get(at) == Some(&SPACE) {
                at += 1;
            }
            let Some(&b) = line.get(at) else {
                return true;
            };
            let after = if b == b'>' {
                at + 1
            } else if b == b'*' {
                // The marker's own space is still on the line: the sift
                // drops it only when the line ends.
                if line.get(at + 1) != Some(&SPACE) {
                    return false;
                }
                at + 1
            } else if b.is_ascii_digit() {
                let digits = line
                    .get(at..)
                    .unwrap_or_default()
                    .iter()
                    .take_while(|d| d.is_ascii_digit())
                    .count();
                let dot = at + digits;
                if line.get(dot) != Some(&b'.') {
                    return false;
                }
                if line.get(dot + 1) != Some(&SPACE) {
                    return false;
                }
                dot + 1
            } else {
                return false;
            };
            at = after;
        }
    }

    /// End the input and return the sifted text.
    pub(crate) fn finish(mut self) -> String {
        self.finish_tables();

        if self.in_code {
            // The input ends inside a code block: a `<pre>` the page never
            // closes. A sequence cut by the end of the input writes nothing.
            self.carry_len = 0;
            self.close_code();
        }

        if self.carry_len != 0 && !self.line_start {
            // The input ends inside a multibyte sequence. Nothing is written
            // for it, and it still counts as the last thing on the line, so a
            // space before it stays.
            self.last_whitespace = false;
        }

        sift_trim_end(&mut self.out, self.last_whitespace);

        // Drop trailing newline(s)
        if self.out.ends_with("\r\n") {
            let _ = self.out.pop();
            let _ = self.out.pop();
        } else if self.out.ends_with('\n') {
            let _ = self.out.pop();
        }

        // The caller keeps the markdown, so it is not handed a buffer much
        // larger than what it holds. A little spare is left as it is: giving
        // it back costs a call to the allocator.
        let len = self.out.len();
        if self.out.capacity() - len > len / 4 + SPARE_KEPT {
            self.out.shrink_to_fit();
        }

        self.out
    }

    /// Complete a sequence the last piece left unfinished. Returns what is
    /// left of `piece`.
    #[inline]
    fn finish_carry<'a>(&mut self, piece: &'a [u8]) -> &'a [u8] {
        if self.carry_len == 0 {
            return piece;
        }

        let have = self.carry_len;
        let need = sequence_len(self.carry[0]);
        let take = need.saturating_sub(have).min(piece.len());
        let (head, rest) = piece.split_at(take);

        if let Some(slot) = self.carry.get_mut(have..have + take) {
            slot.copy_from_slice(head);
        }

        if have + take < need {
            self.carry_len = have + take;
            return rest;
        }

        self.carry_len = 0;
        let carry = self.carry;
        if let Some(sequence) = carry.get(..need) {
            self.sequence(sequence);
        }
        rest
    }

    /// Keep the first bytes of a sequence that the piece cut short.
    #[inline]
    fn start_carry(&mut self, head: &[u8]) {
        if let Some(slot) = self.carry.get_mut(..head.len()) {
            slot.copy_from_slice(head);
            self.carry_len = head.len();
        }
    }

    /// Complete a sequence that a piece cut short inside a code block. Only
    /// continuation bytes are taken, so a malformed sequence never swallows
    /// the close marker. Returns what is left of `piece`.
    fn finish_code_carry<'a>(&mut self, piece: &'a [u8]) -> &'a [u8] {
        let need = sequence_len(self.carry[0]).min(self.carry.len());
        let mut taken = 0usize;

        while self.carry_len < need {
            match piece.get(taken) {
                Some(&b) if (0x80..0xC0).contains(&b) => {
                    if let Some(slot) = self.carry.get_mut(self.carry_len) {
                        *slot = b;
                    }
                    self.carry_len += 1;
                    taken += 1;
                }
                // The piece ran out. Wait for the next one.
                None => return &[],
                // Not a continuation byte: the sequence is malformed.
                Some(_) => break,
            }
        }

        let carry = self.carry;
        let sequence = carry.get(..self.carry_len).unwrap_or_default();
        match core::str::from_utf8(sequence) {
            Ok(text) => self.out.push_str(text),
            Err(_) => self.out.push_str(&String::from_utf8_lossy(sequence)),
        }
        self.carry_len = 0;
        self.code_kept = self.out.len();

        piece.get(taken..).unwrap_or_default()
    }

    /// Start a code block: end the current line and any open link label, and
    /// write the opening fence on a line of its own.
    fn open_code(&mut self) {
        if !self.line_start {
            if self.last_whitespace {
                self.out.pop();
            }
            self.out.push('\n');
        }
        self.out.push_str("```\n");

        self.label_depth = 0;
        self.label_trim = false;
        self.heading = 0;
        self.last_whitespace = false;
        self.last_carriage_return = false;
        self.in_code = true;
        self.code_id = self.ends.code();
        self.code_skip = 0;
        self.code_first = true;
        self.code_start = self.out.len();
        self.code_kept = self.code_start;
        self.tick_run = 0;
        self.tick_max = 0;
    }

    /// End the open code block: drop the whitespace after its last line and
    /// write the closing fence on a line of its own.
    ///
    /// Nothing here reads the code again. Where the code ends and how long
    /// its longest run of backticks is were both counted while it was copied.
    fn close_code(&mut self) {
        let kept = self.code_kept.clamp(self.code_start, self.out.len());
        if self.out.is_char_boundary(kept) {
            self.out.truncate(kept);
        }
        let code_len = self.out.len() - self.code_start;

        // Code that holds a run of three or more backticks, a markdown sample
        // say, needs a fence longer than its longest run or the run would
        // close the block early. Both fences grow by the same number of
        // backticks. The opening fence is already written, so growing it
        // moves the code up by that many bytes. That move is bounded: a block
        // over `CODE_FENCE_GROW_MAX` bytes, or a run over
        // `CODE_FENCE_TICKS_MAX`, keeps the plain three backtick fence.
        let longest = self.tick_max as usize;
        let extra =
            if (3..=CODE_FENCE_TICKS_MAX).contains(&longest) && code_len <= CODE_FENCE_GROW_MAX {
                longest - 2
            } else {
                0
            };
        // `code_start` sits right after the opening fence's newline.
        let at = self.code_start.saturating_sub(1);
        let extra = if extra != 0 && self.out.is_char_boundary(at) {
            self.out
                .insert_str(at, TICKS.get(..extra).unwrap_or_default());
            extra
        } else {
            0
        };

        if code_len != 0 {
            self.out.push('\n');
        }
        self.out.push_str("```");
        self.out.push_str(TICKS.get(..extra).unwrap_or_default());
        self.out.push('\n');

        self.in_code = false;
        self.code_first = false;
        self.line_start = true;
        self.last_whitespace = false;
        self.last_carriage_return = false;
    }

    /// Copy the open code block from `ind` until it closes or the piece ends.
    /// Returns the index after what was consumed.
    #[inline]
    fn code_runs(&mut self, bytes: &[u8], mut ind: usize) -> usize {
        while self.in_code && ind < bytes.len() {
            ind = self.code_run(bytes, ind);
        }
        ind
    }

    /// Copy code block bytes as they are, from `ind` up to the close marker
    /// or the end of the piece. Returns the index after what was consumed.
    ///
    /// One loop finds the close marker, counts backtick runs for the fence
    /// length and notes where the last byte that is not whitespace sits, so
    /// each code byte is looked at once and copied once.
    fn code_run(&mut self, bytes: &[u8], ind: usize) -> usize {
        let len = bytes.len();
        let mut start = ind;

        while self.code_skip != 0 {
            match bytes.get(start) {
                // A parameter of a dropped marker. It is no text of the page.
                Some(&b) if b & 0xC0 == 0x40 => {
                    start += 1;
                    self.code_skip -= 1;
                }
                Some(_) => self.code_skip = 0,
                None => return start,
            }
        }

        if self.code_first {
            // HTML ignores one newline right after `<pre>`.
            match bytes.get(start) {
                Some(&CARRIAGE_RETURN) => return start + 1,
                Some(&LINE_FEED) => start += 1,
                _ => {}
            }
            self.code_first = false;
        }

        let rest = bytes.get(start..).unwrap_or_default();
        let mut close = None;
        let mut ascii = true;
        // One past the last byte of `rest` that is not ASCII whitespace.
        let mut text_end = 0usize;
        let mut tick_run = self.tick_run;
        let mut tick_max = self.tick_max;

        // True when the loop stopped on a marker it drops rather than the
        // close marker.
        let mut dropped_marker = false;

        for (at, &b) in rest.iter().enumerate() {
            if b == CODE_BLOCK_CLOSE {
                close = Some(at);
                break;
            }
            if is_link_label_marker(b) || b == CODE_BLOCK_OPEN || b == HEADING || b == HEADING_CLOSE || is_table_marker(b)
            {
                // An anchor that opened before the `<pre>` and closes inside
                // it writes its close marker here, a `<pre>` inside the
                // `<pre>` writes an open marker, and a table that opened
                // before a `<pre>` the page never closes still writes its
                // end. None of it is code: drop it, and the bytes that
                // belong to it.
                self.code_skip = match b {
                    TABLE_OPEN => 1,
                    CELL_OPEN => CELL_PARAMS,
                    _ => 0,
                };
                // The backtick run goes on across it, since the bytes on
                // either side end up next to each other.
                close = Some(at);
                dropped_marker = true;
                break;
            }
            if b == b'`' {
                tick_run = tick_run.saturating_add(1);
                if tick_run > tick_max {
                    tick_max = tick_run;
                }
            } else {
                tick_run = 0;
            }
            if b >= 0x80 {
                ascii = false;
            }
            if !is_ascii_whitespace(b) {
                text_end = at + 1;
            }
        }

        self.tick_run = tick_run;
        self.tick_max = tick_max;

        let mut stop = start + close.unwrap_or(rest.len());

        if close.is_none() && !ascii {
            // The piece may end inside a multibyte sequence. Find its first
            // byte in the last three and keep the cut sequence for the next
            // piece.
            let tail_from = stop.saturating_sub(3).max(start);
            for at in (tail_from..stop).rev() {
                let b = bytes[at];
                if b < 0x80 {
                    break;
                }
                if b >= 0xC0 {
                    if at + sequence_len(b) > stop {
                        self.start_carry(&bytes[at..stop]);
                        stop = at;
                    }
                    break;
                }
            }
        }

        let run = bytes.get(start..stop).unwrap_or_default();
        let text_end = text_end.min(run.len());
        let before = self.out.len();
        match core::str::from_utf8(run) {
            Ok(text) => {
                self.out.push_str(text);
                if text_end != 0 {
                    self.code_kept = before + text_end;
                }
            }
            Err(_) => {
                // Malformed bytes. The part up to the last byte that is not
                // whitespace goes through the lossy decoder; what follows it
                // is ASCII whitespace.
                let (head, tail) = run.split_at(text_end);
                self.out.push_str(&String::from_utf8_lossy(head));
                if text_end != 0 {
                    self.code_kept = self.out.len();
                }
                self.out.push_str(&String::from_utf8_lossy(tail));
            }
        }

        if dropped_marker {
            stop + 1
        } else if close.is_some() {
            self.close_code();
            stop + 1
        } else {
            len
        }
    }

    /// Write one whole multibyte sequence and update the line state.
    #[inline]
    fn sequence(&mut self, slice: &[u8]) {
        let was_last_whitespace = self.last_whitespace;
        let was_whitespace = push_sequence(slice, &mut self.out);

        if self.line_start {
            // A multibyte character always ends the line start trim, and a
            // space written for one there is kept.
            self.line_start = false;
            return;
        }

        if was_whitespace
            && (self.label_depth > 0 || self.cell)
            && (self.label_trim || was_last_whitespace)
        {
            // Unicode space inside a label or a cell folds like ASCII space.
            self.out.pop();
            self.last_whitespace = was_last_whitespace;
        } else {
            self.last_whitespace = was_whitespace;
            self.label_trim = false;
        }
        self.last_carriage_return = false;
    }

    /// Copy a run of multibyte characters in one write. `ind` is the start of
    /// a whole sequence that ends at `end`, and its first byte is not a
    /// checked lead. Returns the index after the run.
    #[inline]
    fn multibyte_run(&mut self, bytes: &[u8], ind: usize, end: usize) -> usize {
        let len = bytes.len();
        let mut stop = end;

        while stop < len {
            let b = bytes[stop];
            if b < 0x80 || is_checked_lead(b) {
                break;
            }
            let next = stop + sequence_len(b);
            if next > len {
                break;
            }
            stop = next;
        }

        let run = &bytes[ind..stop];

        match core::str::from_utf8(run) {
            Ok(text) => {
                self.out.push_str(text);
                self.line_start = false;
                self.last_whitespace = false;
                self.last_carriage_return = false;
                self.label_trim = false;
            }
            Err(_) => {
                // Malformed bytes in the run. Take it one sequence at a time,
                // the lengths read from each first byte.
                let mut at = 0usize;
                while at < run.len() {
                    let next = (at + sequence_len(run[at])).min(run.len());
                    self.sequence(&run[at..next]);
                    at = next;
                }
            }
        }

        stop
    }

    /// Write a run whose every byte the caller has seen to be ASCII (0x20 to
    /// 0x7E).
    #[inline(always)]
    fn push_ascii(&mut self, run: &[u8]) {
        debug_assert!(run.is_ascii());
        // Safety: ASCII, as the caller checked.
        self.out.push_str(unsafe { std::str::from_utf8_unchecked(run) });
    }

    /// Copy a run of printable ASCII in one write. Outside a link label the run
    /// also takes each single space that sits between two printable bytes,
    /// which is what a line of prose is made of. Returns the index after it.
    #[inline]
    fn ascii_run(&mut self, bytes: &[u8], ind: usize) -> usize {
        let len = bytes.len();
        // Inside a label a space also checks the label length, so it takes
        // the slow path there.
        let take_spaces = self.label_depth == 0;
        let mut stop = ind + 1;

        loop {
            while stop < len && is_regular_ascii(bytes[stop]) {
                stop += 1;
            }
            if take_spaces
                && stop + 1 < len
                && bytes[stop] == SPACE
                && is_regular_ascii(bytes[stop + 1])
            {
                stop += 2;
            } else {
                break;
            }
        }

        self.push_ascii(&bytes[ind..stop]);
        self.last_whitespace = false;
        self.last_carriage_return = false;
        self.label_trim = false;

        stop
    }

    /// One ASCII whitespace byte in the body of a line.
    #[inline]
    fn whitespace(&mut self, b: u8) {
        if self.label_depth > 0 {
            if self.out.len().saturating_sub(self.label_start) <= LINK_LABEL_MAX {
                self.last_carriage_return = false;
                if self.label_trim || self.last_whitespace {
                    return;
                }
                self.last_whitespace = true;
                self.out.push(' ');
                return;
            }
            // Runaway label: stop folding, keep newlines from here.
            self.label_depth = 0;
            self.label_trim = false;
        }

        if self.cell {
            // A table row is one line, so a newline in a cell is a space.
            self.last_carriage_return = false;
            if self.label_trim || self.last_whitespace {
                return;
            }
            self.last_whitespace = true;
            self.out.push(' ');
            return;
        }

        if is_newline(b) {
            // Drop trailing ASCII space before newline (fixes " \n").
            if self.last_whitespace {
                self.out.pop();
            }
            if self.last_carriage_return {
                self.out.push('\r');
            }
            self.out.push('\n');

            // A new line starts with every flag clear.
            self.line_start = true;
            self.last_whitespace = false;
            self.last_carriage_return = false;
            return;
        }

        self.last_carriage_return = b == CARRIAGE_RETURN;

        if self.last_whitespace {
            return;
        }
        self.last_whitespace = true;
        self.out.push(' ');
    }
}

/// Length of the UTF-8 sequence a first byte announces. A continuation byte in
/// first position counts as the start of a two byte sequence.
#[inline]
const fn sequence_len(first_byte: u8) -> usize {
    match get_char_metadata(first_byte) {
        Character::SingleByte { .. } => 1,
        Character::MultiByte { len } => len,
    }
}

/// Binary extracted from `std`.
#[inline]
const fn get_char_metadata(first_byte: u8) -> Character {
    match first_byte {
        0b0000_0000..=0b0111_1111 => Character::SingleByte { data: first_byte },
        0b1000_0000..=0b1101_1111 => Character::MultiByte { len: 2 },
        0b1110_0000..=0b1110_1111 => Character::MultiByte { len: 3 },
        0b1111_0000..=0b1111_1111 => Character::MultiByte { len: 4 },
    }
}

/// The largest code block, in bytes, whose opening fence is grown when the
/// code holds a run of three or more backticks. Growing the fence moves the
/// block up inside the output, so the bound keeps that move a fixed cost.
const CODE_FENCE_GROW_MAX: usize = 64 * 1024;

/// The longest backtick run inside code that a fence is grown past.
const CODE_FENCE_TICKS_MAX: usize = 32;

/// Longest run of list and quote markers looked at when a heading lands in
/// the middle of a line. A longer line holds more than markers.
const BLOCK_PREFIX_MAX: usize = 64;

/// Backticks to add to a fence, `CODE_FENCE_TICKS_MAX` of them.
const TICKS: &str = "````````````````````````````````";

#[allow(clippy::cast_possible_truncation)]
const SPACE: u8 = ' ' as u32 as u8;
#[allow(clippy::cast_possible_truncation)]
const HORIZONTAL_TAB: u8 = '\t' as u32 as u8;
#[allow(clippy::cast_possible_truncation)]
const LINE_FEED: u8 = '\n' as u32 as u8;
#[allow(clippy::cast_possible_truncation)]
const FORM_FEED: u8 = '\x0C' as u32 as u8;
#[allow(clippy::cast_possible_truncation)]
const CARRIAGE_RETURN: u8 = '\r' as u32 as u8;

/// ASCII whitespace definition (matches `char::is_ascii_whitespace`).
#[inline]
const fn is_ascii_whitespace(codepoint: u8) -> bool {
    matches!(
        codepoint,
        SPACE | HORIZONTAL_TAB | LINE_FEED | FORM_FEED | CARRIAGE_RETURN
    )
}

#[cfg(test)]
mod tests {
    use super::SiftSink;

    fn whole(input: &[u8]) -> String {
        let mut sink = SiftSink::with_capacity(input.len());
        sink.push(input);
        sink.finish()
    }

    fn pieces(input: &[u8], cuts: &[usize]) -> String {
        let mut sink = SiftSink::with_capacity(0);
        let mut from = 0usize;
        for cut in cuts {
            sink.push(&input[from..*cut]);
            from = *cut;
        }
        sink.push(&input[from..]);
        sink.finish()
    }

    const CASES: &[&[u8]] = &[
        b"",
        b"\n",
        b"  a  b  \n\n  c \t d  ",
        b"a \xE2",
        b"\xE2",
        b" \xF0\x9F",
        "caf\u{e9}  \u{65e5}\u{672c}\u{8a9e} \u{1f600}\n\n\u{a0}x\u{2009}\u{202f}y".as_bytes(),
        "\u{feff}a \u{feff} b\n\u{feff}".as_bytes(),
        b"[\x02  one \n two\t\x03](u) tail  \r\n next",
        "see [\x02 \u{a0} caf\u{e9} \u{a0}\n \x03](https://example.com/a b)\n".as_bytes(),
        b"\x80a\xC3\n\xFFzz\xE3\x81 x\xBF\xBF\xBF\xBF y",
        b"word word  word \n word\tword\x0Cword",
        b"[\x02 a \xE2",
        b"[\x02 a \xE3\x81\x82\xE3AB \x03](u)",
        "a \u{feff}".as_bytes(),
    ];

    /// Cutting the input anywhere, into two or three pieces, never changes
    /// the result.
    #[test]
    fn any_split_gives_the_same_output() {
        for case in CASES {
            let want = whole(case);
            for first in 0..=case.len() {
                assert_eq!(pieces(case, &[first]), want, "{case:02x?} cut at {first}");
                for second in first..=case.len() {
                    assert_eq!(
                        pieces(case, &[first, second]),
                        want,
                        "{case:02x?} cut at {first} and {second}"
                    );
                }
            }
        }
    }

    /// One byte at a time is the hardest split for the carried sequence.
    #[test]
    fn single_byte_pieces_give_the_same_output() {
        for case in CASES {
            let mut sink = SiftSink::with_capacity(0);
            for b in case.iter() {
                sink.push(std::slice::from_ref(b));
            }
            assert_eq!(sink.finish(), whole(case), "{case:02x?}");
        }
    }

    /// Code drops the markers of a table, and the parameters with them,
    /// wherever the input is cut.
    #[test]
    fn code_holds_no_marker_parameters() {
        let input: &[u8] = b"\x0Ex\x11n|\x14BBC@c\x15|\x13\n|\x14BAA@\x12d\x0Fe";
        for first in 0..=input.len() {
            for second in first..=input.len() {
                let out = pieces(input, &[first, second]);
                assert_eq!(out, "```\nx|c|\n|d\n```\ne", "cut at {first} and {second}");
            }
        }
    }

    /// Every piece that arrives while a table is open goes through the table
    /// code, none through the short paths `push` has for tables.
    fn long_path(input: &[u8], cuts: &[usize]) -> String {
        let mut sink = SiftSink::with_capacity(0);
        let mut from = 0usize;
        for cut in cuts {
            let piece = &input[from..*cut];
            if sink.table_mode {
                sink.push_tables(piece);
            } else {
                let _ = sink.text(piece);
            }
            from = *cut;
        }
        sink.finish()
    }

    /// Table markup in the pieces the rewriter writes it in. `push` takes
    /// the short paths, for the later rows of a pipe table and for a table
    /// written the old way, and gives what the table code gives.
    #[test]
    fn short_table_paths_give_what_the_table_code_gives() {
        const PIECES: &[&[u8]] = &[
            b"\x11n", b"\x11n", b"\x11d", b"\x11l", b"\x11p", b"\x12", b"\x13\n",
            // A row start, with and without spans, and a `<th>`.
            b"|\x14BAA@", b"|\x14BAA@", b"|\x14BAA@", b"|\x14BAA@", b"|\x14BBC@", b"\x14ABA@",
            b"\x14AAA@", b"|\x14CAA@",
            // The end of a cell, whole and in two.
            b"\x15|", b"\x15|", b"\x15|", b"\x15|", b"\x15|", b"\x15|", b"\x15|", b"\x15", b"|",
            b"\n", b"\n", b"\x13",
            // What cells hold.
            b"a", b"one two", b"one  two ", b" lead", b"x | y", b"42", b"tail\n", b"\xC3\xA9",
            b"\xC2\xA0", b"\xC3", b"[\x02", b"label", b"\x03](/u)", b"`", b"  ", b"\x10## ",
            b"\x0E", b"\x0F", b"\x16", b"\x17", b"\x18", b"\x19* ",
        ];
        let long = vec![b'z'; 5000];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };

        for round in 0..20_000 {
            let mut input: Vec<u8> = Vec::new();
            let mut cuts: Vec<usize> = Vec::new();
            let mut add = |piece: &[u8]| {
                input.extend_from_slice(piece);
                cuts.push(input.len());
            };
            // Half the rounds start as a well formed table, so the rows
            // after the first two are reached.
            if round % 2 == 0 {
                add(if round % 4 == 0 { b"\x11n" } else { b"\x11l" });
                for _ in 0..2 + next() % 5 {
                    add(b"|\x14BAA@");
                    for cell in 0..1 + next() % 4 {
                        if cell == 0 || next() % 5 != 0 {
                            add(PIECES[27 + (next() % 10) as usize]);
                        }
                        add(b"\x15|");
                    }
                    // A row that ends, one whose `</tr>` is missing, and
                    // text after the row.
                    match next() % 8 {
                        0 => {}
                        1 => add(b"\n"),
                        2 => {
                            add(b"\x13\n");
                            add(b"text");
                            add(b"\n");
                        }
                        _ => add(b"\x13\n"),
                    }
                }
            }
            for _ in 0..next() % 60 {
                add(PIECES[(next() % PIECES.len() as u64) as usize]);
                if next() % 400 == 0 {
                    add(&long);
                }
            }
            assert_eq!(
                pieces(&input, &cuts),
                long_path(&input, &cuts),
                "round {round}: {:?} cut at {cuts:?}",
                String::from_utf8_lossy(&input)
            );
        }
    }

    /// Seeded random bytes, malformed sequences included, cut into random
    /// pieces. Long enough to pass the label fold limit.
    #[test]
    fn random_bytes_in_random_pieces_give_the_same_output() {
        const ALPHABET: &[u8] = &[
            b'a', b'b', b'.', b'[', b']', b' ', b' ', b'\t', b'\n', b'\r', 0x0C, 0x02, 0x02, 0x03,
            0x80, 0xA0, 0xAF, 0xBB, 0xBF, 0xC2, 0xC3, 0xE2, 0xE3, 0xEF, 0xF0, 0xFF,
        ];
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };

        for round in 0..300 {
            let len = (next() % 9000) as usize;
            let mut input = Vec::with_capacity(len);
            for _ in 0..len {
                input.push(ALPHABET[(next() % ALPHABET.len() as u64) as usize]);
            }

            let want = whole(&input);
            let mut sink = SiftSink::with_capacity(0);
            let mut from = 0usize;
            while from < input.len() {
                let size = 1 + (next() % 97) as usize;
                let to = (from + size).min(input.len());
                sink.push(&input[from..to]);
                from = to;
            }
            assert!(sink.finish() == want, "round {round}");
        }
    }

    /// A label longer than the fold limit, fed in uneven pieces.
    #[test]
    fn long_label_survives_any_piece_size() {
        let mut input = b"intro\n[\x02".to_vec();
        for n in 0..1500 {
            input.extend_from_slice(b"label ");
            if n % 7 == 0 {
                input.push(b'\n');
            }
            if n % 11 == 0 {
                input.extend_from_slice("\u{a0}\u{e9}\u{65e5}".as_bytes());
            }
        }
        input.extend_from_slice(b"\x03](u)\nafter  text\n");

        let want = whole(&input);
        for size in [1usize, 2, 3, 5, 7, 64, 251, 4096] {
            let mut sink = SiftSink::with_capacity(0);
            for piece in input.chunks(size) {
                sink.push(piece);
            }
            assert_eq!(sink.finish(), want, "piece size {size}");
        }
    }
}
