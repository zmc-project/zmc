//! Emulator на `alacritty_terminal` (TM-5): `Term`, `Processor` і перетворення
//! клітинок у наші типи. Типи бібліотеки за межі цього модуля не виходять.

use std::cell::RefCell;
use std::rc::Rc;

use alacritty_terminal::Grid;
use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions as _;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode, test::TermSize};
use alacritty_terminal::vte::ansi::{self, NamedColor, Processor, StdSyncHandler};

use crate::emulator::{Cell, Color, Cursor, CursorShape, Emulator, Event, Features, Gone, LineNo, Mark, MarkKind, Palette, Rgb, Row, Screen, Style, View, Width, default_color, modes};

/// Скільки рядків прокрутки тримає емулятор.
pub const SCROLLBACK: usize = 10_000;

/// Шматок, яким байти йдуть бібліотеці (TM-5.1).
const SLICE: usize = 4096;

/// Що слухач зібрав під час розбору.
struct Shared {
    replies: Vec<u8>,
    events: Vec<Event>,
    size: WindowSize,
    palette: Option<Palette>,
}

#[derive(Clone)]
struct Listener(Rc<RefCell<Shared>>);

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        let mut shared = self.0.borrow_mut();
        match event {
            TermEvent::PtyWrite(text) => shared.replies.extend_from_slice(text.as_bytes()),
            TermEvent::TextAreaSizeRequest(format) => {
                let reply = format(shared.size);
                shared.replies.extend_from_slice(reply.as_bytes());
            }
            TermEvent::ColorRequest(index, format) => {
                let color = shared.palette.as_ref().and_then(|palette| palette.color(index)).unwrap_or_else(|| default_color(index));
                let reply = format(ansi::Rgb { r: color.r, g: color.g, b: color.b });
                shared.replies.extend_from_slice(reply.as_bytes());
            }
            TermEvent::Title(title) => shared.events.push(Event::Title(title)),
            TermEvent::ResetTitle => shared.events.push(Event::Title(String::new())),
            TermEvent::Bell => shared.events.push(Event::Bell),
            TermEvent::ClipboardStore(_, text) => shared.events.push(Event::Clipboard(text)),
            _ => {}
        }
    }
}

pub struct Alacritty {
    term: Term<Listener>,
    parser: Processor<StdSyncHandler>,
    shared: Rc<RefCell<Shared>>,
}

impl Alacritty {
    pub fn new(cols: u16, rows: u16) -> Self {
        let (cols, rows) = (cols.max(2), rows.max(1));
        let size = WindowSize { num_lines: rows, num_cols: cols, cell_width: 1, cell_height: 1 };
        let shared = Rc::new(RefCell::new(Shared { replies: Vec::new(), events: Vec::new(), size, palette: None }));
        let config = Config { scrolling_history: SCROLLBACK, ..Config::default() };
        let term = Term::new(config, &TermSize::new(cols as usize, rows as usize), Listener(shared.clone()));
        Self { term, parser: Processor::new(), shared }
    }

    /// Логічних рядків, що випали з прокрутки, і чи випав початок рядка, що
    /// лишився першим (лічильники латки на `Grid`, TM-5.2). Документ — основний
    /// екран, і на альтернативному теж.
    fn dropped(&self) -> (u64, bool) {
        let grid = self.term.primary_grid();
        (grid.dropped_lines(), grid.dropped_wrapped())
    }

    /// Мітка OSC 133 з `Term` — у нашу (TM-5.2, TM-5.4): номер логічного
    /// рядка — лічильник викинутих логічних рядків плюс рядки без `WRAPLINE`
    /// над рядком мітки. Види, крім `A`–`D`, подій не дають. Номера нема
    /// лише в мітки, поставленої на альтернативному екрані: мітка основного
    /// екрана, за якою в тому самому шматку програма взяла альтернативний
    /// (`C` і `vim`), свій рядок має (PT-3.17).
    fn mark(&self, prompt: &alacritty_terminal::term::SemanticPrompt) -> Option<Mark> {
        let kind = match prompt.kind {
            'A' => MarkKind::A,
            'B' => MarkKind::B,
            'C' => MarkKind::C,
            'D' => MarkKind::D,
            _ => return None,
        };
        let exit = if kind == MarkKind::D { prompt.params.first().and_then(|code| code.parse().ok()) } else { None };
        let key = prompt.params.iter().find_map(|param| param.strip_prefix("zmc=")).map(str::to_string);
        let number = prompt.params.iter().find_map(|param| param.strip_prefix("n=")?.parse().ok());
        let line = if prompt.alt { None } else { self.line_of_row(prompt.row) };
        Some(Mark { kind, exit, key, prompt: number, row: prompt.point.line.0.max(0) as usize, col: prompt.point.column.0, grid_row: prompt.row, line })
    }

