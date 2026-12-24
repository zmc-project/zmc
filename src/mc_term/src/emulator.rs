//! Інтерфейс емулятора (TM-3): трейт і наші типи стану екрана, подій і
//! запитів. Жодного типу бібліотеки емулятора тут нема — реалізація за
//! трейтом перетворює свої типи в ці.

/// Номер логічного рядка, наскрізний з першого байта, який побачив емулятор
/// (TM-3.6). Рядки, що випали з прокрутки, номерів не зсувають.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineNo(pub u64);

/// Колір RGB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Колір знака: типовий, іменований 0–15 (тьмяні — як звичайні, з прапорцем
/// `DIM`), індексований 0–255, RGB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Color {
    #[default]
    Default,
    Named(u8),
    Indexed(u8),
    Rgb(Rgb),
}

/// Вигляд знака: кольори й прапорці.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub underline: Color,
    pub flags: u16,
}

impl Style {
    pub const BOLD: u16 = 1 << 0;
    pub const DIM: u16 = 1 << 1;
    pub const ITALIC: u16 = 1 << 2;
    pub const INVERSE: u16 = 1 << 3;
    pub const HIDDEN: u16 = 1 << 4;
    pub const STRIKEOUT: u16 = 1 << 5;
    pub const UNDERLINE: u16 = 1 << 6;
    pub const DOUBLE_UNDERLINE: u16 = 1 << 7;
    pub const UNDERCURL: u16 = 1 << 8;
    pub const DOTTED_UNDERLINE: u16 = 1 << 9;
    pub const DASHED_UNDERLINE: u16 = 1 << 10;

    pub fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }
}

/// Ширина клітинки.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Width {
    #[default]
    One,
    /// Перша половина широкого знака.
    Two,
    /// Друга половина широкого знака: свого знака не має.
    Tail,
    /// Порожня клітинка в кінці рядка: широкий знак не вліз і перейшов на
    /// наступний рядок.
    Pad,
}

/// Клітинка екрана.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub c: char,
    /// Комбінувальні знаки після `c`.
    pub extra: Vec<char>,
    pub width: Width,
    pub style: Style,
    /// Гіперпосилання — номер у `Screen::links`.
    pub link: Option<u32>,
}

impl Default for Cell {
    fn default() -> Self {
        Self { c: ' ', extra: Vec::new(), width: Width::One, style: Style::default(), link: None }
    }
}

impl Cell {
    /// Знаків документа в клітинці: знак і комбінувальні; друга половина
    /// широкого й порожня в кінці рядка — нуль.
    pub fn chars(&self) -> usize {
        match self.width {
            Width::Tail | Width::Pad => 0,
            Width::One | Width::Two => 1 + self.extra.len(),
        }
    }
}

/// Рядок екрана.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub cells: Vec<Cell>,
    /// Рядок переноситься на наступний.
    pub wrap: bool,
    /// Місце в документі: логічний рядок і знак, з якого рядок починається.
    pub line: LineNo,
    pub offset: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Beam,
    Hollow,
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub shape: CursorShape,
    pub visible: bool,
    pub blink: bool,
}

/// Режими вводу (SH-10.6): біти — ті самі, що в кадрі.
pub mod modes {
    pub const APP_CURSOR: u32 = 1 << 0;
    pub const APP_KEYPAD: u32 = 1 << 1;
    pub const MOUSE_CLICK: u32 = 1 << 2;
    pub const MOUSE_DRAG: u32 = 1 << 3;
    pub const MOUSE_MOTION: u32 = 1 << 4;
    pub const SGR_MOUSE: u32 = 1 << 5;
    pub const UTF8_MOUSE: u32 = 1 << 6;
    pub const BRACKETED_PASTE: u32 = 1 << 7;
    pub const FOCUS_IN_OUT: u32 = 1 << 8;
    pub const ALT_SCREEN: u32 = 1 << 9;
    pub const ALTERNATE_SCROLL: u32 = 1 << 10;
}

/// Стан екрана. `Emulator::screen` заповнює наданий, не виділяючи пам'ять
/// наново.
#[derive(Clone, Debug, Default)]
pub struct Screen {
    pub cols: usize,
    pub rows: Vec<Row>,
    pub cursor: Cursor,
    /// Програма на альтернативному екрані.
    pub alt: bool,
    /// Режими вводу, біти з `modes`.
    pub modes: u32,
    /// Рядків в історії прокрутки.
    pub history: usize,
    /// Таблиця гіперпосилань екрана: адреси.
    pub links: Vec<String>,
}

