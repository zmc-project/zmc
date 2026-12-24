//! Де в документі частини, які розбираються окремо (MR-2.3, MR-4.1): один
//! прохід рядками, без розбору розмітки. Рахує Opsbox: увесь текст — у нього.

use std::hash::Hasher as _;

/// Початок частини: рядок файла (з нуля) і байт.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    pub line: u64,
    pub offset: u64,
}

/// Документ очима Opsbox: частини, визначення посилань і версія тексту.
#[derive(Clone, Debug)]
pub struct Outline {
    /// Початки частин підряд; перший — початок файла.
    starts: Vec<Start>,
    size: u64,
    lines: u64,
    /// Рядки `[мітка]: адреса`: діють на весь документ (MR-4.2).
    definitions: String,
    version: u64,
}

/// Місце, навколо якого потрібні частини (MR-4.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum At {
    /// Рядок з нуля; за кінцем — останній.
    Line(u64),
    /// Байт файла.
    Offset(u64),
    /// Заголовок за slug.
    Heading(String),
    /// Текст виноски за міткою.
    Footnote(String),
}

/// Частини навколо місця — одного тексту.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parts {
    pub version: u64,
    pub size: u64,
    pub lines: u64,
    /// Рядок місця.
    pub line: u64,
    /// Перший рядок і перший байт першої частини.
    pub first_line: u64,
    pub offset: u64,
    pub text: Vec<String>,
    /// Порожнє, коли той, хто питає, цю версію вже має.
    pub definitions: String,
}

/// Відповідь на «дай частини навколо».
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Parts(Parts),
    /// Такого заголовка чи виноски нема.
    NoSuchPlace,
    /// Не рендериться: текст не в UTF-8 чи частина довша за `LIMIT`.
    Plain,
}

/// Найдовша частина, байтів: справжні документи мають до сотні кілобайтів, а
/// файл без порожніх рядків на багато мегабайтів — не документ, і розклад
/// одного такого абзацу зупинив би вікно.
const LIMIT: u64 = 1 << 20;

/// Усередині чого стоїть рядок.
enum Inside {
    Nothing,
    /// Код в огорожі; `quoted` — огорожа в цитаті й кінчається разом із нею.
    Fence { byte: u8, len: usize, quoted: bool },
    /// `<pre>`, `<script>`, `<style>`, `<textarea>`.
    Raw,
    Comment,
    /// Front matter `+++`.
    Front,
}

const RAW_TAGS: [&[u8]; 4] = [b"pre", b"script", b"style", b"textarea"];

/// Прохід рядками: текст іде шматками будь-якої довжини.
pub struct Scan {
    outline: Outline,
    inside: Inside,
    /// Початок рядка, якого шматок не закінчив.
    rest: Vec<u8>,
    /// Доки в `rest` переносу рядка вже шукали.
    searched: usize,
    line: Start,
    /// Попередній рядок порожній (чи його нема).
    after_blank: bool,
    /// Після попереднього рядка може стояти визначення посилання.
    definition_fits: bool,
    /// Попередній рядок — `[мітка]:`, адреса якої на цьому.
    address_next: bool,
    utf8: bool,
    hasher: std::hash::DefaultHasher,
}

impl Default for Scan {
    fn default() -> Self {
        Self {
            outline: Outline { starts: vec![Start { line: 0, offset: 0 }], size: 0, lines: 0, definitions: String::new(), version: 0 },
            inside: Inside::Nothing,
            rest: Vec::new(),
            searched: 0,
            line: Start { line: 0, offset: 0 },
            after_blank: true,
            definition_fits: true,
            address_next: false,
            utf8: true,
            hasher: Default::default(),
        }
    }
}

impl Scan {
    pub fn feed(&mut self, chunk: &[u8]) {
        self.hasher.write(chunk);
        self.outline.size += chunk.len() as u64;
        self.rest.extend_from_slice(chunk);
        let rest = std::mem::take(&mut self.rest);
        let mut from = 0;
        let mut at = self.searched;
        while at < rest.len() {
            let end = match rest[at] {
                b'\n' => at + 1,
                // `\r` у кінці шматка: перенос чи половина `\r\n` — скаже
                // наступний.
                b'\r' if at + 1 == rest.len() => break,
                b'\r' if rest[at + 1] == b'\n' => at + 2,
                b'\r' => at + 1,
                _ => {
                    at += 1;
                    continue;
                }
            };
            self.line(&rest[from..at]);
            self.line = Start { line: self.line.line + 1, offset: self.line.offset + (end - from) as u64 };
            from = end;
            at = end;
        }
        self.searched = at - from;
        self.rest = rest[from..].to_vec();
    }

