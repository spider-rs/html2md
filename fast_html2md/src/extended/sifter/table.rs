//! Tables in the sift.
//!
//! The rewriter writes a marker for each `<table>`, `<tr>` and cell and the
//! same pipes and newlines it always wrote. This module reads the markers and
//! decides, once per table, which of two things the table is:
//!
//! - a data table, written as a pipe table: one line per row, a delimiter row
//!   under the header row, a pipe inside a cell escaped, and an empty cell for
//!   every column a `colspan` or `rowspan` covers;
//! - anything else, written from the same bytes the way the sift wrote every
//!   table before it knew about them, markers dropped.
//!
//! The decision is made when the second row starts, from the first row alone,
//! so a table of any length is written as it arrives. Until then the table's
//! bytes are held, at most [`HEAD_MAX`] of them. Nothing is read twice after
//! that, and a table inside a table costs its own bytes once.
//!
//! The header row: a pipe table has to have one, and HTML tables often have
//! none. The first row is the header when the page says so, with a `<thead>`
//! around it or with `<th>` for every cell. Otherwise the header row is
//! written empty and every row of the page stays a data row. A first row of
//! `<td>` may be column names or may be the first record, and a row of data
//! read as column names pairs every later value with the wrong name.
//!
//! What makes a data table is in [`Table::is_data`]. It follows the test
//! browsers use to tell a data table from a layout table for a screen reader,
//! as far as that test can be made without CSS.

use super::{is_ascii_whitespace, SiftSink, LINE_FEED};
use crate::{
    is_table_marker, table_hint, CELL_CLOSE, CELL_OPEN, CELL_PARAMS, CODE_BLOCK_OPEN, HEADING,
    ROW_OPEN, TABLE_BLOCK, TABLE_CLOSE, TABLE_DATA, TABLE_HEAD, TABLE_OPEN,
};

/// Most bytes of a table held while its first row is read. A first row that
/// is longer is not a row of a data table.
const HEAD_MAX: usize = 64 * 1024;

/// Most columns a pipe table is written with, as before.
const COLUMNS_MAX: usize = 256;

/// Most bytes one cell of a pipe table holds. A cell that is longer is page
/// layout, and the rest of the table is written the old way.
const CELL_MAX: usize = 16 * 1024;

/// The tables that are open.
#[derive(Default)]
pub(super) struct Tables {
    /// Open tables that are written the old way.
    plain_depth: u32,
    /// The innermost open table that is still being read or is a pipe table.
    shaped: Option<Box<Table>>,
    /// The marker whose bytes are still arriving: `TABLE_OPEN` or `CELL_OPEN`.
    pending: u8,
    params: [u8; CELL_PARAMS],
    params_len: usize,
}

impl Tables {
    /// True while any table is open or a marker is half read.
    #[inline]
    pub(super) fn active(&self) -> bool {
        self.shaped.is_some() || self.plain_depth != 0 || self.pending != 0
    }
}

/// What is known of the table being read.
struct Table {
    /// True once the table is known to be a data table.
    data: bool,
    hint: u8,

    // The first row, while it is read.
    /// The table's bytes so far, markers included.
    head: Vec<u8>,
    /// True inside a cell of the held bytes.
    head_in_cell: bool,
    /// Columns of the first row that has a cell.
    columns: usize,
    th: u32,
    td: u32,
    /// A `<th>` of the first row spans columns or rows.
    th_spans: bool,
    /// The first row holds a list item, a quote, a rule, a heading or a
    /// `<pre>`.
    block: bool,
    /// A `<thead>`, `<caption>`, `<col>` or the like came before the second
    /// row.
    data_element: bool,
    /// A `<thead>` came before the first row.
    thead: bool,
    /// A cell of the first row holds text.
    text: bool,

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
    /// Input bytes the open cell has taken.
    cell_bytes: usize,
    /// True while text outside every cell is being written.
    stray: bool,
    colspan: usize,
    rowspan: u16,
    /// Rows each column is still covered for by a cell above.
    covered: Vec<u16>,
    /// Tables open inside the open cell.
    nested: u32,
    /// Cells open in those tables.
    nested_cells: u32,
}

impl Table {
    fn new(hint: u8) -> Box<Self> {
        Box::new(Table {
            data: false,
            hint,
            head: Vec::new(),
            head_in_cell: false,
            columns: 0,
            th: 0,
            td: 0,
            th_spans: false,
            block: false,
            data_element: false,
            thead: false,
            text: false,
            column: 0,
            row_started: false,
            delimiter_due: true,
            empty_header: 0,
            in_cell: false,
            cell_bytes: 0,
            stray: false,
            colspan: 1,
            rowspan: 1,
            covered: Vec::new(),
            nested: 0,
            nested_cells: 0,
        })
    }

