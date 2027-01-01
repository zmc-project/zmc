//! Полотно Run screen (SPEC §37.9): сітка клітинок, яку
//! Opsbox шле кадрами. Тут нічого не розбирається — кадр застосовується до
//! сітки, сітка малюється тим самим `paint_grid`, що й колись термінал Zed.
//! Клавіші й миша кодуються за режимами з кадру.

use std::collections::HashMap;

use gpui::{Hsla, Keystroke, Rgba};
use mc_frame::{Frame, FrameColor, FrameStyle};
use mc_text::sgr;
use mc_theme::Palette;

use crate::{CellStyle, CursorShape, GridCell};

/// Режими вводу програми (біти — як у кадрі).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes(pub u32);

impl Modes {
    pub const NONE: Self = Self(0);
    pub const APP_CURSOR: Self = Self(1 << 0);
    pub const APP_KEYPAD: Self = Self(1 << 1);
    pub const MOUSE_CLICK: Self = Self(1 << 2);
    pub const MOUSE_DRAG: Self = Self(1 << 3);
    pub const MOUSE_MOTION: Self = Self(1 << 4);
    pub const SGR_MOUSE: Self = Self(1 << 5);
    pub const UTF8_MOUSE: Self = Self(1 << 6);
    pub const BRACKETED_PASTE: Self = Self(1 << 7);
    pub const FOCUS_IN_OUT: Self = Self(1 << 8);
    pub const ALT_SCREEN: Self = Self(1 << 9);
    pub const ALTERNATE_SCROLL: Self = Self(1 << 10);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Програма хоче звітів миші.
    pub fn mouse(self) -> bool {
        self.0 & (Self::MOUSE_CLICK.0 | Self::MOUSE_DRAG.0 | Self::MOUSE_MOTION.0) != 0
    }
}

/// Клітинка полотна.
#[derive(Clone, Debug, Default, PartialEq)]
struct Cell {
    text: String,
    wide: bool,
    style: u16,
}

/// Рядок полотна.
#[derive(Clone, Debug, Default)]
struct Row {
    cells: Vec<Cell>,
    wrap: bool,
    /// Місце в документі: логічний рядок і знак, з якого рядок починається.
    line: usize,
    offset: usize,
}

/// Точка сітки: рядок, колонка.
pub type Point = (usize, usize);

/// Точка документа — виводу Run, як його нумерує `Run.lines`: логічний рядок і
/// знак у ньому (SPEC §37 SH-10.7). Виділення стоїть на документі, а
/// не на екрані: новий вивід і прокрутка його не зсувають.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct DocPoint {
    pub line: usize,
    pub ch: usize,
}

/// Виділення: дві точки документа в будь-якому порядку.
pub type Selection = (DocPoint, DocPoint);

/// Чи знак `point` усередині виділення.
pub fn selected(selection: Option<Selection>, point: DocPoint) -> bool {
    selection.is_some_and(|(a, b)| {
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        start <= point && point <= end
    })
}

/// Сигнальна клавіша термінала (PT-2.39).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// Ctl-c.
    Interrupt,
    /// Ctl-\.
    Quit,
    /// Ctl-z.
    Suspend,
}

/// Що клавіша дає програмі: байти в потік вводу чи сигнальну клавішу.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyInput {
    Bytes(Vec<u8>),
    Control(Control),
}

/// Сітка Run screen.
#[derive(Clone, Default)]
pub struct Canvas {
    pub cols: usize,
    pub rows: usize,
    lines: Vec<Row>,
    styles: HashMap<u16, sgr::Style>,
    pub cursor: (usize, usize),
    pub cursor_shape: Option<CursorShape>,
    pub modes: Modes,
    pub title: String,
    /// Номер стану terminal останнього застосованого кадру (NF-3.1).
    pub seq: u64,
}

