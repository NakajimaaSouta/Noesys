//! What a terminal shows. Programs don't only write text to it, but also commands such as "go to
//! line 3", "from here on in red" or "empty this line". This follows them, like the terminals
//! since the VT100, and keeps the lines that come out of it. So the page only has to draw them,
//! all windows show the same, and the assistant can read them.

use super::width::width;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Lines that are kept above those on the screen.
const KEPT: usize = 5000;
/// The longest command or title that is listened to.
const LONGEST: usize = 4096;
/// A program can ask to wait until its picture is complete, but not for longer.
const HELD: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, PartialEq, Default, Debug)]
enum Color {
    #[default]
    Usual,
    /// One of the 256 that every terminal has.
    Of(u8),
    Rgb(u8, u8, u8),
}

impl Color {
    fn json(self) -> Value {
        match self {
            Color::Usual => Value::Null,
            Color::Of(n) => json!(n),
            Color::Rgb(r, g, b) => json!(format!("#{r:02x}{g:02x}{b:02x}")),
        }
    }
}

const BOLD: u8 = 1;
const DIM: u8 = 2;
const ITALIC: u8 = 4;
const UNDER: u8 = 8;
const SWAPPED: u8 = 16;
const HIDDEN: u8 = 32;
const STRUCK: u8 = 64;

#[derive(Clone, Copy, PartialEq, Default, Debug)]
struct Style {
    fg: Color,
    bg: Color,
    marks: u8,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Cell {
    ch: char,
    /// An accent, or what makes an emoji of a symbol.
    more: Option<char>,
    style: Style,
    /// 2: it takes two cells. 0: the second one of those.
    wide: u8,
}

impl Cell {
    /// Nothing, on the background of `style`.
    fn blank(style: Style) -> Cell {
        Cell { ch: ' ', more: None, style: Style { bg: style.bg, ..Style::default() }, wide: 1 }
    }
}

#[derive(Clone, Default, Debug)]
struct Line {
    /// Up to the last one that was written.
    cells: Vec<Cell>,
    /// It was full, and its text goes on in the next line.
    goes_on: bool,
    /// When it was changed last, see `Screen::rev`.
    rev: u64,
}

impl Line {
    fn set(&mut self, x: usize, cell: Cell) {
        if self.cells.len() <= x {
            self.cells.resize(x + 1, Cell::blank(Style::default()));
        }
        // No half of a wide character stays behind.
        if self.cells[x].wide == 0 && x > 0 {
            self.cells[x - 1] = Cell::blank(self.cells[x - 1].style);
        }
        if self.cells[x].wide == 2 && x + 1 < self.cells.len() {
            self.cells[x + 1] = Cell::blank(self.cells[x + 1].style);
        }
        self.cells[x] = cell;
    }

    /// The line is cut at `x`: a wide character that is there with both sides of it becomes two
    /// empty cells.
    fn part(&mut self, x: usize) {
        if x > 0 && self.cells.get(x).is_some_and(|c| c.wide == 0) {
            self.cells[x - 1..=x].iter_mut().for_each(|c| *c = Cell::blank(c.style));
        }
    }

    fn text(&self) -> String {
        self.cells.iter().filter(|c| c.wide > 0).flat_map(|c| [Some(c.ch), c.more]).flatten().collect()
    }

    /// For the page: its number, whether it goes on, and its text in pieces of one look.
    fn json(&self, n: u64) -> Value {
        let mut out = vec![json!(n), json!(self.goes_on as u8)];
        let (mut text, mut style) = (String::new(), Style::default());
        let mut done = |text: &mut String, style: Style, wide: u8| {
            if !text.is_empty() {
                let text = std::mem::take(text);
                out.push(if style == Style::default() && wide == 0 { json!(text) } else { json!([text, style.fg.json(), style.bg.json(), style.marks, wide]) });
            }
        };
        for c in self.cells.iter().filter(|c| c.wide > 0) {
            // Other fonts step in for these, with other widths: each gets a box of its own.
            let boxed = c.wide == 2 || c.more.is_some() || !matches!(c.ch, ' '..='\u{24f}' | '\u{370}'..='\u{52f}' | '\u{2500}'..='\u{259f}');
            if boxed || c.style != style {
                done(&mut text, style, 0);
                style = c.style;
            }
            text.push(c.ch);
            if boxed {
                text.extend(c.more);
                done(&mut text, style, c.wide);
            }
        }
        done(&mut text, style, 0);
        Value::Array(out)
    }
}

/// The lines of one of the two screens: the usual one, and the one for programs that fill it.
#[derive(Default)]
struct Sheet {
    /// The last ones are on the screen, those before it are the history.
    lines: VecDeque<Line>,
    /// The number of the first one. A line keeps its number for as long as it is there.
    first: u64,
    /// When all of them got new numbers.
    fresh: u64,
    saved: Cursor,
}

#[derive(Clone, Copy, Default, Debug)]
struct Cursor {
    x: usize,
    y: usize,
    /// It stands on the last cell, which is written: the next character begins a new line.
    full: bool,
    style: Style,
    /// Letters are drawn as lines and corners, in the first and in the second set of characters.
    lines: [bool; 2],
    second: bool,
}

/// What the page has to know to send keys and the mouse.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Wants {
    /// The arrow keys in their other form.
    arrows: bool,
    /// Pasted text with a mark before and after it.
    paste: bool,
    /// 0, or what it wants to know of the mouse: 1000 clicks, 1002 also dragging, 1003 every move.
    mouse: u16,
    /// The mouse in the form that has no limits.
    far: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Text,
    Escape,
    /// "ESC [", until a letter ends it.
    Command,
    /// "ESC ]": a title and the like, until BEL or "ESC \".
    Title,
    TitleEnd,
    /// Things that are not for this terminal, until "ESC \".
    Skip,
    SkipEnd,
    /// The next character chooses a set of characters.
    Set(usize),
    /// The next character belongs to something that isn't done here.
    Ignore,
}

/// What a window has already of the two screens, as the `rev` of the last frame.
#[derive(Default)]
pub struct Seen {
    pub main: u64,
    pub full: u64,
    pub state: Value,
}

