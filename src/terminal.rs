//! A small terminal emulator for the integrated terminal panel.
//!
//! The PTY side lives in `workspace::terminal_panel`; this module only turns
//! bytes into a grid of styled cells. It covers what interactive shells and
//! build tools actually emit: cursor movement, erasing, scrolling, the
//! alternate screen, and SGR colors. Mouse reporting and bracketed paste are
//! ignored, so a full-screen TUI can still draw, but the app cannot respond to
//! its pointer or paste protocols yet.

use std::collections::VecDeque;

use unicode_width::UnicodeWidthChar;

/// How many scrolled-off rows the terminal keeps.
pub const SCROLLBACK_LIMIT: usize = 1_000;

/// A terminal color. `Indexed` uses the xterm palette: 0-15 are the named
/// colors, 16-231 the 6x6x6 cube, and 232-255 the grayscale ramp.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// The attributes of one cell's text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub reverse: bool,
}

/// One character cell. `width` is 0 for the second half of a double-width
/// character, so rendering can skip it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub style: Style,
    pub width: u8,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            style: Style::default(),
            width: 1,
        }
    }
}

struct SavedScreen {
    grid: Vec<Vec<Cell>>,
    scrollback: VecDeque<Vec<Cell>>,
    cursor_row: usize,
    cursor_col: usize,
    style: Style,
}

/// A grid of styled cells plus the parser state that fills it.
pub struct Terminal {
    cols: usize,
    rows: usize,
    grid: Vec<Vec<Cell>>,
    scrollback: VecDeque<Vec<Cell>>,
    cursor_row: usize,
    cursor_col: usize,
    saved_cursor: Option<(usize, usize, Style)>,
    style: Style,
    parser: vte::Parser,
    scroll_top: usize,
    scroll_bottom: usize,
    /// A character was written in the last column; the next printable one wraps.
    wrap_next: bool,
    cursor_visible: bool,
    /// How far the view is scrolled back from the live screen, in rows.
    view_offset: usize,
    alt_screen: Option<SavedScreen>,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            cols,
            rows,
            grid: blank_grid(cols, rows),
            scrollback: VecDeque::new(),
            cursor_row: 0,
            cursor_col: 0,
            saved_cursor: None,
            style: Style::default(),
            parser: vte::Parser::new(),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            wrap_next: false,
            cursor_visible: true,
            view_offset: 0,
            alt_screen: None,
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn on_alt_screen(&self) -> bool {
        self.alt_screen.is_some()
    }

    /// Feeds raw PTY output through the ANSI parser.
    pub fn feed(&mut self, bytes: &[u8]) {
        // `advance` borrows the parser mutably and calls back into `self`,
        // so move the parser out for the duration of the call.
        let mut parser = std::mem::take(&mut self.parser);
        parser.advance(self, bytes);
        self.parser = parser;
    }

    /// The rows currently on screen, oldest first. When scrolled back this
    /// starts inside the scrollback.
    pub fn visible_lines(&self) -> Vec<&[Cell]> {
        let offset = self.view_offset.min(self.scrollback.len());
        let total = self.scrollback.len() + self.rows;
        let end = total - offset;
        let start = end.saturating_sub(self.rows);
        let mut lines = Vec::with_capacity(self.rows);
        for index in start..end {
            if index < self.scrollback.len() {
                lines.push(self.scrollback[index].as_slice());
            } else {
                lines.push(self.grid[index - self.scrollback.len()].as_slice());
            }
        }
        lines
    }

    /// Where the cursor is on the visible screen, if it should be drawn.
    pub fn cursor_position(&self) -> Option<(usize, usize)> {
        if self.view_offset > 0 || !self.cursor_visible || self.cursor_row >= self.rows {
            return None;
        }
        Some((
            self.cursor_row,
            self.cursor_col.min(self.cols.saturating_sub(1)),
        ))
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.view_offset = (self.view_offset + lines).min(self.scrollback.len());
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.view_offset = self.view_offset.saturating_sub(lines);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.view_offset = 0;
    }

