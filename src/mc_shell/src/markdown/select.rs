//! Виділення мишею (MR-7.8): два місця файла. Росте від натиснутого знаками,
//! словами чи рядками екрана.

use std::ops::Range;

use mc_textfile::column::TextPos;

use crate::selection::SelectionKind;

/// Чим росте виділення: клік, подвійний, потрійний.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Char,
    Word,
    Row,
}

impl Unit {
    pub fn of(clicks: usize) -> Self {
        match clicks {
            0 | 1 => Unit::Char,
            2 => Unit::Word,
            _ => Unit::Row,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Selection {
    /// Натиснуте: порожнє місце, слово чи рядок.
    anchor: Range<TextPos>,
    pub range: Range<TextPos>,
    pub unit: Unit,
    /// Протягнуте із Sht — у PRIMARY, без нього — для явного копіювання.
    pub kind: SelectionKind,
}

impl Selection {
    pub fn new(anchor: Range<TextPos>, unit: Unit, kind: SelectionKind) -> Self {
        Self { range: anchor.clone(), anchor, unit, kind }
    }

    pub fn extend(&mut self, to: Range<TextPos>) {
        self.range = self.anchor.start.min(to.start)..self.anchor.end.max(to.end);
    }

    pub fn is_empty(&self) -> bool {
        self.range.start >= self.range.end
    }
}

/// Слово, у якому лежить знак `at`; не слово — низка таких самих знаків.
pub(crate) fn word(text: &str, at: usize) -> Range<usize> {
    let class = |c: char| if c.is_alphanumeric() || c == '_' { 2 } else { u8::from(!c.is_whitespace()) };
    let at = if at < text.len() { at } else { text.char_indices().last().map_or(0, |(last, _)| last) };
    let Some(kind) = text.get(at..).and_then(|rest| rest.chars().next()).map(class) else { return at..at };
    let start = mc_markdown::piece(text, 0..at).char_indices().rev().take_while(|(_, c)| class(*c) == kind).last().map_or(at, |(start, _)| start);
    let end = mc_markdown::piece(text, at..text.len()).char_indices().find(|(_, c)| class(*c) != kind).map_or(text.len(), |(end, _)| at + end);
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_textfile::column::CharCol;

    fn pos(row: u32, column: usize) -> TextPos {
        TextPos { row, column: CharCol::new(column) }
    }

    #[test]
    fn слово_під_знаком() {
        assert_eq!(word("one дві, три", 6), 4..10);
        assert_eq!(word("one дві, три", 10), 10..11);
        assert_eq!(word("one дві, три", 3), 3..4);
        assert_eq!(word("one", 3), 0..3);
        assert_eq!(word("", 0), 0..0);
    }

    #[test]
    fn виділення_росте_в_обидва_боки_від_слова() {
        let mut selection = Selection::new(pos(5, 2)..pos(5, 6), Unit::Word, SelectionKind::Clip);
        selection.extend(pos(7, 0)..pos(7, 3));
        assert_eq!(selection.range, pos(5, 2)..pos(7, 3));
        selection.extend(pos(1, 1)..pos(1, 4));
        assert_eq!(selection.range, pos(1, 1)..pos(5, 6));
    }
}