pub struct Screen {
    cols: usize,
    rows: usize,
    main: Sheet,
    full: Sheet,
    /// The one for programs that fill the screen is shown.
    filled: bool,
    at: Cursor,
    /// Where it was on the usual screen.
    left: Cursor,
    /// The lines that scroll, both included.
    region: (usize, usize),
    /// Lines count from the region.
    origin: bool,
    wrap: bool,
    insert: bool,
    shown: bool,
    shape: usize,
    wants: Wants,
    pub title: String,
    /// The page is light, for programs that ask for the background.
    pub light: bool,
    last: char,
    held: Option<Instant>,
    state: State,
    heard: String,
    /// The beginning of a character whose other bytes are still to come.
    rest: Vec<u8>,
    /// What the program asked for, to be sent to it.
    answer: String,
    /// Counts what came in. A line has the number of its last change.
    rev: u64,
}

impl Screen {
    pub fn new(cols: usize, rows: usize) -> Screen {
        let (cols, rows) = within(cols, rows);
        let sheet = || Sheet { lines: (0..rows).map(|_| Line { rev: 1, ..Line::default() }).collect(), fresh: 1, ..Sheet::default() };
        Screen {
            cols,
            rows,
            main: sheet(),
            full: sheet(),
            filled: false,
            at: Cursor::default(),
            left: Cursor::default(),
            region: (0, rows - 1),
            origin: false,
            wrap: true,
            insert: false,
            shown: true,
            shape: 0,
            wants: Wants::default(),
            title: String::new(),
            light: false,
            last: ' ',
            held: None,
            state: State::Text,
            heard: String::new(),
            rest: Vec::new(),
            answer: String::new(),
            rev: 1,
        }
    }

    /// Something the program wrote. Returns what it has to be told in answer.
    pub fn feed(&mut self, data: &[u8]) -> String {
        self.rev += 1;
        let mut all = std::mem::take(&mut self.rest);
        all.extend_from_slice(data);
        let mut part = &all[..];
        while !part.is_empty() {
            match std::str::from_utf8(part) {
                Ok(text) => {
                    text.chars().for_each(|c| self.take(c));
                    break;
                }
                Err(e) => {
                    let (good, bad) = part.split_at(e.valid_up_to());
                    std::str::from_utf8(good).unwrap_or_default().chars().for_each(|c| self.take(c));
                    let Some(n) = e.error_len() else {
                        self.rest = bad.to_vec();
                        break;
                    };
                    self.take('\u{fffd}');
                    part = &bad[n..];
                }
            }
        }
        std::mem::take(&mut self.answer)
    }

    /// Is the program in the middle of a picture?
    pub fn is_held(&self) -> bool {
        self.held.is_some_and(|since| since.elapsed() < HELD)
    }

    /// What changed since a window got it last, or None.
    pub fn frame(&self, seen: &mut Seen) -> Option<Value> {
        let (sheet, have) = if self.filled { (&self.full, &mut seen.full) } else { (&self.main, &mut seen.main) };
        let all = sheet.fresh > *have;
        let lines: Vec<Value> = (sheet.first..).zip(&sheet.lines).filter(|(_, l)| all || l.rev > *have).map(|(n, l)| l.json(n)).collect();
        let state = json!({
            "filled": self.filled, "first": sheet.first, "top": sheet.first + (sheet.lines.len() - self.rows) as u64, "rows": self.rows, "cols": self.cols,
            "x": self.at.x, "y": self.at.y, "shown": self.shown, "shape": self.shape,
            "arrows": self.wants.arrows, "paste": self.wants.paste, "mouse": self.wants.mouse, "far": self.wants.far,
        });
        if lines.is_empty() && !all && seen.state == state {
            return None;
        }
        *have = self.rev;
        seen.state = state.clone();
        let mut frame = state;
        frame["rev"] = json!(self.rev);
        frame["all"] = json!(all);
        frame["lines"] = json!(lines);
        Some(frame)
    }

    /// The last lines as text, without what was only broken because the window is narrow.
    pub fn text(&self, most: usize) -> String {
        let (mut out, mut part) = (Vec::new(), String::new());
        for line in &self.sheet().lines {
            part.push_str(&line.text());
            if !line.goes_on {
                out.push(std::mem::take(&mut part).trim_end().to_string());
            }
        }
        out.push(part.trim_end().to_string()); // it went on in a line that has left at the bottom
        while out.last().is_some_and(String::is_empty) {
            out.pop();
        }
        out[out.len().saturating_sub(most)..].join("\n")
    }

    // ------------------------------------------------------------ the size

    /// False: it has this size already.
    pub fn resize(&mut self, cols: usize, rows: usize) -> bool {
        let (cols, rows) = within(cols, rows);
        if (cols, rows) == (self.cols, self.rows) {
            return false;
        }
        self.rev += 1;
        let mut at = if self.filled { self.left } else { self.at };
        self.fit_main(cols, rows, &mut at);
        for line in &mut self.full.lines {
            line.part(cols);
            line.cells.truncate(cols);
            line.rev = self.rev;
        }
        self.full.lines.resize(rows, Line { rev: self.rev, ..Line::default() });
        if self.filled {
            self.left = at;
            (self.at.x, self.at.y, self.at.full) = (self.at.x.min(cols - 1), self.at.y.min(rows - 1), false);
        } else {
            self.at = at;
        }
        (self.cols, self.rows, self.region) = (cols, rows, (0, rows - 1));
        true
    }