fn color(color: FrameColor) -> sgr::Color {
    match color {
        FrameColor::Default => sgr::Color::Default,
        FrameColor::Named(i) => sgr::Color::Named(i),
        FrameColor::Indexed(i) => sgr::Color::Indexed(i),
        FrameColor::Rgb(r, g, b) => sgr::Color::Rgb(r, g, b),
    }
}

fn style(style: &FrameStyle) -> sgr::Style {
    sgr::Style { fg: color(style.fg), bg: color(style.bg), underline_color: color(style.underline), flags: style.flags }
}

impl Canvas {
    /// Застосувати кадр; повертає дзвінок і запис у буфер обміну, якщо були.
    pub fn apply(&mut self, frame: &Frame) -> (bool, Option<String>) {
        // Номер лише росте: кадр без номера (0) його не скидає.
        self.seq = self.seq.max(frame.seq);
        let (cols, rows) = (frame.cols as usize, frame.rows as usize);
        if frame.full || cols != self.cols || rows != self.rows {
            self.cols = cols;
            self.rows = rows;
            self.lines = vec![Row::default(); rows];
        }
        // Повний кадр несе свою таблицю стилів: Opsbox міг почати номери
        // наново (R-199).
        if frame.full {
            self.styles.clear();
        }
        for (id, def) in &frame.styles {
            self.styles.insert(*id, style(def));
        }
        for line in &frame.lines {
            let Some(row) = self.lines.get_mut(line.row as usize) else { continue };
            row.wrap = line.wrap;
            row.line = line.line as usize;
            row.offset = line.offset as usize;
            row.cells.clear();
            let mut chars = line.text.chars();
            for run in &line.runs {
                let mc_frame::Run { style: id, kind, len } = mc_frame::Run::unpack(*run);
                let (kind, len) = (kind, len as usize);
                if matches!(kind, mc_frame::RunKind::Combined | mc_frame::RunKind::WideCombined) {
                    // Комбінований: одна клітинка з `len` знаків; широкий — ще й
                    // заступник другої половини, як у широкого (R-42).
                    let text: String = chars.by_ref().take(len).collect();
                    let wide = kind == mc_frame::RunKind::WideCombined;
                    row.cells.push(Cell { text, wide, style: id });
                    if wide {
                        row.cells.push(Cell { text: String::new(), wide: false, style: id });
                    }
                    continue;
                }
                for _ in 0..len {
                    let Some(c) = chars.next() else { break };
                    row.cells.push(Cell { text: c.to_string(), wide: kind == mc_frame::RunKind::Wide, style: id });
                    if kind == mc_frame::RunKind::Wide {
                        // Друга половина широкого знака — порожня клітинка-заступник.
                        row.cells.push(Cell { text: String::new(), wide: false, style: id });
                    }
                }
            }
        }
        self.cursor = (frame.cursor.row as usize, frame.cursor.col as usize);
        self.cursor_shape = match (frame.cursor.visible, frame.cursor.shape) {
            (false, _) | (_, 4) => None,
            (_, 1) => Some(CursorShape::Underline),
            (_, 2) => Some(CursorShape::Bar),
            (_, 3) => Some(CursorShape::Hollow),
            _ => Some(CursorShape::Block),
        };
        self.modes = Modes(frame.modes);
        self.title = frame.title.clone();
        (frame.bell, frame.clipboard.clone())
    }

    /// Набране, якого terminal ще не намалював (bigjob no-flicker, NF-1
    /// PRD): знаки `text` у рядку `row` від колонки `col`, решта рядка —
    /// порожня, курсор — за ними. Рядок, що пішов у Shell, не зникає між Enter
    /// і кадром, де bash намалював його сам.
    pub fn echo(&mut self, row: usize, col: usize, text: &str) {
        let cols = self.cols;
        let Some(line) = self.lines.get_mut(row) else { return };
        line.cells.resize_with(col.max(line.cells.len()), || Cell { text: " ".into(), wide: false, style: 0 });
        line.cells.truncate(col);
        let mut column = col;
        // Клітинки — одним правилом із сіткою екрана: комбінувальний знак —
        // у клітинці свого знака, а не окремою клітинкою (Н4, R-994).
        for (cell, width) in mc_text::column::cells(text) {
            let wide = width == 2;
            if column + usize::from(wide) >= cols {
                break;
            }
            line.cells.push(Cell { text: cell.to_string(), wide, style: 0 });
            column += 1;
            if wide {
                line.cells.push(Cell { text: String::new(), wide: false, style: 0 });
                column += 1;
            }
        }
        self.cursor = (row, column.min(cols.saturating_sub(1)));
    }

