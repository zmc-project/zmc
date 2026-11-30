//! Провайдер mdfs (SPEC §21.5b): Markdown-документ як каталог розділів.
//! Розділ — заголовок і текст до наступного заголовка того самого чи
//! вищого рівня; розділ без підрозділів — файл, з підрозділами — каталог.
//! Вміст будь-якого запису — байти документа без змін (MD-4.2).

use std::ops::Range;

use mc_textfile::usertext::UserText as _;

/// Запис документа в поданні панелі: шлях від кореня документа (`03 VFS/02
/// tarfs.md`), каталог чи файл і байти документа, які він займає. Каталог
/// займає весь розділ із підрозділами (MD-5.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdEntry {
    pub path: String,
    pub is_dir: bool,
    pub range: Range<usize>,
}

impl MdEntry {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    pub fn parent(&self) -> &str {
        self.path.rsplit_once('/').map_or("", |(parent, _)| parent)
    }
}

/// Найдовше ім'я запису в байтах, як у ФС (MD-4.4).
const NAME_MAX: usize = 255;

/// Опції розбору — ті самі, що в рендері переглядача (`markdown::parser::
/// PARSE_OPTIONS`, §18.6), плюс front matter YAML, який не заголовок
/// (MD-3.2). Без «розумної» пунктуації: назва розділу — текст заголовка, а
/// не його типографська версія.
fn options() -> pulldown_cmark::Options {
    use pulldown_cmark::Options;
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_OLD_FOOTNOTES
        | Options::ENABLE_GFM
        | Options::ENABLE_SUPERSCRIPT
        | Options::ENABLE_SUBSCRIPT
}

/// Заголовок документа: рівень, початок його рядка і текст без розмітки.
struct Heading {
    level: u8,
    start: usize,
    title: String,
}

/// Заголовки верхнього рівня документа: заголовок у блоці коду, цитаті чи
/// списку — не розділ (MD-3.2).
fn headings(text: &str) -> Vec<Heading> {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut current: Option<Heading> = None;
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if depth == 0
                    && let Tag::Heading { level, .. } = tag
                {
                    let start = text.line_start(text.clip(range.start)).get();
                    current = Some(Heading { level: level as u8, start, title: String::new() });
                }
                depth += 1;
            }
            Event::End(tag) => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && matches!(tag, TagEnd::Heading(_))
                    && let Some(heading) = current.take()
                {
                    out.push(heading);
                }
            }
            Event::Text(part) | Event::Code(part) if current.is_some() => {
                if let Some(heading) = current.as_mut() {
                    heading.title.push_str(&part);
                }
            }
            Event::SoftBreak | Event::HardBreak if current.is_some() => {
                if let Some(heading) = current.as_mut() {
                    heading.title.push(' ');
                }
            }
            _ => {}
        }
    }
    out
}

/// Ім'я запису з номером і назвою (MD-4.3, MD-4.4): `/` у назві — `_`;
/// порожня назва — лише номер; ім'я не довше за `NAME_MAX` байтів, обрізане
/// по межі символу, `.md` лишається.
fn entry_name(number: &str, title: &str, is_dir: bool) -> String {
    let title = title.trim().replace('/', "_");
    let suffix = if is_dir { "" } else { ".md" };
    if title.is_empty() {
        return format!("{number}{suffix}");
    }
    let budget = NAME_MAX - number.len() - 1 - suffix.len();
    // Заголовок — текст людини: обрізається на межі графеми.
    let cut = title.floor_grapheme(title.clip(budget));
    format!("{number} {}{suffix}", title.before(cut).trim_end())
}

fn join(base: &str, name: &str) -> String {
    if base.is_empty() { name.to_string() } else { format!("{base}/{name}") }
}

/// Розділ дерева: заголовок, межі в документі й підрозділи.
struct Node {
    start: usize,
    end: usize,
    title: String,
    children: Vec<usize>,
}

