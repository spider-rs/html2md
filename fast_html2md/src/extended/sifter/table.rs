//! Tables in the sift.
//!
//! The rewriter marks each `<table>` and its cells and writes the same pipes
//! and newlines it always wrote. This module reads the markers and writes
//! each table one of two ways:
//!
//! - a data table as a pipe table: one line per row, a delimiter row under
//!   the header row, a pipe inside a cell escaped, and an empty cell for
//!   every column a `colspan` or `rowspan` covers;
//! - anything else from the same bytes, the way the sift wrote every table
//!   before it knew about them, markers dropped.
//!
//! The first two rows decide which ([`Table::is_data`], [`Row::fits`]).
//! They are held while they are read, at most [`HEAD_MAX`] bytes, and then
//! written one way or the other. Every later row of a pipe table is written
//! as it arrives: nothing more is held, and a table of any length costs the
//! memory of its first two rows.
//!
//! A later row can still turn out not to be a table row: a cell longer than
//! [`CELL_MAX`], a list longer than [`ITEMS_MAX`], a quote, a rule or another
//! table. The pipe table ends at that byte. Nothing is written for it and
//! nothing is cut: the bytes after it are written the old way, as they are.
//!
//! The header row: a pipe table has to have one, and HTML tables often have
//! none. The first row is the header when the page says so, with a `<thead>`
//! around it or with `<th>` for every cell. Otherwise the header row is
//! written empty and every row of the page stays a data row. A first row of
//! `<td>` may be column names or may be the first record, and a row of data
//! read as column names pairs every later value with the wrong name.
//!
//! What makes a data table follows the test browsers use to tell a data
//! table from a layout table for a screen reader, as far as that test can be
//! made without CSS.

use super::{is_ascii_whitespace, SiftSink, TableEnds};
use crate::{
    is_table_marker, table_hint, CELL_CLOSE, CELL_OPEN, CELL_PARAMS, CELL_ROW_START, CELL_TH,
    CODE_BLOCK_CLOSE, CODE_BLOCK_OPEN, HEADING, HEADING_CLOSE, ROW_CLOSE, TABLE_BLOCK, TABLE_CLOSE, TABLE_DATA, TABLE_HEAD,
    TABLE_ITEM, TABLE_OPEN,
};

/// Most bytes of a table held while its first two rows are read, markers
/// included: a cell's start is five bytes of them. Rows that are longer are
/// page layout.
const HEAD_MAX: usize = 64 * 1024;

/// Bytes of padding a page may always have: the empty cells `colspan` and
/// `rowspan` ask for and the header columns they add.
///
/// A span is a few bytes of the page and can ask for a row of hundreds of
/// cells, on every row after it. Past this much, padding is at most half of
/// the output, so the output stays within a small multiple of the page. A
/// table that asks for more is written as if its cells did not span.
const PADDING_FREE: usize = 4 * 1024;

/// Most columns a pipe table is written with, as before.
const COLUMNS_MAX: usize = 256;

/// Most bytes one cell of a pipe table holds, link targets included. A cell
/// is one line of the output, and a longer one is a page section, not a
/// cell.
const CELL_MAX: usize = 8 * 1024;

/// Most list items one row of a pipe table holds. A short list in a cell is
/// written on the cell's line. A long one is a menu laid out with a table.
const ITEMS_MAX: u32 = 8;

/// The tables that are open.
#[derive(Default)]
pub(super) struct Tables {
    /// Open tables that are written the old way.
    plain_depth: u32,
    /// The innermost open table that is still being read or is a pipe table.
    shaped: Option<Table>,
    /// The buffer the last table held its rows in, kept for the next one, so
    /// a page of many tables allocates it once.
    spare: Vec<u8>,
    /// The marker whose bytes are still arriving: `TABLE_OPEN` or `CELL_OPEN`.
    pending: u8,
    params: [u8; CELL_PARAMS],
    params_len: usize,
    /// Padding written so far, see [`PADDING_FREE`].
    padding: usize,
    /// The rows being held end inside a `<pre>`.
    pub(super) held_code: bool,
    /// For each open table, how many were open in the rewriter once it was.
    /// Kept only when [`TableEnds::LIVE`].
    levels: Vec<u32>,
}

impl Tables {
    /// True while any table is open or a marker is half read.
    #[inline]
    pub(super) fn active(&self) -> bool {
        self.shaped.is_some() || self.plain_depth != 0 || self.pending != 0
    }

    /// The end of a table written the old way, while every open table is.
    /// True when no table is open after it.
    #[inline]
    pub(super) fn plain_close(&mut self) -> bool {
        self.plain_depth = self.plain_depth.saturating_sub(1);
        self.plain_depth == 0
    }

    /// True while every open table is written the old way and no marker is
    /// half read: text between markers is sifted as if no table were open,
    /// so a layout table costs what it did before tables were marked.
    #[inline]
    pub(super) fn plain_only(&self) -> bool {
        self.shaped.is_none() && self.pending == 0
    }
}

