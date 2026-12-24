//! Показаний текст блока і те, з яких місць файла взявся кожен його знак
//! (MR-5.4).

use crate::piece;
use std::ops::Range;

/// Шрифтові риси відтинка.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub strong: bool,
    pub emphasis: bool,
    pub strike: bool,
    pub code: bool,
    pub link: bool,
}

/// Відтинок показаного тексту і байти частини, з яких він узявся.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub shown: Range<usize>,
    pub src: Range<usize>,
    /// Знак у знак; інакше показане й написане різні (`&amp;` — `&`), і
    /// відтинок лічиться одним цілим.
    pub exact: bool,
}

/// Куди веде посилання.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Url(String),
    /// Текст виноски з цією міткою.
    Footnote(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub shown: Range<usize>,
    /// Усе посилання у файлі, разом з адресою.
    pub src: Range<usize>,
    pub target: Target,
}

/// Текст, який бачить людина. Місця у файлі — байти від початку частини.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Text {
    shown: String,
    marks: Vec<Mark>,
    /// Відтинки підряд, без проміжків: кінець і риси.
    styles: Vec<(usize, Style)>,
    links: Vec<Link>,
}

impl Text {
    pub fn shown(&self) -> &str {
        &self.shown
    }

    pub fn links(&self) -> &[Link] {
        &self.links
    }

    pub fn marks(&self) -> &[Mark] {
        &self.marks
    }

