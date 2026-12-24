//! Документ, який отримало вікно (MR-5): частини розібраними, місце файла ↔
//! блок. Частини приходять шматками, тож частини посередині може не бути —
//! відповідь тоді «бракує рядка N» (`Near::Missing`), а не помилка.

use crate::block::{Block, Definitions, Kind, Marker, Spot, Wrap, parse};
use crate::outline::{At, Parts, breaks};
use crate::piece;
use mc_textfile::column::{CharCol, TextPos};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

/// Розібрана частина. `id` — свій у кожного розбору: за ним тримаються
/// розклад і кольори коду.
#[derive(Debug)]
pub struct Part {
    id: u64,
    text: String,
    /// Чи це початок файла: front matter буває лише там.
    first: bool,
    line_starts: Vec<usize>,
    blocks: Vec<Block>,
}

impl Part {
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

/// Частина на своєму місці у файлі.
#[derive(Clone, Debug)]
struct Held {
    line: u32,
    offset: u64,
    part: Rc<Part>,
}

impl Held {
    fn end(&self) -> u64 {
        self.offset + self.part.text.len() as u64
    }

    /// Рядок, з якого починається наступна частина.
    fn next_line(&self) -> u32 {
        self.line + self.part.line_starts.len() as u32 - 1
    }
}

/// Блок документа: перший рядок його частини й номер у ній. Дійсний, поки
/// версія тексту та сама.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockAt {
    line: u32,
    index: usize,
}

/// Блок, який шукали.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Near {
    Here(BlockAt),
    /// Частини з цим рядком ще нема.
    Missing(u32),
}

/// Позначка знайденого в блоці (MR-7.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hit {
    /// Показані знаки: клітинка й відтинок її тексту.
    Shown(usize, Range<usize>),
    /// Текст посилання, в адресі якого лежить знайдене.
    Link(usize, Range<usize>),
    /// Знайденого не видно: воно стоїть після цього знака; `None` — перед
    /// усім показаним у блоці.
    Hidden(Option<Spot>),
}

#[derive(Debug, Default)]
pub struct Document {
    version: u64,
    size: u64,
    lines: u32,
    definition_lines: String,
    definitions: Definitions,
    /// За рядком; сусідні за рядком частини не мусять бути сусідніми у файлі.
    held: Vec<Held>,
    /// Частини попередньої версії, яких у цій ще не приходило: той самий
    /// текст візьме їх розібраними (MR-5.2).
    old: HashMap<String, Vec<Rc<Part>>>,
    next_id: u64,
}

/// Початки рядків тексту; переноси — як у переглядачі (FO-3.3).
pub(crate) fn line_starts(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let ends = bytes.iter().enumerate().filter(|(at, b)| **b == b'\n' || **b == b'\r' && bytes.get(at + 1) != Some(&b'\n'));
    std::iter::once(0).chain(ends.map(|(at, _)| at + 1)).collect()
}

