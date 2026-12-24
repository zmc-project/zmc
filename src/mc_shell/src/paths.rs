//! Шлях, набраний людиною (SPEC §36.4, DR-151).
//!
//! Одне місце, де рядок із поля діалогу чи командного рядка стає шляхом:
//! `~` і `$ЗМІННІ` — хоста, де лежать файли (P-6.1); адреса `sftp://` чи
//! `ops://` — як є; у шляху всередину архіву файл архіву розгортається, як
//! звичайний шлях; відносний — від каталогу панелі. Порядок правил — `input_expand_dialog` (`wtools.c:493`) і
//! `mkdir_cmd` (`cmd.c:760`): `\~` на початку — буквальна тильда.

use super::*;
use mc_vfs::VfsPath;
use std::path::{Path, PathBuf};

/// Як розуміти абсолютний шлях на панелі сервера чи архіву.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Absolute {
    /// Шлях машини табору, як `vfs_path_from_str` MC: `/tmp` з панелі
    /// сервера — локальний `/tmp`.
    Local,
    /// Шлях на тій самій машині, що й панель (ціль посилання на сервері).
    SameHost,
}

/// Адреса іншої файлової системи: сервер, інший табір, усередину архіву.
pub(crate) fn is_address(text: &str) -> bool {
    crate::sftp::remote_link(text) || is_inner_address(text)
}

/// Шлях усередині файла в синтаксисі MC: архів (`/a.tar/utar://x`) чи
/// розділ документа Markdown (`/doc.md/md://01 A`) — обидва види, а не
/// лише архів (archReview261011 §9.4).
pub(crate) fn is_inner_address(text: &str) -> bool {
    text.contains(mc_vfs::TAR_PREFIX) || text.contains(mc_vfs::MD_PREFIX)
}

/// Пошук змінної середовища за ім'ям.
type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Домівка для `~` набраного шляху (SPEC path-forms PF-2.5): домівка машини, де
/// шлях лежить.
#[derive(Clone, Copy, Debug)]
enum Home<'a> {
    Known(&'a Path),
    /// Домівки не знаємо (до рукостискання; панель іншої машини для шляху на
    /// ній): `~` шляху не дає, а не стає каталогом `~` (R-266, R-477).
    Unknown,
    /// Слово вже розкрито (`cd_word`): `~` тут — буквальна назва.
    Expanded,
}

impl<'a> Home<'a> {
    fn of(home: Option<&'a Path>) -> Self {
        home.map_or(Home::Unknown, Home::Known)
    }
}

/// `~` і `$ЗМІННІ`; `\~` на початку — буквальна тильда. `env` — хоста, де
/// лежать файли; `env` нема — змінні не розкриваються (ціль Copy, RE-4.1).
/// `None` — `~` без відомої домівки.
fn expand(raw: &str, home: Home<'_>, env: Option<Env<'_>>) -> Option<PathBuf> {
    let mut text = raw.trim().to_string();
    if let Some(rest) = text.strip_prefix("\\~") {
        return Some(PathBuf::from(format!("~{rest}")));
    }
    // Лише `~` і `~/…`: `~ім'я` — домівка іншого користувача, якої тут не
    // знаємо, тож лишається як є, як у MC з невідомим користувачем (R-107).
    if let Some(rest) = mc_vfs::home_rest(&text) {
        match home {
            Home::Known(home) => text = if rest.is_empty() { home.to_string_lossy().into_owned() } else { home.join(rest).to_string_lossy().into_owned() },
            Home::Unknown => return None,
            Home::Expanded => {}
        }
    }
    Some(match env {
        Some(env) => PathBuf::from(expand_vars(&text, env)),
        None => PathBuf::from(text),
    })
}