    fn style_of(&self, id: u16) -> sgr::Style {
        if id == 0 { sgr::Style::default() } else { self.styles.get(&id).copied().unwrap_or_default() }
    }

    /// Комірки для малювання і номер комірки курсора; `selection` — у точках
    /// документа.
    pub fn cells(&self, palette: &Palette, focused: bool, selection: Option<Selection>) -> (Vec<GridCell>, Option<(CursorShape, usize)>) {
        let mut out = Vec::new();
        let mut cursor = None;
        for (row_index, row) in self.lines.iter().enumerate() {
            let mut ch = row.offset;
            for (column, cell) in row.cells.iter().enumerate() {
                if cell.text.is_empty() && column > 0 && row.cells[column - 1].wide {
                    continue;
                }
                if (row_index, column) == self.cursor {
                    cursor = Some(out.len());
                }
                let selected = !cell.text.is_empty() && selected(selection, DocPoint { line: row.line, ch });
                ch += cell.text.chars().count();
                out.push(grid_cell(row_index, column, if cell.text.is_empty() { " " } else { &cell.text }, cell.wide, self.style_of(cell.style), selected, palette));
            }
            // Курсор за кінцем надісланого рядка — на порожній клітинці.
            if self.cursor.0 == row_index && self.cursor.1 >= row.cells.len() && cursor.is_none() {
                cursor = Some(out.len());
                out.push(grid_cell(row_index, self.cursor.1, " ", false, sgr::Style::default(), false, palette));
            }
        }
        let shape = self.cursor_shape.map(|shape| if focused { shape } else { CursorShape::Hollow });
        (out, shape.zip(cursor))
    }

    /// Рядки екрана, на яких лежать логічні рядки документа `lines`: від
    /// першого до останнього. Жодного на екрані — `None`.
    pub fn rows_of(&self, lines: std::ops::Range<usize>) -> Option<std::ops::Range<usize>> {
        let first = self.lines.iter().position(|row| lines.contains(&row.line))?;
        let last = self.lines.iter().rposition(|row| lines.contains(&row.line))?;
        Some(first..last + 1)
    }

    /// Скільки рядків екрана зайнято: порожніх унизу запит рядків документа не
    /// віддає (`Emulator::lines`), хоч на екрані вони є.
    pub fn filled(&self) -> usize {
        let blank = |row: &Row| row.cells.iter().all(|cell| cell.text.trim().is_empty());
        self.lines.iter().rposition(|row| !blank(row)).map_or(0, |last| last + 1)
    }

    /// Точка документа під клітинкою екрана: за кінцем рядка — кінець рядка.
    pub fn point_at(&self, (row, column): Point) -> Option<DocPoint> {
        let line = self.lines.get(row.min(self.lines.len().checked_sub(1)?))?;
        let mut ch = line.offset;
        for cell in line.cells.iter().take(column) {
            ch += cell.text.chars().count();
        }
        // Права половина широкого знака — точка самого знака, а не наступного
        // (codeReview261008 WGF #47).
        if column > 0
            && line.cells.get(column).is_some_and(|cell| cell.text.is_empty())
            && let Some(wide) = line.cells.get(column - 1).filter(|cell| cell.wide)
        {
            ch -= wide.text.chars().count();
        }
        Some(DocPoint { line: line.line, ch })
    }

