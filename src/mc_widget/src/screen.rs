//! Текстова сітка екрана (SPEC §4.8).
//!
//! Кожен текстовий бокс і кожен штрих рамки під час `prepaint` повідомляє свої
//! межі невидимим `canvas`. Наприкінці кадру записи зводяться в сітку
//! знакомісць **у порядку малювання**: пізніший запис перекриває раніший, як
//! пізніше намальоване перекриває раніше на екрані. Звідси виділення мишею,
//! копіювання і текстовий знімок для звірки з MC.

use gpui::{
    App, Bounds, Global, Hsla, IntoElement, Pixels, Point, Styled, Window, canvas,
};

/// Колір знака і тла клітинки — для виділення справжньою інверсією (B-082).
pub type Colors = (Hsla, Hsla);
use mc_text::char_width;

/// Штрих виходить із клітинки ліворуч, праворуч, угору, вниз.
const LEFT: u8 = 1;
const RIGHT: u8 = 2;
const UP: u8 = 4;
const DOWN: u8 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cell {
    Blank,
    Char(char),
    /// Друга половина широкого символу.
    Wide,
    /// Штрих рамки; біти — у який бік він виходить із клітинки.
    Line(u8),
}

impl Cell {
    fn is_vertical_line(self) -> bool {
        matches!(self, Cell::Line(m) if m & (UP | DOWN) != 0)
    }

    fn is_horizontal_line(self) -> bool {
        matches!(self, Cell::Line(m) if m & (LEFT | RIGHT) != 0)
    }
}

/// Прямокутник у клітинках, межі включно.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CellRect {
    pub top: usize,
    pub left: usize,
    pub bottom: usize,
    pub right: usize,
}

#[derive(Clone, Default, Debug)]
pub struct Grid {
    pub cols: usize,
    pub rows: usize,
    cells: Vec<Cell>,
    /// Кольори клітинок: хто намалював знак чи тло; штрихи рамки кольорів
    /// не міняють.
    colors: Vec<Option<Colors>>,
}