    /// The usual screen in another size. The console of Windows knows nothing of the history: for it
    /// all begins with the first line of the screen, and it writes its lines again from there. So that
    /// line stays the first one, and what is above it is broken anew by itself.
    fn fit_main(&mut self, cols: usize, rows: usize, at: &mut Cursor) {
        let rev = self.rev;
        let sheet = &mut self.main;
        let mut top = sheet.lines.len() - self.rows;
        let mut here = top + at.y;
        // What is empty below the cursor needn't push anything out.
        while sheet.lines.len() > here + 1 && sheet.lines.back().is_some_and(|l| l.cells.is_empty()) {
            sheet.lines.pop_back();
        }
        if cols != self.cols {
            let old = std::mem::take(&mut sheet.lines);
            let (was_top, was_here) = (top, here);
            let mut i = 0;
            while i < old.len() {
                // All lines that are one: they are put together and broken anew.
                let end = (i..old.len()).find(|k| !old[*k].goes_on || k + 1 == was_top).unwrap_or(old.len() - 1);
                let (mut cells, mut here_at) = (Vec::new(), None);
                if i == was_top {
                    top = sheet.lines.len();
                }
                for (k, line) in old.range(i..=end).enumerate() {
                    if i + k == was_here {
                        here_at = Some(cells.len() + at.x + at.full as usize);
                    }
                    cells.extend_from_slice(&line.cells);
                }
                let (before, mut from, mut starts) = (sheet.lines.len(), 0, Vec::new());
                loop {
                    let mut to = (from + cols).min(cells.len());
                    if to < cells.len() && cells[to].wide == 0 && to > from + 1 {
                        to -= 1; // a wide character isn't cut in two
                    }
                    starts.push(from);
                    sheet.lines.push_back(Line { cells: cells[from..to].to_vec(), goes_on: to < cells.len() || old[end].goes_on, rev });
                    from = to;
                    if from >= cells.len() {
                        break;
                    }
                }
                if let Some(cell) = here_at {
                    let k = starts.partition_point(|s| *s <= cell) - 1;
                    here = before + k;
                    at.x = cell - starts[k];
                    at.full = at.x >= cols;
                    at.x = at.x.min(cols - 1);
                }
                i = end + 1;
            }
            sheet.fresh = rev;
        }
        top = top.max(sheet.lines.len().saturating_sub(rows));
        sheet.lines.resize_with(top + rows, || Line { rev, ..Line::default() });
        at.y = here.saturating_sub(top).min(rows - 1);
        let over = top.saturating_sub(KEPT);
        sheet.lines.drain(..over);
        sheet.first += over as u64;
    }

    // ------------------------------------------------------------ lines and cells

    fn sheet(&self) -> &Sheet {
        if self.filled { &self.full } else { &self.main }
    }

    fn sheet_mut(&mut self) -> &mut Sheet {
        if self.filled { &mut self.full } else { &mut self.main }
    }

    /// A line of the screen, to be changed.
    fn line(&mut self, y: usize) -> &mut Line {
        let (rev, rows) = (self.rev, self.rows);
        let lines = &mut self.sheet_mut().lines;
        let top = lines.len() - rows;
        let line = &mut lines[top + y];
        line.rev = rev;
        line
    }

    fn blank_line(&self) -> Line {
        let cell = Cell::blank(self.at.style);
        Line { cells: if cell.style.bg == Color::Usual { Vec::new() } else { vec![cell; self.cols] }, goes_on: false, rev: self.rev }
    }

    /// The lines of the region move up. What leaves the screen at its top goes to the history.
    fn scroll(&mut self, n: usize) {
        let (from, to) = self.region;
        if from > 0 || self.filled {
            return self.take_out(from, n);
        }
        let (rows, rev, blank) = (self.rows, self.rev, self.blank_line());
        let sheet = &mut self.main;
        for _ in 0..n.min(to + 1) {
            let at = sheet.lines.len() - rows + to + 1;
            sheet.lines.insert(at, blank.clone());
            // Those below the region have other numbers now.
            sheet.lines.range_mut(at..).for_each(|l| l.rev = rev);
            if sheet.lines.len() > KEPT + rows {
                sheet.lines.pop_front();
                sheet.first += 1;
            }
        }
    }

    /// Take out lines from `y` on. Those below move up, and empty ones come at the end.
    fn take_out(&mut self, y: usize, n: usize) {
        self.move_lines(y, n, |lines, from, to, blank| {
            lines.remove(from);
            lines.insert(to, blank);
        });
    }

    /// Put in empty lines at `y`. Those below move down, and the last ones are gone.
    fn put_in(&mut self, y: usize, n: usize) {
        self.move_lines(y, n, |lines, from, to, blank| {
            lines.remove(to);
            lines.insert(from, blank);
        });
    }

    fn move_lines(&mut self, y: usize, n: usize, step: fn(&mut VecDeque<Line>, usize, usize, Line)) {
        let to = self.region.1;
        if y < self.region.0 || y > to {
            return;
        }
        let (rows, rev, blank) = (self.rows, self.rev, self.blank_line());
        let lines = &mut self.sheet_mut().lines;
        let top = lines.len() - rows;
        for _ in 0..n.min(to - y + 1) {
            step(lines, top + y, top + to, blank.clone());
        }
        lines.range_mut(top + y..=top + to).for_each(|l| l.rev = rev);
    }

    /// Empty a part of a line.
    fn erase(&mut self, y: usize, from: usize, to: usize) {
        let (blank, cols) = (Cell::blank(self.at.style), self.cols);
        let line = self.line(y);
        let plain = blank.style.bg == Color::Usual;
        for x in from..if plain { to.min(line.cells.len()) } else { to } {
            line.set(x, blank);
        }
        if to >= cols {
            line.goes_on = false;
            if plain {
                line.cells.truncate(from);
            }
            if from == 0 {
                self.cut_before(y);
            }
        }
    }

    /// The line above, which can be one of the history, doesn't go on in this one any more.
    fn cut_before(&mut self, y: usize) {
        let (rows, rev) = (self.rows, self.rev);
        let lines = &mut self.sheet_mut().lines;
        let at = lines.len() - rows + y;
        if let Some(line) = at.checked_sub(1).map(|i| &mut lines[i]).filter(|l| l.goes_on) {
            (line.goes_on, line.rev) = (false, rev);
        }
    }

    fn down(&mut self) {
        if self.at.y == self.region.1 {
            self.scroll(1);
        } else if self.at.y + 1 < self.rows {
            self.at.y += 1;
        }
    }

    fn up(&mut self) {
        if self.at.y == self.region.0 {
            self.put_in(self.region.0, 1);
        } else {
            self.at.y = self.at.y.saturating_sub(1);
        }
    }