    /// Шматок логічного рядка, що на екрані: номер його першого знака й текст.
    pub fn line_piece(&self, line: usize) -> Option<(usize, String)> {
        let mut rows = self.lines.iter().filter(|row| row.line == line).peekable();
        let offset = rows.peek()?.offset;
        Some((offset, rows.flat_map(|row| row.cells.iter().map(|cell| cell.text.as_str())).collect()))
    }

    /// Текст логічних рядків документа, що цілком на екрані: номер рядка → текст
    /// (копіювання без запиту, SH-10.7).
    pub fn line_texts(&self) -> std::collections::HashMap<usize, String> {
        let mut out: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
        let mut partial = std::collections::HashSet::new();
        for (index, row) in self.lines.iter().enumerate() {
            let text: String = row.cells.iter().map(|cell| cell.text.as_str()).collect();
            if row.offset == 0 {
                out.insert(row.line, text);
            } else if let Some(line) = out.get_mut(&row.line) {
                line.push_str(&text);
            } else {
                // Початок рядка — над екраном: з полотна його не взяти.
                partial.insert(row.line);
            }
            // Рядок, що переноситься за низ екрана, теж неповний.
            if row.wrap && index + 1 == self.lines.len() {
                partial.insert(row.line);
            }
        }
        for line in partial {
            out.remove(&line);
        }
        out
    }

    /// Що клавіша дає програмі; `None` — клавіша не для програми. Ctl-c,
    /// Ctl-\ і Ctl-z — сигнальні клавіші: їх власник термінала шле
    /// сигналом поза потоком вводу, а Opsbox робить те, що драйвер
    /// термінала (PT-2.39).
    pub fn key(&self, keystroke: &Keystroke) -> Option<KeyInput> {
        let bytes = self.key_bytes(keystroke)?;
        Some(match bytes.as_slice() {
            [0x03] => KeyInput::Control(Control::Interrupt),
            [0x1c] => KeyInput::Control(Control::Quit),
            [0x1a] => KeyInput::Control(Control::Suspend),
            _ => KeyInput::Bytes(bytes),
        })
    }

    /// Байти клавіші для програми; `None` — клавіша не для програми.
    fn key_bytes(&self, keystroke: &Keystroke) -> Option<Vec<u8>> {
        if let Some(text) = crate::keys::to_esc_str(keystroke, self.modes, false) {
            return Some(text.as_bytes().to_vec());
        }
        let plain = !keystroke.modifiers.control && !keystroke.modifiers.platform && !keystroke.modifiers.function;
        match keystroke.key_char.as_deref() {
            Some(text) if plain && !text.is_empty() => {
                let mut bytes = Vec::new();
                if keystroke.modifiers.alt {
                    bytes.push(0x1b);
                }
                bytes.extend_from_slice(text.as_bytes());
                Some(bytes)
            }
            _ => None,
        }
    }

    /// Вставка: з bracketed paste, якщо програма його ввімкнула.
    pub fn paste(&self, text: &str) -> Vec<u8> {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.modes.contains(Modes::BRACKETED_PASTE) {
            let clean = text.replace("\x1b[201~", "");
            format!("\x1b[200~{clean}\x1b[201~").into_bytes()
        } else {
            text.into_bytes()
        }
    }