/// Вид мітки OSC 133.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkKind {
    /// Початок запрошення.
    A,
    /// Кінець запрошення, початок команди.
    B,
    /// Команда пішла виконуватись.
    C,
    /// Команда скінчилась.
    D,
}

/// Мітка OSC 133 (TM-3.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub kind: MarkKind,
    /// Код виходу — лише для `D` з кодом.
    pub exit: Option<i32>,
    /// Параметр `zmc=<ключ>`: так свої мітки ставить Shell ZMC, а мітки
    /// програми в тому самому терміналі (fish, starship) ключа не мають (R-10).
    pub key: Option<String>,
    /// Параметр `n=<номер>` мітки `B` Shell ZMC: номер запрошення, який bash
    /// рахує, розкриваючи `PS1`. Заново надруковане запрошення має новий
    /// номер, перемальовування рядка readline — той самий (SL-3.3).
    pub prompt: Option<u64>,
    /// Курсор на екрані в мить мітки.
    pub row: usize,
    pub col: usize,
    /// Наскрізний рядок сітки під курсором: рядки, що прокрутилися чи
    /// випали з прокрутки, його не зсувають, а перенесений рядок дає кожен
    /// свій рядок сітки. Різниця двох міток — скільки рядків екрана між ними,
    /// хоч би екран між ними прокрутився (PT-3.11). Зміна розміру, що
    /// переносить рядки наново, рахунок збиває.
    pub grid_row: u64,
    /// Логічний рядок мітки; `None` — він уже вийшов з прокрутки.
    pub line: Option<LineNo>,
}

/// Подія емулятора, зібрана під час `feed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Mark(Mark),
    /// OSC 0/2; порожній — скидання заголовка.
    Title(String),
    /// OSC 7.
    Cwd(String),
    Bell,
    /// OSC 52.
    Clipboard(String),
}

/// Місце в документі: логічний рядок і знак у ньому.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct DocPoint {
    pub line: LineNo,
    pub ch: usize,
}

/// Номер рядка, якого вже нема.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gone;

/// Що реалізація вміє з того, що інтерфейс може попросити (TM-3.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    pub marks: bool,
    pub cwd: bool,
    pub hyperlinks: bool,
    pub underline_colors: bool,
}

/// Вузький погляд на курсор — для фільтра байтів (TM-4.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// Рядок курсора на екрані, з 0.
    pub cursor_row: usize,
    pub rows: usize,
    pub alt: bool,
}

/// Палітра теми (SH-10.4): 16 кольорів, передній план і тло — для відповідей
/// на запити кольорів OSC 4, 10, 11.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Palette {
    pub colors: Vec<Rgb>,
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
}

impl Palette {
    /// Колір за номером запиту: 0–15, 256 — передній план, 257 — тло.
    pub fn color(&self, index: usize) -> Option<Rgb> {
        match index {
            0..16 => self.colors.get(index).copied(),
            256 => self.fg,
            257 => self.bg,
            _ => None,
        }
    }
}

/// Кольори xterm за замовчуванням: 16 основних, куб 6×6×6, сірі, передній
/// план і тло.
pub fn default_color(index: usize) -> Rgb {
    const BASE: [(u8, u8, u8); 16] = [
        (0, 0, 0), (205, 0, 0), (0, 205, 0), (205, 205, 0), (0, 0, 238), (205, 0, 205), (0, 205, 205), (229, 229, 229),
        (127, 127, 127), (255, 0, 0), (0, 255, 0), (255, 255, 0), (92, 92, 255), (255, 0, 255), (0, 255, 255), (255, 255, 255),
    ];
    let (r, g, b) = match index {
        0..16 => BASE[index],
        16..232 => {
            let i = index - 16;
            let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
            (level(i / 36), level(i / 6 % 6), level(i % 6))
        }
        232..=255 => {
            let v = (8 + (index - 232) * 10) as u8;
            (v, v, v)
        }
        257 => (0, 0, 0),
        _ => (229, 229, 229),
    };
    Rgb { r, g, b }
}