    fn go(&mut self, x: usize, y: usize) {
        let (from, to) = if self.origin { self.region } else { (0, self.rows - 1) };
        (self.at.x, self.at.y, self.at.full) = (x.min(self.cols - 1), (from + y).min(to), false);
    }

    fn put(&mut self, c: char) {
        let c = if self.at.lines[self.at.second as usize] { as_line(c) } else { c };
        let wide = width(c);
        if wide == 0 {
            return self.add_to_last(c);
        }
        if self.wrap && (self.at.full || self.at.x + wide > self.cols) {
            self.line(self.at.y).goes_on = true;
            self.at.x = 0;
            self.down();
        }
        self.at.full = false;
        let (x, y, cols) = (self.at.x.min(self.cols.saturating_sub(wide)), self.at.y, self.cols);
        if self.insert {
            self.open_gap(x, wide);
        }
        let cell = Cell { ch: c, more: None, style: self.at.style, wide: wide as u8 };
        let line = self.line(y);
        line.set(x, cell);
        if wide == 2 && x + 1 < cols {
            line.set(x + 1, Cell { ch: ' ', wide: 0, ..cell });
            line.cells[x] = cell; // it isn't half of an old one
        }
        self.at.x = (x + wide).min(cols - 1);
        self.at.full = x + wide >= cols;
        self.last = c;
    }

    /// Accents belong to the character before them.
    fn add_to_last(&mut self, c: char) {
        let (x, y) = (if self.at.full { self.at.x + 1 } else { self.at.x }, self.at.y);
        let line = self.line(y);
        let Some(mut x) = x.checked_sub(1).filter(|x| *x < line.cells.len()) else { return };
        if line.cells[x].wide == 0 && x > 0 {
            x -= 1;
        }
        line.cells[x].more.get_or_insert(c);
    }

    /// Room for `n` cells; the rest of the line moves to the right.
    fn open_gap(&mut self, x: usize, n: usize) {
        let (blank, cols, y) = (Cell::blank(self.at.style), self.cols, self.at.y);
        let line = self.line(y);
        if x < line.cells.len() {
            line.part(x);
            line.cells.splice(x..x, std::iter::repeat_n(blank, n.min(cols - x)));
            line.part(cols);
            line.cells.truncate(cols);
        }
    }

    // ------------------------------------------------------------ what comes in

    fn take(&mut self, c: char) {
        match (self.state, c) {
            (State::Text, '\x1b') => self.state = State::Escape,
            (State::Text, '\0'..='\x1f' | '\x7f'..='\u{9f}') => self.control(c),
            (State::Text, c) => self.put(c),
            // These end whatever was begun.
            (State::Escape | State::Command | State::TitleEnd | State::SkipEnd | State::Set(_) | State::Ignore, '\x1b') => self.state = State::Escape,
            (_, '\x18' | '\x1a') => self.state = State::Text,
            (State::Escape, c) => self.escape(c),
            (State::Command, '\x40'..='\x7e') => {
                self.state = State::Text;
                let heard = std::mem::take(&mut self.heard);
                self.command(&heard, c);
            }
            (State::Command, '\0'..='\x1f') => self.control(c),
            (State::Title, '\x07') | (State::TitleEnd, '\\') => {
                self.state = State::Text;
                let heard = std::mem::take(&mut self.heard);
                self.named(&heard);
            }
            (State::Title, '\x1b') => self.state = State::TitleEnd,
            (State::Skip, '\x1b') => self.state = State::SkipEnd,
            (State::Command | State::Title, c) => {
                if self.heard.len() < LONGEST {
                    self.heard.push(c);
                }
            }
            (State::Skip, _) => {}
            (State::SkipEnd, '\\') | (State::Ignore, _) => self.state = State::Text,
            (State::TitleEnd | State::SkipEnd, c) => self.escape(c),
            (State::Set(which), c) => {
                self.at.lines[which] = c == '0';
                self.state = State::Text;
            }
        }
    }

    fn control(&mut self, c: char) {
        match c {
            '\x08' => (self.at.x, self.at.full) = (self.at.x.saturating_sub(1), false),
            '\t' => self.go_to_tab(1),
            '\n' | '\x0b' | '\x0c' => {
                self.at.full = false;
                self.down();
            }
            '\r' => (self.at.x, self.at.full) = (0, false),
            '\x0e' | '\x0f' => self.at.second = c == '\x0e',
            _ => {}
        }
    }

    fn go_to_tab(&mut self, n: usize) {
        (self.at.x, self.at.full) = (((self.at.x / 8 + n) * 8).min(self.cols - 1), false);
    }

    /// What follows an ESC.
    fn escape(&mut self, c: char) {
        self.state = State::Text;
        self.heard.clear();
        match c {
            '[' => self.state = State::Command,
            ']' => self.state = State::Title,
            'P' | 'X' | '^' | '_' => self.state = State::Skip,
            '(' | ')' => self.state = State::Set((c == ')') as usize),
            ' ' | '#' | '%' | '*' | '+' | '-' | '.' | '/' => self.state = State::Ignore,
            '7' => self.save(),
            '8' => self.restore(),
            'D' => self.down(),
            'E' => {
                (self.at.x, self.at.full) = (0, false);
                self.down();
            }
            'M' => self.up(),
            'c' => {
                let new = Screen::new(self.cols, self.rows);
                let (rev, light, first) = (self.rev, self.light, self.main.first + self.main.lines.len() as u64);
                *self = Screen { rev, light, ..new };
                (self.main.first, self.main.fresh, self.full.fresh) = (first, rev, rev);
            }
            _ => {}
        }
    }

    fn save(&mut self) {
        let at = self.at;
        self.sheet_mut().saved = at;
    }

    fn restore(&mut self) {
        self.at = self.sheet().saved;
        (self.at.x, self.at.y) = (self.at.x.min(self.cols - 1), self.at.y.min(self.rows - 1));
    }