    pub fn view_offset(&self) -> usize {
        self.view_offset
    }

    /// Clears the screen, scrollback, and attributes.
    pub fn clear(&mut self) {
        self.grid = blank_grid(self.cols, self.rows);
        self.scrollback.clear();
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.saved_cursor = None;
        self.style = Style::default();
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.wrap_next = false;
        self.cursor_visible = true;
        self.view_offset = 0;
    }

    /// Resizes the grid, keeping the bottom of the screen visible.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }

        // Shrinking drops rows off the top into the scrollback, like a real
        // terminal. Growing adds blank rows below the cursor.
        let mut grid = std::mem::take(&mut self.grid);
        if rows < grid.len() {
            let removed = grid.len() - rows;
            for row in grid.drain(..removed) {
                if self.alt_screen.is_none() {
                    push_scrollback(&mut self.scrollback, row);
                }
            }
        } else {
            grid.resize_with(rows, || vec![Cell::default(); self.cols]);
        }
        for row in &mut grid {
            row.resize(cols, Cell::default());
            if row.last().is_some_and(|cell| cell.width == 0)
                && let Some(last) = row.last_mut()
            {
                *last = Cell::default();
            }
        }
        self.grid = grid;
        self.cols = cols;
        self.rows = rows;
        self.cursor_row = self.cursor_row.min(rows - 1);
        self.cursor_col = self.cursor_col.min(cols - 1);
        self.scroll_top = self.scroll_top.min(rows - 1);
        self.scroll_bottom = rows - 1;
        self.wrap_next = false;
        self.view_offset = self.view_offset.min(self.scrollback.len());
    }

    fn blank_row(&self) -> Vec<Cell> {
        vec![Cell::default(); self.cols]
    }

    fn linefeed(&mut self) {
        self.wrap_next = false;
        if self.cursor_row == self.scroll_bottom {
            self.scroll_region_up(1);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.wrap_next = false;
        if self.cursor_row == self.scroll_top {
            self.scroll_region_down(1);
        } else {
            self.cursor_row = self.cursor_row.saturating_sub(1);
        }
    }

    fn scroll_region_up(&mut self, count: usize) {
        for _ in 0..count {
            let removed = self.grid.remove(self.scroll_top);
            self.grid.insert(self.scroll_bottom, self.blank_row());
            if self.alt_screen.is_none() && self.scroll_top == 0 {
                push_scrollback(&mut self.scrollback, removed);
                if self.view_offset > 0 {
                    self.view_offset = (self.view_offset + 1).min(self.scrollback.len());
                }
            }
        }
    }

    fn scroll_region_down(&mut self, count: usize) {
        for _ in 0..count {
            self.grid.remove(self.scroll_bottom);
            self.grid.insert(self.scroll_top, self.blank_row());
        }
    }

    fn erase_cells(&mut self, row: usize, start: usize, end: usize) {
        let width = self.cols;
        let Some(line) = self.grid.get_mut(row) else {
            return;
        };
        let end = end.min(width);
        for cell in &mut line[start.min(width)..end] {
            *cell = Cell::default();
        }
    }

    fn erase_display(&mut self, mode: u16) {
        match mode {
            0 => {
                self.erase_cells(self.cursor_row, self.cursor_col, self.cols);
                for row in self.cursor_row + 1..self.rows {
                    self.erase_cells(row, 0, self.cols);
                }
            }
            1 => {
                for row in 0..self.cursor_row {
                    self.erase_cells(row, 0, self.cols);
                }
                self.erase_cells(self.cursor_row, 0, self.cursor_col + 1);
            }
            2 => {
                for row in 0..self.rows {
                    self.erase_cells(row, 0, self.cols);
                }
            }
            3 => self.scrollback.clear(),
            _ => {}
        }
        self.wrap_next = false;
    }

    fn erase_line(&mut self, mode: u16) {
        match mode {
            0 => self.erase_cells(self.cursor_row, self.cursor_col, self.cols),
            1 => self.erase_cells(self.cursor_row, 0, self.cursor_col + 1),
            2 => self.erase_cells(self.cursor_row, 0, self.cols),
            _ => {}
        }
        self.wrap_next = false;
    }

    fn insert_chars(&mut self, count: usize) {
        let col = self.cursor_col;
        let cols = self.cols;
        if let Some(line) = self.grid.get_mut(self.cursor_row) {
            let count = count.min(cols - col);
            line.splice(col..col, std::iter::repeat_n(Cell::default(), count));
            line.truncate(cols);
        }
    }

    fn delete_chars(&mut self, count: usize) {
        let col = self.cursor_col;
        let cols = self.cols;
        if let Some(line) = self.grid.get_mut(self.cursor_row) {
            let end = (col + count).min(cols);
            line.drain(col..end);
            line.resize(cols, Cell::default());
        }
    }

    fn insert_lines(&mut self, count: usize) {
        if self.cursor_row < self.scroll_top || self.cursor_row > self.scroll_bottom {
            return;
        }
        for _ in 0..count {
            self.grid.remove(self.scroll_bottom);
            self.grid.insert(self.cursor_row, self.blank_row());
        }
    }

    fn delete_lines(&mut self, count: usize) {
        if self.cursor_row < self.scroll_top || self.cursor_row > self.scroll_bottom {
            return;
        }
        for _ in 0..count {
            self.grid.remove(self.cursor_row);
            self.grid.insert(self.scroll_bottom, self.blank_row());
        }
    }

    fn save_cursor(&mut self) {
        self.saved_cursor = Some((self.cursor_row, self.cursor_col, self.style));
    }

    fn restore_cursor(&mut self) {
        if let Some((row, col, style)) = self.saved_cursor {
            self.cursor_row = row.min(self.rows - 1);
            self.cursor_col = col.min(self.cols - 1);
            self.style = style;
            self.wrap_next = false;
        }
    }

    fn enter_alt_screen(&mut self) {
        if self.alt_screen.is_some() {
            return;
        }
        self.saved_cursor = Some((self.cursor_row, self.cursor_col, self.style));
        self.alt_screen = Some(SavedScreen {
            grid: std::mem::replace(&mut self.grid, blank_grid(self.cols, self.rows)),
            scrollback: std::mem::take(&mut self.scrollback),
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
            style: self.style,
        });
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.wrap_next = false;
        self.view_offset = 0;
    }

    fn leave_alt_screen(&mut self) {
        let Some(saved) = self.alt_screen.take() else {
            return;
        };
        self.grid = saved.grid;
        self.scrollback = saved.scrollback;
        self.cursor_row = saved.cursor_row.min(self.rows - 1);
        self.cursor_col = saved.cursor_col.min(self.cols - 1);
        self.style = saved.style;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.wrap_next = false;
        self.view_offset = 0;
    }

    fn set_scroll_region(&mut self, top: usize, bottom: usize) {
        let top = top.min(self.rows - 1);
        let bottom = bottom.min(self.rows - 1);
        if top < bottom {
            self.scroll_top = top;
            self.scroll_bottom = bottom;
        } else {
            self.scroll_top = 0;
            self.scroll_bottom = self.rows - 1;
        }
        self.cursor_row = self.cursor_row.min(self.rows - 1);
        self.cursor_col = self.cursor_col.min(self.cols - 1);
        self.wrap_next = false;
    }

    fn select_graphic_rendition(&mut self, params: &[u16]) {
        if params.is_empty() {
            self.style = Style::default();
            return;
        }
        let mut index = 0;
        while index < params.len() {
            let param = params[index];
            index += 1;
            match param {
                0 => self.style = Style::default(),
                1 => self.style.bold = true,
                2 => self.style.dim = true,
                3 => self.style.italic = true,
                4 => self.style.underline = true,
                7 => self.style.reverse = true,
                21 | 22 => {
                    self.style.bold = false;
                    self.style.dim = false;
                }
                23 => self.style.italic = false,
                24 => self.style.underline = false,
                27 => self.style.reverse = false,
                30..=37 => self.style.fg = Color::Indexed((param - 30) as u8),
                39 => self.style.fg = Color::Default,
                40..=47 => self.style.bg = Color::Indexed((param - 40) as u8),
                49 => self.style.bg = Color::Default,
                90..=97 => self.style.fg = Color::Indexed((param - 90 + 8) as u8),
                100..=107 => self.style.bg = Color::Indexed((param - 100 + 8) as u8),
                38 | 48 => {
                    let color = match params.get(index) {
                        Some(5) => {
                            index += 1;
                            let value = params.get(index).copied().unwrap_or(0);
                            index += 1;
                            Color::Indexed(value.min(255) as u8)
                        }
                        Some(2) => {
                            index += 1;
                            let red = params.get(index).copied().unwrap_or(0).min(255) as u8;
                            let green = params.get(index + 1).copied().unwrap_or(0).min(255) as u8;
                            let blue = params.get(index + 2).copied().unwrap_or(0).min(255) as u8;
                            index += 3;
                            Color::Rgb(red, green, blue)
                        }
                        _ => Color::Default,
                    };
                    if param == 38 {
                        self.style.fg = color;
                    } else {
                        self.style.bg = color;
                    }
                }
                _ => {}
            }
        }
    }
}