impl Grid {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols,
            rows,
            cells: vec![Cell::Blank; cols * rows],
            colors: vec![None; cols * rows],
        }
    }

    /// Кольори клітинки, якщо їх хтось записав.
    pub fn colors(&self, row: usize, col: usize) -> Option<Colors> {
        if row < self.rows && col < self.cols { self.colors[row * self.cols + col] } else { None }
    }

    fn paint(&mut self, row: isize, col: isize, colors: Option<Colors>) {
        if row >= 0 && col >= 0 && (row as usize) < self.rows && (col as usize) < self.cols {
            self.colors[row as usize * self.cols + col as usize] = colors;
        }
    }

    pub fn get(&self, row: usize, col: usize) -> Cell {
        if row < self.rows && col < self.cols {
            self.cells[row * self.cols + col]
        } else {
            Cell::Blank
        }
    }

    fn set(&mut self, row: isize, col: isize, cell: Cell) {
        if row >= 0 && col >= 0 && (row as usize) < self.rows && (col as usize) < self.cols {
            let index = row as usize * self.cols + col as usize;
            // Символ, що перекриває половину широкого, знищує і другу половину.
            if let Cell::Wide = self.cells[index]
                && col > 0
            {
                self.cells[index - 1] = Cell::Blank;
            }
            self.cells[index] = cell;
        }
    }

    fn add_line(&mut self, row: isize, col: isize, mask: u8) {
        if row >= 0 && col >= 0 && (row as usize) < self.rows && (col as usize) < self.cols {
            let index = row as usize * self.cols + col as usize;
            self.cells[index] = match self.cells[index] {
                Cell::Line(old) => Cell::Line(old | mask),
                _ => Cell::Line(mask),
            };
        }
    }

    pub fn put_text(&mut self, row: isize, col: isize, text: &str, max_cols: usize, colors: Option<Colors>) {
        // Бокс фарбує всю свою ширину, хоч текст і коротший.
        for c in 0..max_cols {
            self.paint(row, col + c as isize, colors);
        }
        let mut used = 0usize;
        for ch in text.chars() {
            let w = char_width(ch);
            if w == 0 {
                continue;
            }
            if used + w > max_cols {
                break;
            }
            self.set(row, col + used as isize, Cell::Char(ch));
            if w == 2 {
                self.set(row, col + used as isize + 1, Cell::Wide);
            }
            used += w;
        }
    }

    pub fn put_hline(&mut self, row: isize, first: isize, last: isize) {
        if first == last {
            self.add_line(row, first, LEFT | RIGHT);
            return;
        }
        for col in first..=last {
            let mut mask = 0;
            if col > first {
                mask |= LEFT;
            }
            if col < last {
                mask |= RIGHT;
            }
            self.add_line(row, col, mask);
        }
    }

    pub fn put_vline(&mut self, col: isize, first: isize, last: isize) {
        if first == last {
            self.add_line(first, col, UP | DOWN);
            return;
        }
        for row in first..=last {
            let mut mask = 0;
            if row > first {
                mask |= UP;
            }
            if row < last {
                mask |= DOWN;
            }
            self.add_line(row, col, mask);
        }
    }

    pub fn clear(&mut self, top: isize, left: isize, bottom: isize, right: isize, colors: Option<Colors>) {
        for row in top..=bottom {
            for col in left..=right {
                self.set(row, col, Cell::Blank);
                self.paint(row, col, colors);
            }
        }
    }

    /// Бокс, у якому лежить клітинка: до найближчих ліній з чотирьох боків.
    /// Для клітинки, що сама є лінією, боксу нема.
    pub fn box_at(&self, row: usize, col: usize) -> Option<CellRect> {
        if row >= self.rows || col >= self.cols || matches!(self.get(row, col), Cell::Line(_)) {
            return None;
        }
        let left = (0..col)
            .rev()
            .find(|&c| self.get(row, c).is_vertical_line())
            .map_or(0, |c| c + 1);
        let right = (col + 1..self.cols)
            .find(|&c| self.get(row, c).is_vertical_line())
            .map_or(self.cols - 1, |c| c - 1);
        let top = (0..row)
            .rev()
            .find(|&r| self.get(r, col).is_horizontal_line())
            .map_or(0, |r| r + 1);
        let bottom = (row + 1..self.rows)
            .find(|&r| self.get(r, col).is_horizontal_line())
            .map_or(self.rows - 1, |r| r - 1);
        Some(CellRect {
            top,
            left,
            bottom,
            right,
        })
    }

    /// Текст потокового виділення від `start` до `end` (обидва включно,
    /// `start` раніше за `end`) у межах боксу `rect`. Лінії не копіюються,
    /// хвостові пробіли рядка відкидаються.
    pub fn selected_text(
        &self,
        rect: CellRect,
        start: (usize, usize),
        end: (usize, usize),
    ) -> String {
        let mut lines = Vec::new();
        for (row, first, last) in selection_rows(rect, start, end) {
            let mut line = String::new();
            for col in first..=last {
                match self.get(row, col) {
                    Cell::Char(ch) => line.push(ch),
                    Cell::Wide => {}
                    Cell::Blank | Cell::Line(_) => line.push(' '),
                }
            }
            lines.push(line.trim_end().to_string());
        }
        lines.join("\n")
    }

    /// Рядок `row` від колонки `first` до `last` включно так, як його видно:
    /// лінії — гліфами псевдографіки, друга половина широкого — нічим.
    pub fn row_text(&self, row: usize, first: usize, last: usize) -> String {
        (first..=last)
            .filter_map(|col| match self.get(row, col) {
                Cell::Blank => Some(' '),
                Cell::Char(ch) => Some(ch),
                Cell::Wide => None,
                Cell::Line(mask) => Some(glyph(mask)),
            })
            .collect()
    }

    /// Знімок для звірки з MC: лінії подаються гліфами псевдографіки.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for row in 0..self.rows {
            let mut line = String::new();
            for col in 0..self.cols {
                match self.get(row, col) {
                    Cell::Blank => line.push(' '),
                    Cell::Char(ch) => line.push(ch),
                    Cell::Wide => {}
                    Cell::Line(mask) => line.push(glyph(mask)),
                }
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }
}

/// Рядки потокового виділення в межах боксу: `(рядок, перша колонка, остання)`.
pub fn selection_rows(
    rect: CellRect,
    start: (usize, usize),
    end: (usize, usize),
) -> Vec<(usize, usize, usize)> {
    (start.0..=end.0)
        .map(|row| {
            let first = if row == start.0 { start.1 } else { rect.left };
            let last = if row == end.0 { end.1 } else { rect.right };
            (row, first, last)
        })
        .filter(|(_, first, last)| first <= last)
        .collect()
}