/// What a row holds: the row being read, or the row being written.
#[derive(Default)]
struct Row {
    /// Columns its cells cover.
    columns: usize,
    th: u32,
    td: u32,
    /// A `<th>` spans columns or rows.
    th_spans: bool,
    /// A heading, a quote or a rule.
    block: bool,
    /// A `<pre>`.
    code: bool,
    /// List items.
    items: u32,
    /// A cell holds text.
    text: bool,
    /// True inside a cell.
    in_cell: bool,
    /// Bytes of the open cell.
    cell_bytes: usize,
    /// Bytes of the longest cell.
    cell_max: usize,
    /// A cell just ended and the pipe after it has not come yet.
    after_cell: bool,
    /// Where in the held bytes a plain `<td>` would start, if the bytes
    /// since the last cell turn out to be one: right after that cell's pipe.
    plain_from: Option<usize>,
}

impl Row {
    /// Can this row be one line of a pipe table?
    fn fits(&self) -> bool {
        !self.block && self.items <= ITEMS_MAX && self.cell_max.max(self.cell_bytes) <= CELL_MAX
    }
}

/// What is known of the table being read or written.
struct Table {
    hint: u8,
    /// A `<thead>`, `<caption>`, `<col>` or the like came before the second
    /// row ended.
    data_element: bool,
    /// A `<thead>` came before the first row.
    thead: bool,

    /// The bytes held while the first two rows are read, markers included.
    held: Vec<u8>,
    /// The row being read. Once the table is written, the items and the
    /// cell bytes of the row being written.
    row: Row,
    /// The first row could start a pipe table and the second is being read.
    candidate: bool,
    /// The table is a pipe table and is being written: what arrives is
    /// written as it comes.
    writing: bool,
    /// The rows that were held are being written. They were judged whole,
    /// so nothing in them ends the table.
    replaying: bool,

    // The pipe table, while it is written.
    /// The column the next cell goes in.
    column: usize,
    /// True once the current row has written its first pipe.
    row_started: bool,
    /// True until the delimiter row is written.
    delimiter_due: bool,
    /// Columns of the empty header row still to write above the first row,
    /// 0 when there is none to write.
    empty_header: usize,
    in_cell: bool,
    /// A cell of this row ended and its pipe has not come yet.
    after_cell: bool,
    /// That pipe came: what follows, if it is text, is a plain `<td>`.
    next_cell: bool,
    /// The cell that ended had no start the sift could see: a plain `<td>`
    /// after a `</tr>`. Its text was written as text between rows, and what
    /// follows its pipe is more of that.
    rowless: bool,
    /// The open cell's text ended with a pipe that is not written yet. It is
    /// the next row's own pipe if that row starts next, and text otherwise.
    pipe_owed: bool,
    /// The same for a pipe outside every cell: one that comes where a plain
    /// `<td>` may start and is all there is of it so far, or the last byte so
    /// far of text between rows.
    gap_pipe: bool,
    /// The spans of this table ask for more padding than it may have. They
    /// are not read.
    narrow: bool,
    /// True while text outside every cell is being written.
    stray: bool,
    colspan: usize,
    rowspan: u16,
    /// Rows each column is still covered for by a cell above.
    covered: Vec<u16>,
}

impl Table {
    fn new(hint: u8, mut held: Vec<u8>) -> Self {
        held.clear();
        Table {
            hint,
            data_element: false,
            thead: false,
            held,
            row: Row::default(),
            candidate: false,
            writing: false,
            replaying: false,
            column: 0,
            row_started: false,
            delimiter_due: true,
            empty_header: 0,
            in_cell: false,
            after_cell: false,
            next_cell: false,
            rowless: false,
            pipe_owed: false,
            gap_pipe: false,
            narrow: false,
            stray: false,
            colspan: 1,
            rowspan: 1,
            covered: Vec::new(),
        }
    }

    /// True when the first row is all plain `<th>` cells: a header row,
    /// whatever else the table holds. This is the one case that got a
    /// delimiter row before, and it keeps it.
    fn plain_header(&self) -> bool {
        self.row.td == 0 && self.row.th != 0 && !self.row.th_spans
    }

    /// Could the table whose first row was just read be a data table?
    /// `more_rows` is false when the table ended after that row.
    fn is_data(&self, more_rows: bool) -> bool {
        let row = &self.row;
        if row.columns == 0 || row.columns > COLUMNS_MAX {
            return false;
        }
        if self.plain_header() {
            return true;
        }
        // One row, one column, a first row that holds blocks or no text at
        // all: page layout, or a table no delimiter row would help.
        if !more_rows
            || self.hint == table_hint::PRESENTATION
            || row.block
            || row.code
            || row.items != 0
            || row.columns < 2
            || !row.text
            || row.cell_max.max(row.cell_bytes) > CELL_MAX
        {
            return false;
        }
        // What only a data table has.
        if row.th != 0 || self.data_element || self.hint == table_hint::DATA {
            return true;
        }
        // No sign either way: a plain `<table>` of rows and cells is data
        // unless the tag carries the attributes layout tables were built
        // with.
        self.hint != table_hint::LAYOUT
    }
}

#[inline]
fn param(b: u8) -> u32 {
    u32::from(b & 0x3F)
}