    /// Логічний рядок, якому належить рядок сітки з наскрізним номером `row`;
    /// `None` — рядок чи початок його логічного рядка вже випав. Рахує по
    /// основному екрану, хоч би який був зараз.
    fn line_of_row(&self, row: u64) -> Option<LineNo> {
        let grid = self.term.primary_grid();
        let history = grid.history_size() as u64;
        let line = (row.checked_sub(grid.dropped_rows())? as i64 - history as i64) as i32;
        if line >= grid.screen_lines() as i32 {
            return None;
        }
        let (mut number, partial) = (grid.dropped_lines(), grid.dropped_wrapped());
        let mut started = !partial;
        for above in grid.topmost_line().0..line {
            if !Self::wraps(grid, above) {
                number += 1;
                started = true;
            }
        }
        started.then_some(LineNo(number))
    }

    fn wrapped(&self, line: i32) -> bool {
        Self::wraps(self.term.grid(), line)
    }

    /// Рядок `line` сітки `grid` переноситься в наступний.
    fn wraps(grid: &Grid<alacritty_terminal::term::cell::Cell>, line: i32) -> bool {
        grid[Line(line)][Column(grid.columns() - 1)].flags.contains(Flags::WRAPLINE)
    }

    /// Межі логічних рядків: перший і останній рядок сітки кожного, від верху
    /// прокрутки. Порожні рядки внизу екрана — не вивід. На альтернативному
    /// екрані основний лежить окремо — порожньо.
    fn groups(&self) -> Vec<(i32, i32)> {
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            return Vec::new();
        }
        Self::groups_in(self.term.grid())
    }

    /// Межі логічних рядків сітки `grid` (`groups`).
    fn groups_in(grid: &Grid<alacritty_terminal::term::cell::Cell>) -> Vec<(i32, i32)> {
        let columns = grid.columns();
        let (top, bottom) = (grid.topmost_line().0, grid.bottommost_line().0);
        let mut groups = Vec::new();
        let mut start = top;
        for line in top..=bottom {
            if !Self::wraps(grid, line) || line == bottom {
                groups.push((start, line));
                start = line + 1;
            }
        }
        let blank = |&(first, last): &(i32, i32)| (first..=last).all(|line| (0..columns).all(|c| grid[Line(line)][Column(c)].c == ' '));
        while groups.last().is_some_and(blank) {
            groups.pop();
        }
        groups
    }

    /// Знаків документа в рядку сітки.
    fn row_chars(&self, line: i32) -> u32 {
        let grid = self.term.grid();
        let row = &grid[Line(line)];
        (0..grid.columns())
            .map(|c| &row[Column(c)])
            .filter(|cell| !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER))
            .map(|cell| 1 + cell.zerowidth().map_or(0, |z| z.len() as u32))
            .sum()
    }

    /// Місце кожного рядка екрана в документі: логічний рядок і знак, з якого
    /// рядок екрана починається.
    fn row_positions(&self) -> Vec<(LineNo, u32)> {
        let grid = self.term.grid();
        let rows = grid.screen_lines() as i32;
        let (dropped, _) = self.dropped();
        // Від верху прокрутки до першого рядка екрана.
        let (mut index, mut offset) = (dropped, 0u32);
        for line in grid.topmost_line().0..0 {
            if self.wrapped(line) {
                offset += self.row_chars(line);
            } else {
                index += 1;
                offset = 0;
            }
        }
        let mut out = Vec::with_capacity(rows as usize);
        for line in 0..rows {
            out.push((LineNo(index), offset));
            if self.wrapped(line) {
                offset += self.row_chars(line);
            } else {
                index += 1;
                offset = 0;
            }
        }
        out
    }

    /// Клітинки рядків сітки `first..=last` підряд.
    fn group_cells(&self, first: i32, last: i32) -> Vec<Cell> {
        Self::cells_in(self.term.grid(), first, last)
    }

    /// Клітинки рядків `first..=last` сітки `grid`.
    fn cells_in(grid: &Grid<alacritty_terminal::term::cell::Cell>, first: i32, last: i32) -> Vec<Cell> {
        let columns = grid.columns();
        let mut cells = Vec::with_capacity(columns * (last - first + 1) as usize);
        for line in first..=last {
            let row = &grid[Line(line)];
            for column in 0..columns {
                let mut cell = Cell::default();
                convert(&row[Column(column)], &mut cell, None);
                cells.push(cell);
            }
        }
        cells
    }
}

