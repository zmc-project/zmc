//! Позиція в рядку тексту (B-125). Одиниць чотири, і їх легко сплутати: байт
//! UTF-8 (він же колонка lscode), знак, знакомісце на екрані і рядок з 0 чи
//! з 1. Типи не дають передати одне замість іншого, перетворення — лише
//! функції цього модуля, а ширина знака — одна, `char_width`. Модуль без GPUI:
//! ним користуються і Pult, і Opsbox.

/// Зсув у байтах UTF-8 від початку рядка.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteCol(usize);

/// Номер знака (`char`) від початку рядка, з 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CharCol(usize);

/// Знакомісце на екрані: табуляція — до наступної кратної `tab`, широкий
/// знак — два, комбінований — нуль (`char_width`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScreenCol(usize);


impl ByteCol {
    /// Байти від початку рядка. Створити `ByteCol` із числа поза цим крейтом
    /// не можна: зміщення дає лише текст (`UserText::clip`, функції цього
    /// модуля), і воно завжди на межі знака.
    pub fn get(self) -> usize {
        self.0
    }

    pub(crate) fn at(byte: usize) -> Self {
        Self(byte)
    }
}

impl CharCol {
    pub fn new(index: usize) -> Self {
        Self(index)
    }

    pub fn get(self) -> usize {
        self.0
    }
}

impl ScreenCol {
    pub fn new(column: usize) -> Self {
        Self(column)
    }

    pub fn get(self) -> usize {
        self.0
    }
}


/// Місце в тексті: рядок з 0 і знак у ньому. Рядок «з 1» — лише на межі з
/// людиною й зовнішніми форматами (`line()`, `at_line`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextPos {
    pub row: u32,
    pub column: CharCol,
}

impl TextPos {
    /// Рядок з 1 (`файл:42`, рядок стану) і знак з 0.
    pub fn at_line(line: u32, column: CharCol) -> Self {
        Self { row: line.saturating_sub(1), column }
    }

    /// Рядок з 1.
    pub fn line(&self) -> u32 {
        self.row + 1
    }
}

/// Ширина знака на екрані: широкий — 2, комбінований і керуючий — 0.
pub fn char_width(ch: char) -> usize {
    unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0)
}

/// Ширина рядка на екрані — сума ширин знаків (`char_width`): одна ширина
/// на весь ZMC (SPEC §44).
/// Рядок, розкладений по клітинках сітки (archReview261124 Н4, `CellRow`):
/// клітинка — знак разом із наступними знаками нульової ширини
/// (комбінувальні, з'єднувачі, селектори), ширина — одна чи дві. Знаки
/// нульової ширини на початку рядка, яким нема до чого приєднатись,
/// пропускаються. Одне правило для всіх, хто кладе текст у клітинки.
pub fn cells(text: &str) -> impl Iterator<Item = (&str, usize)> {
    let mut rest = text;
    std::iter::from_fn(move || {
        loop {
            let mut chars = rest.char_indices();
            let (_, first) = chars.next()?;
            let width = char_width(first);
            let end = chars.find(|(_, ch)| char_width(*ch) != 0).map_or(rest.len(), |(at, _)| at);
            let (cell, tail) = rest.split_at(end);
            rest = tail;
            if width != 0 {
                return Some((cell, width));
            }
        }
    })
}

pub fn display_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

/// Обрізає посередині: початок на половину ширини, `~`, кінець рядка
/// (`str_trunc`, `lib/strutil/strutilutf8.c:866`; так само ріжуть поля
/// `J_*_FIT`). Широкий символ не розривається, тож результат буває на
/// знакомісце вужчий за `columns`.
pub fn truncate_middle(s: &str, columns: usize) -> String {
    let total = display_width(s);
    if total <= columns {
        return s.to_string();
    }
    if columns == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    let mut used = 0usize;
    while let Some(&ch) = chars.peek() {
        let w = char_width(ch);
        if used + w > columns / 2 {
            break;
        }
        out.push(ch);
        used += w;
        chars.next();
    }
    out.push('~');
    // `utf8_tool_skip_chars_to (total - width + 1)` — лік іде від місця,
    // де зупинився початок.
    let skip = total - columns + 1;
    let mut skipped = 0usize;
    while skipped < skip {
        let Some(ch) = chars.next() else { break };
        skipped += char_width(ch);
    }
    out.extend(chars);
    out
}