impl Document {
    /// Версія тексту; нуль — тексту ще нема.
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn lines(&self) -> u32 {
        self.lines
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Приймає частини. Інша версія — інший текст: з попереднього лишається
    /// лише розібране, чий текст не змінився. Повертає `true`, якщо версія
    /// інша.
    pub fn take(&mut self, parts: Parts) -> bool {
        let changed = parts.version != self.version;
        if changed {
            let held = std::mem::take(&mut self.held);
            // Змінені частини свого тексту вже не дочекаються: коли їх
            // набралося на цілий документ, усі старі — геть.
            let waiting: usize = self.old.iter().map(|(text, same)| text.len() * same.len()).sum();
            if waiting as u64 > self.size.saturating_mul(2) {
                self.old.clear();
            }
            if parts.definitions == self.definition_lines {
                for held in held {
                    self.old.entry(held.part.text.clone()).or_default().push(held.part);
                }
            } else {
                self.old.clear();
                self.definitions = Definitions::parse(&parts.definitions);
                self.definition_lines = parts.definitions;
            }
            (self.version, self.size, self.lines) = (parts.version, parts.size, clamp(parts.lines));
        }
        let (mut line, mut offset) = (clamp(parts.first_line), parts.offset);
        for text in parts.text {
            let next = (line + breaks(text.as_bytes()) as u32, offset + text.len() as u64);
            if let Err(at) = self.held.binary_search_by_key(&line, |held| held.line) {
                let first = line == 0;
                let same = self.old.get_mut(&text).and_then(|same| Some(same.swap_remove(same.iter().position(|part| part.first == first)?)));
                let part = same.unwrap_or_else(|| Rc::new(self.parse(text, first)));
                self.held.insert(at, Held { line, offset, part });
            }
            (line, offset) = next;
        }
        changed
    }

    fn parse(&mut self, text: String, first: bool) -> Part {
        self.next_id += 1;
        let line_starts = line_starts(&text);
        let blocks = parse(&text, &line_starts, first, &self.definitions);
        Part { id: self.next_id, text, first, line_starts, blocks }
    }

    pub fn parts(&self) -> impl Iterator<Item = &Rc<Part>> {
        self.held.iter().map(|held| &held.part)
    }

    /// Ключі всіх розібраних частин, зокрема тих, що чекають свого тексту.
    pub fn known(&self) -> HashSet<u64> {
        self.parts().chain(self.old.values().flatten()).map(|part| part.id).collect()
    }

    /// Перший рядок відтинка, частини з яким ще нема.
    pub fn gap(&self, range: &Range<TextPos>) -> Option<u32> {
        let mut line = range.start.row.min(self.lines.saturating_sub(1));
        loop {
            let Some(held) = self.held(line) else { return Some(line) };
            line = held.next_line();
            if line > range.end.row || held.end() == self.size {
                return None;
            }
        }
    }

    /// Частини з їхніми першими рядками.
    pub fn parts_at(&self) -> impl Iterator<Item = (u32, &Rc<Part>)> {
        self.held.iter().map(|held| (held.line, &held.part))
    }

    /// Частина, у якій лежить рядок.
    fn held(&self, line: u32) -> Option<&Held> {
        let held = self.held.get(self.held.partition_point(|held| held.line <= line).checked_sub(1)?)?;
        (line < held.next_line() || held.end() == self.size).then_some(held)
    }

    fn held_at(&self, at: BlockAt) -> Option<&Held> {
        self.held.binary_search_by_key(&at.line, |held| held.line).ok().map(|index| &self.held[index])
    }

    /// Блок, якому належить рядок (MR-2.4); рядок за кінцем — останній.
    pub fn block_of(&self, line: u32) -> Near {
        let line = line.min(self.lines.saturating_sub(1));
        let Some(held) = self.held(line) else { return Near::Missing(line) };
        let index = held.part.blocks.partition_point(|block| block.line <= line - held.line).saturating_sub(1);
        Near::Here(BlockAt { line: held.line, index })
    }

    pub fn last(&self) -> Near {
        self.block_of(u32::MAX)
    }

    /// Наступний блок; `None` — документ скінчився.
    pub fn next(&self, at: BlockAt) -> Option<Near> {
        let held = self.held_at(at)?;
        if at.index + 1 < held.part.blocks.len() {
            return Some(Near::Here(BlockAt { index: at.index + 1, ..at }));
        }
        (held.end() < self.size).then(|| match self.held(held.next_line()) {
            Some(next) => Near::Here(BlockAt { line: next.line, index: 0 }),
            None => Near::Missing(held.next_line()),
        })
    }

    pub fn previous(&self, at: BlockAt) -> Option<Near> {
        if at.index > 0 {
            return Some(Near::Here(BlockAt { index: at.index - 1, ..at }));
        }
        let line = at.line.checked_sub(1)?;
        Some(match self.held(line) {
            Some(held) => Near::Here(BlockAt { line: held.line, index: held.part.blocks.len() - 1 }),
            None => Near::Missing(line),
        })
    }

    pub fn block(&self, at: BlockAt) -> Option<&Block> {
        self.held_at(at)?.part.blocks.get(at.index)
    }

    /// Блоки з одного списку, цитати чи виноски.
    pub fn one_root(&self, a: BlockAt, b: BlockAt) -> bool {
        a.line == b.line && self.block(a).map(|block| block.root) == self.block(b).map(|block| block.root)
    }

    /// Перший рядок файла, що належить блокові.
    pub fn line_of(&self, at: BlockAt) -> Option<u32> {
        Some(at.line + self.block(at)?.line)
    }

    /// Ключ блока, що переживає правку решти документа: частина й номер.
    pub fn key(&self, at: BlockAt) -> Option<(u64, usize)> {
        Some((self.held_at(at)?.part.id, at.index))
    }

    /// Місце файла показаного знака.
    pub fn place(&self, at: BlockAt, spot: Spot) -> Option<TextPos> {
        let held = self.held_at(at)?;
        Some(position(held, held.part.blocks.get(at.index)?.src_at(spot)))
    }

    /// Місце файла одразу після знака, що стоїть перед `spot`: розмітка за
    /// ним — уже не його.
    pub fn place_after(&self, at: BlockAt, spot: Spot) -> Option<TextPos> {
        let held = self.held_at(at)?;
        Some(position(held, held.part.blocks.get(at.index)?.src_after(spot)))
    }

    /// Блок місця й перший показаний знак не раніше за нього.
    pub fn find(&self, place: TextPos) -> Result<(BlockAt, Spot), u32> {
        let at = match self.block_of(place.row) {
            Near::Here(at) => at,
            Near::Missing(line) => return Err(line),
        };
        let spot = self.held_at(at).and_then(|held| Some(held.part.blocks.get(at.index)?.spot(byte(held, place)))).unwrap_or_default();
        Ok((at, spot))
    }

    /// Байт файла — місцем; `None` — частини з ним нема.
    pub fn place_of(&self, offset: u64) -> Option<TextPos> {
        let held = self.held.get(self.held.partition_point(|held| held.offset <= offset).checked_sub(1)?)?;
        let at = (offset - held.offset) as usize;
        (at < held.part.text.len() || held.end() == self.size).then(|| position(held, at.min(held.part.text.len())))
    }

    /// Місце — байтом файла.
    pub fn offset_of(&self, place: TextPos) -> Option<u64> {
        let held = self.held(place.row.min(self.lines.saturating_sub(1)))?;
        Some(held.offset + byte(held, place) as u64)
    }

    /// Кого просити, щоб навколо рядків `[top, bottom]` було не менше за
    /// `margin` байтів у кожен бік (MR-5.1).
    pub fn shortage(&self, top: u32, bottom: u32, margin: u64) -> Option<(At, Side)> {
        let (mut line, mut got) = (bottom, 0);
        while got <= margin {
            let Some(held) = self.held(line) else { return Some((At::Line(line.into()), Side::After)) };
            if held.end() == self.size {
                break;
            }
            got += if line == bottom { 0 } else { held.part.text.len() as u64 };
            line = held.next_line();
        }
        let (mut line, mut got) = (top, 0);
        while got <= margin {
            let Some(held) = self.held(line) else { return Some((At::Line(line.into()), Side::Before)) };
            got += if line == top { 0 } else { held.part.text.len() as u64 };
            line = held.line.checked_sub(1)?;
        }
        None
    }

    /// Показане між двома місцями: блок, клітинка, відтинок.
    pub fn shown_between(&self, range: &Range<TextPos>) -> Vec<(BlockAt, usize, Range<usize>)> {
        let mut out = Vec::new();
        self.each_block(range, |at, block, from, to| {
            out.extend(block.shown_between(from, to).into_iter().map(|(cell, range)| (at, cell, range)));
        });
        out
    }

    /// Блоки, яких торкається відтинок, і байти його країв у кожному.
    fn each_block(&self, range: &Range<TextPos>, mut each: impl FnMut(BlockAt, &Block, Option<usize>, Option<usize>)) {
        let (Near::Here(first), Near::Here(last)) = (self.block_of(range.start.row), self.block_of(range.end.row)) else { return };
        let mut next = Some(Near::Here(first));
        while let Some(Near::Here(at)) = next {
            if at > last {
                break;
            }
            if let (Some(held), Some(block)) = (self.held_at(at), self.block(at)) {
                let from = (at == first).then(|| byte(held, range.start));
                let to = (at == last).then(|| byte(held, range.end));
                each(at, block, from, to);
            }
            next = self.next(at);
        }
    }

    /// Текст відтинка для буфера обміну (MR-5.5).
    pub fn text_between(&self, range: &Range<TextPos>) -> String {
        let mut out = String::new();
        let mut previous: Option<(BlockAt, u32)> = None;
        self.each_block(range, |at, block, from, to| {
            let shown = block.shown_between(from, to);
            // Порожній пункт теж пункт, а сама лінія чи решта порожнього —
            // нічого.
            if shown.is_empty() && !(block.starts_item() && from.is_none()) {
                return;
            }
            if let Some((last, root)) = previous {
                let one_list = last.line == at.line && root == block.root && block.starts_item();
                out.push_str(if one_list { "\n" } else { "\n\n" });
            }
            // Маркер — коли копіюються пункти, а не слова всередині одного.
            let whole = from.is_none_or(|from| block.spot(from) == Spot::default());
            let several = previous.is_some() || to.is_none();
            if whole && several {
                push_marker(&mut out, block);
            }
            let columns = match &block.kind {
                Kind::Table(table) => table.align.len().max(1),
                _ => 1,
            };
            let mut row = None;
            for (cell, range) in shown {
                match row.replace(cell / columns) {
                    Some(last) if last != cell / columns => out.push('\n'),
                    Some(_) => out.push('\t'),
                    None => {}
                }
                out.push_str(block.text(cell).and_then(|text| text.shown().get(range)).unwrap_or_default());
            }
            previous = Some((at, block.root));
        });
        out
    }

    /// Позначки знайденого (MR-7.5) — байти файла.
    pub fn hits(&self, found: &Range<u64>) -> Vec<(BlockAt, Hit)> {
        let (Some(start), Some(end)) = (self.place_of(found.start), self.place_of(found.end)) else { return Vec::new() };
        let mut out = Vec::new();
        self.each_block(&(start..end), |at, block, from, to| {
            let src = from.unwrap_or(0)..to.unwrap_or(usize::MAX);
            for (cell, text) in block.texts().enumerate() {
                out.extend(text.shown_in(&src).into_iter().map(|range| (at, Hit::Shown(cell, range))));
            }
        });
        if !out.is_empty() {
            return out;
        }
        let Near::Here(at) = self.block_of(start.row) else { return out };
        let (Some(held), Some(block)) = (self.held_at(at), self.block(at)) else { return out };
        let src = byte(held, start);
        for (cell, text) in block.texts().enumerate() {
            if let Some(link) = text.links().iter().find(|link| link.src.contains(&src)) {
                return vec![(at, Hit::Link(cell, link.shown.clone()))];
            }
        }
        let mut before = None;
        for (cell, text) in block.texts().enumerate() {
            let passed = &text.marks()[..text.marks().partition_point(|mark| mark.src.start < src)];
            if let Some(last) = passed.last() {
                let end = last.shown.end;
                before = Some(Spot { cell, at: piece(text.shown(), 0..end).char_indices().last().map_or(0, |(at, _)| at) });
            }
        }
        vec![(at, Hit::Hidden(before))]
    }
}

/// Бік екрана, з якого бракує тексту.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Before,
    After,
}