    /// Is the table whose first row was just read a data table? `more_rows`
    /// is false when the table ended after that row.
    fn is_data(&self, more_rows: bool) -> bool {
        if self.columns == 0 || self.columns > COLUMNS_MAX {
            return false;
        }
        // A first row of plain header cells is a header row, whatever else
        // the table holds. This is the one case that got a delimiter row
        // before, and it keeps it.
        if self.td == 0 && self.th != 0 && !self.th_spans {
            return true;
        }
        // One row, one column, a first row that holds blocks or no text at
        // all: page layout, or a table no delimiter row would help.
        if !more_rows
            || self.hint == table_hint::PRESENTATION
            || self.block
            || self.columns < 2
            || !self.text
        {
            return false;
        }
        // What only a data table has.
        if self.th != 0 || self.data_element || self.hint == table_hint::DATA {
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

impl SiftSink {
    /// Sift input that starts at a table marker or inside a table. Returns
    /// the bytes consumed: everything up to the point where no table is open
    /// and the next byte is not a table marker.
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
        if let Some(table) = self.tables.shaped.as_deref_mut() {
            table.nested = 0;
            table.nested_cells = 0;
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
        } else {
            self.cell_open(params);
        }
        ind
    }

    fn table_open(&mut self, hint: u8) {
        match self.tables.shaped.as_deref() {
            // A table inside the first row: the outer one is page layout.
            Some(table) if !table.data => self.table_plain(),
            // A table inside a cell of a pipe table is that cell's text.
            Some(table) if table.in_cell => {
                if let Some(table) = self.tables.shaped.as_deref_mut() {
                    table.nested = table.nested.saturating_add(1);
                }
                self.cell_gap();
                return;
            }
            // A table after a pipe table the page never closed.
            Some(_) => self.table_end(),
            None => {}
        }
        self.tables.shaped = Some(Table::new(hint));
    }

    fn cell_open(&mut self, params: [u8; CELL_PARAMS]) {
        let is_th = params[0] & 1 == 1;
        let colspan = param(params[1]).max(1) as usize;
        let rowspan = (param(params[2]) | (param(params[3]) << 6)).max(1);

        let Some(table) = self.tables.shaped.as_deref_mut() else {
            // In a table written the old way, or in none: nothing to do.
            return;
        };

        if !table.data {
            table.head.push(CELL_OPEN);
            table.head.extend_from_slice(&params);
            table.head_in_cell = true;
            table.columns += colspan;
            if is_th {
                table.th += 1;
                table.th_spans |= colspan != 1 || rowspan != 1;
            } else {
                table.td += 1;
            }
            return;
        }

        if table.nested != 0 {
            table.nested_cells = table.nested_cells.saturating_add(1);
            self.cell_gap();
            return;
        }

        // A cell the page never closed ends where the next one starts.
        self.cell_close();
        if !self.tables.shaped.as_deref().is_some_and(|t| t.row_started) {
            self.end_line();
            let columns = self
                .tables
                .shaped
                .as_deref_mut()
                .map_or(0, |t| std::mem::take(&mut t.empty_header));
            if columns != 0 {
                // No row of the page is marked as the header: an empty one,
                // then the delimiter row, then the page's rows as data.
                self.out.push('|');
                for _ in 0..columns {
                    self.out.push_str(" |");
                }
                self.out.push_str("\n|");
                for _ in 0..columns {
                    self.out.push_str("---|");
                }
                self.out.push('\n');
            }
            self.write_str("|");
        }
        let Some(table) = self.tables.shaped.as_deref_mut() else {
            return;
        };
        table.row_started = true;
        table.stray = false;
        // Columns a cell above still covers come first, each an empty cell.
        let mut skipped = 0usize;
        while table.covered.get(table.column).is_some_and(|&rows| rows != 0) {
            if let Some(rows) = table.covered.get_mut(table.column) {
                *rows -= 1;
            }
            table.column += 1;
            skipped += 1;
        }
        table.in_cell = true;
        table.colspan = colspan;
        table.rowspan = rowspan.min(u32::from(u16::MAX)) as u16;
        table.cell_bytes = 0;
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
        let Some(table) = self.tables.shaped.as_deref_mut() else {
            return;
        };
        if !table.data || !table.in_cell {
            return;
        }
        table.in_cell = false;
        table.nested = 0;
        table.nested_cells = 0;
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

    /// End the current row of the pipe table.
    fn row_end(&mut self) {
        self.cell_close();
        let Some(table) = self.tables.shaped.as_deref_mut() else {
            return;
        };
        if !table.data {
            return;
        }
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

    /// End the pipe table.
    fn table_end(&mut self) {
        self.row_end();
        self.tables.shaped = None;
    }

    /// The table being read is not a data table. Write what was held of it
    /// the old way and leave the rest to the plain path.
    fn table_plain(&mut self) {
        let Some(table) = self.tables.shaped.take() else {
            return;
        };
        self.tables.plain_depth = self.tables.plain_depth.saturating_add(1);
        self.table_replay(&table.head);
    }

    /// Run held bytes again now that the table's kind is known.
    fn table_replay(&mut self, held: &[u8]) {
        let mut rest = held;
        while !rest.is_empty() {
            let used = self.table_run(rest);
            // Held bytes that follow the end of every table cannot be:
            // they were held because a table was open. Still, never loop.
            if used == 0 {
                let _ = self.text(rest);
                break;
            }
            rest = rest.get(used..).unwrap_or_default();
        }
    }

    /// Decide what the table being read is, at the start of its second row
    /// (`more_rows`) or at its end.
    fn table_decide(&mut self, more_rows: bool) {
        let Some(table) = self.tables.shaped.as_deref_mut() else {
            return;
        };
        if table.data {
            return;
        }
        if !table.is_data(more_rows) {
            self.table_plain();
            return;
        }
        table.data = true;
        table.column = 0;
        // The first row is the header when the page marks it as one.
        // Otherwise the header is a row of empty cells.
        let header = table.thead || (table.td == 0 && table.th != 0);
        let columns = table.columns.clamp(1, COLUMNS_MAX);
        let held = std::mem::take(&mut table.head);
        if !header {
            table.delimiter_due = false;
            table.empty_header = columns;
        }
        self.table_replay(&held);
    }

    /// One marker that takes no bytes after it.
    fn table_marker(&mut self, marker: u8) {
        let Some(table) = self.tables.shaped.as_deref_mut() else {
            // Only the end of a table matters to the plain path.
            if marker == TABLE_CLOSE {
                self.tables.plain_depth = self.tables.plain_depth.saturating_sub(1);
            }
            return;
        };

        if !table.data {
            match marker {
                TABLE_CLOSE => {
                    self.table_decide(false);
                    if self.tables.shaped.is_some() {
                        self.table_end();
                    } else {
                        self.tables.plain_depth = self.tables.plain_depth.saturating_sub(1);
                    }
                }
                ROW_OPEN if table.columns != 0 => {
                    // The second row: the first is whole.
                    self.table_decide(true);
                    self.table_marker(ROW_OPEN);
                }
                TABLE_BLOCK => table.block = true,
                TABLE_DATA => table.data_element = true,
                TABLE_HEAD => {
                    table.data_element = true;
                    table.thead |= table.columns == 0;
                }
                _ => {
                    if marker == CELL_CLOSE {
                        table.head_in_cell = false;
                    }
                    table.head.push(marker);
                }
            }
            return;
        }

        table.stray = false;

        if table.nested != 0 {
            // Inside a table that is itself inside a cell.
            match marker {
                TABLE_CLOSE => {
                    table.nested -= 1;
                    if table.nested == 0 {
                        table.nested_cells = 0;
                    }
                }
                CELL_CLOSE => table.nested_cells = table.nested_cells.saturating_sub(1),
                _ => {}
            }
            self.cell_gap();
            return;
        }

        match marker {
            TABLE_CLOSE => self.table_end(),
            ROW_OPEN => self.row_end(),
            CELL_CLOSE => self.cell_close(),
            _ => {}
        }
    }

    /// Text between two markers, inside a table.
    fn table_content(&mut self, content: &[u8]) {
        let Some(table) = self.tables.shaped.as_deref_mut() else {
            // The old way: the text is sifted like any other.
            self.plain_text(content);
            return;
        };

        if !table.data {
            if table.head.len() + content.len() > HEAD_MAX {
                self.table_plain();
                self.plain_text(content);
                return;
            }
            for &b in content {
                if b == HEADING || b == CODE_BLOCK_OPEN {
                    table.block = true;
                } else if table.head_in_cell && !is_ascii_whitespace(b) {
                    table.text = true;
                }
            }
            table.head.extend_from_slice(content);
            return;
        }

        if table.in_cell {
            if table.nested != 0 && table.nested_cells == 0 {
                // The pipes and newlines of the table inside this cell.
                self.cell_gap();
                return;
            }
            let room = CELL_MAX.saturating_sub(table.cell_bytes);
            if content.len() > room {
                // Page layout after all. Close the table at the same input
                // byte however the input was cut, and write the rest the
                // old way.
                let (fits, rest) = content.split_at(room);
                self.cell_text(fits);
                self.table_end();
                self.tables.plain_depth = self.tables.plain_depth.saturating_add(1);
                self.plain_text(rest);
                return;
            }
            table.cell_bytes += content.len();
            self.cell_text(content);
            return;
        }

        if table.stray {
            self.plain_text(content);
            return;
        }

        // Between cells the rewriter writes pipes and newlines, which the
        // pipe table writes itself. Anything else is text the page put
        // outside every cell, a caption say: it gets lines of its own.
        if content
            .iter()
            .all(|&b| is_ascii_whitespace(b) || b == b'|' || b == HEADING)
        {
            return;
        }
        table.stray = true;
        let row_open = table.row_started;
        if row_open {
            self.row_end();
            // The row was cut, not finished: its delimiter row, if it was
            // due, is written. Later cells start a new row.
        } else {
            self.end_line();
        }
        self.plain_text(content);
    }

    /// Text in a table written the old way, or outside the cells of a pipe
    /// table.
    fn plain_text(&mut self, content: &[u8]) {
        let used = self.text(content);
        debug_assert_eq!(used, content.len());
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

    /// Structure of a table inside a cell: one space between its cells.
    fn cell_gap(&mut self) {
        if self.cell {
            self.whitespace(LINE_FEED);
        }
    }
}
