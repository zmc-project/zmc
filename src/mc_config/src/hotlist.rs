//! Hotlist каталогів (F-2.12) у форматі файлу `hotlist` MC (`hotlist.c`):
//!
//! ```text
//! GROUP "Проєкти"
//!   ENTRY "zmc" URL "/home/u/dev/zmc"
//! ENDGROUP
//! ENTRY "tmp" URL "/tmp"
//! #коментар
//! ```
//!
//! Ключові слова — без огляду на регістр і скорочені до будь-якого префікса
//! (`hot_next_token` порівнює `strncmp` на довжину токена). Рядки в лапках,
//! `\` екранує наступний знак. Файл лежить поруч із конфігом.

use std::path::{Path, PathBuf};

/// Вузол дерева (`struct hotlist` без службового `..`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Group { label: String, children: Vec<Node> },
    Entry { label: String, directory: String },
    /// Рядок `#…` зберігається як є, у списку не видно.
    Comment(String),
}

impl Node {
    pub fn label(&self) -> &str {
        match self {
            Node::Group { label, .. } | Node::Entry { label, .. } => label,
            Node::Comment(text) => text,
        }
    }
}

/// Ознака вузла для операцій: група — назвою, запис — назвою й каталогом.
/// Номер для цього не годиться: інша сесія могла змінити порядок
/// (SPEC pult-opsbox P-12.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ident {
    Group(String),
    Entry(String, String),
    Comment(String),
}

impl Node {
    pub fn ident(&self) -> Ident {
        match self {
            Node::Group { label, .. } => Ident::Group(label.clone()),
            Node::Entry { label, directory } => Ident::Entry(label.clone(), directory.clone()),
            Node::Comment(text) => Ident::Comment(text.clone()),
        }
    }
}

/// Вузол групи для операції: ознака й порядковий номер серед однойменних
/// у тій самій групі — щоб із кількох однакових записів зачепити вибраний.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    pub ident: Ident,
    pub nth: usize,
}

impl From<Ident> for Mark {
    fn from(ident: Ident) -> Self {
        Self { ident, nth: 0 }
    }
}

/// Позначка вузла `index` групи `children`.
pub fn mark_of(children: &[Node], index: usize) -> Option<Mark> {
    let ident = children.get(index)?.ident();
    let nth = children[..index].iter().filter(|node| node.ident() == ident).count();
    Some(Mark { ident, nth })
}

/// Де вузол `mark`: `nth`-й з однойменних, а якщо інша сесія лишила їх
/// менше, — перший.
fn find(children: &[Node], mark: &Mark) -> Option<usize> {
    let mut same = children.iter().enumerate().filter(|(_, node)| node.ident() == mark.ident).map(|(i, _)| i);
    let first = same.next()?;
    Some(if mark.nth == 0 { first } else { same.nth(mark.nth - 1).unwrap_or(first) })
}

/// Місце в групі для нового чи переміщеного вузла.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Anchor {
    Start,
    End,
    Before(Mark),
    After(Mark),
}

/// Одна зміна hotlist, яку можна накласти на будь-яку його версію. Групи —
/// шляхом їхніх назв від кореня.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Insert { group: Vec<String>, at: Anchor, node: Node },
    Remove { group: Vec<String>, target: Mark },
    Move { from: Vec<String>, target: Mark, to: Vec<String>, at: Anchor },
}

/// Назви груп за шляхом індексів.
pub fn labels_of(nodes: &[Node], path: &[usize]) -> Vec<String> {
    let mut labels = Vec::new();
    let mut nodes = nodes;
    for &i in path {
        match nodes.get(i) {
            Some(Node::Group { label, children }) => {
                labels.push(label.clone());
                nodes = children;
            }
            _ => break,
        }
    }
    labels
}

/// Шлях індексів групи за назвами; групи вже нема — `None`.
pub fn path_of_labels(nodes: &[Node], labels: &[String]) -> Option<Vec<usize>> {
    let mut path = Vec::new();
    let mut nodes = nodes;
    for label in labels {
        let at = nodes.iter().position(|n| matches!(n, Node::Group { label: l, .. } if l == label))?;
        path.push(at);
        match &nodes[at] {
            Node::Group { children, .. } => nodes = children,
            _ => return None,
        }
    }
    Some(path)
}

fn group_by_labels<'a>(nodes: &'a mut Vec<Node>, labels: &[String]) -> Option<&'a mut Vec<Node>> {
    let mut nodes = nodes;
    for label in labels {
        let at = nodes.iter().position(|n| matches!(n, Node::Group { label: l, .. } if l == label))?;
        match &mut nodes[at] {
            Node::Group { children, .. } => nodes = children,
            _ => return None,
        }
    }
    Some(nodes)
}