fn glyph(mask: u8) -> char {
    match mask {
        m if m == LEFT | RIGHT | UP | DOWN => '┼',
        m if m == LEFT | RIGHT | DOWN => '┬',
        m if m == LEFT | RIGHT | UP => '┴',
        m if m == UP | DOWN | RIGHT => '├',
        m if m == UP | DOWN | LEFT => '┤',
        m if m == RIGHT | DOWN => '┌',
        m if m == LEFT | DOWN => '┐',
        m if m == RIGHT | UP => '└',
        m if m == LEFT | UP => '┘',
        m if m & (UP | DOWN) != 0 && m & (LEFT | RIGHT) == 0 => '│',
        _ => '─',
    }
}

enum Op {
    Text(Bounds<Pixels>, String, Option<Colors>),
    Stroke(Bounds<Pixels>),
    Fill(Bounds<Pixels>, Option<Colors>),
}

/// Записи поточного кадру і зведена сітка попереднього.
#[derive(Default)]
pub struct ScreenRecorder {
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    cols: usize,
    rows: usize,
    ops: Vec<Op>,
    grid: Grid,
}

impl Global for ScreenRecorder {}

impl ScreenRecorder {
    /// Сітка останнього завершеного кадру.
    pub fn grid(cx: &App) -> Grid {
        cx.try_global::<Self>().map(|r| r.grid.clone()).unwrap_or_default()
    }

    /// Клітинка під точкою вікна.
    pub fn cell_at(cx: &App, point: Point<Pixels>) -> Option<(usize, usize)> {
        let r = cx.try_global::<Self>()?;
        if r.cell_width <= Pixels::ZERO || r.line_height <= Pixels::ZERO {
            return None;
        }
        let col = ((point.x - r.origin.x) / r.cell_width).floor();
        let row = ((point.y - r.origin.y) / r.line_height).floor();
        (col >= 0. && row >= 0. && (col as usize) < r.cols && (row as usize) < r.rows)
            .then_some((row as usize, col as usize))
    }

    /// Клітинка під точкою, притиснута до меж сітки: для протягування мишею
    /// за край вікна.
    pub fn cell_near(cx: &App, point: Point<Pixels>) -> Option<(usize, usize)> {
        let r = cx.try_global::<Self>()?;
        if r.cols == 0 || r.rows == 0 || r.cell_width <= Pixels::ZERO {
            return None;
        }
        let col = r.col_of(point.x).floor().clamp(0., (r.cols - 1) as f32);
        let row = r.row_of(point.y).floor().clamp(0., (r.rows - 1) as f32);
        Some((row as usize, col as usize))
    }

    fn col_of(&self, x: Pixels) -> f32 {
        (x - self.origin.x) / self.cell_width
    }

    fn row_of(&self, y: Pixels) -> f32 {
        (y - self.origin.y) / self.line_height
    }

    fn build(&mut self) {
        let mut grid = Grid::new(self.cols, self.rows);
        // Півпікселя всередину, щоб край штриха на межі клітинок не зачепив
        // сусідню.
        let inset = gpui::px(0.5);
        for op in &self.ops {
            match op {
                Op::Text(b, text, colors) => {
                    let col = self.col_of(b.origin.x).round() as isize;
                    let row = self.row_of(b.origin.y).round() as isize;
                    let max = (b.size.width / self.cell_width).round().max(0.) as usize;
                    grid.put_text(row, col, text, max, *colors);
                }
                Op::Stroke(b) => {
                    let first_col = self.col_of(b.origin.x + inset).floor() as isize;
                    let last_col = self.col_of(b.origin.x + b.size.width - inset).floor() as isize;
                    let first_row = self.row_of(b.origin.y + inset).floor() as isize;
                    let last_row =
                        self.row_of(b.origin.y + b.size.height - inset).floor() as isize;
                    if b.size.width >= b.size.height {
                        grid.put_hline(first_row, first_col, last_col);
                    } else {
                        grid.put_vline(first_col, first_row, last_row);
                    }
                }
                Op::Fill(b, colors) => {
                    let left = self.col_of(b.origin.x).round() as isize;
                    let right = self.col_of(b.origin.x + b.size.width).round() as isize - 1;
                    let top = self.row_of(b.origin.y).round() as isize;
                    let bottom = self.row_of(b.origin.y + b.size.height).round() as isize - 1;
                    grid.clear(top, left, bottom, right, *colors);
                }
            }
        }
        self.grid = grid;
    }
}

fn push(cx: &mut App, op: Op) {
    cx.default_global::<ScreenRecorder>().ops.push(op);
}