/// Клітинка alacritty — у нашу; `links` — таблиця гіперпосилань екрана.
fn convert(from: &alacritty_terminal::term::cell::Cell, to: &mut Cell, links: Option<&mut Vec<String>>) {
    // На початку пропуску табуляції alacritty кладе сам `\t` — мітку для
    // копіювання тексту. Клітинка екрана — одне знакомісце, і табуляція в ній
    // — пробіл: інакше рядок журналу мав би `\t` і ще пробіли пропуску, і
    // гортання розгорнуло б табуляцію вдруге (`modified:` git status їхав
    // праворуч).
    to.c = if from.c == '\t' { ' ' } else { from.c };
    to.extra.clear();
    if let Some(extra) = from.zerowidth() {
        to.extra.extend_from_slice(extra);
    }
    to.width = if from.flags.contains(Flags::WIDE_CHAR) {
        Width::Two
    } else if from.flags.contains(Flags::WIDE_CHAR_SPACER) {
        Width::Tail
    } else if from.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
        Width::Pad
    } else {
        Width::One
    };
    to.style = style_of(from);
    to.link = None;
    if let Some(links) = links
        && let Some(link) = from.hyperlink()
    {
        let index = links.iter().position(|uri| uri == link.uri()).unwrap_or_else(|| {
            links.push(link.uri().to_string());
            links.len() - 1
        });
        to.link = Some(index as u32);
    }
}

fn color_of(color: ansi::Color, default: NamedColor) -> Color {
    match color {
        ansi::Color::Named(named) if named == default => Color::Default,
        ansi::Color::Named(named) => match named as usize {
            index @ 0..16 => Color::Named(index as u8),
            // Тьмяні — як звичайні з прапорцем dim.
            index @ 259..267 => Color::Named((index - 259) as u8),
            _ => Color::Default,
        },
        ansi::Color::Indexed(index) => Color::Indexed(index),
        ansi::Color::Spec(rgb) => Color::Rgb(Rgb { r: rgb.r, g: rgb.g, b: rgb.b }),
    }
}

fn style_of(cell: &alacritty_terminal::term::cell::Cell) -> Style {
    let mut flags = 0u16;
    for (flag, bit) in [
        (Flags::BOLD, Style::BOLD),
        (Flags::DIM, Style::DIM),
        (Flags::ITALIC, Style::ITALIC),
        (Flags::INVERSE, Style::INVERSE),
        (Flags::HIDDEN, Style::HIDDEN),
        (Flags::STRIKEOUT, Style::STRIKEOUT),
        (Flags::UNDERLINE, Style::UNDERLINE),
        (Flags::DOUBLE_UNDERLINE, Style::DOUBLE_UNDERLINE),
        (Flags::UNDERCURL, Style::UNDERCURL),
        (Flags::DOTTED_UNDERLINE, Style::DOTTED_UNDERLINE),
        (Flags::DASHED_UNDERLINE, Style::DASHED_UNDERLINE),
    ] {
        if cell.flags.contains(flag) {
            flags |= bit;
        }
    }
    let underline = cell.underline_color().map_or(Color::Default, |color| color_of(color, NamedColor::Foreground));
    Style { fg: color_of(cell.fg, NamedColor::Foreground), bg: color_of(cell.bg, NamedColor::Background), underline, flags }
}

fn modes_of(mode: TermMode) -> u32 {
    let mut bits = 0u32;
    for (flag, bit) in [
        (TermMode::APP_CURSOR, modes::APP_CURSOR),
        (TermMode::APP_KEYPAD, modes::APP_KEYPAD),
        (TermMode::MOUSE_REPORT_CLICK, modes::MOUSE_CLICK),
        (TermMode::MOUSE_DRAG, modes::MOUSE_DRAG),
        (TermMode::MOUSE_MOTION, modes::MOUSE_MOTION),
        (TermMode::SGR_MOUSE, modes::SGR_MOUSE),
        (TermMode::UTF8_MOUSE, modes::UTF8_MOUSE),
        (TermMode::BRACKETED_PASTE, modes::BRACKETED_PASTE),
        (TermMode::FOCUS_IN_OUT, modes::FOCUS_IN_OUT),
        (TermMode::ALT_SCREEN, modes::ALT_SCREEN),
        (TermMode::ALTERNATE_SCROLL, modes::ALTERNATE_SCROLL),
    ] {
        if mode.contains(flag) {
            bits |= bit;
        }
    }
    bits
}