/// Емулятор термінала (TM-3). Реалізацію створює `emulator()`; хто її
/// тримає, типу не бачить.
pub trait Emulator {
    /// Байти з pty.
    fn feed(&mut self, bytes: &[u8]);
    fn resize(&mut self, cols: u16, rows: u16);
    /// Палітра для відповідей на запити кольорів; `None` — кольори xterm.
    fn set_palette(&mut self, palette: Option<Palette>);
    /// Стан екрана — у наданий `out`.
    fn screen(&self, out: &mut Screen);
    fn view(&self) -> View;
    /// Рядок курсора від початку до курсора — питання програми (SH-8.9).
    fn cursor_text(&self) -> String;
    /// Події, зібрані з минулого виклику.
    fn take_events(&mut self, out: &mut Vec<Event>);
    /// Відповіді програмі (DA, DSR, розмір, кольори), зібрані з минулого
    /// виклику: їх забирає лише Terminal.
    fn take_replies(&mut self, out: &mut Vec<u8>);
    /// Логічні рядки основного екрана й прокрутки, клітинками; номер, якого
    /// вже нема, — `Gone`. На альтернативному екрані — порожньо.
    fn lines(&self, from: LineNo, count: usize) -> Result<Vec<Vec<Cell>>, Gone>;
    /// Усі логічні рядки основного екрана й прокрутки, і тоді, коли
    /// емулятор зараз на альтернативному: кінцевий запис Run (SH-9.3, R-08).
    /// Живим запитам — `lines`, де на альтернативному екрані порожньо.
    fn final_lines(&self) -> Vec<Vec<Cell>> {
        let first = self.first_line();
        self.lines(first, (self.end_line().0 - first.0) as usize).unwrap_or_default()
    }

    /// Непорожніх рядків самого основного екрана — рядків сітки, без
    /// прокрутки над ним (SH-9.3 «екран заповнений», doc-line DL-1.1, R-57).
    /// Емулятор без сітки — непорожні серед останніх `rows` логічних рядків.
    fn filled_rows(&self) -> usize {
        let rows = self.view().rows;
        self.final_lines().iter().rev().take(rows).filter(|cells| cells.iter().any(|cell| !cell.c.is_whitespace())).count()
    }
    /// Перший номер, що є.
    fn first_line(&self) -> LineNo;
    /// Номер за останнім.
    fn end_line(&self) -> LineNo;
    /// Текст між двома місцями документа (`to` не входить), рядки — через `\n`.
    fn text(&self, from: DocPoint, to: DocPoint) -> String {
        let (from, to) = if to < from { (to, from) } else { (from, to) };
        let first = from.line.max(self.first_line());
        let count = (to.line.0 + 1).saturating_sub(first.0) as usize;
        let Ok(lines) = self.lines(first, count) else { return String::new() };
        let mut out = String::new();
        for (index, cells) in lines.iter().enumerate() {
            let number = LineNo(first.0 + index as u64);
            let text = cell_text(cells);
            let chars: Vec<char> = text.chars().collect();
            let start = if number == from.line { from.ch.min(chars.len()) } else { 0 };
            let end = if number == to.line { to.ch.min(chars.len()) } else { chars.len() };
            if index > 0 {
                out.push('\n');
            }
            out.extend(chars[start..end.max(start)].iter());
        }
        out
    }
    fn supports(&self) -> Features;
}

/// Текст клітинок: знак і комбінувальні, без другої половини широкого;
/// пробіли в кінці — геть.
pub fn cell_text(cells: &[Cell]) -> String {
    let mut text = String::new();
    for cell in cells {
        if cell.chars() == 0 {
            continue;
        }
        text.push(cell.c);
        text.extend(cell.extra.iter());
    }
    text.truncate(text.trim_end_matches(' ').len());
    text
}

/// Творець емулятора: стовпці й рядки.
pub type Maker = fn(u16, u16) -> Box<dyn Emulator>;

/// Реалізації крейта: назва й творець. Тести інтерфейсу ганяються на кожній
/// (TM-7.1).
pub fn emulators() -> Vec<(&'static str, Maker)> {
    vec![("alacritty", |cols, rows| Box::new(crate::alacritty::Alacritty::new(cols, rows)))]
}

/// Емулятор за замовчуванням.
pub fn emulator(cols: u16, rows: u16) -> Box<dyn Emulator> {
    Box::new(crate::alacritty::Alacritty::new(cols, rows))
}