/// What a byte of a held row says about the row.
const HELD_TEXT: u8 = 1;
const HELD_HEADING: u8 = 2;
const HELD_CODE: u8 = 4;
const HELD_CODE_END: u8 = 8;
const HELD_CLASS: [u8; 256] = {
    let mut class = [HELD_TEXT; 256];
    class[HEADING as usize] = HELD_HEADING;
    class[HEADING_CLOSE as usize] = HELD_HEADING;
    class[CODE_BLOCK_OPEN as usize] = HELD_CODE;
    class[CODE_BLOCK_CLOSE as usize] = HELD_TEXT | HELD_CODE_END;
    let mut b = 0usize;
    while b <= b' ' as usize {
        if is_ascii_whitespace(b as u8) {
            class[b] = 0;
        }
        b += 1;
    }
    class
};

/// Byte classes of [`is_plain_run`]: printable, space, anything else.
const RUN_CLASS: [u8; 256] = {
    let mut class = [3u8; 256];
    let mut b = 0x21usize;
    while b < 0x7F {
        if b as u8 != b'|' {
            class[b] = 0;
        }
        b += 1;
    }
    class[b' ' as usize] = 2;
    class
};

/// True when the piece is printable ASCII with no pipe, starts with no space
/// and holds no two in a row: text the sift copies as it stands.
#[inline(always)]
fn is_plain_run(piece: &[u8]) -> bool {
    let mut before = 2u8;
    for &b in piece {
        let class = RUN_CLASS[b as usize];
        if class + before > 2 {
            return false;
        }
        before = class;
    }
    true
}

/// True for a byte that stops the short path through a cell's text: a pipe,
/// which is escaped, or a table marker.
#[inline(always)]
const fn stops_cell_text(b: u8) -> bool {
    b == b'|' || is_table_marker(b)
}

impl<E: TableEnds> SiftSink<E> {
    /// Every table opened while more than `low` were open has ended.
    #[cold]
    #[inline(never)]
    pub(super) fn close_tables_above(&mut self, low: u32) {
        if self.in_code || self.cell_code || self.tables.held_code {
            self.sync_code();
        }
        while self.tables.levels.last().is_some_and(|&level| level > low) {
            self.tables.levels.pop();
            self.break_carry();
            self.tables.pending = 0;
            self.table_marker(TABLE_CLOSE);
        }
        self.table_mode = self.tables.active();
    }

    /// The `<pre>` the held rows end in has ended.
    pub(super) fn hold_code_end(&mut self) {
        self.tables.held_code = false;
        if let Some(table) = self.tables.shaped.as_mut() {
            table.held.push(CODE_BLOCK_CLOSE);
        }
    }

    /// Take `bytes` of padding from what the page may have. False when there
    /// is not that much left.
    fn take_padding(&mut self, bytes: usize) -> bool {
        let padding = self.tables.padding + bytes;
        if bytes != 0 && padding > PADDING_FREE + self.out.len() / 2 {
            return false;
        }
        self.tables.padding = padding;
        true
    }

    /// The short path for a pipe table's later rows. The rewriter writes a
    /// plain cell as the same few pieces each time: the cell's text, then
    /// its end marker and pipe, and at a row's start a pipe and a start
    /// marker. Each is done here in one step, as `table_run` would do it
    /// byte by byte. False, with nothing done, for any other piece or state.
    #[inline(always)]
    pub(super) fn written_row_piece(&mut self, piece: &[u8]) -> bool {
        if self.tables.pending != 0 || self.carry_len != 0 || self.in_code || self.cell_code {
            return false;
        }
        let Some(table) = self.tables.shaped.as_mut() else {
            return false;
        };
        if !table.writing
            || table.replaying
            || table.after_cell
            || table.pipe_owed
            || table.gap_pipe
        {
            return false;
        }

        match *piece {
            // The end of a cell and the pipe after it.
            [CELL_CLOSE, b'|'] => {
                if !table.in_cell || table.colspan != 1 || table.rowspan != 1 {
                    return false;
                }
                table.in_cell = false;
                table.next_cell = true;
                table.stray = false;
                table.column += 1;
                if self.last_whitespace {
                    self.out.pop();
                }
                self.label_depth = 0;
                self.label_trim = false;
                self.cell = false;
                self.last_whitespace = false;
                self.last_carriage_return = false;
                self.line_start = false;
                self.out.push('|');
                true
            }
            // The end of a row and the newline after it.
            [ROW_CLOSE, b'\n'] if !table.in_cell => {
                table.next_cell = false;
                table.stray = false;
                true
            }
            [b'\n'] if !table.in_cell && !table.stray => true,
            // A row's first cell. Its spans are not used in these rows.
            [b'|', CELL_OPEN, a, b, c, d] => {
                if table.in_cell || [a, b, c, d].iter().any(|&p| p & 0xC0 != 0x40) {
                    return false;
                }
                if a & CELL_ROW_START == 0 {
                    return false;
                }
                table.stray = false;
                self.row_end();
                self.cell_start(1, 1);
                true
            }
            [first, ..] => {
                // One look at the bytes says whether the piece can be copied
                // as it is. What cannot goes through the sift, unless it
                // holds something the table code has to see.
                let plain = self.label_depth == 0 && is_plain_run(piece);
                if !plain && piece.iter().any(|&b| stops_cell_text(b)) {
                    return false;
                }
                if !table.in_cell {
                    // Text after a cell's pipe: a plain `<td>` starts, in a
                    // column no cell above covers.
                    if !table.next_cell
                        || first <= b' '
                        || piece.len() > CELL_MAX
                        || table.covered.get(table.column).is_some_and(|&rows| rows != 0)
                    {
                        return false;
                    }
                    table.in_cell = true;
                    table.next_cell = false;
                    table.stray = false;
                    table.colspan = 1;
                    table.rowspan = 1;
                    table.row.cell_bytes = 0;
                    self.cell = true;
                    self.line_start = false;
                    self.last_whitespace = false;
                    self.last_carriage_return = false;
                    self.label_trim = true;
                } else if piece.len() > CELL_MAX.saturating_sub(table.row.cell_bytes) {
                    return false;
                }
                table.row.cell_bytes += piece.len();
                if plain {
                    self.push_ascii(piece);
                    self.line_start = false;
                    self.last_whitespace = piece.last() == Some(&b' ');
                    self.last_carriage_return = false;
                    self.label_trim = false;
                } else {
                    let _ = self.text(piece);
                }
                true
            }
            [] => true,
        }
    }

