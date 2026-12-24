//! Блоки однієї частини (MR-2.2, MR-5): що показати і з яких місць файла.

use crate::piece;
use crate::text::{Style, Target, Text};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Parser, Tag, TagEnd};
use std::collections::HashMap;
use std::ops::Range;

/// Найменше, що розкладається окремо.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub kind: Kind,
    /// Обгортки, від зовнішньої.
    pub wraps: Vec<Wrap>,
    /// Байти частини.
    pub src: Range<usize>,
    /// Перший рядок — від початку частини; блокові належать рядки до
    /// першого рядка наступного блока (MR-2.4).
    pub line: u32,
    /// Котрий блок верхнього рівня в частині: блоки одного списку чи цитати
    /// мають той самий.
    pub root: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Paragraph(Text),
    Heading(u8, Text),
    /// Код і мова, як її названо в огорожі.
    Code(String, Text),
    Table(Table),
    Rule,
    Html(Text),
    /// Частина, у якій нема чого показати.
    Nothing,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub align: Vec<Align>,
    /// Рядки з однаковою кількістю клітинок; перший — заголовок.
    pub rows: Vec<Vec<Text>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// Обгортка блока. `first` — блок у ній перший: він малює маркер.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wrap {
    Quote,
    Item { marker: Marker, first: bool },
    Footnote { label: String, first: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    Bullet,
    Number(u64),
    Task(bool),
}

/// Показаний знак блока: клітинка таблиці (для решти — 0) і байт її
/// показаного тексту.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Spot {
    pub cell: usize,
    pub at: usize,
}

impl Block {
    /// Тексти блока в порядку читання: для таблиці — клітинки рядок за
    /// рядком.
    pub fn texts(&self) -> Box<dyn Iterator<Item = &Text> + '_> {
        match &self.kind {
            Kind::Paragraph(text) | Kind::Heading(_, text) | Kind::Code(_, text) | Kind::Html(text) => Box::new(std::iter::once(text)),
            Kind::Table(table) => Box::new(table.rows.iter().flatten()),
            Kind::Rule | Kind::Nothing => Box::new(std::iter::empty()),
        }
    }

    pub fn text(&self, cell: usize) -> Option<&Text> {
        self.texts().nth(cell)
    }

    /// Перший показаний знак, що взявся з місця `src` чи далі; нема такого —
    /// кінець останнього тексту.
    pub fn spot(&self, src: usize) -> Spot {
        let mut last = Spot::default();
        for (cell, text) in self.texts().enumerate() {
            if let Some(at) = text.shown_at(src) {
                return Spot { cell, at };
            }
            if !text.is_empty() {
                last = Spot { cell, at: text.shown().len() };
            }
        }
        last
    }

    /// Місце файла показаного знака.
    pub fn src_at(&self, spot: Spot) -> usize {
        // Порожня клітинка свого місця у файлі не має: береться сусідня.
        let texts = self.texts().skip(spot.cell).enumerate();
        texts.filter_map(|(skipped, text)| text.src_at(if skipped == 0 { spot.at } else { 0 })).next().unwrap_or(self.src.start)
    }

    /// Місце файла після знака, що стоїть перед `spot`.
    pub fn src_after(&self, spot: Spot) -> usize {
        self.text(spot.cell).and_then(|text| text.src_after(spot.at)).unwrap_or_else(|| self.src_at(spot))
    }

    /// Показане з місць `[from, to)`; `None` — від початку чи до кінця блока.
    pub fn shown_between(&self, from: Option<usize>, to: Option<usize>) -> Vec<(usize, Range<usize>)> {
        let at = |text: &Text, src: Option<usize>, none: usize| src.map_or(none, |src| text.shown_at(src).unwrap_or(text.shown().len()));
        self.texts()
            .enumerate()
            .map(|(cell, text)| (cell, at(text, from, 0)..at(text, to, text.shown().len())))
            .filter(|(_, range)| range.start < range.end)
            .collect()
    }

    /// Блок починає пункт списку чи виноску.
    pub fn starts_item(&self) -> bool {
        self.wraps.iter().any(|wrap| matches!(wrap, Wrap::Item { first: true, .. } | Wrap::Footnote { first: true, .. }))
    }
}