    /// "ESC ] number ; text".
    fn named(&mut self, heard: &str) {
        let (what, text) = heard.split_once(';').unwrap_or((heard, ""));
        match (what, text) {
            ("0" | "2", _) => self.title = text.chars().filter(|c| !c.is_control()).take(200).collect(),
            ("10" | "11", "?") => {
                let bright = self.light == (what == "11");
                let color = if bright { "f5f5/f4f4/eded" } else { "1f1f/1e1e/1d1d" };
                self.answer += &format!("\x1b]{what};rgb:{color}\x1b\\");
            }
            _ => {}
        }
    }

    /// "ESC [ numbers letter".
    fn command(&mut self, heard: &str, letter: char) {
        let lead = heard.chars().next().filter(|c| matches!(c, '?' | '>' | '<' | '='));
        let heard = &heard[lead.map_or(0, char::len_utf8)..];
        let numbers = heard.trim_end_matches(|c| (' '..='/').contains(&c));
        let sign = &heard[numbers.len()..];
        // No screen is that large, and what is added to them still fits.
        let list: Vec<usize> = numbers.split(';').map(|n| n.parse().unwrap_or(0).min(u16::MAX.into())).collect();
        let at = |i: usize| list.get(i).copied().unwrap_or(0);
        let n = at(0).max(1);
        let (x, y) = (self.at.x, self.at.y);
        match (lead, sign, letter) {
            (None, "", 'A') => (self.at.y, self.at.full) = (y.saturating_sub(n).max(if y >= self.region.0 { self.region.0 } else { 0 }), false),
            (None, "", 'B' | 'e') => (self.at.y, self.at.full) = ((y + n).min(if y <= self.region.1 { self.region.1 } else { self.rows - 1 }), false),
            (None, "", 'C' | 'a') => (self.at.x, self.at.full) = ((x + n).min(self.cols - 1), false),
            (None, "", 'D') => (self.at.x, self.at.full) = (x.saturating_sub(n), false),
            (None, "", 'E') => (self.at.x, self.at.y, self.at.full) = (0, (y + n).min(self.rows - 1), false),
            (None, "", 'F') => (self.at.x, self.at.y, self.at.full) = (0, y.saturating_sub(n), false),
            (None, "", 'G' | '`') => (self.at.x, self.at.full) = ((n - 1).min(self.cols - 1), false),
            (None, "", 'd') => self.go(x, n - 1),
            (None, "", 'H' | 'f') => self.go(at(1).max(1) - 1, n - 1),
            (None, "", 'I') => self.go_to_tab(n),
            (None, "", 'Z') => (self.at.x, self.at.full) = ((x.div_ceil(8).saturating_sub(n)) * 8, false),
            (_, "", 'J') => self.erase_screen(at(0)),
            (_, "", 'K') => match at(0) {
                0 => self.erase(y, x, self.cols),
                1 => self.erase(y, 0, x + 1),
                _ => self.erase(y, 0, self.cols),
            },
            (None, "", 'X') => self.erase(y, x, (x + n).min(self.cols)),
            (None, "", '@') => self.open_gap(x, n),
            (None, "", 'P') => {
                let line = self.line(y);
                let to = (x + n).min(line.cells.len());
                if x < to {
                    line.part(x);
                    line.part(to);
                    line.cells.drain(x..to);
                }
            }
            (None, "", 'L') => self.put_in(y, n),
            (None, "", 'M') => self.take_out(y, n),
            (None, "", 'S') => self.scroll(n),
            (None, "", 'T') => self.put_in(self.region.0, n),
            (None, "", 'b') => (0..n.min(self.cols * self.rows)).for_each(|_| self.put(self.last)),
            (None, "", 'm') => self.at.style = styled(self.at.style, numbers),
            (None, "", 'r') => {
                let to = if at(1) == 0 { self.rows } else { at(1).min(self.rows) };
                if n < to {
                    self.region = (n - 1, to - 1);
                    self.go(0, 0);
                }
            }
            (None, "", 's') => self.save(),
            (None, "", 'u') => self.restore(),
            (None, "", 'h' | 'l') => self.insert = if at(0) == 4 { letter == 'h' } else { self.insert },
            (Some('?'), "", 'h' | 'l') => list.iter().for_each(|m| self.mode(*m, letter == 'h')),
            (Some('?'), "$", 'p') => {
                let state = match at(0) {
                    2026 => 2 - self.held.is_some() as u8,
                    2004 => 2 - self.wants.paste as u8,
                    _ => 0,
                };
                self.answer += &format!("\x1b[?{};{state}$y", at(0));
            }
            (None, "!", 'p') => {
                (self.region, self.origin, self.wrap, self.insert, self.shown, self.wants) = ((0, self.rows - 1), false, true, false, true, Wants::default());
                self.at = Cursor { x, y, ..Cursor::default() };
            }
            (None, " ", 'q') => self.shape = at(0),
            (None, "", 'n') if at(0) == 5 => self.answer += "\x1b[0n",
            (None | Some('?'), "", 'n') if at(0) == 6 => {
                let y = if self.origin { y.saturating_sub(self.region.0) } else { y };
                self.answer += &format!("\x1b[{}{};{}R", if lead.is_some() { "?" } else { "" }, y + 1, x + 1);
            }
            (None, "", 'c') => self.answer += "\x1b[?62;22c",
            (Some('>'), "", 'c') => self.answer += "\x1b[>0;10;1c",
            (None, "", 't') if at(0) == 18 => self.answer += &format!("\x1b[8;{};{}t", self.rows, self.cols),
            _ => {}
        }
    }

    fn erase_screen(&mut self, what: usize) {
        let (x, y, cols) = (self.at.x, self.at.y, self.cols);
        match what {
            0 => {
                self.erase(y, x, cols);
                (y + 1..self.rows).for_each(|y| self.erase(y, 0, cols));
            }
            1 => {
                (0..y).for_each(|y| self.erase(y, 0, cols));
                self.erase(y, 0, x + 1);
            }
            2 => (0..self.rows).for_each(|y| self.erase(y, 0, cols)),
            3 if !self.filled => {
                let history = self.main.lines.len() - self.rows;
                self.main.lines.drain(..history);
                self.main.first += history as u64;
            }
            _ => {}
        }
    }