/// `$ЗМІННІ` рядка (RE-4.1) — одне правило для Prompt і діалогів, як
/// `examine_cd` MC (`cd.c:98`): `$NAME` і `${NAME}`, ім'я — як у bash (ASCII,
/// цифри, `_`); `\$` — знак `$`; невідома змінна лишається як набрана, а не
/// порожнім рядком, тож `$NOPE/sub` не стає `/sub`. Один прохід зліва
/// направо: підставлене не переглядається, тож `A='x$A'` не росте без
/// кінця, а `$HOME` не заміняється всередині `$HOMEDIR` (codeReview261008
/// WGF #50).
pub(crate) fn expand_vars(text: &str, env: Env<'_>) -> String {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['$', '\\']) {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        let after = from.get(1..).unwrap_or_default();
        if from.starts_with('\\') {
            match after.strip_prefix('$') {
                Some(tail) => {
                    out.push('$');
                    rest = tail;
                }
                None => {
                    out.push('\\');
                    rest = after;
                }
            }
            continue;
        }
        let (name, typed, tail) = match after.strip_prefix('{') {
            Some(inner) => match inner.split_once('}') {
                Some((name, tail)) if !name.is_empty() && name.chars().all(is_name) => (name, from.get(..name.len() + 3).unwrap_or("$"), tail),
                _ => ("", "$", after),
            },
            None => {
                let len = after.find(|c: char| !is_name(c)).unwrap_or(after.len());
                let (name, tail) = after.split_at(len);
                (name, from.get(..1 + len).unwrap_or("$"), tail)
            }
        };
        match (name.is_empty(), env(name)) {
            (false, Some(value)) => out.push_str(&value),
            _ => out.push_str(typed),
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Аргумент `cd` з Prompt чи рядок Quick cd → шлях (SPEC prompt-commitment
/// PC-5.1) — одним проходом, за `examine_cd` MC (`cd.c:77-165`): лапки й `\`
/// знімаються, `~` і `~/` на початку поза лапками — домівка хоста, `$NAME` і
/// `${NAME}` — змінна хоста поза одинарними лапками (невідома лишається як
/// набрана, RE-4.1); `\$` і `$` в одинарних лапках — знак `$`. Підставлене не
/// переглядається, а результат далі не розкривається (R-54).
pub(crate) fn cd_word(raw: &str, home: Option<&Path>, env: Env<'_>) -> Option<String> {
    let chars: Vec<char> = raw.trim().chars().collect();
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    let at_tilde = chars.first() == Some(&'~') && chars.get(1).is_none_or(|c| *c == '/');
    if at_tilde {
        // Домівки не знаємо — шляху нема, а не каталог `~` (PF-2.5).
        out.push_str(&home?.to_string_lossy());
        i = 1;
    }
    // `$` з місця `at`: ім'я й де воно кінчається; без імені — сам знак.
    let var = |at: usize, out: &mut String| -> usize {
        let is_name = |c: &char| c.is_ascii_alphanumeric() || *c == '_';
        let (name, end) = if chars.get(at + 1) == Some(&'{') {
            match chars[at + 2..].iter().position(|c| *c == '}') {
                Some(len) if len > 0 && chars[at + 2..at + 2 + len].iter().all(is_name) => (chars[at + 2..at + 2 + len].iter().collect::<String>(), at + 3 + len),
                _ => (String::new(), at + 1),
            }
        } else {
            let len = chars[at + 1..].iter().take_while(|c| is_name(c)).count();
            (chars[at + 1..at + 1 + len].iter().collect(), at + 1 + len)
        };
        match (name.is_empty(), env(&name)) {
            (false, Some(value)) => out.push_str(&value),
            _ => out.extend(&chars[at..end]),
        }
        end
    };
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                if let Some(next) = chars.get(i + 1) {
                    out.push(*next);
                }
                i += 2;
            }
            '\'' => {
                let end = chars[i + 1..].iter().position(|c| *c == '\'').map_or(chars.len(), |len| i + 1 + len);
                out.extend(&chars[i + 1..end]);
                i = end + 1;
            }
            '"' => {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    match (chars[i], chars.get(i + 1)) {
                        ('\\', Some(next @ ('"' | '\\' | '$' | '`'))) => {
                            out.push(*next);
                            i += 2;
                        }
                        ('$', _) => i = var(i, &mut out),
                        (c, _) => {
                            out.push(c);
                            i += 1;
                        }
                    }
                }
                i += 1;
            }
            '$' => i = var(i, &mut out),
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(out)
}

/// Адреса, що не розбирається: шлях на ній не будується — викликач каже про
/// це людині, а не підставляє каталог панелі (codeReview260929 #82, B-123).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BadAddress(pub String);

impl std::fmt::Display for BadAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cannot change directory to\n{}", self.0)
    }
}