    /// Sift input that starts at a table marker or inside a table. Returns
    /// the bytes consumed: everything up to the point where no table is open
    /// and the next byte is not a table marker.
    #[inline(always)]
    pub(super) fn table_run(&mut self, bytes: &[u8]) -> usize {
        let len = bytes.len();
        let mut ind = 0usize;

        while ind < len {
            if self.tables.pending != 0 {
                ind = self.table_params(bytes, ind);
                continue;
            }

            let b = bytes[ind];
            if is_table_marker(b) {
                ind += 1;
                // A character the last text left cut short ends here.
                self.break_carry();
                match b {
                    // The end was read from `ends`, ahead of this piece.
                    TABLE_CLOSE if E::LIVE => {}
                    TABLE_OPEN | CELL_OPEN => {
                        self.tables.pending = b;
                        self.tables.params_len = 0;
                    }
                    _ => self.table_marker(b),
                }
                continue;
            }

            if !self.tables.active() {
                break;
            }

            let stop = bytes[ind..]
                .iter()
                .position(|&b| is_table_marker(b))
                .map_or(len, |at| ind + at);
            self.table_content(&bytes[ind..stop]);
            ind = stop;
        }

        ind
    }

    /// End every open table at the end of the input.
    pub(super) fn finish_tables(&mut self) {
        self.tables.pending = 0;
        if !self.tables.active() {
            return;
        }
        // A character cut short by the end of the input writes nothing.
        if !self.in_code {
            self.carry_len = 0;
        }
        self.table_marker(TABLE_CLOSE);
        self.tables.shaped = None;
        self.tables.plain_depth = 0;
    }

    /// Write a character that a marker cut short, as the malformed text it is.
    fn break_carry(&mut self) {
        if self.carry_len == 0 || self.in_code {
            return;
        }
        let carry = self.carry;
        let cut = self.carry_len;
        self.carry_len = 0;
        if let Some(sequence) = carry.get(..cut) {
            self.sequence(sequence);
        }
    }

    /// Read the bytes that follow `TABLE_OPEN` or `CELL_OPEN`, as many as
    /// this piece holds. Returns the index after them.
    fn table_params(&mut self, bytes: &[u8], mut ind: usize) -> usize {
        let need = if self.tables.pending == TABLE_OPEN {
            1
        } else {
            CELL_PARAMS
        };

        while self.tables.params_len < need {
            let Some(&b) = bytes.get(ind) else {
                return ind;
            };
            if b & 0xC0 != 0x40 {
                // Not a byte the rewriter writes here: the marker did not
                // come from it. Drop the marker and read the byte as text.
                self.tables.pending = 0;
                return ind;
            }
            if let Some(slot) = self.tables.params.get_mut(self.tables.params_len) {
                *slot = b;
            }
            self.tables.params_len += 1;
            ind += 1;
        }

        let marker = self.tables.pending;
        let params = self.tables.params;
        self.tables.pending = 0;
        if marker == TABLE_OPEN {
            self.table_open(params[0]);
            // A heading that holds a table keeps its lines. Last: the table
            // around this one may have been held, heading and all, and only
            // been written just now.
            self.heading = 0;
        } else {
            self.cell_open(params);
        }
        ind
    }

    fn table_open(&mut self, hint: u8) {
        match self.tables.shaped.as_ref() {
            // A table inside a row of a pipe table. The pipe table ends
            // here, and the inner table is judged on its own.
            Some(table) if table.writing => self.table_leave(),
            // A table inside one of the first two rows: the outer table is
            // page layout.
            Some(_) => self.table_plain(),
            None => {}
        }
        let held = std::mem::take(&mut self.tables.spare);
        self.tables.shaped = Some(Table::new(hint, held));
        if E::LIVE {
            if self.tables.levels.is_empty() {
                // Ends of tables in content that is not written.
                let _ = self.ends.take_low();
            }
            let level = self.ends.depth();
            self.tables.levels.push(level);
        }
    }