/// Рядок команди на `columns` знакомісць: запрошення в мить Enter і команда
/// (SH-9.2, ST-3.4) — заголовок запису Runs, рядок команди в strip і перший
/// рядок terminal Run (B-167). Задовге запрошення (глибокий каталог)
/// скорочується посередині, щоб команду було видно цілою; команду, що й сама
/// не влазить, обрізає кінець рядка.
pub fn command_line(prompt: &str, cmd: &str, columns: usize) -> String {
    let (prompt_width, cmd_width) = (display_width(prompt), display_width(cmd));
    if prompt_width + cmd_width <= columns {
        return format!("{prompt}{cmd}");
    }
    // Запрошенню лишається хоч трохи: `user@host:…dir$ ` має бути впізнаваним.
    let room = columns.saturating_sub(cmd_width).max(PROMPT_MIN.min(prompt_width));
    format!("{}{cmd}", truncate_middle(prompt, room))
}

/// Найменше знакомісць запрошення в рядку команди.
const PROMPT_MIN: usize = 16;

/// Байт → знак; байт посеред знака — цей знак.
pub fn char_col(line: &str, byte: ByteCol) -> CharCol {
    CharCol(line.char_indices().take_while(|(i, _)| *i < byte.0).count())
}

/// Знак → байт; за кінцем рядка — його кінець.
pub fn byte_col(line: &str, ch: CharCol) -> ByteCol {
    ByteCol(line.char_indices().nth(ch.0).map_or(line.len(), |(i, _)| i))
}

/// Байт → знакомісце на екрані.
pub fn screen_col(line: &str, byte: ByteCol, tab: usize) -> ScreenCol {
    let tab = tab.max(1);
    let mut col = 0;
    for (i, c) in line.char_indices() {
        if i >= byte.0 {
            break;
        }
        col = match c {
            '\t' => (col / tab + 1) * tab,
            c => col + char_width(c),
        };
    }
    ScreenCol(col)
}

/// Знакомісце → байт: знак, що займає це знакомісце, чи кінець рядка.
pub fn byte_at_screen(line: &str, screen: ScreenCol, tab: usize) -> ByteCol {
    let tab = tab.max(1);
    let mut col = 0;
    for (i, c) in line.char_indices() {
        let next = match c {
            '\t' => (col / tab + 1) * tab,
            c => col + char_width(c),
        };
        if next > screen.0 {
            return ByteCol(i);
        }
        col = next;
    }
    ByteCol(line.len())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn клітинки_рядка() {
        let laid: Vec<_> = cells("и\u{306}か\u{3099}a").collect();
        assert_eq!(laid, vec![("и\u{306}", 1), ("か\u{3099}", 2), ("a", 1)]);
        assert_eq!(cells("\u{306}x").collect::<Vec<_>>(), vec![("x", 1)]);
    }

    #[test]
    fn одиниці_колонки() {
        let line = "привіт\tx界y";
        let x = ByteCol(line.find('x').unwrap());
        assert_eq!(char_col(line, x), CharCol(7));
        assert_eq!(byte_col(line, CharCol(7)), x);
        assert_eq!(screen_col(line, x, 8), ScreenCol(8));
        assert_eq!(screen_col(line, ByteCol(line.find('y').unwrap()), 8), ScreenCol(11));
        assert_eq!(byte_at_screen(line, ScreenCol(8), 8), x);
        assert_eq!(byte_at_screen(line, ScreenCol(10), 8), ByteCol(line.find('界').unwrap()));
    }
}