/// Невидимий супутник текстового боксу: записує його вміст у сітку.
pub fn record_text(text: String, colors: Colors) -> impl IntoElement {
    canvas(
        move |bounds, _: &mut Window, cx: &mut App| push(cx, Op::Text(bounds, text, Some(colors))),
        |_, _, _, _| {},
    )
    // Без явного кута абсолютний елемент стає у «статичну» позицію —
    // після тексту батька, тобто на рядок нижче.
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Супутник штриха рамки.
pub fn record_stroke() -> impl IntoElement {
    canvas(
        |bounds, _: &mut Window, cx: &mut App| push(cx, Op::Stroke(bounds)),
        |_, _, _, _| {},
    )
    // Без явного кута абсолютний елемент стає у «статичну» позицію —
    // після тексту батька, тобто на рядок нижче.
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Супутник суцільної заливки, що ховає все під собою (тло діалогу, тінь).
pub fn record_fill(colors: Option<Colors>) -> impl IntoElement {
    canvas(
        move |bounds, _: &mut Window, cx: &mut App| push(cx, Op::Fill(bounds, colors)),
        |_, _, _, _| {},
    )
    // Без явного кута абсолютний елемент стає у «статичну» позицію —
    // після тексту батька, тобто на рядок нижче.
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Початок кадру: ставиться першим дитям кореня. Задає початок сітки й
/// розмір клітинки, скидає записи.
pub fn begin_frame(cell_width: Pixels, line_height: Pixels) -> impl IntoElement {
    canvas(
        move |bounds, _: &mut Window, cx: &mut App| {
            let r = cx.default_global::<ScreenRecorder>();
            r.origin = bounds.origin;
            r.cell_width = cell_width;
            r.line_height = line_height;
            // Корінь займає ціле число рядків; по ширині залишок праворуч від
            // панелей, як у термінала, тож колонки — з відкиданням.
            r.cols = (bounds.size.width / cell_width).floor().max(0.) as usize;
            r.rows = (bounds.size.height / line_height).round().max(0.) as usize;
            r.ops.clear();
        },
        |_, _, _, _| {},
    )
    // Без явного кута абсолютний елемент стає у «статичну» позицію —
    // після тексту батька, тобто на рядок нижче.
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Кінець кадру: ставиться останнім дитям кореня. Зводить записи в сітку і,
/// якщо задано `ZMC_SCREEN_DUMP`, пише знімок у файл.
pub fn end_frame() -> impl IntoElement {
    canvas(
        |_, _: &mut Window, cx: &mut App| {
            let r = cx.default_global::<ScreenRecorder>();
            r.build();
            if let Some(path) = std::env::var_os("ZMC_SCREEN_DUMP") {
                let _ = mc_paths::scratch::replace(std::path::Path::new(&path), r.grid.to_text().as_bytes());
            }
        },
        |_, _, _, _| {},
    )
    // Без явного кута абсолютний елемент стає у «статичну» позицію —
    // після тексту батька, тобто на рядок нижче.
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framed() -> Grid {
        // ┌──┬──┐
        // │ab│cd│
        // └──┴──┘
        let mut g = Grid::new(7, 3);
        g.put_hline(0, 0, 6);
        g.put_hline(2, 0, 6);
        g.put_vline(0, 0, 2);
        g.put_vline(3, 0, 2);
        g.put_vline(6, 0, 2);
        g.put_text(1, 1, "ab", 2, None);
        g.put_text(1, 4, "cd", 2, None);
        g
    }

    #[test]
    fn стики_ліній_дають_правильні_гліфи() {
        assert_eq!(framed().to_text(), "┌──┬──┐\n│ab│cd│\n└──┴──┘\n");
    }

    #[test]
    fn бокс_обмежений_найближчими_лініями() {
        let g = framed();
        assert_eq!(
            g.box_at(1, 4),
            Some(CellRect {
                top: 1,
                left: 4,
                bottom: 1,
                right: 5
            })
        );
        assert_eq!(g.box_at(0, 1), None);
    }

    #[test]
    fn виділення_не_копіює_лінії_і_хвостові_пробіли() {
        let mut g = Grid::new(10, 3);
        g.put_text(0, 0, "one   ", 6, None);
        g.put_text(1, 0, "two", 3, None);
        g.put_vline(6, 0, 2);
        let rect = g.box_at(0, 0).unwrap();
        assert_eq!(rect.right, 5);
        assert_eq!(g.selected_text(rect, (0, 1), (1, 5)), "ne\ntwo");
    }

    #[test]
    fn широкий_символ_займає_дві_клітинки() {
        let mut g = Grid::new(4, 1);
        g.put_text(0, 0, "日本", 4, None);
        assert_eq!(g.to_text(), "日本\n");
        assert_eq!(g.get(0, 1), Cell::Wide);
    }
}