    /// Відтинки з однаковими рисами, підряд.
    pub fn runs(&self) -> impl Iterator<Item = (Range<usize>, Style)> + '_ {
        let mut from = 0;
        self.styles.iter().map(move |(to, style)| (std::mem::replace(&mut from, *to)..*to, *style))
    }

    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    /// Прапорець у клітинці таблиці: `[x]`, `[ ]`.
    pub fn checkbox(&self) -> Option<bool> {
        match self.shown.trim() {
            "[x]" | "[X]" => Some(true),
            "[ ]" => Some(false),
            _ => None,
        }
    }

    /// Місце файла, з якого взявся знак `shown`; за останнім — кінець
    /// останнього.
    pub fn src_at(&self, shown: usize) -> Option<usize> {
        let index = self.marks.partition_point(|mark| mark.shown.end <= shown);
        match self.marks.get(index) {
            Some(mark) if mark.exact => Some(mark.src.start + shown.saturating_sub(mark.shown.start)),
            Some(mark) => Some(mark.src.start),
            None => self.marks.last().map(|mark| mark.src.end),
        }
    }

    /// Місце одразу після знака, що закінчується на `shown`.
    pub fn src_after(&self, shown: usize) -> Option<usize> {
        let mark = self.marks.get(self.marks.partition_point(|mark| mark.shown.end < shown)).filter(|mark| mark.shown.start < shown)?;
        Some(if mark.exact { mark.src.start + shown - mark.shown.start } else { mark.src.end })
    }

    /// Перший показаний знак, що взявся з місця `src` чи далі.
    pub fn shown_at(&self, src: usize) -> Option<usize> {
        let mark = self.marks.get(self.marks.partition_point(|mark| mark.src.end <= src))?;
        Some(if mark.exact { mark.shown.start + src.saturating_sub(mark.src.start) } else { mark.shown.start })
    }

    /// Показані знаки, що взялися з `src`.
    pub fn shown_in(&self, src: &Range<usize>) -> Vec<Range<usize>> {
        let mut out: Vec<Range<usize>> = Vec::new();
        for mark in &self.marks[self.marks.partition_point(|mark| mark.src.end <= src.start)..] {
            if mark.src.start >= src.end {
                break;
            }
            let range = if mark.exact {
                let start = mark.shown.start + src.start.saturating_sub(mark.src.start);
                start..mark.shown.end - mark.src.end.saturating_sub(src.end)
            } else {
                mark.shown.clone()
            };
            match out.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => out.push(range),
            }
        }
        out.retain(|range| !range.is_empty());
        out
    }

    pub fn link_at(&self, shown: usize) -> Option<&Link> {
        self.links.iter().find(|link| link.shown.contains(&shown))
    }

    pub(crate) fn push(&mut self, shown: &str, src: Range<usize>, exact: bool, style: Style) {
        if shown.is_empty() {
            return;
        }
        let from = self.shown.len();
        self.shown.push_str(shown);
        let to = self.shown.len();
        match self.marks.last_mut() {
            Some(last) if exact && last.exact && last.src.end == src.start => {
                last.shown.end = to;
                last.src.end = src.end;
            }
            _ => self.marks.push(Mark { shown: from..to, src, exact }),
        }
        match self.styles.last_mut() {
            Some((end, last)) if *last == style => *end = to,
            _ => self.styles.push((to, style)),
        }
    }

    /// Показане, що лежить у `source[src]` не зовсім так, як написане: код
    /// у рядку, перенесений у файлі чи з `\|` у таблиці. Що збігається —
    /// знак у знак, решта — цілим.
    pub(crate) fn push_aligned(&mut self, shown: &str, source: &str, src: Range<usize>, style: Style) {
        let mut rest = shown;
        let mut at = src.start;
        let mut wrapped = false;
        while let (Some(want), Some(have)) = (rest.chars().next(), piece(source, at..src.end).chars().next()) {
            let mut next = at + have.len_utf8();
            if want == have {
                self.push(want.encode_utf8(&mut [0; 4]), at..next, true, style);
                rest = rest.strip_prefix(want).unwrap_or_default();
                wrapped = false;
            } else if matches!(have, '\n' | '\r') && want == ' ' && !wrapped {
                rest = rest.strip_prefix(want).unwrap_or_default();
                // Парсер дає пробіл на кожен знак `\r\n`, а перенос один.
                if have == '\r' && piece(source, next..src.end).starts_with('\n') {
                    next += 1;
                    rest = rest.strip_prefix(' ').unwrap_or(rest);
                }
                self.push(" ", at..next, false, style);
                wrapped = true;
            } else if !(have == '\\' || wrapped && matches!(have, '\n' | ' ' | '\t' | '>')) {
                break;
            }
            at = next;
        }
        self.push(rest, at..src.end, false, style);
    }

    pub(crate) fn len(&self) -> usize {
        self.shown.len()
    }

    pub(crate) fn add_link(&mut self, shown: Range<usize>, src: Range<usize>, target: Target) {
        if !shown.is_empty() {
            self.links.push(Link { shown, src, target });
        }
    }

    /// Прибирає перенос рядка в кінці.
    pub(crate) fn trim_last_break(&mut self) {
        let len = self.shown.len();
        let end = self.shown.strip_suffix('\n').map_or(len, |text| text.strip_suffix('\r').unwrap_or(text).len());
        if end == len {
            return;
        }
        self.shown.truncate(end);
        while let Some(last) = self.marks.last_mut() {
            if last.shown.start < end {
                last.src.end -= if last.exact { last.shown.end - end } else { 0 };
                last.shown.end = end;
                break;
            }
            self.marks.pop();
        }
        while self.styles.len() > 1 && self.styles[self.styles.len() - 2].0 >= end {
            self.styles.pop();
        }
        match self.styles.last_mut() {
            Some(last) if end > 0 => last.0 = end,
            _ => self.styles.clear(),
        }
    }

    /// Голі адреси в тексті — посилання.
    pub(crate) fn link_urls(&mut self) {
        if !self.shown.contains("://") {
            return;
        }
        let mut finder = linkify::LinkFinder::new();
        finder.kinds(&[linkify::LinkKind::Url]);
        let mut spans: Vec<Range<usize>> = Vec::new();
        for (range, style) in self.runs() {
            if style.link || style.code {
                continue;
            }
            match spans.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => spans.push(range),
            }
        }
        for span in spans {
            let found: Vec<(Range<usize>, String)> =
                finder.links(piece(&self.shown, span.clone())).map(|link| (span.start + link.start()..span.start + link.end(), link.as_str().to_string())).collect();
            for (shown, url) in found {
                let (Some(from), Some(last)) = (self.src_at(shown.start), piece(&self.shown, shown.clone()).char_indices().last()) else { continue };
                let last_at = shown.start + last.0;
                let to = self.src_at(last_at).map_or(from, |at| at + last.1.len_utf8());
                self.restyle(&shown, |style| style.link = true);
                self.add_link(shown, from..to, Target::Url(url));
            }
        }
        self.links.sort_by_key(|link| link.shown.start);
    }

    fn restyle(&mut self, range: &Range<usize>, change: impl Fn(&mut Style)) {
        let mut styles: Vec<(usize, Style)> = Vec::with_capacity(self.styles.len() + 2);
        for (run, style) in self.runs() {
            let (from, to) = (range.start.clamp(run.start, run.end), range.end.clamp(run.start, run.end));
            let mut changed = style;
            change(&mut changed);
            for (end, start, style) in [(from, run.start, style), (to, from, changed), (run.end, to, style)] {
                if start < end {
                    match styles.last_mut() {
                        Some((last_end, last)) if *last == style => *last_end = end,
                        _ => styles.push((end, style)),
                    }
                }
            }
        }
        self.styles = styles;
    }
}

