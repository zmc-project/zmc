//! Текст людини (SPEC §44): усе, що рахує позицію в тексті, який набрала,
//! відкрила чи побачила людина, — тут. Текст файла, рядок поля вводу,
//! питання програми й відповідь, вивід Run, ім'я файла для показу.
//!
//! Це не свій тип рядка, а методи над `str` поверх `unicode-segmentation`
//! (межі графем і слів, UAX #29) і однієї ширини знака (`column::char_width`).
//! Позиція в тексті — `ByteCol`: створити його можна лише з самого тексту, і
//! він завжди на межі знака, тож зріз за ним не панікує. Крок курсора —
//! графема: комбінувальний знак і емодзі з модифікатором не розрізаються.
//!
//! Службові рядки (протокол, конфіг, keymap, `mc.ext.ini`) — звичайний `&str`,
//! і розбирають їх перевірюваними методами (`strip_prefix`, `split_once`,
//! `split_at_checked`, `get`): байтовий зріз заборонено на весь воркспейс.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation as _;

use crate::column::{ByteCol, ScreenCol, char_width};

/// Позиції й зрізи тексту людини.
pub trait UserText {
    /// Зміщення ззовні (Zed, регулярний вираз, протокол) → позиція тексту:
    /// найближча межа знака не далі `byte`, за кінцем — кінець.
    fn clip(&self, byte: usize) -> ByteCol;
    /// Діапазон зміщень ззовні → діапазон позицій (обидві межі — `clip`).
    fn clip_range(&self, bytes: Range<usize>) -> Range<ByteCol> {
        self.clip(bytes.start)..self.clip(bytes.end)
    }
    /// Початок тексту.
    fn start(&self) -> ByteCol {
        ByteCol::at(0)
    }
    /// Кінець тексту.
    fn end(&self) -> ByteCol;
    /// Шматок між двома позиціями; переставлені межі — порожній.
    fn part(&self, range: Range<ByteCol>) -> &str;
    /// Текст до позиції.
    fn before(&self, at: ByteCol) -> &str;
    /// Текст від позиції.
    fn after(&self, at: ByteCol) -> &str;
    /// Межа графеми не далі позиції: обрізати тут — не розірвати графему.
    fn floor_grapheme(&self, at: ByteCol) -> ByteCol;
    /// Наступна межа графеми; у кінці — кінець.
    fn next_grapheme(&self, at: ByteCol) -> ByteCol;
    /// Попередня межа графеми; на початку — початок.
    fn prev_grapheme(&self, at: ByteCol) -> ByteCol;
    /// Початок графеми з номером `index` (з 0); за кінцем — кінець.
    fn grapheme_at(&self, index: usize) -> ByteCol;
    /// Номер графеми, на якій позиція (скільки графем до неї).
    fn grapheme_index(&self, at: ByteCol) -> usize;
    /// Скільки графем у тексті.
    fn grapheme_count(&self) -> usize;
    /// Ширина на екрані без табуляцій: широкий знак — 2, комбінувальний — 0.
    fn width(&self) -> usize;
    /// Знакомісце позиції; табуляція — до наступної кратної `tab`.
    fn screen_col(&self, at: ByteCol, tab: usize) -> ScreenCol;
    /// Графема, що займає знакомісце `col`; за кінцем — кінець.
    fn at_screen(&self, col: ScreenCol, tab: usize) -> ByteCol;
    /// Найдовший початок, що влазить у `columns` знакомісць, не розриваючи
    /// графему.
    fn fit_width(&self, columns: usize) -> &str;
    /// Початок рядка, в якому позиція.
    fn line_start(&self, at: ByteCol) -> ByteCol;
    /// Кінець рядка, в якому позиція (перед `\n`).
    fn line_end(&self, at: ByteCol) -> ByteCol;
    /// Перше входження `pattern` від позиції.
    fn find_from(&self, pattern: &str, from: ByteCol) -> Option<ByteCol>;
    /// Слово навколо позиції: найдовший шматок зі знаків `is_word`.
    fn word_around(&self, at: ByteCol, is_word: impl Fn(char) -> bool) -> Range<ByteCol>;
}