    /// Звіт миші програмі (`button`: 0 ліва, 1 середня, 2 права, 64/65 колесо;
    /// `pressed` — натиснута чи відпущена, `motion` — рух).
    pub fn mouse_report(&self, point: Point, button: u8, pressed: bool, motion: bool) -> Option<Vec<u8>> {
        if !self.modes.mouse() {
            return None;
        }
        if motion && !self.modes.contains(Modes::MOUSE_DRAG) && !self.modes.contains(Modes::MOUSE_MOTION) {
            return None;
        }
        let code = button as u32 + if motion { 32 } else { 0 };
        let (row, col) = (point.0 + 1, point.1 + 1);
        if self.modes.contains(Modes::SGR_MOUSE) {
            return Some(format!("\x1b[<{code};{col};{row}{}", if pressed { 'M' } else { 'm' }).into_bytes());
        }
        let code = if pressed || button >= 64 { code } else { 3 };
        let encode = |v: usize, out: &mut Vec<u8>| {
            let v = 32 + v as u32;
            if self.modes.contains(Modes::UTF8_MOUSE) {
                let mut buf = [0u8; 4];
                out.extend_from_slice(char::from_u32(v).unwrap_or(' ').encode_utf8(&mut buf).as_bytes());
            } else {
                out.push(v.min(255) as u8);
            }
        };
        let mut out = b"\x1b[M".to_vec();
        out.push((32 + code).min(255) as u8);
        encode(col, &mut out);
        encode(row, &mut out);
        Some(out)
    }
}

/// Комірка з кольорами теми: inverse, dim, hidden і виділення — уже враховано.
pub fn grid_cell(row: usize, column: usize, text: &str, wide: bool, style: sgr::Style, selected: bool, palette: &Palette) -> GridCell {
    let (mut fg, mut bg) = (convert(palette, style.fg, palette.default_fg), convert(palette, style.bg, palette.default_bg));
    if style.flags & sgr::INVERSE != 0 {
        std::mem::swap(&mut fg, &mut bg);
    }
    if style.flags & sgr::DIM != 0 {
        fg = Rgba { r: fg.r * 2. / 3., g: fg.g * 2. / 3., b: fg.b * 2. / 3., a: fg.a };
    }
    if selected {
        std::mem::swap(&mut fg, &mut bg);
    }
    let hidden = style.flags & sgr::HIDDEN != 0;
    GridCell {
        row,
        column,
        text: if hidden { " ".to_string() } else { text.to_string() },
        wide,
        fg: fg.into(),
        bg: bg.into(),
        style: CellStyle {
            bold: style.flags & sgr::BOLD != 0,
            italic: style.flags & sgr::ITALIC != 0,
            underline: style.flags & (sgr::UNDERLINE | sgr::DOUBLE_UNDERLINE | sgr::DOTTED_UNDERLINE | sgr::DASHED_UNDERLINE) != 0,
            undercurl: style.flags & sgr::UNDERCURL != 0,
            strike: style.flags & sgr::STRIKE != 0,
        },
    }
}

/// Рядок виводу з SGR → комірки рядка `row`, від колонки `column`; повертає
/// ширину в колонках.
pub fn sgr_cells(line: &[u8], row: usize, column: usize, palette: &Palette, out: &mut Vec<GridCell>) -> usize {
    let mut at = column;
    for (text, style) in sgr::parse(line) {
        for c in text.chars() {
            if c == '\t' {
                let stop = (at / 8 + 1) * 8;
                while at < stop {
                    out.push(grid_cell(row, at, " ", false, style, false, palette));
                    at += 1;
                }
                continue;
            }
            let width = mc_text::char_width(c);
            if width == 0 {
                if let Some(last) = out.last_mut() {
                    last.text.push(c);
                }
                continue;
            }
            out.push(grid_cell(row, at, &c.to_string(), width == 2, style, false, palette));
            at += width;
        }
    }
    at - column
}