/// Рядок людини → шлях VFS відносно `base`. Порожній — сама `base`.
fn resolve(raw: &str, base: &VfsPath, absolute: Absolute, home: Home<'_>, env: Option<Env<'_>>) -> Result<VfsPath, BadAddress> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(base.clone());
    }
    let bad = || BadAddress(raw.to_string());
    if is_address(raw) {
        let path = VfsPath::parse(raw).ok_or_else(bad)?;
        // Файл архіву чи документа, набраний відносно чи з `~`, — від
        // каталогу панелі, як звичайний шлях (`vfs_canon` MC): інакше
        // Opsbox шукав би його від власного робочого каталогу.
        return resolve_outermost(path, &|file| match file.to_str() {
            Some(text) if !text.is_empty() => resolve_plain(text, base, absolute, home, env),
            _ => Some(VfsPath::Local(file.to_path_buf())),
        })
        .ok_or_else(bad);
    }
    resolve_plain(raw, base, absolute, home, env).ok_or_else(bad)
}

/// Звичайний шлях (не адреса) → шлях VFS відносно `base`; `None` — `~` без
/// відомої домівки.
fn resolve_plain(raw: &str, base: &VfsPath, absolute: Absolute, home: Home<'_>, env: Option<Env<'_>>) -> Option<VfsPath> {
    // Шлях на машині панелі сервера чи хоста `ops://`: домівки тієї машини
    // Pult не знає, а домівка табору там чужа (R-477).
    let home = match home {
        Home::Known(_) if absolute == Absolute::SameHost && base.server().is_some() => Home::Unknown,
        home => home,
    };
    let path = expand(raw, home, env)?;
    if !path.is_absolute() {
        return Some(base.join(path));
    }
    Some(match absolute {
        Absolute::SameHost => base.with_path_on_machine(&path),
        _ => VfsPath::Local(path),
    })
}

/// Шлях усередині файла, де найзовнішній локальний файл замінено на
/// `local(файл)`; решта — як є.
fn resolve_outermost(path: VfsPath, local: &dyn Fn(&Path) -> Option<VfsPath>) -> Option<VfsPath> {
    Some(match path {
        VfsPath::Archive { file, inner } => VfsPath::Archive { file: Box::new(resolve_outermost(*file, local)?), inner },
        VfsPath::Markdown { file, inner } => VfsPath::Markdown { file: Box::new(resolve_outermost(*file, local)?), inner },
        VfsPath::Local(file) => local(&file)?,
        other => other,
    })
}

impl McShell {
    /// Рядок людини → шлях VFS відносно `base`. Порожній — сама `base`.
    pub(crate) fn resolve_user_path(&self, raw: &str, base: &VfsPath, absolute: Absolute) -> Result<VfsPath, BadAddress> {
        resolve(raw, base, absolute, Home::of(self.host_facts().home().as_deref()), Some(&|name| self.host_var(name)))
    }

    /// Ціль Copy / Move: лише `~`, без `$ЗМІННИХ` — як MC, де ціль
    /// копіювання розгортає тільки тильду: `price$1` лишається `price$1`
    /// (codeReview260927 WGF #64).
    pub(crate) fn resolve_copy_target(&self, raw: &str, side: Side) -> Result<VfsPath, BadAddress> {
        let base = self.list(side).cwd.clone();
        resolve(raw, &base, Absolute::Local, Home::of(self.host_facts().home().as_deref()), None)
    }

    /// Шлях, уже розкритий `cd_word`, відносно каталогу панелі `side`: без
    /// тильди й змінних — їх розкрито один раз (PC-5.1).
    pub(crate) fn resolve_word_in_panel(&self, word: &str, side: Side) -> Result<VfsPath, BadAddress> {
        let base = self.list(side).cwd.clone();
        resolve(word, &base, Absolute::Local, Home::Expanded, None)
    }