impl UserText for str {
    fn clip(&self, byte: usize) -> ByteCol {
        ByteCol::at(self.floor_char_boundary(byte))
    }

    fn end(&self) -> ByteCol {
        ByteCol::at(self.len())
    }

    fn part(&self, range: Range<ByteCol>) -> &str {
        self.get(range.start.get()..range.end.get().max(range.start.get())).unwrap_or_default()
    }

    fn before(&self, at: ByteCol) -> &str {
        self.get(..at.get()).unwrap_or(self)
    }

    fn after(&self, at: ByteCol) -> &str {
        self.get(at.get()..).unwrap_or_default()
    }

    fn floor_grapheme(&self, at: ByteCol) -> ByteCol {
        if at >= self.end() {
            return self.end();
        }
        ByteCol::at(self.grapheme_indices(true).map(|(start, _)| start).take_while(|start| *start <= at.get()).last().unwrap_or(0))
    }

    fn next_grapheme(&self, at: ByteCol) -> ByteCol {
        let tail = self.after(at);
        let step = tail.graphemes(true).next().map_or(0, str::len);
        ByteCol::at(at.get() + step)
    }

    fn prev_grapheme(&self, at: ByteCol) -> ByteCol {
        let head = self.before(at);
        let step = head.graphemes(true).next_back().map_or(0, str::len);
        ByteCol::at(at.get() - step)
    }

    fn grapheme_at(&self, index: usize) -> ByteCol {
        ByteCol::at(self.grapheme_indices(true).nth(index).map_or(self.len(), |(at, _)| at))
    }

    fn grapheme_index(&self, at: ByteCol) -> usize {
        self.grapheme_indices(true).take_while(|(start, _)| *start < at.get()).count()
    }

    fn grapheme_count(&self) -> usize {
        self.graphemes(true).count()
    }

    fn width(&self) -> usize {
        crate::column::display_width(self)
    }

    fn screen_col(&self, at: ByteCol, tab: usize) -> ScreenCol {
        let tab = tab.max(1);
        let mut col = 0;
        for c in self.before(at).chars() {
            col = match c {
                '\t' => (col / tab + 1) * tab,
                c => col + char_width(c),
            };
        }
        ScreenCol::new(col)
    }

    fn at_screen(&self, col: ScreenCol, tab: usize) -> ByteCol {
        let tab = tab.max(1);
        let mut used = 0;
        for (start, grapheme) in self.grapheme_indices(true) {
            let next = if grapheme == "\t" { (used / tab + 1) * tab } else { used + grapheme.width() };
            if next > col.get() {
                return ByteCol::at(start);
            }
            used = next;
        }
        self.end()
    }

    fn fit_width(&self, columns: usize) -> &str {
        let mut used = 0;
        for (start, grapheme) in self.grapheme_indices(true) {
            used += grapheme.width();
            if used > columns {
                return self.before(ByteCol::at(start));
            }
        }
        self
    }

    fn line_start(&self, at: ByteCol) -> ByteCol {
        ByteCol::at(self.before(at).rfind('\n').map_or(0, |i| i + 1))
    }

    fn line_end(&self, at: ByteCol) -> ByteCol {
        ByteCol::at(self.after(at).find('\n').map_or(self.len(), |i| at.get() + i))
    }

    fn find_from(&self, pattern: &str, from: ByteCol) -> Option<ByteCol> {
        self.after(from).find(pattern).map(|i| ByteCol::at(from.get() + i))
    }

    fn word_around(&self, at: ByteCol, is_word: impl Fn(char) -> bool) -> Range<ByteCol> {
        let start = self.before(at).char_indices().rev().take_while(|(_, c)| is_word(*c)).last().map_or(at.get(), |(i, _)| i);
        let end = self.after(at).char_indices().find(|(_, c)| !is_word(*c)).map_or(self.len(), |(i, _)| at.get() + i);
        ByteCol::at(start)..ByteCol::at(end)
    }
}