    /// Текст скінчився; `None` — він не в UTF-8.
    pub fn finish(mut self) -> Option<Outline> {
        let mut last = std::mem::take(&mut self.rest);
        if last.last() == Some(&b'\r') {
            last.pop();
            self.line(&last);
            self.line.line += 1;
            last.clear();
        }
        self.line(&last);
        self.outline.lines = self.line.line + 1;
        self.outline.version = self.hasher.finish();
        self.utf8.then_some(self.outline)
    }

    /// Рядок без переносу.
    fn line(&mut self, line: &[u8]) {
        let line = if self.line.line == 0 { line.strip_prefix("\u{FEFF}".as_bytes()).unwrap_or(line) } else { line };
        // Перенос рядка не буває всередині знака UTF-8, тож рядки
        // перевіряються окремо.
        self.utf8 &= std::str::from_utf8(line).is_ok();
        let blank = line.iter().all(|b| matches!(b, b' ' | b'\t'));
        if let Inside::Fence { quoted: true, .. } = self.inside
            && !line.trim_ascii_start().starts_with(b">")
        {
            self.inside = Inside::Nothing;
        }
        match self.inside {
            Inside::Nothing => {
                if self.after_blank && !blank && !matches!(line[0], b' ' | b'\t') && !list_marker(line) && self.line.line > 0 {
                    self.outline.starts.push(self.line);
                }
                let label = self.definition_fits.then(|| after_label(line)).flatten();
                let definition = label.is_some() || self.address_next && !blank;
                if definition {
                    self.outline.definitions.push_str(&String::from_utf8_lossy(line));
                    self.outline.definitions.push('\n');
                }
                self.address_next = label.is_some_and(|address| address.trim_ascii().is_empty());
                // Порожній пункт списку абзацом не продовжується.
                let empty_item = list_marker_len(line).is_some_and(|len| line[len..].trim_ascii().is_empty());
                self.definition_fits = blank || definition || empty_item || line.starts_with(b"#") || is_whole_html(line);
                self.inside = self.opens(line);
            }
            Inside::Fence { byte, len, .. } => {
                let mark = line.trim_ascii_start();
                let mark = if mark.starts_with(b">") { mark.trim_ascii_start_matches_quote() } else { mark };
                let count = mark.iter().take_while(|b| **b == byte).count();
                if count >= len && mark[count..].trim_ascii().is_empty() {
                    self.close();
                }
            }
            Inside::Raw => {
                if closes_raw(line) {
                    self.close();
                }
            }
            Inside::Comment => {
                if contains(line, b"-->") {
                    self.close();
                }
            }
            Inside::Front => {
                if line.trim_ascii_end() == b"+++" {
                    self.close();
                }
            }
        }
        self.after_blank = blank;
    }

    fn close(&mut self) {
        self.inside = Inside::Nothing;
        self.definition_fits = true;
    }

    /// Що відкриває рядок.
    fn opens(&self, line: &[u8]) -> Inside {
        if self.line.line == 0 && line.trim_ascii_end() == b"+++" {
            return Inside::Front;
        }
        let indent = line.iter().take_while(|b| **b == b' ').count();
        if indent <= 3
            && let Some(html) = line[indent..].strip_prefix(b"<")
        {
            if html.starts_with(b"!--") {
                return if is_whole_html(line) { Inside::Nothing } else { Inside::Comment };
            }
            if opens_raw(html) {
                return if is_whole_html(line) { Inside::Nothing } else { Inside::Raw };
            }
        }
        // Огорожа — після будь-якого відступу, маркерів цитати й списку.
        let (mut mark, mut quoted) = (line, false);
        loop {
            let text = mark.trim_ascii_start_matches_quote();
            quoted |= mark[..mark.len() - text.len()].contains(&b'>');
            let Some(marker) = list_marker_len(text).filter(|len| text.len() > *len) else {
                mark = text;
                break;
            };
            mark = &text[marker..];
        }
        let byte = match mark.first() {
            Some(byte @ (b'`' | b'~')) => *byte,
            _ => return Inside::Nothing,
        };
        let len = mark.iter().take_while(|b| **b == byte).count();
        if len < 3 || byte == b'`' && mark[len..].contains(&b'`') {
            return Inside::Nothing;
        }
        Inside::Fence { byte, len, quoted }
    }
}