    fn cell_open(&mut self, params: [u8; CELL_PARAMS]) {
        let is_th = params[0] & CELL_TH != 0;
        let row_start = params[0] & CELL_ROW_START != 0;
        let colspan = param(params[1]).max(1) as usize;
        let rowspan = (param(params[2]) | (param(params[3]) << 6)).max(1);

        let Some(table) = self.tables.shaped.as_ref() else {
            // In a table written the old way, or in none: nothing to do.
            return;
        };

        if !table.writing && row_start && table.row.columns != 0 {
            // The row before this one is whole.
            self.row_done(true);
        }
        let Some(table) = self.tables.shaped.as_mut() else {
            // The table went plain with that row.
            return;
        };

        if !table.writing {
            if table.held.len() + 1 + CELL_PARAMS > HEAD_MAX {
                self.table_plain();
                return;
            }
            table.held.push(CELL_OPEN);
            table.held.extend_from_slice(&params);
            let row = &mut table.row;
            row.after_cell = false;
            row.plain_from = None;
            row.cell_max = row.cell_max.max(row.cell_bytes);
            row.cell_bytes = 0;
            row.in_cell = true;
            row.columns += colspan;
            if is_th {
                row.th += 1;
                row.th_spans |= colspan != 1 || rowspan != 1;
            } else {
                row.td += 1;
            }
            return;
        }

        // Spans count in the rows the table was judged from, which the
        // replay writes. A later row is one cell per cell, as 0.0.66 wrote
        // every row: the rewriter reads no span there, so a cell of it costs
        // what it did. The columns a rowspan above still covers are kept.
        let (colspan, rowspan) = if table.replaying && !table.narrow {
            (colspan, rowspan)
        } else {
            (1, 1)
        };
        if row_start {
            table.gap_pipe = false;
        } else {
            self.stray_pipe();
        }
        let Some(table) = self.tables.shaped.as_mut() else {
            return;
        };
        table.gap_pipe = false;
        if row_start {
            // The pipe held back from the last cell was this row's own.
            table.pipe_owed = false;
            self.row_end();
        } else {
            // A cell the page never closed ends where the next one starts.
            self.cell_close();
        }
        self.cell_start(colspan, rowspan);
    }

    /// Start a cell of the pipe table that is being written.
    fn cell_start(&mut self, colspan: usize, rowspan: u32) {
        let Some(table) = self.tables.shaped.as_mut() else {
            return;
        };
        let from = table.column.min(table.covered.len());
        let covered = table.covered.get(from..).unwrap_or_default();
        let mut skipped = covered.iter().take_while(|&&rows| rows != 0).count();
        if skipped != 0 && !self.take_padding(skipped) {
            skipped = 0;
            if let Some(table) = self.tables.shaped.as_mut() {
                table.covered.clear();
            }
        }
        let Some(table) = self.tables.shaped.as_mut() else {
            return;
        };
        let row_started = std::mem::replace(&mut table.row_started, true);
        let empty_header = if row_started {
            0
        } else {
            std::mem::take(&mut table.empty_header)
        };
        table.stray = false;
        table.after_cell = false;
        table.next_cell = false;
        // Columns a cell above still covers come first, each an empty cell.
        for _ in 0..skipped {
            if let Some(rows) = table.covered.get_mut(table.column) {
                *rows = rows.saturating_sub(1);
            }
            table.column += 1;
        }
        table.in_cell = true;
        table.colspan = colspan;
        table.rowspan = rowspan.min(u32::from(u16::MAX)) as u16;
        table.row.cell_bytes = 0;
        if !row_started {
            table.row.items = 0;
        }

        if !row_started {
            // A heading the table's rows came to stand in keeps its lines.
            self.heading = 0;
            self.end_line();
            if empty_header != 0 {
                // No row of the page is marked as the header: an empty one,
                // then the delimiter row, then the page's rows as data.
                self.out.push('|');
                for _ in 0..empty_header {
                    self.out.push_str(" |");
                }
                self.out.push_str("\n|");
                for _ in 0..empty_header {
                    self.out.push_str("---|");
                }
                self.out.push('\n');
            }
            self.out.push('|');
        }
        for _ in 0..skipped {
            self.out.push('|');
        }

        self.cell = true;
        self.line_start = false;
        self.last_whitespace = false;
        self.last_carriage_return = false;
        // Trim the cell's leading whitespace.
        self.label_trim = true;
    }