fn blank_grid(cols: usize, rows: usize) -> Vec<Vec<Cell>> {
    vec![vec![Cell::default(); cols]; rows]
}

fn push_scrollback(scrollback: &mut VecDeque<Vec<Cell>>, row: Vec<Cell>) {
    scrollback.push_back(row);
    while scrollback.len() > SCROLLBACK_LIMIT {
        scrollback.pop_front();
    }
}

impl vte::Perform for Terminal {
    fn print(&mut self, c: char) {
        let width = UnicodeWidthChar::width(c).unwrap_or(0);
        if width == 0 {
            // Combining marks have nowhere to go in a single-cell grid.
            return;
        }
        if self.wrap_next || self.cursor_col + width > self.cols {
            self.cursor_col = 0;
            self.linefeed();
        }
        self.wrap_next = false;
        let row = self.cursor_row;
        let col = self.cursor_col;
        if let Some(cell) = self.grid.get_mut(row).and_then(|line| line.get_mut(col)) {
            *cell = Cell {
                ch: c,
                style: self.style,
                width: width as u8,
            };
        }
        if width == 2
            && col + 1 < self.cols
            && let Some(cell) = self
                .grid
                .get_mut(row)
                .and_then(|line| line.get_mut(col + 1))
        {
            *cell = Cell {
                ch: ' ',
                style: self.style,
                width: 0,
            };
        }
        self.cursor_col = col + width;
        if self.cursor_col >= self.cols {
            self.cursor_col = self.cols - 1;
            self.wrap_next = true;
        }
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' | 0x0b | 0x0c => self.linefeed(),
            b'\r' => {
                self.cursor_col = 0;
                self.wrap_next = false;
            }
            b'\x08' => {
                self.wrap_next = false;
                self.cursor_col = self.cursor_col.saturating_sub(1);
            }
            b'\t' => {
                self.wrap_next = false;
                let next = (self.cursor_col / 8 + 1) * 8;
                self.cursor_col = next.min(self.cols - 1);
            }
            _ => {}
        }
    }

    fn csi_dispatch(
        &mut self,
        params: &vte::Params,
        _intermediates: &[u8],
        ignore: bool,
        action: char,
    ) {
        if ignore {
            return;
        }
        let flat: Vec<u16> = params
            .iter()
            .flat_map(|group| group.iter().copied())
            .collect();
        let count =
            |index: usize| flat.get(index).copied().filter(|n| *n != 0).unwrap_or(1) as usize;
        match action {
            'A' => {
                self.cursor_row = self.cursor_row.saturating_sub(count(0));
                self.wrap_next = false;
            }
            'B' => {
                self.cursor_row = (self.cursor_row + count(0)).min(self.rows - 1);
                self.wrap_next = false;
            }
            'C' => {
                self.cursor_col = (self.cursor_col + count(0)).min(self.cols - 1);
                self.wrap_next = false;
            }
            'D' => {
                self.cursor_col = self.cursor_col.saturating_sub(count(0));
                self.wrap_next = false;
            }
            'E' => {
                self.cursor_row = (self.cursor_row + count(0)).min(self.rows - 1);
                self.cursor_col = 0;
                self.wrap_next = false;
            }
            'F' => {
                self.cursor_row = self.cursor_row.saturating_sub(count(0));
                self.cursor_col = 0;
                self.wrap_next = false;
            }
            'G' => {
                self.cursor_col = (count(0) - 1).min(self.cols - 1);
                self.wrap_next = false;
            }
            'd' => {
                self.cursor_row = (count(0) - 1).min(self.rows - 1);
                self.wrap_next = false;
            }
            'H' | 'f' => {
                self.cursor_row = (count(0) - 1).min(self.rows - 1);
                self.cursor_col = (count(1) - 1).min(self.cols - 1);
                self.wrap_next = false;
            }
            'J' => self.erase_display(flat.first().copied().unwrap_or(0)),
            'K' => self.erase_line(flat.first().copied().unwrap_or(0)),
            'L' => self.insert_lines(count(0)),
            'M' => self.delete_lines(count(0)),
            '@' => self.insert_chars(count(0)),
            'P' => self.delete_chars(count(0)),
            'S' => self.scroll_region_up(count(0)),
            'T' => self.scroll_region_down(count(0)),
            'X' => {
                self.erase_cells(self.cursor_row, self.cursor_col, self.cursor_col + count(0));
                self.wrap_next = false;
            }
            'm' => self.select_graphic_rendition(&flat),
            'h' | 'l' => {
                for mode in &flat {
                    match (action, *mode) {
                        ('h', 25) => self.cursor_visible = true,
                        ('l', 25) => self.cursor_visible = false,
                        ('h', 47 | 1047 | 1049) => self.enter_alt_screen(),
                        ('l', 47 | 1047 | 1049) => self.leave_alt_screen(),
                        _ => {}
                    }
                }
            }
            'r' => {
                let top = flat.first().copied().unwrap_or(1).max(1) as usize - 1;
                let bottom = flat.get(1).copied().unwrap_or(self.rows as u16).max(1) as usize - 1;
                self.set_scroll_region(top, bottom);
            }
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, _intermediates: &[u8], _ignore: bool, byte: u8) {
        match byte {
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => self.linefeed(),
            b'E' => {
                self.linefeed();
                self.cursor_col = 0;
            }
            b'M' => self.reverse_index(),
            b'c' => self.clear(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(terminal: &Terminal) -> Vec<String> {
        terminal
            .visible_lines()
            .iter()
            .map(|line| {
                line.iter()
                    .filter(|cell| cell.width > 0)
                    .map(|cell| cell.ch)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    fn cell(terminal: &Terminal, row: usize, col: usize) -> Cell {
        terminal.visible_lines()[row][col]
    }

    #[test]
    fn prints_text_and_wraps_at_the_edge() {
        let mut terminal = Terminal::new(5, 3);
        terminal.feed(b"hello");
        assert_eq!(screen(&terminal), ["hello", "", ""]);
        terminal.feed(b"!");
        assert_eq!(screen(&terminal), ["hello", "!", ""]);
        terminal.feed(b"\r\n");
        assert_eq!(terminal.cursor_position(), Some((2, 0)));
    }

    #[test]
    fn handles_newlines_and_backspace() {
        let mut terminal = Terminal::new(10, 3);
        terminal.feed(b"abc\r\nxy");
        assert_eq!(screen(&terminal), ["abc", "xy", ""]);
        terminal.feed(b"\x08z");
        assert_eq!(screen(&terminal), ["abc", "xz", ""]);
        terminal.feed(b"\tQ");
        assert_eq!(screen(&terminal)[1], "xz      Q");
    }

    #[test]
    fn parses_sgr_colors_and_attributes() {
        let mut terminal = Terminal::new(20, 2);
        terminal.feed(b"\x1b[31mred\x1b[0m \x1b[1;4mhi\x1b[0m");
        assert_eq!(cell(&terminal, 0, 0).style.fg, Color::Indexed(1));
        assert_eq!(cell(&terminal, 0, 4).style.fg, Color::Default);
        assert!(cell(&terminal, 0, 5).style.bold);
        assert!(cell(&terminal, 0, 5).style.underline);
        terminal.feed(b"\x1b[38;5;196mX\x1b[48;2;1;2;3mY");
        assert_eq!(cell(&terminal, 0, 6).style.fg, Color::Indexed(196));
        assert_eq!(cell(&terminal, 0, 7).style.bg, Color::Rgb(1, 2, 3));
    }

    #[test]
    fn moves_the_cursor_and_erases() {
        let mut terminal = Terminal::new(8, 3);
        terminal.feed(b"abcdefgh\x1b[1;3H\x1b[K");
        assert_eq!(screen(&terminal), ["ab", "", ""]);
        terminal.feed(b"\x1b[2J");
        assert_eq!(screen(&terminal), ["", "", ""]);
        terminal.feed(b"\x1b[3;4Hx");
        assert_eq!(screen(&terminal), ["", "", "   x"]);
    }

    #[test]
    fn scrolls_into_the_scrollback() {
        let mut terminal = Terminal::new(5, 2);
        terminal.feed(b"one\r\ntwo\r\nthree");
        assert_eq!(screen(&terminal), ["two", "three"]);
        terminal.scroll_up(1);
        assert_eq!(screen(&terminal), ["one", "two"]);
        assert_eq!(terminal.cursor_position(), None);
        terminal.scroll_to_bottom();
        assert_eq!(screen(&terminal), ["two", "three"]);
    }

    #[test]
    fn restores_the_screen_after_alt_screen() {
        let mut terminal = Terminal::new(10, 2);
        terminal.feed(b"shell");
        terminal.feed(b"\x1b[?1049h\x1b[2Jfull");
        assert!(terminal.on_alt_screen());
        assert_eq!(screen(&terminal), ["full", ""]);
        terminal.feed(b"\x1b[?1049l");
        assert!(!terminal.on_alt_screen());
        assert_eq!(screen(&terminal), ["shell", ""]);
    }

    #[test]
    fn resize_keeps_content_and_fills_new_cells() {
        let mut terminal = Terminal::new(4, 2);
        terminal.feed(b"abcd\r\nef");
        terminal.resize(6, 3);
        assert_eq!(screen(&terminal), ["abcd", "ef", ""]);
        terminal.feed(b"gh");
        assert_eq!(screen(&terminal)[1], "efgh");
        terminal.resize(2, 4);
        assert_eq!(screen(&terminal), ["ab", "ef", "", ""]);
    }

    #[test]
    fn delete_and_insert_shift_the_line() {
        let mut terminal = Terminal::new(6, 1);
        terminal.feed(b"abcdef\x1b[1;2H\x1b[2P");
        assert_eq!(screen(&terminal), ["adef"]);
        terminal.feed(b"\x1b[2@xy");
        assert_eq!(screen(&terminal), ["axydef"]);
    }

    #[test]
    fn clear_resets_the_screen_and_scrollback() {
        let mut terminal = Terminal::new(4, 2);
        terminal.feed(b"one\r\ntwo\r\nthree");
        terminal.clear();
        assert_eq!(screen(&terminal), ["", ""]);
        assert_eq!(terminal.cursor_position(), Some((0, 0)));
        terminal.scroll_up(5);
        assert_eq!(terminal.view_offset(), 0);
    }

    #[test]
    fn scroll_region_keeps_status_lines_fixed() {
        let mut terminal = Terminal::new(5, 4);
        terminal.feed(b"top\x1b[2;3r\x1b[2;1Hone\x1b[3;1Htwo");
        assert_eq!(screen(&terminal), ["top", "one", "two", ""]);
        terminal.feed(b"\x1b[3;1H\r\n");
        assert_eq!(screen(&terminal), ["top", "two", "", ""]);
    }
}