/// Визначення посилань усього документа (MR-4.2): мітка — адреса.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Definitions(HashMap<String, String>);

/// Мітки порівнюються без огляду на регістр і довжину пропусків.
fn label(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

impl Definitions {
    pub fn parse(lines: &str) -> Self {
        let parser = Parser::new_ext(lines, crate::options(false));
        Self(parser.reference_definitions().iter().map(|(name, definition)| (label(name), definition.dest.to_string())).collect())
    }
}

/// Обгортка, що відкрита зараз.
struct Open {
    wrap: Wrap,
    /// Скільки блоків було, коли вона відкрилась.
    blocks: usize,
}

/// Блок, що збирається.
struct Leaf {
    kind: LeafKind,
    text: Text,
    src: Range<usize>,
}

enum LeafKind {
    Paragraph,
    Heading(u8),
    Code(String),
    Html,
    Table(Table),
}

struct Builder<'a> {
    source: &'a str,
    line_starts: &'a [usize],
    blocks: Vec<Block>,
    open: Vec<Open>,
    /// Наступний номер пункту — для кожного відкритого списку.
    lists: Vec<Option<u64>>,
    leaf: Option<Leaf>,
    /// Де почалися обгортки, у яких блока ще не було.
    wrapped: Option<usize>,
    root: u32,
    styles: [u32; 4],
    links: Vec<(usize, usize, Target)>,
    /// Глибина посилань і картинок.
    link_depth: usize,
    comment: bool,
}

const STRONG: usize = 0;
const EMPHASIS: usize = 1;
const STRIKE: usize = 2;
const CODE: usize = 3;

/// Розбирає частину; `first` — вона починає файл. Блоків завжди хоч один.
pub(crate) fn parse(source: &str, line_starts: &[usize], first: bool, definitions: &Definitions) -> Vec<Block> {
    let bom = if first && source.starts_with('\u{FEFF}') { '\u{FEFF}'.len_utf8() } else { 0 };
    let mut callback = |link: pulldown_cmark::BrokenLink<'_>| definitions.0.get(&label(&link.reference)).map(|url| (url.clone().into(), "".into()));
    let parser = Parser::new_with_broken_link_callback(piece(source, bom..source.len()), crate::options(first), Some(&mut callback));
    let mut builder = Builder {
        source,
        line_starts,
        blocks: Vec::new(),
        open: Vec::new(),
        lists: Vec::new(),
        leaf: None,
        wrapped: None,
        root: 0,
        styles: [0; 4],
        links: Vec::new(),
        link_depth: 0,
        comment: false,
    };
    let mut depth = 0usize;
    let mut skip = false;
    for (event, range) in parser.into_offset_iter() {
        let range = range.start + bom..range.end + bom;
        match event {
            Event::Start(Tag::MetadataBlock(_)) => skip = true,
            Event::End(TagEnd::MetadataBlock(_)) => skip = false,
            _ if skip => {}
            event => {
                let (start, end) = (matches!(event, Event::Start(_)), matches!(event, Event::End(_)));
                depth += usize::from(start);
                builder.event(event, range);
                depth -= usize::from(end);
                if depth == 0 {
                    builder.root += 1;
                }
            }
        }
    }
    builder.finish()
}