    /// End the open cell of the pipe table, if there is one.
    fn cell_close(&mut self) {
        let Some(table) = self.tables.shaped.as_ref() else {
            return;
        };
        if !table.in_cell {
            return;
        }
        let further = table.colspan - 1;
        let pads = self.take_padding(further);
        let Some(table) = self.tables.shaped.as_mut() else {
            return;
        };
        if !pads {
            table.colspan = 1;
        }
        table.in_cell = false;
        table.after_cell = true;
        table.next_cell = false;
        // A pipe held back from the cell's text was text after all.
        let pipe = std::mem::take(&mut table.pipe_owed);
        let colspan = table.colspan;
        let rowspan = table.rowspan;
        let column = table.column;
        table.column += colspan;
        if rowspan > 1 && column + colspan <= COLUMNS_MAX {
            if table.covered.len() < column + colspan {
                table.covered.resize(column + colspan, 0);
            }
            if let Some(covered) = table.covered.get_mut(column..column + colspan) {
                covered.fill(rowspan - 1);
            }
        }

        if pipe {
            self.write_str("\\|");
        }
        if self.last_whitespace {
            self.out.pop();
        }
        if self.cell_code {
            // A `<pre>` the cell never closed.
            self.cell_code = false;
            self.out.push('`');
        }
        // A link label the cell left open ends with it.
        self.label_depth = 0;
        self.label_trim = false;
        self.cell = false;
        self.last_whitespace = false;
        self.last_carriage_return = false;
        self.line_start = false;
        // The cell's own pipe, then an empty cell for each further column
        // it spans.
        for _ in 0..colspan {
            self.out.push('|');
        }
    }

    /// End the row of the pipe table that is being written, if one is.
    fn row_end(&mut self) {
        self.cell_close();
        let Some(table) = self.tables.shaped.as_mut() else {
            return;
        };
        if !table.writing {
            return;
        }
        table.after_cell = false;
        table.next_cell = false;
        table.gap_pipe = false;
        // The row is over for the columns it did not reach too.
        let from = table.column.min(table.covered.len());
        if let Some(rest) = table.covered.get_mut(from..) {
            for rows in rest {
                *rows = rows.saturating_sub(1);
            }
        }
        let started = std::mem::take(&mut table.row_started);
        let columns = std::mem::take(&mut table.column);
        if !started {
            return;
        }
        let delimiter = std::mem::take(&mut table.delimiter_due);
        self.out.push('\n');
        if delimiter {
            self.out.push('|');
            for _ in 0..columns.clamp(1, COLUMNS_MAX) {
                self.out.push_str("---|");
            }
            self.out.push('\n');
        }
        self.line_start = true;
        self.last_whitespace = false;
        self.last_carriage_return = false;
    }

    /// The table being read is not a data table. Write what was held of it
    /// the old way and leave the rest to the plain path.
    fn table_plain(&mut self) {
        let Some(table) = self.tables.shaped.take() else {
            return;
        };
        self.tables.plain_depth = self.tables.plain_depth.saturating_add(1);
        self.table_replay(&table.held);
        self.table_spare(table.held);
    }

    /// The pipe table that is being written ends at this byte: what follows
    /// is not something a table row holds. Nothing is written for it. The
    /// open cell stops folding its lines, and the rest of the table is left
    /// to the plain path, which writes it as it comes.
    fn table_leave(&mut self) {
        let Some(table) = self.tables.shaped.take() else {
            return;
        };
        self.tables.plain_depth = self.tables.plain_depth.saturating_add(1);
        if table.pipe_owed || table.gap_pipe {
            // Held back from text, and still text.
            self.write_str("|");
        }
        if self.cell_code {
            self.cell_code = false;
            self.out.push('`');
        }
        self.cell = false;
        self.label_trim = false;
        self.table_spare(table.held);
    }

    /// Keep a table's buffer for the next table, unless a table opened in
    /// the meantime already holds one.
    fn table_spare(&mut self, held: Vec<u8>) {
        if held.capacity() > self.tables.spare.capacity() {
            self.tables.spare = held;
        }
    }

    /// Run held bytes again now that it is known what they are.
    fn table_replay(&mut self, held: &[u8]) {
        self.tables.held_code = false;
        let mut rest = held;
        while !rest.is_empty() {
            let used = self.table_run(rest);
            // Held bytes that follow the end of every table cannot be: they
            // were held because a table was open. Still, never loop.
            if used == 0 {
                let _ = self.text(rest);
                break;
            }
            rest = rest.get(used..).unwrap_or_default();
        }
    }

    /// One of the first two rows is whole. Decide what it makes the table.
    /// `more_rows` is false at the end of the table.
    fn row_done(&mut self, more_rows: bool) {
        let Some(table) = self.tables.shaped.as_mut() else {
            return;
        };
        if table.writing {
            return;
        }

        if !table.candidate {
            // The first row.
            if !table.is_data(more_rows) {
                self.table_plain();
                return;
            }
            let header = table.thead || (table.row.td == 0 && table.row.th != 0);
            // The columns that are there only because a cell spans them: a
            // header cell and a delimiter cell each, six bytes.
            let cells = (table.row.th + table.row.td) as usize;
            let further = table.row.columns.saturating_sub(cells) * 6;
            let narrow = !self.take_padding(further);
            let Some(table) = self.tables.shaped.as_mut() else {
                return;
            };
            table.narrow = narrow;
            if !header {
                let columns = if narrow { cells } else { table.row.columns };
                table.delimiter_due = false;
                table.empty_header = columns.clamp(1, COLUMNS_MAX);
            }
            if !table.plain_header() && more_rows {
                // The second row has a say: hold the first until it ends.
                table.candidate = true;
                table.row = Row::default();
                return;
            }
        } else if !table.row.fits() || table.row.columns == 0 {
            // The second row is not a table row, so neither is the first.
            self.table_plain();
            return;
        }

        // A pipe table. Write the rows that were held, and from here on
        // every row as it arrives.
        let Some(table) = self.tables.shaped.as_mut() else {
            return;
        };
        table.candidate = false;
        table.writing = true;
        table.replaying = true;
        table.row = Row::default();
        let held = std::mem::take(&mut table.held);
        self.table_replay(&held);
        if let Some(table) = self.tables.shaped.as_mut() {
            table.replaying = false;
        }
        self.table_spare(held);
    }