/// Рядок без відступів і маркерів цитати спереду.
trait Quoted {
    fn trim_ascii_start_matches_quote(&self) -> &[u8];
}

impl Quoted for [u8] {
    fn trim_ascii_start_matches_quote(&self) -> &[u8] {
        let skip = self.iter().take_while(|b| matches!(b, b' ' | b'\t' | b'>')).count();
        &self[skip..]
    }
}

/// Довжина маркера списку (`-`, `*`, `+`, `12.`, `3)`), за яким пропуск чи
/// кінець рядка.
fn list_marker_len(line: &[u8]) -> Option<usize> {
    let len = match line.first()? {
        b'-' | b'*' | b'+' => 1,
        b'0'..=b'9' => {
            let digits = line.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 9 || !matches!(line.get(digits), Some(b'.' | b')')) {
                return None;
            }
            digits + 1
        }
        _ => return None,
    };
    line.get(len).is_none_or(|b| matches!(b, b' ' | b'\t')).then_some(len)
}

fn list_marker(line: &[u8]) -> bool {
    list_marker_len(line).is_some()
}

/// Що стоїть після `[мітка]:` (MR-4.2); виноска `[^мітка]:` — не визначення.
fn after_label(line: &[u8]) -> Option<&[u8]> {
    let indent = line.iter().take_while(|b| **b == b' ').count();
    let label = line[indent..].strip_prefix(b"[").filter(|label| indent <= 3 && label.first() != Some(&b'^'))?;
    let end = label.iter().position(|b| *b == b']').filter(|end| *end > 0)?;
    label[end + 1..].strip_prefix(b":")
}

fn contains(line: &[u8], what: &[u8]) -> bool {
    line.windows(what.len()).any(|at| at == what)
}

/// `<pre`, `<script`… — назва тега після `<`.
fn opens_raw(html: &[u8]) -> bool {
    RAW_TAGS.iter().any(|tag| html.get(..tag.len()).is_some_and(|name| name.eq_ignore_ascii_case(tag)) && html.get(tag.len()).is_none_or(|b| *b == b'>' || b.is_ascii_whitespace()))
}

/// Коментар чи сирий HTML, закритий у тому самому рядку.
fn is_whole_html(line: &[u8]) -> bool {
    let indent = line.iter().take_while(|b| **b == b' ').count();
    line[indent..].strip_prefix(b"<").filter(|_| indent <= 3).is_some_and(|html| if html.starts_with(b"!--") { contains(html, b"-->") } else { opens_raw(html) && closes_raw(line) })
}

fn closes_raw(line: &[u8]) -> bool {
    line.iter().enumerate().filter(|(_, b)| **b == b'<').any(|(at, _)| {
        let Some(name) = line[at + 1..].strip_prefix(b"/") else { return false };
        RAW_TAGS.iter().any(|tag| name.get(..tag.len()).is_some_and(|name| name.eq_ignore_ascii_case(tag)) && name.get(tag.len()) == Some(&b'>'))
    })
}

/// Скільки переносів рядка в тексті (FO-3.3).
pub(crate) fn breaks(text: &[u8]) -> u64 {
    text.iter().enumerate().filter(|(at, b)| **b == b'\n' || **b == b'\r' && text.get(at + 1) != Some(&b'\n')).count() as u64
}

impl Outline {
    /// Увесь текст одним шматком; `None` — не UTF-8.
    pub fn of(text: &[u8]) -> Option<Self> {
        let mut scan = Scan::default();
        scan.feed(text);
        scan.finish()
    }