/// Відмінна середина двох текстів (правка, що робить з `old` `new`):
/// діапазон у старому й у новому. Межі — на межах знаків: «é» і «è» мають
/// спільний перший байт, але не спільний знак.
pub fn changed_middle(old: &str, new: &str) -> (Range<ByteCol>, Range<ByteCol>) {
    let common = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    let prefix = old.floor_char_boundary(common).min(new.floor_char_boundary(common));
    let (old_tail, new_tail) = (old.get(prefix..).unwrap_or_default(), new.get(prefix..).unwrap_or_default());
    let same = old_tail.bytes().rev().zip(new_tail.bytes().rev()).take_while(|(a, b)| a == b).count();
    // Спільний кінець — від межі знака в обох текстах.
    let mut suffix = same;
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    (ByteCol::at(prefix)..ByteCol::at(old.len() - suffix), ByteCol::at(prefix)..ByteCol::at(new.len() - suffix))
}

/// Рядки, на яких перевіряється кожна текстова операція (PRD user-text §6):
/// латиниця поруч із кирилицею, тире, ієрогліфи, комбінувальні знаки, емодзі
/// з модифікатором, таби й порожній рядок.
pub const AWKWARD: &[&str] = &[
    "for привіт",
    "ab—c",
    "界面x字",
    "e\u{301}te\u{301}",
    "👍🏽ok👨‍👩‍👧",
    "\tx\t界\t",
    "",
    "привіт світ",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn кожна_позиція_не_панікує_і_стоїть_на_межі() {
        for text in AWKWARD {
            for byte in 0..=text.len() + 2 {
                let at = text.clip(byte);
                assert!(text.is_char_boundary(at.get()), "{text:?} {byte}");
                let _ = (text.before(at), text.after(at), text.part(at..text.end()));
                assert!(text.floor_grapheme(at) <= at);
                let next = text.next_grapheme(at);
                let prev = text.prev_grapheme(at);
                assert!(next >= at && prev <= at);
                let col = text.screen_col(at, 4);
                let back = text.at_screen(col, 4);
                assert!(text.is_char_boundary(back.get()));
                let _ = text.word_around(at, char::is_alphanumeric);
                let _ = (text.line_start(at), text.line_end(at), text.find_from("x", at));
            }
            for columns in 0..12 {
                assert!(text.fit_width(columns).width() <= columns);
            }
        }
    }

    #[test]
    fn крок_графемою() {
        let text = "e\u{301}x";
        assert_eq!(text.next_grapheme(text.start()).get(), "e\u{301}".len());
        assert_eq!(text.grapheme_count(), 2);
        let emoji = "👍🏽ok";
        assert_eq!(emoji.next_grapheme(emoji.start()).get(), "👍🏽".len());
        assert_eq!(emoji.grapheme_at(1).get(), "👍🏽".len());
        assert_eq!(emoji.grapheme_index(emoji.end()), 3);
    }

    #[test]
    fn знакомісця() {
        let text = "界面x";
        assert_eq!(text.width(), 5);
        assert_eq!(text.at_screen(ScreenCol::new(3), 8).get(), "界".len());
        assert_eq!(text.fit_width(3), "界");
        assert_eq!("\tx".screen_col("\tx".end(), 4), ScreenCol::new(5));
    }

    #[test]
    fn відмінна_середина() {
        let (old, new) = old_new("aéb", "aèb");
        assert_eq!((old, new), ("é", "è"));
        let (old, new) = old_new("привіт", "привІт");
        assert_eq!((old, new), ("і", "І"));
        let (old, new) = old_new("abc", "abc");
        assert_eq!((old, new), ("", ""));
        for a in AWKWARD {
            for b in AWKWARD {
                let _ = old_new(a, b);
            }
        }
    }

    fn old_new<'a>(old: &'a str, new: &'a str) -> (&'a str, &'a str) {
        let (o, n) = changed_middle(old, new);
        (old.part(o), new.part(n))
    }

    /// 261009 #1: «курсор + крок» посеред `п` — позиція стає на межу знака.
    #[test]
    fn зміщення_посеред_знака() {
        let text = "for привіт";
        let at = text.clip(5);
        assert_eq!(at.get(), 4);
        assert_eq!(text.before(at), "for ");
    }
}