/// Записи документа в порядку документа (MD-4.1): корінь — `00.md` з текстом
/// до першого заголовка, якщо він не порожній, далі розділи.
pub fn index(doc: &[u8]) -> Result<Vec<MdEntry>, std::str::Utf8Error> {
    let text = std::str::from_utf8(doc)?;
    let found = headings(text);
    // Кінець розділу — наступний заголовок того самого чи вищого рівня.
    let mut nodes: Vec<Node> = Vec::with_capacity(found.len());
    for (at, heading) in found.iter().enumerate() {
        let end = found[at + 1..].iter().find(|next| next.level <= heading.level).map_or(text.len(), |next| next.start);
        nodes.push(Node { start: heading.start, end, title: heading.title.clone(), children: Vec::new() });
    }
    // Підрозділ — найближчий глибший заголовок, хоч і через пропущений
    // рівень (MD-3.3).
    let mut roots = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for at in 0..found.len() {
        while stack.last().is_some_and(|&top| found[top].level >= found[at].level) {
            stack.pop();
        }
        match stack.last() {
            Some(&parent) => nodes[parent].children.push(at),
            None => roots.push(at),
        }
        stack.push(at);
    }
    let mut out = Vec::new();
    let first = nodes.first().map_or(text.len(), |node| node.start);
    if !text.before(text.clip(first)).trim().is_empty() {
        out.push(MdEntry { path: "00.md".into(), is_dir: false, range: 0..first });
    }
    emit("", &roots, &nodes, &mut out);
    Ok(out)
}

/// Записи сусідів `children` під `prefix`; глибина — не більша за шість
/// рівнів заголовків, тож рекурсія неглибока.
fn emit(prefix: &str, children: &[usize], nodes: &[Node], out: &mut Vec<MdEntry>) {
    let width = children.len().to_string().len().max(2);
    for (position, &at) in children.iter().enumerate() {
        let node = &nodes[at];
        let number = format!("{:0width$}", position + 1);
        let is_dir = !node.children.is_empty();
        let path = join(prefix, &entry_name(&number, &node.title, is_dir));
        out.push(MdEntry { path: path.clone(), is_dir, range: node.start..node.end });
        if is_dir {
            // Заголовок розділу з текстом до першого підрозділу.
            let own = node.start..nodes[node.children[0]].start;
            out.push(MdEntry { path: join(&path, "00.md"), is_dir: false, range: own });
            emit(&path, &node.children, nodes, out);
        }
    }
}

/// Записи каталогу `dir` документа.
pub fn entries_in<'a>(index: &'a [MdEntry], dir: &str) -> Vec<&'a MdEntry> {
    index.iter().filter(|entry| entry.parent() == dir).collect()
}

pub fn find<'a>(index: &'a [MdEntry], path: &str) -> Option<&'a MdEntry> {
    index.iter().find(|entry| entry.path == path)
}

/// Ім'я розділу поза документом (MD-6.2): без номера; каталог — файлом
/// `.md`. `00.md` і порожній заголовок лишаються як є.
pub fn export_name(name: &str, is_dir: bool) -> String {
    let digits = name.bytes().take_while(u8::is_ascii_digit).count();
    let title = match name.get(digits..).and_then(|rest| rest.strip_prefix(' ')) {
        Some(title) if digits > 0 && !title.is_empty() => title,
        _ => name,
    };
    if is_dir { format!("{title}.md") } else { title.to_string() }
}

/// Документ без розділів `cut` (MD-7.1): решта байт у байт. Розділи, що
/// перекриваються (каталог і його підрозділ), вирізаються один раз.
pub fn cut(doc: &[u8], ranges: &[Range<usize>]) -> Vec<u8> {
    let mut ranges: Vec<Range<usize>> = ranges.to_vec();
    ranges.sort_by_key(|range| range.start);
    let mut out = Vec::with_capacity(doc.len());
    let mut at = 0usize;
    for range in ranges {
        if range.start > at {
            out.extend_from_slice(&doc[at..range.start]);
        }
        at = at.max(range.end);
    }
    out.extend_from_slice(&doc[at.min(doc.len())..]);
    out
}