/// Індекс для вставки в `children` за якорем.
fn anchor_index(children: &[Node], at: &Anchor) -> usize {
    match at {
        Anchor::Start => 0,
        Anchor::End => children.len(),
        Anchor::Before(mark) => find(children, mark).unwrap_or(children.len()),
        Anchor::After(mark) => find(children, mark).map_or(children.len(), |i| i + 1),
    }
}

fn insert_at(children: &mut Vec<Node>, at: &Anchor, node: Node) {
    let index = anchor_index(children, at);
    children.insert(index, node);
}

/// Накладає зміну; `false` — у цій версії hotlist застосувати її ні до чого
/// (групу чи вузол уже прибрали).
pub fn apply(nodes: &mut Vec<Node>, op: &Op) -> bool {
    match op {
        Op::Insert { group, at, node } => match group_by_labels(nodes, group) {
            Some(children) => {
                insert_at(children, at, node.clone());
                true
            }
            None => false,
        },
        Op::Remove { group, target } => {
            let Some(children) = group_by_labels(nodes, group) else {
                return false;
            };
            match find(children, target) {
                Some(i) => {
                    children.remove(i);
                    true
                }
                None => false,
            }
        }
        Op::Move { from, target, to, at } => {
            // Групу не кладемо в саму себе.
            if let Ident::Group(label) = &target.ident {
                let mut own = from.clone();
                own.push(label.clone());
                if to.starts_with(&own) {
                    return false;
                }
            }
            let Some(children) = group_by_labels(nodes, from) else {
                return false;
            };
            let Some(i) = find(children, target) else {
                return false;
            };
            // У тій самій групі якір читається до того, як вузол вийде зі
            // списку: інакше якір «перед собою» чи «після себе» вже не
            // знайшовся б, а номер однойменного зсунувся б.
            if from == to {
                let anchored = matches!(at, Anchor::Before(mark) | Anchor::After(mark) if find(children, mark) == Some(i));
                if anchored {
                    return true;
                }
                let index = anchor_index(children, at);
                let node = children.remove(i);
                children.insert(if i < index { index - 1 } else { index }, node);
                return true;
            }
            let node = children.remove(i);
            match group_by_labels(nodes, to) {
                Some(dest) => {
                    insert_at(dest, at, node);
                    true
                }
                None => {
                    // Цілі вже нема — вузол лишається, де був.
                    if let Some(children) = group_by_labels(nodes, from) {
                        children.insert(i.min(children.len()), node);
                    }
                    false
                }
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Token {
    Group,
    Entry,
    EndGroup,
    Url,
    String(String),
    Comment(String),
    Eol,
    Eof,
    Unknown,
}

struct Lexer<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
}

impl Lexer<'_> {
    /// `hot_next_token` (`hotlist.c:1233`).
    fn next(&mut self) -> Token {
        loop {
            // `hot_skip_blanks`: пропуски, але не кінець рядка.
            while self
                .chars
                .peek()
                .is_some_and(|c| *c != '\n' && c.is_ascii_whitespace())
            {
                self.chars.next();
            }
            let Some(c) = self.chars.next() else {
                return Token::Eof;
            };
            match c {
                '\n' => return Token::Eol,
                '#' => {
                    let mut text = String::new();
                    for c in self.chars.by_ref() {
                        if c == '\n' {
                            break;
                        }
                        text.push(c);
                    }
                    return Token::Comment(text);
                }
                '"' => {
                    let mut text = String::new();
                    loop {
                        match self.chars.next() {
                            None => return Token::Eof,
                            Some('"') => return Token::String(text),
                            Some('\\') => match self.chars.next() {
                                None => return Token::Eof,
                                Some(c) => text.push(if c == '\n' { ' ' } else { c }),
                            },
                            Some(c) => text.push(if c == '\n' { ' ' } else { c }),
                        }
                    }
                }
                '\\' if self.chars.peek() == Some(&'\n') => {
                    self.chars.next();
                    continue;
                }
                c => {
                    let mut word = c.to_ascii_uppercase().to_string();
                    while let Some(&c) = self.chars.peek() {
                        if !(c.is_ascii_alphanumeric() || !c.is_ascii()) {
                            break;
                        }
                        word.push(c.to_ascii_uppercase());
                        self.chars.next();
                    }
                    let prefix_of = |keyword: &str| keyword.starts_with(&word);
                    return if prefix_of("GROUP") {
                        Token::Group
                    } else if prefix_of("ENTRY") {
                        Token::Entry
                    } else if prefix_of("ENDGROUP") {
                        Token::EndGroup
                    } else if prefix_of("URL") {
                        Token::Url
                    } else {
                        Token::Unknown
                    };
                }
            }
        }
    }

    fn skip_to_eol(&mut self) {
        loop {
            match self.next() {
                Token::Eol | Token::Eof => return,
                _ => {}
            }
        }
    }
}

/// Розбирає файл. Друге значення — чи була помилка розбору: тоді MC
/// позначає список лише для читання й не перезаписує файл.
pub fn parse(text: &str) -> (Vec<Node>, bool) {
    let mut lexer = Lexer {
        chars: text.chars().peekable(),
    };
    let mut error = false;
    let nodes = parse_group(&mut lexer, &mut error, true);
    (nodes, error)
}

/// `hot_load_file` / `hot_load_group`.
fn parse_group(lexer: &mut Lexer, error: &mut bool, top: bool) -> Vec<Node> {
    let mut nodes = Vec::new();
    loop {
        match lexer.next() {
            Token::Group => match lexer.next() {
                Token::String(label) => {
                    lexer.skip_to_eol();
                    let children = parse_group(lexer, error, false);
                    nodes.push(Node::Group { label, children });
                }
                other => {
                    *error = true;
                    if !matches!(other, Token::Eol | Token::Eof) {
                        lexer.skip_to_eol();
                    }
                }
            },
            Token::Entry => {
                let label = lexer.next();
                let url = lexer.next();
                let directory = lexer.next();
                match (label, url, directory) {
                    (Token::String(label), Token::Url, Token::String(directory)) => {
                        lexer.skip_to_eol();
                        // `~` лишається як є: його розгортає вікно домівкою
                        // хоста табору, де панель і перейде (archReview261011
                        // §9.2), а не домівкою машини, що читає файл.
                        nodes.push(Node::Entry { label, directory });
                    }
                    (.., last) => {
                        *error = true;
                        if !matches!(last, Token::Eol | Token::Eof) {
                            lexer.skip_to_eol();
                        }
                    }
                }
            }
            Token::EndGroup if !top => {
                lexer.skip_to_eol();
                return nodes;
            }
            Token::Comment(text) => nodes.push(Node::Comment(text)),
            Token::Eol => {}
            Token::Eof => {
                // Незакрита група — помилка файлу.
                if !top {
                    *error = true;
                }
                return nodes;
            }
            _ => {
                *error = true;
                lexer.skip_to_eol();
            }
        }
    }
}

/// `hot_save_group`: відступ по два пропуски на рівень, `"` і `\` екрановані.
pub fn to_text(nodes: &[Node]) -> String {
    let mut out = String::new();
    save_group(nodes, 0, &mut out);
    out
}

fn save_group(nodes: &[Node], level: usize, out: &mut String) {
    let quote = |s: &str| {
        let mut q = String::with_capacity(s.len() + 2);
        q.push('"');
        for c in s.chars() {
            if c == '"' || c == '\\' {
                q.push('\\');
            }
            q.push(c);
        }
        q.push('"');
        q
    };
    let indent = " ".repeat(level);
    for node in nodes {
        match node {
            Node::Group { label, children } => {
                out.push_str(&format!("{indent}GROUP {}\n", quote(label)));
                save_group(children, level + 2, out);
                out.push_str(&format!("{indent}ENDGROUP\n"));
            }
            Node::Entry { label, directory } => {
                out.push_str(&format!("{indent}ENTRY {} URL {}\n", quote(label), quote(directory)));
            }
            Node::Comment(text) => out.push_str(&format!("#{text}\n")),
        }
    }
}

/// Читає hotlist; відсутній файл — порожній список без помилки.
pub fn load(path: &Path) -> (Vec<Node>, bool) {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(_) => (Vec::new(), false),
    }
}

/// `save_hotlist`: стара версія лишається як `hotlist.bak`.
pub fn save(path: &Path, nodes: &[Node]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if path.exists() {
        let mut backup = path.as_os_str().to_owned();
        backup.push(".bak");
        if let Ok(old) = std::fs::read(path) {
            let _ = mc_paths::atomic::write_atomic(&PathBuf::from(backup), &old);
        }
    }
    mc_paths::atomic::write_atomic(path, to_text(nodes).as_bytes())
}

#[cfg(test)]
mod tests {
    /// 261006 WGF #73: шлях групи — за назвами, після зсуву індексів.
    #[test]
    fn шлях_за_назвами() {
        let group = |l: &str, children| Node::Group { label: l.into(), children };
        let nodes = vec![group("x", vec![]), group("g", vec![group("h", vec![])])];
        let labels = vec!["g".to_string(), "h".to_string()];
        assert_eq!(super::path_of_labels(&nodes, &labels), Some(vec![1, 0]));
        assert_eq!(super::path_of_labels(&nodes, &["нема".to_string()]), None);
    }

    /// Дві сесії змінюють hotlist незалежно: кожна накладає свою операцію
    /// на свіжий вміст, і в результаті є обидві зміни.
    #[test]
    fn операції_поверх_свіжого() {
        let entry = |l: &str| Node::Entry { label: l.into(), directory: format!("/{l}") };
        let mut file = vec![Node::Group { label: "g".into(), children: vec![entry("a")] }, entry("b")];
        let first = Op::Insert { group: vec!["g".into()], at: Anchor::After(entry("a").ident().into()), node: entry("c") };
        let second = Op::Remove { group: vec![], target: entry("b").ident().into() };
        assert!(apply(&mut file, &first));
        assert!(apply(&mut file, &second));
        assert_eq!(file, vec![Node::Group { label: "g".into(), children: vec![entry("a"), entry("c")] }]);
        let moved = Op::Move { from: vec!["g".into()], target: entry("a").ident().into(), to: vec![], at: Anchor::Start };
        assert!(apply(&mut file, &moved));
        assert_eq!(file[0], entry("a"));
        // Того, що прибрала інша сесія, вже нема — операція нічого не робить.
        assert!(!apply(&mut file, &second));
        let into_self = Op::Move { from: vec![], target: Ident::Group("g".into()).into(), to: vec!["g".into()], at: Anchor::End };
        assert!(!apply(&mut file, &into_self));
    }

    /// Однойменні записи розрізняє номер; переміщення в тій самій групі —
    /// відносно якоря, яким він був до переміщення, а якір на самому
    /// вузлі нічого не міняє.
    #[test]
    fn однойменні_й_переміщення_в_групі() {
        let entry = |l: &str| Node::Entry { label: l.into(), directory: format!("/{l}") };
        let mut file = vec![entry("x"), entry("a"), entry("x"), entry("b")];
        let second_x = mark_of(&file, 2).unwrap();
        assert_eq!(second_x.nth, 1);
        assert!(apply(&mut file, &Op::Remove { group: vec![], target: second_x }));
        assert_eq!(file, vec![entry("x"), entry("a"), entry("b")]);
        let a = mark_of(&file, 1).unwrap();
        let itself = Op::Move { from: vec![], target: a.clone(), to: vec![], at: Anchor::After(a.clone()) };
        assert!(apply(&mut file, &itself));
        assert_eq!(file, vec![entry("x"), entry("a"), entry("b")]);
        let after_b = Op::Move { from: vec![], target: a, to: vec![], at: Anchor::After(mark_of(&file, 2).unwrap()) };
        assert!(apply(&mut file, &after_b));
        assert_eq!(file, vec![entry("x"), entry("b"), entry("a")]);
    }

    use super::*;

    #[test]
    fn читання_і_запис_формату_mc() {
        let text = "GROUP \"Робота\"\n  ENTRY \"zmc\" URL \"/home/u/zmc\"\nENDGROUP\nENTRY \"tmp\" URL \"/tmp\"\n#нотатка\n";
        let (nodes, error) = parse(text);
        assert!(!error);
        assert_eq!(
            nodes,
            vec![
                Node::Group {
                    label: "Робота".into(),
                    children: vec![Node::Entry {
                        label: "zmc".into(),
                        directory: "/home/u/zmc".into()
                    }],
                },
                Node::Entry {
                    label: "tmp".into(),
                    directory: "/tmp".into()
                },
                Node::Comment("нотатка".into()),
            ]
        );
        assert_eq!(to_text(&nodes), text);
    }

    #[test]
    fn ключові_слова_скорочені_й_малими() {
        let (nodes, error) = parse("ent \"a\" u \"/a\"\n");
        assert!(!error);
        assert_eq!(nodes.len(), 1);
    }

    #[test]
    fn лапки_екрануються() {
        let nodes = vec![Node::Entry {
            label: "a\"b\\c".into(),
            directory: "/x".into(),
        }];
        let (back, _) = parse(&to_text(&nodes));
        assert_eq!(back, nodes);
    }

    #[test]
    fn зіпсований_файл_позначається() {
        let (_, error) = parse("GROUP \"a\"\nENTRY \"b\"\n");
        assert!(error);
    }
}