    /// One marker that takes no bytes after it.
    fn table_marker(&mut self, marker: u8) {
        let Some(table) = self.tables.shaped.as_mut() else {
            // Only the end of a table matters to the plain path.
            if marker == TABLE_CLOSE {
                self.tables.plain_depth = self.tables.plain_depth.saturating_sub(1);
            }
            return;
        };

        if table.writing {
            if table.stray {
                self.stray_pipe();
            }
            let Some(table) = self.tables.shaped.as_mut() else {
                return;
            };
            if marker != TABLE_CLOSE {
                table.stray = false;
            }
            match marker {
                TABLE_CLOSE => self.table_close(),
                CELL_CLOSE => {
                    table.rowless = !table.in_cell && !table.next_cell;
                    if !table.in_cell && table.next_cell {
                        // A plain `<td>` with nothing in it, or a pipe.
                        let pipe = std::mem::take(&mut table.gap_pipe);
                        self.cell_start(1, 1);
                        if pipe {
                            self.write_str("\\|");
                        }
                    } else if table.rowless {
                        table.after_cell = true;
                    }
                    self.cell_close();
                }
                ROW_CLOSE => {
                    // What follows is no cell of this row.
                    self.cell_close();
                    if let Some(table) = self.tables.shaped.as_mut() {
                        table.after_cell = false;
                        table.next_cell = false;
                        table.gap_pipe = false;
                    }
                }
                // A quote or a rule, or one list item too many: not a row
                // of a table.
                TABLE_BLOCK if !table.replaying => self.table_leave(),
                TABLE_ITEM => {
                    table.row.items = table.row.items.saturating_add(1);
                    if table.row.items > ITEMS_MAX && !table.replaying {
                        self.table_leave();
                    }
                }
                _ => {}
            }
            return;
        }

        match marker {
            TABLE_CLOSE => {
                self.row_done(false);
                if self.tables.shaped.is_some() {
                    self.table_close();
                } else {
                    self.tables.plain_depth = self.tables.plain_depth.saturating_sub(1);
                }
            }
            CELL_CLOSE => {
                let row = &mut table.row;
                if !row.in_cell {
                    // No start marker: a plain `<td>`. It started after the
                    // pipe of the cell before it.
                    let at = row
                        .plain_from
                        .unwrap_or(table.held.len())
                        .min(table.held.len());
                    let cell = table.held.get(at..).unwrap_or_default();
                    row.text |= cell.iter().any(|&b| !is_ascii_whitespace(b));
                    row.cell_bytes = cell.len();
                    row.columns += 1;
                    row.td += 1;
                }
                row.in_cell = false;
                row.cell_max = row.cell_max.max(row.cell_bytes);
                row.cell_bytes = 0;
                row.after_cell = true;
                row.plain_from = None;
                table.held.push(CELL_CLOSE);
            }
            ROW_CLOSE => {
                let row = &mut table.row;
                row.cell_max = row.cell_max.max(row.cell_bytes);
                row.cell_bytes = 0;
                row.in_cell = false;
                row.after_cell = false;
                row.plain_from = None;
                table.held.push(ROW_CLOSE);
            }
            TABLE_BLOCK => {
                table.row.block = true;
                table.held.push(TABLE_BLOCK);
            }
            TABLE_ITEM => {
                table.row.items = table.row.items.saturating_add(1);
                table.held.push(TABLE_ITEM);
            }
            TABLE_DATA => table.data_element = true,
            TABLE_HEAD => {
                table.data_element = true;
                table.thead |= !table.candidate && table.row.columns == 0;
            }
            // A marker this version does not write.
            _ => {}
        }
    }

    /// The end of the pipe table that is being written.
    fn table_close(&mut self) {
        self.row_end();
        if self.tables.shaped.as_ref().is_some_and(|table| table.stray) {
            // Text between the last row and the end of the table has a line
            // of its own there too.
            self.end_line();
        }
        if let Some(table) = self.tables.shaped.take() {
            self.table_spare(table.held);
        }
        if self.tables.plain_depth != 0 {
            // The pipe table sat in a cell of a layout table, whose own
            // pipes follow. An empty line keeps them from reading as one
            // more row of it.
            self.out.push('\n');
        }
    }