    fn mode(&mut self, mode: usize, on: bool) {
        match mode {
            1 => self.wants.arrows = on,
            6 => {
                self.origin = on;
                self.go(0, 0);
            }
            7 => self.wrap = on,
            25 => self.shown = on,
            47 | 1047 | 1049 if on != self.filled => {
                if on {
                    self.left = self.at;
                    self.filled = true;
                    self.erase_screen(2);
                } else {
                    self.filled = false;
                    self.at = self.left;
                    (self.at.x, self.at.y) = (self.at.x.min(self.cols - 1), self.at.y.min(self.rows - 1));
                }
                self.region = (0, self.rows - 1);
            }
            1000 | 1002 | 1003 => self.wants.mouse = if on { mode as u16 } else { 0 },
            1006 => self.wants.far = on,
            2004 => self.wants.paste = on,
            2026 => self.held = on.then(Instant::now),
            _ => {}
        }
    }
}

/// A size that a terminal can have.
pub fn within(cols: usize, rows: usize) -> (usize, usize) {
    (cols.clamp(2, 1000), rows.clamp(1, 500))
}

/// The look after "ESC [ numbers m".
fn styled(mut s: Style, numbers: &str) -> Style {
    let list: Vec<&str> = numbers.split(';').collect();
    let num = |text: Option<&&str>| text.and_then(|t| t.parse::<u16>().ok()).unwrap_or(0);
    let mut i = 0;
    while i < list.len() {
        let parts: Vec<&str> = list[i].split(':').collect();
        let code = num(parts.first());
        match code {
            0 => s = Style::default(),
            1 => s.marks |= BOLD,
            2 => s.marks |= DIM,
            3 => s.marks |= ITALIC,
            4 if parts.get(1) == Some(&"0") => s.marks &= !UNDER,
            4 | 21 => s.marks |= UNDER,
            7 => s.marks |= SWAPPED,
            8 => s.marks |= HIDDEN,
            9 => s.marks |= STRUCK,
            22 => s.marks &= !(BOLD | DIM),
            23 => s.marks &= !ITALIC,
            24 => s.marks &= !UNDER,
            27 => s.marks &= !SWAPPED,
            28 => s.marks &= !HIDDEN,
            29 => s.marks &= !STRUCK,
            30..=37 => s.fg = Color::Of(code as u8 - 30),
            39 => s.fg = Color::Usual,
            40..=47 => s.bg = Color::Of(code as u8 - 40),
            49 => s.bg = Color::Usual,
            90..=97 => s.fg = Color::Of(code as u8 - 82),
            100..=107 => s.bg = Color::Of(code as u8 - 92),
            38 | 48 | 58 => {
                // "38;5;9" and "38;2;1;2;3", or with colons: "38:5:9", "38:2::1:2:3".
                let (own, more) = if parts.len() > 1 { (&parts[1..], 0) } else { (&list[i + 1..], 1) };
                let (color, used) = match num(own.first()) {
                    5 => (Color::Of(num(own.get(1)) as u8), 2),
                    2 => {
                        let at = if more == 0 && own.len() > 4 { 2 } else { 1 };
                        (Color::Rgb(num(own.get(at)) as u8, num(own.get(at + 1)) as u8, num(own.get(at + 2)) as u8), 4)
                    }
                    _ => (Color::Usual, 0),
                };
                match code {
                    38 => s.fg = color,
                    48 => s.bg = color,
                    _ => {} // the color of the line below the text
                }
                i += used * more;
            }
            _ => {}
        }
        i += 1;
    }
    s
}