impl Builder<'_> {
    fn finish(mut self) -> Vec<Block> {
        self.end_leaf();
        if self.blocks.is_empty() {
            self.blocks.push(Block { kind: Kind::Nothing, wraps: Vec::new(), src: 0..self.source.len(), line: 0, root: 0 });
        }
        self.blocks
    }

    fn style(&self) -> Style {
        let on = |what: usize| self.styles[what] > 0;
        Style { strong: on(STRONG), emphasis: on(EMPHASIS), strike: on(STRIKE), code: on(CODE), link: self.link_depth > 0 }
    }

    /// Де написано показане і чи знак у знак. Відступ, від якого лишилася
    /// частина, парсер додає сам і місцем дає порожній відтинок після нього.
    fn written(&self, shown: &str, range: Range<usize>) -> (Range<usize>, bool) {
        if !range.is_empty() || shown.is_empty() {
            let exact = self.source.get(range.clone()) == Some(shown);
            return (range, exact);
        }
        match range.start.checked_sub(shown.len()).map(|start| start..range.start) {
            Some(before) if self.source.get(before.clone()) == Some(shown) => (before, true),
            _ => (range.start.saturating_sub(1)..range.start, false),
        }
    }

    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag, range),
            Event::Text(text) => {
                let style = self.style();
                let (range, exact) = self.written(&text, range);
                self.text(range.start).push(&text, range, exact, style);
            }
            Event::Code(code) => {
                let written = piece(self.source, range.clone());
                let ticks = written.bytes().take_while(|b| *b == b'`').count();
                let mut src = range.start + ticks..range.end - ticks;
                if piece(self.source, src.clone()).len() > code.len() && !code.starts_with(' ') && piece(self.source, src.clone()).starts_with([' ', '\n', '\r']) {
                    src.start += 1;
                }
                let style = Style { code: true, ..self.style() };
                let source = self.source;
                self.text(range.start).push_aligned(&code, source, src, style);
            }
            Event::Html(html) => {
                if html.starts_with("<!--") {
                    self.comment = true;
                }
                if html.trim_end().ends_with("-->") {
                    self.comment = false;
                } else if !self.comment {
                    let (range, exact) = self.written(&html, range);
                    self.text(range.start).push(&html, range, exact, Style::default());
                }
            }
            Event::InlineHtml(html) => {
                let style = self.style();
                let tag = html.trim_start_matches('<').trim_end_matches('>').trim_end_matches('/').trim().to_lowercase();
                match tag.as_str() {
                    "br" => self.text(range.start).push("\n", range, false, style),
                    "code" => self.styles[CODE] += 1,
                    _ if html.starts_with("</code") && self.styles[CODE] > 0 => self.styles[CODE] -= 1,
                    _ if html.starts_with("<!--") => {}
                    _ => {
                        let (range, exact) = self.written(&html, range);
                        self.text(range.start).push(&html, range, exact, style);
                    }
                }
            }
            Event::FootnoteReference(label) => {
                let style = Style { link: true, ..self.style() };
                let text = self.text(range.start);
                let from = text.len();
                text.push(&format!("[{label}]"), range.clone(), false, style);
                let shown = from..text.len();
                text.add_link(shown, range, Target::Footnote(label.to_string()));
            }
            Event::SoftBreak => {
                let style = self.style();
                self.text(range.start).push(" ", range, false, style);
            }
            Event::HardBreak => {
                let style = self.style();
                self.text(range.start).push("\n", range, false, style);
            }
            Event::Rule => {
                self.end_leaf();
                self.push(Kind::Rule, range);
            }
            Event::TaskListMarker(done) => {
                if let Some(Open { wrap: Wrap::Item { marker, .. }, .. }) = self.open.last_mut() {
                    *marker = Marker::Task(done);
                }
            }
            Event::InlineMath(_) | Event::DisplayMath(_) => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>, range: Range<usize>) {
        match tag {
            Tag::Paragraph => self.begin(LeafKind::Paragraph, range),
            Tag::Heading { level, .. } => {
                let level = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
                self.begin(LeafKind::Heading(level), range);
            }
            Tag::CodeBlock(kind) => {
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info.trim().to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.begin(LeafKind::Code(language), range);
            }
            Tag::HtmlBlock => self.begin(LeafKind::Html, range),
            Tag::Table(align) => {
                let align = align
                    .into_iter()
                    .map(|align| match align {
                        Alignment::Center => Align::Center,
                        Alignment::Right => Align::Right,
                        Alignment::Left | Alignment::None => Align::Left,
                    })
                    .collect();
                self.begin(LeafKind::Table(Table { align, rows: Vec::new() }), range);
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(Leaf { kind: LeafKind::Table(table), .. }) = self.leaf.as_mut() {
                    table.rows.push(Vec::new());
                }
            }
            Tag::TableCell => {}
            Tag::BlockQuote(kind) => {
                self.wrap(Wrap::Quote, range.clone());
                if let Some(kind) = kind {
                    self.alert(kind, range);
                }
            }
            Tag::List(number) => {
                self.end_leaf();
                self.lists.push(number);
            }
            Tag::Item => {
                let marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        *number += 1;
                        Marker::Number(*number - 1)
                    }
                    _ => Marker::Bullet,
                };
                self.wrap(Wrap::Item { marker, first: true }, range);
            }
            Tag::FootnoteDefinition(label) => self.wrap(Wrap::Footnote { label: label.to_string(), first: true }, range),
            Tag::Strong => self.styles[STRONG] += 1,
            Tag::Emphasis => self.styles[EMPHASIS] += 1,
            Tag::Strikethrough => self.styles[STRIKE] += 1,
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.link_depth += 1;
                let from = self.text(range.start).len();
                self.links.push((from, range.start, Target::Url(dest_url.to_string())));
            }
            Tag::Superscript | Tag::Subscript | Tag::DefinitionList | Tag::DefinitionListTitle | Tag::DefinitionListDefinition | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd, range: Range<usize>) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::CodeBlock | TagEnd::HtmlBlock | TagEnd::Table => self.end_leaf(),
            TagEnd::TableCell => {
                if let Some(Leaf { kind: LeafKind::Table(table), text, .. }) = self.leaf.as_mut()
                    && let Some(row) = table.rows.last_mut()
                {
                    let mut text = std::mem::take(text);
                    text.link_urls();
                    row.push(text);
                }
            }
            TagEnd::BlockQuote(_) | TagEnd::FootnoteDefinition | TagEnd::Item => {
                self.end_leaf();
                // Порожній пункт — порожній абзац: маркер лишається.
                if let Some(open) = self.open.last()
                    && open.blocks == self.blocks.len()
                    && open.wrap != Wrap::Quote
                {
                    let end = range.start + piece(self.source, range.clone()).trim_end().len();
                    self.push(Kind::Paragraph(Text::default()), range.start..end);
                }
                self.open.pop();
                self.wrapped = None;
            }
            TagEnd::List(_) => {
                self.lists.pop();
            }
            TagEnd::Strong => self.styles[STRONG] = self.styles[STRONG].saturating_sub(1),
            TagEnd::Emphasis => self.styles[EMPHASIS] = self.styles[EMPHASIS].saturating_sub(1),
            TagEnd::Strikethrough => self.styles[STRIKE] = self.styles[STRIKE].saturating_sub(1),
            TagEnd::Link | TagEnd::Image => {
                let Some((from, src, target)) = self.links.pop() else { return };
                let style = self.style();
                self.link_depth -= 1;
                let outer = self.link_depth > 0;
                let text = self.text(range.start);
                // Картинка без підпису показується своєю адресою.
                if text.len() == from
                    && let (TagEnd::Image, Target::Url(url)) = (&tag, &target)
                {
                    text.push(url, range.clone(), false, style);
                }
                // Картинка всередині посилання веде туди, куди воно.
                if !outer {
                    let shown = from..text.len();
                    text.add_link(shown, src..range.end, target);
                }
            }
            _ => {}
        }
    }

    /// `> [!NOTE]`: назва сповіщення — перший абзац його цитати.
    fn alert(&mut self, kind: pulldown_cmark::BlockQuoteKind, range: Range<usize>) {
        use pulldown_cmark::BlockQuoteKind as Of;
        let name = match kind {
            Of::Note => "Note",
            Of::Tip => "Tip",
            Of::Important => "Important",
            Of::Warning => "Warning",
            Of::Caution => "Caution",
        };
        let written = piece(self.source, range.clone());
        let start = written.find("[!").unwrap_or(0);
        let end = piece(written, start..written.len()).find(']').map_or(written.len(), |end| start + end + 1);
        let src = range.start + start..range.start + end;
        let mut text = Text::default();
        text.push(name, src.clone(), false, Style { strong: true, ..Style::default() });
        self.push(Kind::Paragraph(text), src);
    }

    fn wrap(&mut self, wrap: Wrap, range: Range<usize>) {
        self.end_leaf();
        self.wrapped.get_or_insert(range.start);
        self.open.push(Open { wrap, blocks: self.blocks.len() });
    }

    fn begin(&mut self, kind: LeafKind, range: Range<usize>) {
        self.end_leaf();
        self.leaf = Some(Leaf { kind, text: Text::default(), src: range });
    }

    /// Текст блока, що збирається. Щільний список дає вміст пункту без
    /// абзацу — абзац починається тут.
    fn text(&mut self, at: usize) -> &mut Text {
        &mut self.leaf.get_or_insert_with(|| Leaf { kind: LeafKind::Paragraph, text: Text::default(), src: at..at }).text
    }

    fn end_leaf(&mut self) {
        let Some(mut leaf) = self.leaf.take() else { return };
        self.comment = false;
        self.styles = [0; 4];
        let written = leaf.text.marks().last().map_or(leaf.src.end, |mark| mark.src.end);
        leaf.src.end = leaf.src.end.max(written);
        let kind = match leaf.kind {
            LeafKind::Paragraph | LeafKind::Heading(_) => {
                leaf.text.link_urls();
                match leaf.kind {
                    LeafKind::Heading(level) => Kind::Heading(level, leaf.text),
                    // Абзац із самого коментаря не показує нічого.
                    _ if leaf.text.is_empty() => return,
                    _ => Kind::Paragraph(leaf.text),
                }
            }
            LeafKind::Code(language) => {
                leaf.text.trim_last_break();
                Kind::Code(language, leaf.text)
            }
            LeafKind::Html => {
                leaf.text.trim_last_break();
                if leaf.text.is_empty() {
                    return;
                }
                Kind::Html(leaf.text)
            }
            LeafKind::Table(mut table) => {
                let columns = table.align.len();
                for row in &mut table.rows {
                    row.resize_with(columns, Text::default);
                }
                Kind::Table(table)
            }
        };
        self.push(kind, leaf.src);
    }

    fn push(&mut self, kind: Kind, src: Range<usize>) {
        let start = self.wrapped.take().map_or(src.start, |wrapped| wrapped.min(src.start));
        let index = self.blocks.len();
        let wraps = self
            .open
            .iter()
            .map(|open| {
                let is_first = open.blocks == index;
                match &open.wrap {
                    Wrap::Quote => Wrap::Quote,
                    Wrap::Item { marker, .. } => Wrap::Item { marker: *marker, first: is_first },
                    Wrap::Footnote { label, .. } => Wrap::Footnote { label: label.clone(), first: is_first },
                }
            })
            .collect();
        let line = self.line_starts.partition_point(|line| *line <= start).saturating_sub(1) as u32;
        self.blocks.push(Block { kind, wraps, src: start..src.end, line, root: self.root });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocks(source: &str) -> Vec<Block> {
        with_definitions(source, "")
    }

    fn with_definitions(source: &str, definitions: &str) -> Vec<Block> {
        parse(source, &crate::document::line_starts(source), true, &Definitions::parse(definitions))
    }

    fn shown(block: &Block) -> String {
        block.texts().map(Text::shown).collect::<Vec<_>>().join("|")
    }

    fn lines(blocks: &[Block]) -> Vec<(u32, String)> {
        blocks.iter().map(|block| (block.line, shown(block))).collect()
    }

    #[test]
    fn текст_без_розмітки_знає_своє_місце() {
        let source = "a *b* `c` &amp; [d](/x)\ne";
        let blocks = blocks(source);
        let text = blocks[0].text(0).unwrap();
        assert_eq!(text.shown(), "a b c & d e");
        for mark in text.marks().iter().filter(|mark| mark.exact) {
            assert_eq!(piece(text.shown(), mark.shown.clone()), piece(source, mark.src.clone()));
        }
        assert_eq!(text.src_at(0), Some(0));
        assert_eq!(text.src_at(2), Some(3));
        assert_eq!(text.shown_at(2), Some(2));
        assert_eq!(text.links(), [crate::text::Link { shown: 8..9, src: 16..23, target: Target::Url("/x".into()) }]);
        // Адреса посилання не показується, амперсанд — цілим.
        assert!(text.shown_in(&(19..22)).is_empty());
        assert_eq!(text.shown_in(&(11..12)), vec![6..7]);
        assert_eq!(text.shown_in(&(0..5)), vec![0..3]);
    }

    #[test]
    fn попередження_github() {
        let blocks = blocks("> [!NOTE]\n> text\n\n> [!nope]\n");
        assert_eq!(lines(&blocks), [(0, "Note".into()), (1, "text".into()), (3, "[!nope]".into())]);
        assert!(blocks[..2].iter().all(|block| block.wraps == [Wrap::Quote]));
    }

    #[test]
    fn списки_й_обгортки() {
        let blocks = blocks("- a\n  - b\n\n  c\n-\n- [x] d\n\n> 3. e\n> 4. ```\n>    f\n>    ```\n");
        assert_eq!(lines(&blocks), [(0, "a".into()), (1, "b".into()), (3, "c".into()), (4, String::new()), (5, "d".into()), (7, "e".into()), (8, "f".into())]);
        let item = |marker, first| Wrap::Item { marker, first };
        assert_eq!(blocks[1].wraps, [item(Marker::Bullet, false), item(Marker::Bullet, true)]);
        assert_eq!(blocks[2].wraps, [item(Marker::Bullet, false)]);
        assert_eq!(blocks[3].wraps, [item(Marker::Bullet, true)]);
        assert_eq!(blocks[4].wraps, [item(Marker::Task(true), true)]);
        assert_eq!(blocks[6].wraps, [Wrap::Quote, item(Marker::Number(4), true)]);
        assert_eq!(blocks.iter().map(|block| block.root).collect::<Vec<_>>(), [0, 0, 0, 0, 0, 1, 1]);
    }

    #[test]
    fn приховане_належить_блокові_над_ним() {
        let source = "+++\na = 1\n+++\n\n<!-- x -->\n\n# h\n\n[a]: /1\n\nt <!-- y --> u\n";
        assert_eq!(lines(&blocks(source)), [(6, "h".into()), (10, "t  u".into())]);
        assert_eq!(blocks("<!-- x -->\n")[0].kind, Kind::Nothing);
        assert_eq!(blocks("")[0].kind, Kind::Nothing);
        assert_eq!(shown(&blocks("\u{FEFF}# h\n")[0]), "h");
    }

    #[test]
    fn посилання_за_міткою_з_іншої_частини() {
        let blocks = with_definitions("[one][A  b] [a B] [c]", "[a b]: </x y> \"t\"\n");
        let text = blocks[0].text(0).unwrap();
        assert_eq!(text.shown(), "one a B [c]");
        assert_eq!(text.links().iter().map(|link| link.target.clone()).collect::<Vec<_>>(), [Target::Url("/x y".into()), Target::Url("/x y".into())]);
    }

    #[test]
    fn голі_адреси_виноски_картинки() {
        let blocks = blocks("see http://a.org/c_d_e, `http://x` and[^1] ![](/p.png) [![cap](/i)](/l)\n\n[^1]: note\n");
        let text = blocks[0].text(0).unwrap();
        assert_eq!(text.shown(), "see http://a.org/c_d_e, http://x and[1] /p.png cap");
        let targets: Vec<_> = text.links().iter().map(|link| (piece(text.shown(), link.shown.clone()), link.target.clone())).collect();
        assert_eq!(
            targets,
            [
                ("http://a.org/c_d_e", Target::Url("http://a.org/c_d_e".into())),
                ("[1]", Target::Footnote("1".into())),
                ("/p.png", Target::Url("/p.png".into())),
                ("cap", Target::Url("/l".into()))
            ]
        );
        assert_eq!(blocks[1].wraps, [Wrap::Footnote { label: "1".into(), first: true }]);
    }

    #[test]
    fn таблиця_й_код() {
        let blocks = blocks("|a|b|\n|:-:|-:|\n|`x\\|y`|[x]|\n|z|\n\n```rust\nfn\n\n\tx\n```\n");
        let Kind::Table(table) = &blocks[0].kind else { panic!("{blocks:?}") };
        assert_eq!(table.align, [Align::Center, Align::Right]);
        assert_eq!(table.rows.iter().map(|row| row.iter().map(Text::shown).collect()).collect::<Vec<Vec<_>>>(), [["a", "b"], ["x|y", "[x]"], ["z", ""]]);
        assert_eq!(table.rows[1][1].checkbox(), Some(true));
        let Kind::Code(language, text) = &blocks[1].kind else { panic!("{blocks:?}") };
        assert_eq!((language.as_str(), text.shown()), ("rust", "fn\n\n\tx"));
        // Порожня клітинка — місце наступної чи початок блока.
        assert_eq!(blocks[0].spot(blocks[0].src_at(Spot { cell: 3, at: 0 })), Spot { cell: 3, at: 0 });
    }
}