    /// Text between two markers, inside a table.
    fn table_content(&mut self, content: &[u8]) {
        let Some(table) = self.tables.shaped.as_mut() else {
            // The old way: the text is sifted like any other.
            self.plain_text(content);
            return;
        };

        if !table.writing {
            if table.held.len() + content.len() > HEAD_MAX {
                self.table_plain();
                self.plain_text(content);
                return;
            }
            let row = &mut table.row;
            if row.after_cell {
                // The first bytes after a cell: its pipe, then whatever the
                // next cell holds.
                row.after_cell = false;
                let pipe = usize::from(content.first() == Some(&b'|'));
                row.plain_from = Some(table.held.len() + pipe);
            }
            // One look at the bytes for all there is to know of them.
            let mut seen = 0u8;
            for &b in content {
                seen |= HELD_CLASS[b as usize];
            }
            row.block |= seen & HELD_HEADING != 0;
            row.code |= seen & HELD_CODE != 0;
            if seen & (HELD_CODE | HELD_CODE_END) != 0 {
                let last = content
                    .iter()
                    .rfind(|&&b| b == CODE_BLOCK_OPEN || b == CODE_BLOCK_CLOSE);
                self.tables.held_code = last == Some(&CODE_BLOCK_OPEN);
                self.code_id = self.ends.code();
            }
            if row.in_cell {
                row.cell_bytes += content.len();
                row.text |= seen & HELD_TEXT != 0;
            }
            table.held.extend_from_slice(content);
            return;
        }

        let mut content = content;
        if !table.in_cell {
            if table.after_cell {
                // The pipe the cell before wrote after itself.
                table.after_cell = false;
                let rowless = std::mem::take(&mut table.rowless);
                if content.first() == Some(&b'|') {
                    table.next_cell = !rowless;
                    content = content.get(1..).unwrap_or_default();
                }
            }
            if !table.gap_pipe && !table.stray {
                // Between cells and rows the rewriter writes pipes and
                // newlines, which the pipe table writes itself. A pipe alone
                // is the next row's own if that row starts next, and text
                // otherwise, so it waits for what comes next.
                let gap = |b: &u8| {
                    is_ascii_whitespace(*b) || *b == HEADING || *b == HEADING_CLOSE
                };
                let Some(first) = content.iter().position(|b| !gap(b)) else {
                    return;
                };
                if content.get(first..) == Some(b"|".as_slice()) {
                    table.gap_pipe = true;
                    return;
                }
            }
            if table.next_cell {
                // Text after a cell's pipe with no start marker: a plain
                // `<td>`.
                let pipe = std::mem::take(&mut table.gap_pipe);
                self.cell_start(1, 1);
                if pipe {
                    self.write_str("\\|");
                }
            } else {
                // Text the page put outside every cell, a caption say: it
                // gets lines of its own.
                if !table.stray {
                    table.stray = true;
                    let pipe = table.gap_pipe;
                    if table.row_started {
                        // The row is cut here. Later cells start a new one.
                        self.row_end();
                    } else {
                        self.end_line();
                    }
                    if let Some(table) = self.tables.shaped.as_mut() {
                        table.gap_pipe = pipe;
                    }
                }
                // The pipe the next row starts with comes just ahead of its
                // marker. It is that row's, not this text's, so a pipe at
                // the end waits for what comes next.
                self.stray_pipe();
                let text = content.strip_suffix(b"|");
                self.plain_text(text.unwrap_or(content));
                if let Some(table) = self.tables.shaped.as_mut() {
                    table.gap_pipe = text.is_some();
                }
                return;
            }
        }

        let Some(table) = self.tables.shaped.as_mut() else {
            return;
        };
        // The bytes of the open cell.
        let room = CELL_MAX.saturating_sub(table.row.cell_bytes);
        if content.len() > room && !table.replaying {
            // Longer than a cell: a page section. The table ends at this
            // byte, at the same one however the input was cut.
            let (fits, rest) = content.split_at(room);
            if std::mem::take(&mut table.pipe_owed) {
                self.write_str("\\|");
            }
            self.cell_text(fits);
            self.table_leave();
            self.plain_text(rest);
            return;
        }
        table.row.cell_bytes += content.len();
        if std::mem::take(&mut table.pipe_owed) {
            // More text follows the pipe that was held back: it is text.
            self.write_str("\\|");
        }
        // A pipe at the very end may be the next row's own, written just
        // ahead of that row's marker inside a cell the page never closed.
        // It waits for what comes next.
        let (body, pipe) = match content.split_last() {
            Some((&b'|', body)) => (body, true),
            _ => (content, false),
        };
        self.cell_text(body);
        if pipe {
            if let Some(table) = self.tables.shaped.as_mut() {
                table.pipe_owed = true;
            }
        }
    }

    /// Write the pipe held back from text between rows: it was text.
    fn stray_pipe(&mut self) {
        let Some(table) = self.tables.shaped.as_mut() else {
            return;
        };
        if table.stray && std::mem::take(&mut table.gap_pipe) {
            self.plain_text(b"|");
        }
    }

    /// Text in a table written the old way, or outside the cells of a pipe
    /// table.
    fn plain_text(&mut self, content: &[u8]) {
        let left = self.text(content);
        debug_assert_eq!(left, 0);
    }

    /// Text of a pipe table cell: sifted onto the cell's line, each pipe
    /// escaped.
    fn cell_text(&mut self, content: &[u8]) {
        let mut rest = content;
        while let Some(at) = rest.iter().position(|&b| b == b'|') {
            let (text, tail) = rest.split_at(at);
            self.plain_text(text);
            self.break_carry();
            self.write_str("\\|");
            rest = tail.get(1..).unwrap_or_default();
        }
        self.plain_text(rest);
    }
}