/// Slug заголовка з його видимого тексту, як у GitHub: малі літери, пробіли —
/// дефіси, решта знаків, крім букв, цифр, `-` і `_`, — геть.
fn slug(title: &str) -> String {
    title
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

/// Де починається заголовок за slug (CS-11.1): однакові заголовки
/// розрізняються номером, `name`, `name-1`.
pub(crate) fn heading_offset(text: &str, wanted: &str) -> Option<usize> {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let wanted = wanted.to_lowercase();
    let mut seen: std::collections::HashMap<String, usize> = Default::default();
    let mut depth = 0usize;
    let mut current: Option<(usize, String)> = None;
    let bom = text.len() - text.trim_start_matches('\u{FEFF}').len();
    for (event, range) in Parser::new_ext(piece(text, bom..text.len()), crate::options(true)).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if depth == 0 && matches!(tag, Tag::Heading { .. }) {
                    current = Some((bom + range.start, String::new()));
                }
                depth += 1;
            }
            Event::End(tag) => {
                depth = depth.saturating_sub(1);
                if matches!(tag, TagEnd::Heading(_))
                    && let Some((offset, title)) = current.take()
                {
                    let base = slug(&title);
                    let count = seen.entry(base.clone()).or_insert(0);
                    let slug = if *count == 0 { base } else { format!("{base}-{count}") };
                    *count += 1;
                    if slug == wanted {
                        return Some(offset);
                    }
                }
            }
            Event::Text(part) | Event::Code(part) => {
                if let Some((_, title)) = current.as_mut() {
                    title.push_str(&part);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some((_, title)) = current.as_mut() {
                    title.push(' ');
                }
            }
            _ => {}
        }
    }
    None
}

/// Де починається текст виноски.
pub(crate) fn footnote_offset(text: &str, label: &str) -> Option<usize> {
    use pulldown_cmark::{Event, Parser, Tag};
    let wanted = label.to_lowercase();
    let bom = text.len() - text.trim_start_matches('\u{FEFF}').len();
    Parser::new_ext(piece(text, bom..text.len()), crate::options(true)).into_offset_iter().find_map(|(event, range)| match event {
        Event::Start(Tag::FootnoteDefinition(label)) if label.to_lowercase() == wanted => Some(bom + range.start),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_як_у_github() {
        assert_eq!(slug(" Де що лежить? "), "де-що-лежить");
        assert_eq!(slug("`a_b` — c.d"), "a_b--cd");
    }

    #[test]
    fn код_перенесений_у_цитаті_й_екрановане_в_таблиці() {
        let mut text = Text::default();
        text.push_aligned("a b|c", "a\n> b\\|c", 0..8, Style::default());
        assert_eq!(text.shown(), "a b|c");
        assert_eq!(text.src_at(2), Some(4));
        assert_eq!(text.src_at(3), Some(6));
        assert_eq!(text.shown_at(7), Some(4));
        // Парсер дає пробіл на кожен знак `\r\n`.
        let mut text = Text::default();
        text.push_aligned("a  b", "a\r\nb", 0..4, Style::default());
        assert_eq!(text.shown(), "a b");
        assert_eq!(text.src_at(2), Some(3));
    }
}