/// Документ, у якому розділ `range` замінено на `text` (MD-8.1). Текст без
/// фінального переводу рядка отримує його, щоб наступний заголовок не
/// приліпився до останнього рядка (MD-8.2).
pub fn replace(doc: &[u8], range: Range<usize>, text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(doc.len() + text.len() + 1);
    out.extend_from_slice(&doc[..range.start]);
    out.extend_from_slice(text);
    if !text.is_empty() && !text.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(&doc[range.end..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(doc: &str) -> Vec<String> {
        index(doc.as_bytes())
            .unwrap()
            .into_iter()
            .map(|entry| if entry.is_dir { format!("{}/", entry.path) } else { entry.path })
            .collect()
    }

    fn bytes<'a>(doc: &'a str, path: &str) -> &'a str {
        let index = index(doc.as_bytes()).unwrap();
        let entry = find(&index, path).unwrap();
        doc.part(doc.clip_range(entry.range.clone()))
    }

    const DOC: &str = "intro\n\n# One\ntext one\n\n## A\na\n\n## B\nb\n\n# Two\n```\n# not a heading\n```\n";

    #[test]
    fn розділи_в_порядку_документа() {
        assert_eq!(
            names(DOC),
            ["00.md", "01 One/", "01 One/00.md", "01 One/01 A.md", "01 One/02 B.md", "02 Two.md"]
        );
        assert_eq!(bytes(DOC, "00.md"), "intro\n\n");
        assert_eq!(bytes(DOC, "01 One"), "# One\ntext one\n\n## A\na\n\n## B\nb\n\n");
        assert_eq!(bytes(DOC, "01 One/00.md"), "# One\ntext one\n\n");
        assert_eq!(bytes(DOC, "01 One/02 B.md"), "## B\nb\n\n");
        assert_eq!(bytes(DOC, "02 Two.md"), "# Two\n```\n# not a heading\n```\n");
    }

    #[test]
    fn порожній_вступ_не_розділ_а_setext_і_пропущений_рівень_розділи() {
        let doc = "\n  \nTitle\n=====\n### Deep\nx\n\nSub\n---\ny\n";
        assert_eq!(names(doc), ["01 Title/", "01 Title/00.md", "01 Title/01 Deep.md", "01 Title/02 Sub.md"]);
        assert_eq!(bytes(doc, "01 Title/01 Deep.md"), "### Deep\nx\n\n");
    }

    #[test]
    fn цитата_список_і_front_matter_не_заголовки() {
        let doc = "---\ntitle: x\n---\n> # quoted\n- # listed\n\n# Real\n";
        assert_eq!(names(doc), ["00.md", "01 Real.md"]);
        assert_eq!(bytes(doc, "00.md"), "---\ntitle: x\n---\n> # quoted\n- # listed\n\n");
    }

    #[test]
    fn назва_без_розмітки_номер_ширини_сусідів() {
        let mut doc = String::from("# **Bold** `code` [link](http://x) a/b\n");
        for n in 0..10 {
            doc.push_str(&format!("## S{n}\n"));
        }
        doc.push_str("# \n");
        let all = names(&doc);
        assert_eq!(all[0], "01 Bold code link a_b/");
        assert_eq!(all[2], "01 Bold code link a_b/01 S0.md");
        assert_eq!(all[11], "01 Bold code link a_b/10 S9.md");
        assert_eq!(all[12], "02.md");
        // Однакові заголовки розводить номер.
        assert_eq!(names("# A\n# A\n"), ["01 A.md", "02 A.md"]);
    }

    #[test]
    fn довга_назва_обрізається_по_символу() {
        let doc = format!("# {}\n", "я".repeat(200));
        let name = names(&doc).remove(0);
        assert!(name.len() <= NAME_MAX && name.ends_with(".md"), "{}", name.len());
    }

    #[test]
    fn ім_я_поза_документом() {
        assert_eq!(export_name("03 VFS", true), "VFS.md");
        assert_eq!(export_name("02 tarfs.md", false), "tarfs.md");
        assert_eq!(export_name("00.md", false), "00.md");
        assert_eq!(export_name("03", true), "03.md");
        assert_eq!(export_name("03.md", false), "03.md");
    }

    #[test]
    fn вирізання_і_заміна_байт_у_байт() {
        let index = index(DOC.as_bytes()).unwrap();
        let a = find(&index, "01 One/01 A.md").unwrap().range.clone();
        let one = find(&index, "01 One").unwrap().range.clone();
        let rest = cut(DOC.as_bytes(), &[a.clone(), one.clone()]);
        assert_eq!(String::from_utf8(rest).unwrap(), "intro\n\n# Two\n```\n# not a heading\n```\n");
        let own = find(&index, "01 One/00.md").unwrap().range.clone();
        let rest = String::from_utf8(cut(DOC.as_bytes(), &[own])).unwrap();
        assert_eq!(rest, "intro\n\n## A\na\n\n## B\nb\n\n# Two\n```\n# not a heading\n```\n");
        let edited = String::from_utf8(replace(DOC.as_bytes(), a, b"## A\nnew")).unwrap();
        assert!(edited.contains("## A\nnew\n## B\n"), "{edited}");
    }
}