fn clamp(line: u64) -> u32 {
    line.min(u32::MAX.into()) as u32
}

fn push_marker(out: &mut String, block: &Block) {
    let depth = block.wraps.iter().filter(|wrap| matches!(wrap, Wrap::Item { .. })).count();
    let mut level = 0;
    for wrap in &block.wraps {
        match wrap {
            Wrap::Quote => {}
            Wrap::Item { marker, first } => {
                level += 1;
                if !first {
                    continue;
                }
                if level == depth || out.is_empty() || out.ends_with('\n') {
                    out.push_str(&"  ".repeat(level - 1));
                }
                match marker {
                    Marker::Bullet => out.push_str("- "),
                    Marker::Number(number) => out.push_str(&format!("{number}. ")),
                    Marker::Task(done) => out.push_str(if *done { "[x] " } else { "[ ] " }),
                }
            }
            Wrap::Footnote { label, first } => {
                if *first {
                    out.push_str(&format!("{label}. "));
                }
            }
        }
    }
}

/// Байт частини — місцем файла.
fn position(held: &Held, src: usize) -> TextPos {
    let starts = &held.part.line_starts;
    let row = starts.partition_point(|start| *start <= src).saturating_sub(1);
    let column = held.part.text.get(starts[row]..src).map_or(0, |text| text.chars().count());
    TextPos { row: held.line + row as u32, column: CharCol::new(column) }
}

