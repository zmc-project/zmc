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
pub fn display_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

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