    /// Те саме відносно каталогу панелі `side`.
    pub(crate) fn resolve_in_panel(&self, raw: &str, side: Side, absolute: Absolute) -> Result<VfsPath, BadAddress> {
        let base = self.list(side).cwd.clone();
        self.resolve_user_path(raw, &base, absolute)
    }

    /// Ім'я з діалогу (перегляд за іменем, вставка файла, новий файл) →
    /// шлях VFS: відносне — від каталогу активної панелі, і на сервері чи в
    /// архіві теж, адреса лишається адресою.
    pub(crate) fn resolve_screen_path(&self, raw: &str) -> Result<VfsPath, BadAddress> {
        self.resolve_in_panel(raw, self.active, Absolute::Local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        (name == "PROJ").then(|| "/srv/proj".to_string())
    }

    fn local(text: &str) -> VfsPath {
        VfsPath::Local(PathBuf::from(text))
    }

    /// PC-5.1 (R-54): аргумент `cd` розкривається одним проходом, як
    /// `examine_cd` MC: `\$` і `$` в одинарних лапках — знак, у подвійних
    /// змінна розкривається, підставлене (зі `$` чи `~` у значенні) не
    /// переглядається, `~` — лише на початку поза лапками.
    #[test]
    fn аргумент_cd_розкривається_один_раз() {
        let home = Path::new("/home/u");
        let env = |name: &str| match name {
            "PROJ" => Some("/srv/proj".to_string()),
            "ODD" => Some("x$PROJ/~".to_string()),
            _ => None,
        };
        let w = |raw: &str| cd_word(raw, Some(home), &env).unwrap();
        assert_eq!(w("\\$PROJ"), "$PROJ");
        assert_eq!(w("'$PROJ'"), "$PROJ");
        assert_eq!(w("\"$PROJ\"/a"), "/srv/proj/a");
        assert_eq!(w("${PROJ}x"), "/srv/projx");
        assert_eq!(w("$ODD"), "x$PROJ/~");
        assert_eq!(w("$NOPE/sub"), "$NOPE/sub");
        assert_eq!(w("~"), "/home/u");
        assert_eq!(w("~/src"), "/home/u/src");
        assert_eq!(w("'~'/x"), "~/x");
        assert_eq!(w("~user"), "~user");
        assert_eq!(w("My\\ Docs"), "My Docs");
        assert_eq!(w("\"a\\\"b\""), "a\"b");
        assert_eq!(w("-"), "-");
        assert_eq!(w("a$"), "a$");
        // PF-2.5: без домівки `~` поза лапками шляху не дає.
        assert_eq!(cd_word("~/x", None, &env), None);
        assert_eq!(cd_word("'~'/x", None, &env).as_deref(), Some("~/x"));
    }

    /// archReview261011 §9.4: адреса розділу Markdown — адреса, як і архів.
    #[test]
    fn адреса_розділу_markdown() {
        assert!(is_address("/doc/spec.md/md://01 A"));
        assert!(is_address("/a.tar/utar://x"));
        assert!(!is_address("/home/u/md"));
    }

    /// RE-4.1, R-157, R-180: одне правило розкриття — `${X}`, `\$`,
    /// невідома змінна лишається, ім'я не ковтає продовження, підставлене
    /// не переглядається.
    #[test]
    fn змінні_одним_правилом() {
        let env = |name: &str| match name {
            "PROJ" => Some("/srv/proj".to_string()),
            "HOME" => Some("/h".to_string()),
            "A" => Some("x$A".to_string()),
            _ => None,
        };
        assert_eq!(expand_vars("${PROJ}/src", &env), "/srv/proj/src");
        assert_eq!(expand_vars("$NOPE/sub", &env), "$NOPE/sub");
        assert_eq!(expand_vars("${NOPE}/sub", &env), "${NOPE}/sub");
        assert_eq!(expand_vars("price\\$1", &env), "price$1");
        assert_eq!(expand_vars("$HOME/$HOMEDIR", &env), "/h/$HOMEDIR");
        assert_eq!(expand_vars("$A", &env), "x$A");
        assert_eq!(expand_vars("a\\b$", &env), "a\\b$");
        assert_eq!(expand_vars("${}", &env), "${}");
    }

    fn sftp() -> VfsPath {
        VfsPath::parse("sftp://u@h/home/u").unwrap()
    }

    fn r(raw: &str, base: &VfsPath, absolute: Absolute) -> VfsPath {
        resolve(raw, base, absolute, Home::Known(Path::new("/home/me")), Some(&env)).unwrap()
    }

    /// 260929 #82: адреса, що не розбирається, — помилка, а не каталог панелі.
    #[test]
    fn bad_address_is_an_error() {
        let base = local("/work");
        assert_eq!(resolve("sftp://", &base, Absolute::Local, Home::Unknown, Some(&env)), Err(BadAddress("sftp://".into())));
        // R-266: `~` без домівки — помилка, а не каталог `~`.
        assert_eq!(resolve("~/x", &base, Absolute::Local, Home::Unknown, Some(&env)), Err(BadAddress("~/x".into())));
        assert_eq!(resolve("~/x", &base, Absolute::Local, Home::Expanded, None), Ok(local("/work/~/x")));
    }

    #[test]
    fn local_base() {
        let base = local("/work");
        assert_eq!(r("", &base, Absolute::Local), base);
        assert_eq!(r("a/b", &base, Absolute::Local), local("/work/a/b"));
        assert_eq!(r("/etc", &base, Absolute::Local), local("/etc"));
        assert_eq!(r("~/x", &base, Absolute::Local), local("/home/me/x"));
        assert_eq!(r("\\~", &base, Absolute::Local), local("/work/~"));
        assert_eq!(r("$PROJ/src", &base, Absolute::Local), local("/srv/proj/src"));
        assert_eq!(r("sftp://u@h/tmp", &base, Absolute::Local), VfsPath::parse("sftp://u@h/tmp").unwrap());
    }

    #[test]
    fn server_base() {
        let base = sftp();
        assert_eq!(r("x", &base, Absolute::Local), base.join("x"));
        assert_eq!(r("/tmp", &base, Absolute::Local), local("/tmp"));
        assert_eq!(r("/tmp", &base, Absolute::SameHost), VfsPath::parse("sftp://u@h/tmp").unwrap());
        // R-477: домівка табору на сервері чужа.
        assert_eq!(resolve("~/x", &base, Absolute::SameHost, Home::Known(Path::new("/home/me")), None), Err(BadAddress("~/x".into())));
        assert_eq!(r("~/x", &base, Absolute::Local), local("/home/me/x"));
    }

    /// Адреса всередину архіву чи документа: відносний файл і `~` — від
    /// каталогу панелі, абсолютний — як є.
    #[test]
    fn inner_address_is_resolved_from_panel() {
        let base = local("/work");
        assert_eq!(r("sub/a.tar/utar://x", &base, Absolute::Local), VfsPath::parse("/work/sub/a.tar/utar://x").unwrap());
        assert_eq!(r("~/a.tar/utar://", &base, Absolute::Local), VfsPath::parse("/home/me/a.tar/utar://").unwrap());
        assert_eq!(r("d.md/md://01 A", &base, Absolute::Local), VfsPath::parse("/work/d.md/md://01 A").unwrap());
        assert_eq!(r("/a.tar/utar://x", &base, Absolute::Local), VfsPath::parse("/a.tar/utar://x").unwrap());
        assert_eq!(r("a.tar/utar://x/b.tgz/utar://y", &base, Absolute::Local), VfsPath::parse("/work/a.tar/utar://x/b.tgz/utar://y").unwrap());
        assert_eq!(r("a.tar/utar://x", &sftp(), Absolute::Local), VfsPath::parse("sftp://u@h/home/u/a.tar/utar://x").unwrap());
        assert_eq!(
            r("sftp://u@h/d/a.tar/utar://x", &base, Absolute::Local),
            VfsPath::parse("sftp://u@h/d/a.tar/utar://x").unwrap()
        );
    }
}