/// Місце файла — байтом частини; знак за кінцем рядка — кінець рядка.
fn byte(held: &Held, place: TextPos) -> usize {
    let (starts, text) = (&held.part.line_starts, &held.part.text);
    let row = place.row.saturating_sub(held.line) as usize;
    let Some(start) = starts.get(row) else { return text.len() };
    let line = piece(text, *start..starts.get(row + 1).copied().unwrap_or(text.len()));
    let line = line.trim_end_matches(['\n', '\r']);
    start + line.char_indices().nth(place.column.get()).map_or(line.len(), |(at, _)| at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outline::{Answer, Outline};
    use std::path::{Path, PathBuf};

    fn ask(source: &str, at: At, before: u64, after: u64, known: u64) -> Parts {
        let read = |from: u64, to: u64| Ok::<_, ()>(source.as_bytes()[from as usize..to as usize].to_vec());
        match Outline::of(source.as_bytes()).unwrap().parts(read, &at, before, after, known) {
            Ok(Answer::Parts(parts)) => parts,
            other => panic!("{other:?}"),
        }
    }

    fn whole(source: &str) -> Document {
        let mut document = Document::default();
        assert!(document.take(ask(source, At::Line(0), 0, u64::MAX, 0)));
        document
    }

    fn pos(row: u32, column: usize) -> TextPos {
        TextPos { row, column: CharCol::new(column) }
    }

    /// Усі блоки підряд від першого.
    fn walk(document: &Document) -> Vec<BlockAt> {
        let mut out = Vec::new();
        let mut next = Some(document.block_of(0));
        while let Some(Near::Here(at)) = next {
            out.push(at);
            next = document.next(at);
        }
        assert_eq!(next, None);
        out
    }

    #[test]
    fn бракує_частини() {
        let source = "one\n\ntwo\n\nthree\n\nfour\n";
        let mut document = Document::default();
        document.take(ask(source, At::Line(4), 0, 0, 0));
        assert_eq!(document.block_of(2), Near::Missing(2));
        let Near::Here(three) = document.block_of(5) else { panic!() };
        assert_eq!(document.place(three, Spot::default()), Some(pos(4, 0)));
        assert_eq!(document.next(three), Some(Near::Missing(6)));
        assert_eq!(document.previous(three), Some(Near::Missing(3)));
        assert_eq!(document.last(), Near::Missing(7));
        assert_eq!(document.shortage(4, 5, 0), Some((At::Line(6), Side::After)));
        assert!(!document.take(ask(source, At::Line(6), 0, 0, document.version())));
        assert_eq!(document.shortage(4, 6, 0), Some((At::Line(3), Side::Before)));
        assert!(!document.take(ask(source, At::Line(0), 0, 99, document.version())));
        assert_eq!(document.shortage(4, 5, 99), None);
        assert_eq!(walk(&document).len(), 4);
        assert_eq!(document.last(), document.block_of(6));
        assert_eq!(document.previous(document_first(&document)), None);
    }

    fn document_first(document: &Document) -> BlockAt {
        let Near::Here(at) = document.block_of(0) else { panic!() };
        at
    }

    #[test]
    fn незмінена_частина_впізнається_за_текстом() {
        let mut document = whole("one\n\ntwo [x]\n\nthree\n\ntwo [x]\n");
        let ids = |document: &Document| document.parts().map(|part| part.id()).collect::<Vec<_>>();
        assert_eq!(ids(&document), [1, 2, 3, 4]);
        document.take(ask("new\n\none\n\ntwo [x]\n\nthree!\n\ntwo [x]\n", At::Line(0), 0, 99, document.version()));
        // «one» було початком файла — розбирається наново, як і змінені.
        assert_eq!(ids(&document), [5, 6, 2, 7, 4]);
        document.take(ask("[x]: /1\n\ntwo [x]\n", At::Line(0), 0, 99, document.version()));
        assert_eq!(ids(&document), [8, 9]);
        assert_eq!(document.parts().last().unwrap().blocks()[0].text(0).unwrap().links().len(), 1);
    }

    #[test]
    fn незмінена_частина_впізнається_і_в_наступній_відповіді() {
        let source = "zero\n\none\n\ntwo\n\nthree\n";
        let mut document = whole(source);
        let new = source.replace("zero", "0");
        document.take(ask(&new, At::Line(0), 0, 0, document.version()));
        assert_eq!(document.known().len(), 5);
        document.take(ask(&new, At::Line(2), 0, 99, document.version()));
        assert_eq!(document.parts().map(|part| part.id()).collect::<Vec<_>>(), [5, 2, 3, 4]);
    }

    #[test]
    fn прогалина_у_виділеному() {
        let source = "zero\n\none\n\ntwo\n\nthree\n";
        let mut document = Document::default();
        document.take(ask(source, At::Line(0), 0, 0, 0));
        document.take(ask(source, At::Line(6), 0, 0, document.version()));
        assert_eq!(document.gap(&(pos(0, 0)..pos(0, 3))), None);
        assert_eq!(document.gap(&(pos(0, 0)..pos(6, 3))), Some(2));
        document.take(ask(source, At::Line(2), 0, 99, document.version()));
        assert_eq!(document.gap(&(pos(0, 0)..pos(6, 3))), None);
        assert_eq!(document.text_between(&(pos(0, 0)..pos(6, 5))), "zero\n\none\n\ntwo\n\nthree");
    }

    #[test]
    fn текст_відтинка_для_буфера_обміну() {
        let source = "# h\n\na *b* c\nd\n\n- one\n  - `two`\n- [x] three\n\n1. x\n\n| a | b |\n|---|---|\n| c | |\n\n---\n\n```\ncode\n\nmore\n```\n";
        let document = whole(source);
        assert_eq!(
            document.text_between(&(pos(0, 0)..pos(99, 0))),
            "h\n\na b c d\n\n- one\n  - two\n[x] three\n\n1. x\n\na\tb\nc\n\ncode\n\nmore"
        );
        // Слова всередині одного пункту — без маркера.
        assert_eq!(document.text_between(&(pos(5, 0)..pos(5, 5))), "one");
        assert_eq!(document.text_between(&(pos(2, 3)..pos(5, 4))), "b c d\n\n- on");
        assert_eq!(document.text_between(&(pos(5, 4)..pos(6, 6))), "e\n  - t");
    }

    #[test]
    fn позначки_знайденого() {
        let source = "a [text](http://x.y) b\n<!-- hid -->\n\n```rust\ncode\n```\n\n> q *w*\n> e\n";
        let document = whole(source);
        let hits = |what: &str| {
            let at = source.find(what).unwrap() as u64;
            document.hits(&(at..at + what.len() as u64)).into_iter().map(|(at, hit)| (at.line, hit)).collect::<Vec<_>>()
        };
        assert_eq!(hits("text"), [(0, Hit::Shown(0, 2..6))]);
        assert_eq!(hits("http"), [(0, Hit::Link(0, 2..6))]);
        assert_eq!(hits("t](h"), [(0, Hit::Shown(0, 5..6))]);
        assert_eq!(hits("hid"), [(0, Hit::Hidden(Some(Spot { cell: 0, at: 7 })))]);
        assert_eq!(hits("rust"), [(3, Hit::Hidden(None))]);
        assert_eq!(hits("w*\n> e"), [(7, Hit::Shown(0, 2..5))]);
        assert_eq!(hits("code\n```\n\n> q"), [(3, Hit::Shown(0, 0..4)), (7, Hit::Shown(0, 0..1))]);
    }

    /// Документи репозиторію й залежностей: справжній Markdown, а не вигаданий.
    fn corpus() -> Vec<PathBuf> {
        fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for entry in entries.flatten() {
                let (path, name) = (entry.path(), entry.file_name());
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_dir() && name != "target" && name != ".git" {
                    collect(&path, out);
                } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "md") {
                    out.push(path);
                }
            }
        }
        let mut out = Vec::new();
        collect(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."), &mut out);
        out
    }

    /// MR-10.1: частини, розібрані окремо, — ті самі блоки, що й документ
    /// цілком; кожен рядок — в одному блоці; кожен знак — на своєму місці.
    fn check(source: &str) -> Result<(), String> {
        let Some(outline) = Outline::of(source.as_bytes()) else { return Ok(()) };
        let document = whole(source);
        let starts = line_starts(source);
        if outline.lines() != starts.len() as u64 || document.parts().count() != outline.starts().len() {
            return Err(format!("рядків {} проти {}", outline.lines(), starts.len()));
        }
        let full = parse(source, &starts, true, &document.definitions);
        let mut expected = full.iter().filter(|block| block.kind != Kind::Nothing);
        let mut last_line = None;
        for at in walk(&document) {
            let (held, block) = (document.held_at(at).unwrap(), document.block(at).unwrap());
            let line = held.line + block.line;
            if last_line.is_some_and(|last| last >= line) && at.index > 0 {
                return Err(format!("рядок {line}: два блоки"));
            }
            last_line = Some(line);
            if document.block_of(line) != Near::Here(at) {
                return Err(format!("рядок {line}: чужий блок"));
            }
            for (cell, text) in block.texts().enumerate() {
                let mut end = 0;
                for mark in text.marks() {
                    if mark.shown.start != end || mark.exact && piece(text.shown(), mark.shown.clone()) != piece(&held.part.text, mark.src.clone()) {
                        return Err(format!("рядок {line}: {mark:?} у {text:?}"));
                    }
                    end = mark.shown.end;
                }
                if end != text.shown().len() || text.runs().last().map_or(0, |(run, _)| run.end) != end {
                    return Err(format!("рядок {line}: риси чи місця не до кінця у {text:?}"));
                }
                for mark in text.marks() {
                    let spot = Spot { cell, at: mark.shown.start };
                    let place = document.place(at, spot).unwrap();
                    if document.find(place) != Ok((at, spot)) {
                        return Err(format!("рядок {line}: {spot:?} → {place:?} → {:?}", document.find(place)));
                    }
                }
            }
            if block.kind == Kind::Nothing {
                continue;
            }
            let Some(want) = expected.next() else { return Err(format!("рядок {line}: зайвий блок {block:?}")) };
            let shift = |text: &Text| text.marks().first().map(|mark| mark.src.start + held.offset as usize);
            let same = want.kind_text() == block.kind_text() && want.wraps == block.wraps && want.line == line && want.texts().map(|text| text.marks().first().map(|mark| mark.src.start)).eq(block.texts().map(shift));
            if !same {
                return Err(format!("рядок {line}:\n частина {block:?}\n цілком {want:?}"));
            }
        }
        expected.next().map_or(Ok(()), |block| Err(format!("рядок {}: загублено {block:?}", block.line)))
    }

    use crate::text::Text;

    impl Block {
        fn kind_text(&self) -> (std::mem::Discriminant<Kind>, Vec<&str>) {
            (std::mem::discriminant(&self.kind), self.texts().map(Text::shown).collect())
        }
    }

    #[test]
    fn частини_дають_той_самий_документ() {
        let files = corpus();
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let failed: Vec<String> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    scope.spawn(|| {
                        let mut failed = Vec::new();
                        while let Some(path) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                            let Ok(source) = std::fs::read_to_string(path) else { continue };
                            if let Err(error) = check(&source) {
                                failed.push(format!("{}: {error}", path.display()));
                            }
                            // Той самий документ із переносами Windows.
                            if !source.contains('\r')
                                && let Err(error) = check(&source.replace('\n', "\r\n"))
                            {
                                failed.push(format!("{} (CRLF): {error}", path.display()));
                            }
                        }
                        failed
                    })
                })
                .collect();
            workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect()
        });
        let shown: Vec<String> = failed.iter().take(6).map(|line| line.chars().take(900).collect()).collect();
        assert!(failed.is_empty(), "{} з {}:\n{}", failed.len(), files.len(), shown.join("\n"));
    }
}