/// Колір теми для кольору SGR.
pub fn convert(palette: &Palette, color: sgr::Color, default: Hsla) -> Rgba {
    match color {
        sgr::Color::Default => default.into(),
        sgr::Color::Named(index) | sgr::Color::Indexed(index) => palette.indexed(index as u16).into(),
        sgr::Color::Rgb(r, g, b) => Rgba { r: r as f32 / 255., g: g as f32 / 255., b: b as f32 / 255., a: 1. },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_frame::{FrameCursor, FrameLine};

    fn frame(lines: Vec<FrameLine>) -> Frame {
        Frame { cols: 10, rows: 2, full: true, lines, cursor: FrameCursor { row: 0, col: 3, shape: 0, visible: true, blink: false }, ..Frame::default() }
    }

    /// NF-1 PRD: набране стає після запрошення, решта рядка — порожня,
    /// курсор — за набраним; не ширше за полотно.
    #[test]
    fn порожнє_внизу_екрана_не_зайняте() {
        let mut canvas = Canvas::default();
        let line = |row, text: &str| FrameLine { row, wrap: false, text: text.into(), runs: vec![text.len() as u32], line: 0, offset: 0 };
        canvas.apply(&frame(vec![line(0, "$ ls"), line(1, "  ")]));
        assert_eq!(canvas.filled(), 1);
        canvas.apply(&frame(vec![line(0, ""), line(1, "a")]));
        assert_eq!(canvas.filled(), 2);
        canvas.apply(&frame(vec![]));
        assert_eq!(canvas.filled(), 0);
    }

    #[test]
    fn набране_після_запрошення() {
        let mut canvas = Canvas::default();
        let line = FrameLine { row: 0, wrap: false, text: "$ old".into(), runs: vec![5], line: 0, offset: 0 };
        canvas.apply(&frame(vec![line]));
        canvas.echo(0, 2, "ls -l");
        let text: String = canvas.lines[0].cells.iter().map(|cell| cell.text.as_str()).collect();
        assert_eq!(text, "$ ls -l");
        assert_eq!(canvas.cursor, (0, 7));
        canvas.echo(1, 4, "abcdefgh");
        let text: String = canvas.lines[1].cells.iter().map(|cell| cell.text.as_str()).collect();
        assert_eq!(text, "    abcdef", "до краю полотна в 10 колонок");
        assert_eq!(canvas.cursor, (1, 9));
    }

    #[test]
    fn кадр_і_точки_документа() {
        let mut canvas = Canvas::default();
        // «ab», широкий «界», комбінований «é»: рядок документа 7 зі знака 3.
        let line = FrameLine { row: 0, wrap: false, text: "ab界e\u{301}".into(), runs: vec![2, 1 << 14 | 1, 2 << 14 | 2], line: 7, offset: 3 };
        canvas.apply(&frame(vec![line]));
        assert_eq!(canvas.lines[0].cells.len(), 5);
        // Колонка 4 — за широким знаком (дві колонки): знаки a, b, 界 — 3 + 3.
        assert_eq!(canvas.point_at((0, 4)), Some(DocPoint { line: 7, ch: 6 }));
        assert!(!canvas.line_texts().contains_key(&7), "рядок починається над екраном");
        assert_eq!(canvas.line_piece(7), Some((3, "ab界e\u{301}".to_string())));
        assert_eq!(canvas.line_piece(8), None);
        let selection = Some((DocPoint { line: 7, ch: 4 }, DocPoint { line: 7, ch: 5 }));
        let (cells, _) = canvas.cells(&Palette::default(), true, selection);
        let plain = canvas.cells(&Palette::default(), true, None).0;
        let changed: Vec<usize> = (0..cells.len()).filter(|i| cells[*i].fg != plain[*i].fg).collect();
        assert_eq!(changed, vec![1, 2]);
    }

    #[test]
    fn миша_sgr() {
        let canvas = Canvas { modes: Modes(Modes::MOUSE_CLICK.0 | Modes::SGR_MOUSE.0), ..Canvas::default() };
        assert_eq!(canvas.mouse_report((1, 4), 0, true, false), Some(b"\x1b[<0;5;2M".to_vec()));
        assert_eq!(Canvas::default().mouse_report((0, 0), 0, true, false), None);
    }

    #[test]
    fn вставка() {
        let canvas = Canvas { modes: Modes::BRACKETED_PASTE, ..Canvas::default() };
        assert_eq!(canvas.paste("a\nb"), b"\x1b[200~a\rb\x1b[201~".to_vec());
    }
}