/// The set of characters for frames: letters stand for lines and corners.
fn as_line(c: char) -> char {
    const LINES: &str = "◆▒␉␌␍␊°±␤␋┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥π≠£·";
    match c {
        '`'..='~' => LINES.chars().nth(c as usize - '`' as usize).unwrap_or(c),
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen of 10 cells and 4 lines that got this.
    fn after(text: &str) -> Screen {
        let mut s = Screen::new(10, 4);
        s.feed(text.as_bytes());
        s
    }

    fn shown(s: &Screen) -> Vec<String> {
        let sheet = s.sheet();
        sheet.lines.range(sheet.lines.len() - s.rows..).map(Line::text).collect()
    }

    #[test]
    fn text_fills_lines_and_old_ones_go_to_the_history() {
        let s = after("one\r\ntwo\r\n0123456789ab\r\nlast\r\nend");
        assert_eq!(shown(&s), ["0123456789", "ab", "last", "end"]);
        assert_eq!(s.text(99), "one\ntwo\n0123456789ab\nlast\nend", "a full line isn't broken for a reader");
        assert_eq!(s.text(2), "last\nend");
        // Lines that are put in above it push its second half out.
        assert_eq!(after("\r\n\r\n0123456789ab\x1b[H\x1b[L").text(99), "\n\n\n0123456789");
        // A line that is exactly full doesn't begin a new one by itself.
        assert_eq!(shown(&after("0123456789\r\nx")), ["0123456789", "x", "", ""]);
    }

    #[test]
    fn the_cursor_goes_where_it_is_sent() {
        assert_eq!(shown(&after("abc\x1b[2;3Hx\x1b[Ay\x1b[10Dz\x1b[4;99Hq\x08w")), ["zbcy", "  x", "", "        wq"]);
        assert_eq!(shown(&after("a\tb\x1b[1;1H\x1b[Cc")), ["ac      b", "", "", ""]);
        assert_eq!(shown(&after("one\x1b7\x1b[3;1Htwo\x1b8!")), ["one!", "", "two", ""]);
    }

    #[test]
    fn parts_of_the_screen_are_emptied() {
        assert_eq!(shown(&after("abcdef\x1b[3D\x1b[K")), ["abc", "", "", ""]);
        assert_eq!(shown(&after("abcdef\x1b[3D\x1b[1K")), ["    ef", "", "", ""]);
        assert_eq!(shown(&after("abcdef\x1b[3D\x1b[2X!")), ["abc! f", "", "", ""]);
        assert_eq!(shown(&after("a\r\nb\r\nc\r\nd\x1b[2;1H\x1b[J")), ["a", "", "", ""]);
        assert_eq!(shown(&after("a\r\nb\r\nc\x1b[2J\x1b[Hx")), ["x", "", "", ""]);
        let mut s = after("1\r\n2\r\n3\r\n4\r\n5\r\n6");
        assert_eq!(s.text(99), "1\n2\n3\n4\n5\n6");
        s.feed(b"\x1b[3J");
        assert_eq!((s.text(99).as_str(), s.main.first), ("3\n4\n5\n6", 2));
    }

    #[test]
    fn cells_and_lines_are_put_in_and_taken_out() {
        assert_eq!(shown(&after("abcdef\x1b[1;3H\x1b[2@")), ["ab  cdef", "", "", ""]);
        assert_eq!(shown(&after("abcdef\x1b[1;3H\x1b[2P")), ["abef", "", "", ""]);
        assert_eq!(shown(&after("abcdef\x1b[1;3H\x1b[4hXY\x1b[4lZ")), ["abXYZdef", "", "", ""]);
        assert_eq!(shown(&after("a\r\nb\r\nc\r\nd\x1b[2;1H\x1b[L")), ["a", "", "b", "c"]);
        assert_eq!(shown(&after("a\r\nb\r\nc\r\nd\x1b[2;1H\x1b[2M")), ["a", "d", "", ""]);
    }

    #[test]
    fn a_part_of_the_screen_scrolls_by_itself() {
        // Lines 2 and 3 scroll; 1 and 4 stay.
        assert_eq!(shown(&after("a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[3;1H\nx")), ["a", "c", "x", "d"]);
        assert_eq!(shown(&after("a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[2;1H\x1bMx")), ["a", "x", "b", "d"]);
        // With a status line at the bottom, what leaves at the top is kept.
        let s = after("a\r\nb\r\nc\r\nstatus\x1b[1;3r\x1b[3;1H\nx");
        assert_eq!((shown(&s), s.text(99).as_str()), (["b", "c", "x", "status"].map(String::from).to_vec(), "a\nb\nc\nx\nstatus"));
    }

    #[test]
    fn a_program_that_fills_the_screen_leaves_nothing_behind() {
        let mut s = after("$ vim\r\n\x1b[?1049h\x1b[2;2Hfull");
        assert_eq!(shown(&s), ["", " full", "", ""]);
        s.feed(b"\r\n\n\n\n\n\x1b[?1049l$ ");
        assert_eq!(shown(&s), ["$ vim", "$ ", "", ""]);
        assert_eq!(s.text(9), "$ vim\n$");
    }

    #[test]
    fn colors_and_marks_are_told_to_the_page() {
        let line = |text: &str| after(text).main.lines[0].json(7);
        assert_eq!(line("plain"), json!([7, 0, "plain"]));
        assert_eq!(line("a\x1b[1;31mb\x1b[0mc"), json!([7, 0, "a", ["b", 1, null, 1, 0], "c"]));
        assert_eq!(line("\x1b[38;5;200;48;2;1;2;255mx"), json!([7, 0, ["x", 200, "#0102ff", 0, 0]]));
        assert_eq!(line("\x1b[38:2::1:2:3;4:3mx\x1b[4:0my"), json!([7, 0, ["x", "#010203", null, 8, 0], ["y", "#010203", null, 0, 0]]));
        assert_eq!(line("\x1b[97;100;7mx"), json!([7, 0, ["x", 15, 8, 16, 0]]));
        assert_eq!(line("\x1b[44m\x1b[K")[2], json!([" ".repeat(10), null, 4, 0, 0]), "emptied in the color of the background");
        // Not a color: what keys are to be sent like.
        assert_eq!(line("\x1b[>4;1mx"), json!([7, 0, "x"]));
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let s = after("漢字a\u{301}é");
        assert_eq!((s.at.x, shown(&s)[0].as_str()), (6, "漢字a\u{301}é"));
        assert_eq!(s.main.lines[0].json(0), json!([0, 0, ["漢", null, null, 0, 2], ["字", null, null, 0, 2], ["a\u{301}", null, null, 0, 1], "é"]));
        assert_eq!(shown(&after("漢字\x1b[1;2Hx")), [" x字", "", "", ""], "half a character doesn't stay");
        assert_eq!(shown(&after("012345678漢")), ["012345678", "漢", "", ""], "and isn't cut at the end of a line");
        // Cells are put in and taken out before one, in the middle of it, and where it has no room any more.
        let cells = |text: &str| after(text).main.lines[0].cells.iter().map(|c| (c.ch, c.wide)).collect::<Vec<_>>();
        assert_eq!(cells("漢字\x1b[1G\x1b[@x"), [('x', 1), ('漢', 2), (' ', 0), ('字', 2), (' ', 0)]);
        assert_eq!(shown(&after("漢字\x1b[3G\x1b[4hx"))[0], "漢x字");
        assert_eq!(cells("漢字\x1b[2G\x1b[@"), [(' ', 1), (' ', 1), (' ', 1), ('字', 2), (' ', 0)]);
        assert_eq!(cells("漢字\x1b[1G\x1b[2P"), [('字', 2), (' ', 0)]);
        assert_eq!(cells("漢字\x1b[2G\x1b[2P"), [(' ', 1), (' ', 1)]);
        assert_eq!(cells("01234567漢\x1b[1G\x1b[@")[7..], [('6', 1), ('7', 1), (' ', 1)]);
        // Nor does half of one stay at the edge when the window gets narrower.
        let mut s = after("\x1b[?1049h漢字語");
        s.resize(3, 4);
        assert_eq!(s.full.lines[0].cells.iter().map(|c| (c.ch, c.wide)).collect::<Vec<_>>(), [('漢', 2), (' ', 0), (' ', 1)]);
        // Its bytes can come one by one.
        let mut s = Screen::new(10, 4);
        "漢!".bytes().for_each(|b| drop(s.feed(&[b])));
        s.feed(b"\xff.");
        assert_eq!(shown(&s)[0], "漢!\u{fffd}.");
    }

    #[test]
    fn programs_get_their_answers() {
        let mut s = after("ab");
        assert_eq!(s.feed(b"\x1b[6n\x1b[c\x1b[5n\x1b[18t"), "\x1b[1;3R\x1b[?62;22c\x1b[0n\x1b[8;4;10t");
        assert_eq!(s.feed(b"\x1b]11;?\x07"), "\x1b]11;rgb:1f1f/1e1e/1d1d\x1b\\");
        s.light = true;
        assert_eq!(s.feed(b"\x1b]11;?\x1b\\\x1b[?2026$p"), "\x1b]11;rgb:f5f5/f4f4/eded\x1b\\\x1b[?2026;2$y");
        s.feed(b"\x1b]0;npm run dev\x07\x1bPnot for me\x1b\\\x1b(0lqk\x1b(B.");
        assert_eq!((s.title.as_str(), shown(&s)[0].as_str()), ("npm run dev", "ab┌─┐."));
        // Something for another terminal in something for another terminal, as tmux has it.
        assert_eq!(shown(&after("\x1bPtmux;\x1b\x1b]52;c;x\x07\x1b\\ok\x1b]0;a\x1b\x1b[1Gno"))[0], "no");
    }

    #[test]
    fn a_window_gets_only_what_changed() {
        let (mut s, mut seen) = (after("one\r\ntwo"), Seen::default());
        let all = s.frame(&mut seen).unwrap();
        assert_eq!((all["all"].clone(), all["lines"].as_array().unwrap().len(), all["y"].clone()), (json!(true), 4, json!(1)));
        assert!(s.frame(&mut seen).is_none());
        s.feed(b"!");
        let next = s.frame(&mut seen).unwrap();
        assert_eq!((next["all"].clone(), next["lines"].clone()), (json!(false), json!([[1, 0, "two!"]])));
        // Three lines leave: only the new ones are sent, not those that moved up.
        s.feed(b"\r\n3\r\n4\r\n5\r\n6");
        let next = s.frame(&mut seen).unwrap();
        assert_eq!((next["top"].clone(), next["lines"].clone()), (json!(2), json!([[2, 0, "3"], [3, 0, "4"], [4, 0, "5"], [5, 0, "6"]])));
        // What was written just before another screen came is there when it goes.
        s.feed(b"\r\nvim\x1b[?1049hfull");
        assert_eq!(s.frame(&mut seen).unwrap()["filled"], json!(true));
        s.feed(b"\x1b[?1049l");
        let back = s.frame(&mut seen).unwrap();
        assert_eq!((back["all"].clone(), back["lines"].clone()), (json!(false), json!([[6, 0, "vim"]])));
    }

    #[test]
    fn long_lines_are_broken_anew_in_another_width() {
        let mut s = after("0123456789abcdef\r\n$ ls");
        s.resize(6, 4);
        assert_eq!(shown(&s), ["012345", "6789ab", "cdef", "$ ls"]);
        assert_eq!((s.at.x, s.at.y), (4, 3));
        s.resize(20, 4);
        assert_eq!(shown(&s), ["0123456789abcdef", "$ ls", "", ""]);
        assert_eq!((s.at.x, s.at.y), (4, 1));
        s.feed(b"!");
        assert_eq!(shown(&s)[1], "$ ls!");
    }

    /// The console of Windows begins with the first line on the screen, wherever its text began.
    #[test]
    fn what_is_on_the_screen_stays_apart_from_the_history() {
        let mut s = after("0123456789abcdef\r\n1\r\n2\r\n$");
        assert_eq!((shown(&s), s.main.first + s.main.lines.len() as u64), (["abcdef", "1", "2", "$"].map(String::from).to_vec(), 5));
        s.resize(4, 5);
        assert_eq!(shown(&s), ["abcd", "ef", "1", "2", "$"]);
        // It writes them again, and nothing is lost by that.
        s.feed(b"\x1b[Habcdef\x1b[K\r\n1\x1b[K\r\n2\x1b[K\r\n$\x1b[K");
        assert_eq!(s.text(9), "0123456789abcdef\n1\n2\n$");
        s.resize(20, 5);
        assert_eq!((shown(&s)[0].as_str(), s.text(9).as_str()), ("abcdef", "0123456789abcdef\n1\n2\n$"));
        // An empty screen has nothing to do with the line above it.
        s.feed(b"\x1b[2J\x1b[Hnew");
        assert_eq!(s.text(9), "0123456789\nnew");
    }

    #[test]
    fn a_lower_window_keeps_the_line_with_the_cursor() {
        let mut s = after("1\r\n2\r\n3\r\n4");
        s.resize(10, 2);
        assert_eq!((shown(&s), s.at.y, s.text(9).as_str()), (vec!["3".to_string(), "4".into()], 1, "1\n2\n3\n4"));
        s.resize(10, 4);
        assert_eq!((shown(&s), s.at.y), (vec!["3".to_string(), "4".into(), String::new(), String::new()], 1));
        // Empty lines below it go first.
        let mut s = after("1\r\n2");
        s.resize(10, 2);
        assert_eq!((shown(&s), s.main.first), (vec!["1".to_string(), "2".into()], 0));
        // While a program fills the screen, the one below changes too.
        let mut s = after("0123456789ab\x1b[?1049hfull");
        s.resize(6, 3);
        s.feed(b"\x1b[?1049l!");
        assert_eq!(shown(&s), ["012345", "6789ab", "!"]);
    }

    #[test]
    fn nothing_that_comes_in_breaks_it() {
        // Every command with every kind of number, in the smallest sizes too.
        for (cols, rows) in [(2, 1), (3, 2), (10, 4)] {
            let mut s = Screen::new(cols, rows);
            for lead in ["", "?", ">", "1;1r\x1b["] {
                for letter in ' '..='~' {
                    for n in ["", "0", "1", "2;2", "3", "47", "1049", "65535;65535", "18446744073709551615;18446744073709551615", "99999999999999999999"] {
                        s.feed(format!("漢a\x1b[{lead}{n}{letter}字\x1b{letter}\n\x1b\\").as_bytes());
                        s.resize(2 + n.len() % cols.max(2), rows);
                        s.frame(&mut Seen::default());
                    }
                }
            }
            assert!(s.main.lines.len() <= KEPT + rows && s.main.lines.len() >= s.rows);
        }
    }
}