    pub fn starts(&self) -> &[Start] {
        &self.starts
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn lines(&self) -> u64 {
        self.lines
    }

    /// Кінець частини `index` — байт.
    fn end(&self, index: usize) -> u64 {
        self.starts.get(index + 1).map_or(self.size, |next| next.offset)
    }

    /// Частини навколо `at` (MR-4.4): та, де лежить місце, і сусідні, поки з
    /// кожного боку не набереться `before` і `after` байтів. `read` читає
    /// байти тексту `[від, до)`; `known` — версія, яку вже має той, хто питає.
    pub fn parts<E>(&self, mut read: impl FnMut(u64, u64) -> Result<Vec<u8>, E>, at: &At, before: u64, after: u64, known: u64) -> Result<Answer, E> {
        if (0..self.starts.len()).any(|index| self.end(index) - self.starts[index].offset > LIMIT) {
            return Ok(Answer::Plain);
        }
        let at = match at {
            At::Heading(_) | At::Footnote(_) => {
                let Ok(text) = String::from_utf8(read(0, self.size)?) else { return Ok(Answer::Plain) };
                let found = match at {
                    At::Heading(slug) => crate::text::heading_offset(&text, slug),
                    At::Footnote(label) => crate::text::footnote_offset(&text, label),
                    At::Line(_) | At::Offset(_) => None,
                };
                let Some(offset) = found else { return Ok(Answer::NoSuchPlace) };
                At::Offset(offset as u64)
            }
            at => at.clone(),
        };
        let index = match at {
            At::Line(line) => self.starts.partition_point(|start| start.line <= line),
            At::Offset(offset) => self.starts.partition_point(|start| start.offset <= offset),
            At::Heading(_) | At::Footnote(_) => 1,
        }
        .saturating_sub(1);
        let (mut first, mut last) = (index, index);
        while first > 0 && self.starts[index].offset - self.starts[first].offset < before {
            first -= 1;
        }
        while last + 1 < self.starts.len() && self.end(last) - self.end(index) < after {
            last += 1;
        }
        let start = self.starts[first];
        let bytes = read(start.offset, self.end(last))?;
        let mut text = Vec::with_capacity(last - first + 1);
        for part in first..=last {
            let range = (self.starts[part].offset - start.offset) as usize..(self.end(part) - start.offset) as usize;
            let Some(part) = bytes.get(range).and_then(|bytes| std::str::from_utf8(bytes).ok()) else { return Ok(Answer::Plain) };
            text.push(part.to_string());
        }
        let line = match at {
            At::Line(line) => line.min(self.lines.saturating_sub(1)),
            At::Offset(offset) => {
                let upto = (offset.min(self.size) - start.offset) as usize;
                let passed = &bytes[..upto.min(bytes.len())];
                // `\r` перед місцем і `\n` на ньому — один перенос, ще не
                // пройдений.
                let half = passed.last() == Some(&b'\r') && bytes.get(upto) == Some(&b'\n');
                start.line + breaks(passed) - u64::from(half)
            }
            At::Heading(_) | At::Footnote(_) => start.line,
        };
        Ok(Answer::Parts(Parts {
            version: self.version,
            size: self.size,
            lines: self.lines,
            line,
            first_line: start.line,
            offset: start.offset,
            text,
            definitions: if known == self.version { String::new() } else { self.definitions.clone() },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn starts(text: &str) -> Vec<u64> {
        Outline::of(text.as_bytes()).unwrap().starts.iter().map(|start| start.line).collect()
    }

    #[test]
    fn опорний_рядок_після_порожнього_біля_лівого_краю() {
        assert_eq!(starts("a\nb\n\nc\n\n  d\n\n- e\n\n1. f\n\n# g\n"), [0, 3, 11]);
        assert_eq!(starts(""), [0]);
        assert_eq!(starts("\n\na\n"), [0, 2]);
        assert_eq!(starts("a\r\n\r\nb\r\rc"), [0, 2, 4]);
    }

    #[test]
    fn усередині_коду_опорних_рядків_нема() {
        assert_eq!(starts("```\na\n\nb\n```\n\nc\n"), [0, 6]);
        assert_eq!(starts("- x\n  ~~~~ rust\na\n\nb\n~~~\n\nc\n  ~~~~\n\nd\n"), [0, 10]);
        // Коротша, інша чи з текстом огорожа коду не закриває.
        assert_eq!(starts("````\n```\n\na\n~~~~\n\nb\n```` x\n\nc\n````\n\nd\n"), [0, 12]);
        // `` ` `` у рядку огорожі — код у рядку, а не огорожа.
        assert_eq!(starts("``` a ``` b\n\nc\n"), [0, 2]);
        // Незакрита огорожа цитати кінчається разом із цитатою.
        assert_eq!(starts("> ```\n> a\n\nb\n\nc\n"), [0, 3, 5]);
        assert_eq!(starts("> ```\n> a\n>\n> b\n> ```\n\nc\n"), [0, 6]);
    }

    #[test]
    fn усередині_html_коментаря_й_front_matter_опорних_рядків_нема() {
        assert_eq!(starts("<pre>\na\n\nb\n</pre>\n\nc\n"), [0, 6]);
        assert_eq!(starts("<PRE class=x>\na\n\nb</PRE>\n\nc\n"), [0, 5]);
        assert_eq!(starts("<!-- a\n\nb -->\n\nc\n"), [0, 4]);
        assert_eq!(starts("<!-- a -->\n\nc\n"), [0, 2]);
        assert_eq!(starts("<preface>\n\nc\n"), [0, 2]);
        assert_eq!(starts("+++\na\n\nb\n+++\n\nc\n"), [0, 6]);
        assert_eq!(starts("x\n\n+++\n\nb\n"), [0, 2, 4]);
    }

    #[test]
    fn визначення_посилань() {
        let doc = "[a]: /1\n[B c]: <2> \"t\"\ntext\n[no]: /x\n\n[^n]: note\n\n# h\n [d]: /4\n```\n\n[code]: /x\n```\n[e]: /5\n<!-- x -->\n[f]: /6\n[g]:\n  /7\n-\n[i]: /8\n[j]:\n\nk\n";
        assert_eq!(Outline::of(doc.as_bytes()).unwrap().definitions, "[a]: /1\n[B c]: <2> \"t\"\n [d]: /4\n[e]: /5\n[f]: /6\n[g]:\n  /7\n[i]: /8\n[j]:\n");
    }

    #[test]
    fn прохід_не_залежить_від_шматків() {
        let doc = "a\r\n\r\nб\r\r```\nx\n\ny\n```\n\nкінець\r";
        let whole = Outline::of(doc.as_bytes()).unwrap();
        for size in 1..9 {
            let mut scan = Scan::default();
            for chunk in doc.as_bytes().chunks(size) {
                scan.feed(chunk);
            }
            let outline = scan.finish().unwrap();
            assert_eq!((outline.starts, outline.lines, outline.version), (whole.starts.clone(), whole.lines, whole.version), "{size}");
        }
        assert_eq!(whole.lines, breaks(doc.as_bytes()) + 1);
        assert!(Outline::of(b"a\n\xff\n").is_none());
    }

    fn ask(doc: &str, at: At, before: u64, after: u64) -> Parts {
        let read = |from: u64, to: u64| Ok::<_, ()>(doc.as_bytes()[from as usize..to as usize].to_vec());
        match Outline::of(doc.as_bytes()).unwrap().parts(read, &at, before, after, 0) {
            Ok(Answer::Parts(parts)) => parts,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn частини_навколо_місця() {
        let doc = "one\n\ntwo\nmore\n\nthree\n\nfour";
        let parts = ask(doc, At::Line(3), 0, 0);
        assert_eq!((parts.line, parts.first_line, parts.offset, parts.lines), (3, 2, 5, 8));
        assert_eq!(parts.text, ["two\nmore\n\n"]);
        assert_eq!(ask(doc, At::Line(3), 1, 1).text, ["one\n\n", "two\nmore\n\n", "three\n\n"]);
        assert_eq!(ask(doc, At::Line(99), 0, 99).text, ["four"]);
        assert_eq!(ask(doc, At::Line(99), 0, 0).line, 7);
        // Байт посеред рядка — його рядок; за кінцем — останній.
        assert_eq!(ask(doc, At::Offset(10), 0, 0).line, 3);
        assert_eq!(ask(doc, At::Offset(8), 0, 0).line, 2);
        assert_eq!(ask(doc, At::Offset(999), 0, 0).line, 7);
        assert_eq!(ask("a\r\nb", At::Offset(2), 0, 0).line, 0);
        assert_eq!(ask("a\r\nb", At::Offset(3), 0, 0).line, 1);
    }

    #[test]
    fn заголовок_і_виноска() {
        let doc = "# A b\n\nx[^1]\n\n## A b\n\n```\n# A b\n```\n\nq\n\n[^1]: note\n";
        assert_eq!(ask(doc, At::Heading("a-b-1".into()), 0, 0).line, 4);
        assert_eq!(ask(doc, At::Footnote("1".into()), 0, 0).line, 12);
        let read = |from: u64, to: u64| Ok::<_, ()>(doc.as_bytes()[from as usize..to as usize].to_vec());
        assert_eq!(Outline::of(doc.as_bytes()).unwrap().parts(read, &At::Heading("a-b-2".into()), 0, 0, 0), Ok(Answer::NoSuchPlace));
    }
}