impl Emulator for Alacritty {
    fn feed(&mut self, bytes: &[u8]) {
        // Мітки — після кожного шматка, поки їхній рядок ще в сітці (TM-5.1).
        // Каталог шматка — раніше за його мітки: оболонка друкує OSC 7 перед
        // запрошенням, і мітка `B` того самого шматка вже бачить новий
        // каталог (PT-3.10).
        for slice in bytes.chunks(SLICE) {
            self.parser.advance(&mut self.term, slice);
            let prompts = self.term.take_semantic_prompts();
            let marks: Vec<Mark> = prompts.iter().filter_map(|prompt| self.mark(prompt)).collect();
            let cwd = self.term.take_working_directory();
            let mut shared = self.shared.borrow_mut();
            shared.events.extend(cwd.map(Event::Cwd));
            shared.events.extend(marks.into_iter().map(Event::Mark));
        }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = (cols.max(2), rows.max(1));
        self.shared.borrow_mut().size = WindowSize { num_lines: rows, num_cols: cols, cell_width: 1, cell_height: 1 };
        self.term.resize(TermSize::new(cols as usize, rows as usize));
    }

    fn set_palette(&mut self, palette: Option<Palette>) {
        self.shared.borrow_mut().palette = palette;
    }

    fn screen(&self, out: &mut Screen) {
        let grid = self.term.grid();
        let (cols, rows) = (grid.columns(), grid.screen_lines());
        let positions = self.row_positions();
        out.cols = cols;
        out.links.clear();
        out.rows.resize_with(rows, Row::default);
        for (index, row) in out.rows.iter_mut().enumerate() {
            let source = &grid[Line(index as i32)];
            row.cells.resize_with(cols, Cell::default);
            for (column, cell) in row.cells.iter_mut().enumerate() {
                convert(&source[Column(column)], cell, Some(&mut out.links));
            }
            row.wrap = source[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            (row.line, row.offset) = positions.get(index).copied().unwrap_or_default();
        }
        let style = self.term.cursor_style();
        let point = grid.cursor.point;
        out.cursor = Cursor {
            row: point.line.0.max(0) as usize,
            col: point.column.0,
            shape: match style.shape {
                ansi::CursorShape::Block => CursorShape::Block,
                ansi::CursorShape::Underline => CursorShape::Underline,
                ansi::CursorShape::Beam => CursorShape::Beam,
                ansi::CursorShape::HollowBlock => CursorShape::Hollow,
                ansi::CursorShape::Hidden => CursorShape::Hidden,
            },
            visible: self.term.mode().contains(TermMode::SHOW_CURSOR),
            blink: style.blinking,
        };
        let mode = *self.term.mode();
        out.alt = mode.contains(TermMode::ALT_SCREEN);
        out.modes = modes_of(mode);
        out.history = grid.history_size();
    }

    fn view(&self) -> View {
        let grid = self.term.grid();
        View { cursor_row: grid.cursor.point.line.0.max(0) as usize, rows: grid.screen_lines(), alt: self.term.mode().contains(TermMode::ALT_SCREEN) }
    }

    fn cursor_text(&self) -> String {
        let grid = self.term.grid();
        let row = &grid[grid.cursor.point.line];
        let end = grid.cursor.point.column.0.min(grid.columns());
        (0..end).map(|c| row[Column(c)].c).collect()
    }

    fn take_events(&mut self, out: &mut Vec<Event>) {
        out.append(&mut self.shared.borrow_mut().events);
    }

    fn take_replies(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.shared.borrow_mut().replies);
    }

    fn lines(&self, from: LineNo, count: usize) -> Result<Vec<Vec<Cell>>, Gone> {
        if from < self.first_line() {
            return Err(Gone);
        }
        let (dropped, _) = self.dropped();
        let groups = self.groups();
        let skip = (from.0 - dropped) as usize;
        Ok(groups.iter().skip(skip).take(count).map(|&(first, last)| self.group_cells(first, last)).collect())
    }

    fn final_lines(&self) -> Vec<Vec<Cell>> {
        let grid = self.term.primary_grid();
        let (_, partial) = self.dropped();
        Self::groups_in(grid).into_iter().skip(usize::from(partial)).map(|(first, last)| Self::cells_in(grid, first, last)).collect()
    }

    fn filled_rows(&self) -> usize {
        let grid = self.term.primary_grid();
        let columns = grid.columns();
        (0..grid.screen_lines() as i32).filter(|&line| (0..columns).any(|c| grid[Line(line)][Column(c)].c != ' ')).count()
    }

    fn first_line(&self) -> LineNo {
        let (dropped, partial) = self.dropped();
        LineNo(dropped + partial as u64)
    }

    fn end_line(&self) -> LineNo {
        let (dropped, _) = self.dropped();
        LineNo(dropped + self.groups().len() as u64).max(self.first_line())
    }

    fn supports(&self) -> Features {
        Features { marks: true, cwd: true, hyperlinks: true, underline_colors: true }
    }
}
