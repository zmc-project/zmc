//! Дії за типом файлу — `mc.ext.ini` MC (`src/filemanager/ext.c`).
//!
//! Секції перевіряються в порядку файлу: `Directory` (лише для каталогів),
//! `Type` (вивід `file`), `Regex` чи `Shell` по імені. Перша, що підійшла,
//! дає дію `Open` / `View` / `Edit`; `Include=` веде в `[Include/…]`; чого
//! нема — береться з `[Default]`.

use std::path::{Path, PathBuf};

use regex::{Regex, RegexBuilder};

use crate::macros::{MacroContext, Piece, Script, expand_format, name_quote};

/// Ім'я файлу (`MC_EXT_FILE`).
pub const FILE_NAME: &str = "mc.ext.ini";
/// Секція-позначка формату 4.0 (`descr_group`).
const DESCR_GROUP: &str = "mc.ext.ini";
const DEFAULT_GROUP: &str = "Default";

/// Запас на машині без MC: мінімум, щоб Enter на картинці чи PDF не був
/// порожнім.
/// Дефолтні правила — `mc.ext.ini` MC, перенесений у сирці
/// (`script/vendor-mc-rules.sh`); `@EXTHELPERSDIR@` підставляється під час роботи.
const BUILTIN: &str = include_str!("../assets/mc.ext.ini");

/// Каталог помічників правил (`ext.d` MC) — файлів пакета (DR-145): поруч
/// із бінарником, у `../share/zmc/ext.d` (`/usr/bin` → `/usr/share/zmc`);
/// без пакета (запуск із `target/`) — у сирцях, звідки зібрано.
pub fn helpers_dir() -> PathBuf {
    mc_paths::install::data("ext.d", concat!(env!("CARGO_MANIFEST_DIR"), "/assets/ext.d"))
}

/// Дія, яку просять (`regex_command_for (…, action)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    View,
    Edit,
}

impl Action {
    fn key(self) -> &'static str {
        match self {
            Action::Open => "Open",
            Action::View => "View",
            Action::Edit => "Edit",
        }
    }
}

#[derive(Clone, Debug)]
struct Group {
    name: String,
    keys: Vec<(String, String)>,
    /// Регулярки `Directory`, `Type`, `Regex`, скомпільовані раз під час
    /// розбору, а не на кожен Enter / F3 (секцій близько двохсот).
    /// Неправильна регулярка — `None`: ні з чим не збігається.
    directory: Option<Regex>,
    type_re: Option<Regex>,
    regex: Option<Regex>,
}

impl Group {
    /// `mc_config_get_string_raw`: значення без розекранування.
    fn get(&self, key: &str) -> Option<&str> {
        self.keys.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    fn get_bool(&self, key: &str) -> bool {
        self.get(key).is_some_and(|v| v == "true" || v == "1")
    }

    fn compile(&mut self) {
        let re = |pattern: Option<&str>, ignore_case: bool| {
            pattern.and_then(|p| RegexBuilder::new(p).case_insensitive(ignore_case).build().ok())
        };
        self.directory = re(self.get("Directory"), false);
        self.type_re = re(self.get("Type"), self.get_bool("TypeIgnoreCase"));
        self.regex = re(self.get("Regex"), self.get_bool("RegexIgnoreCase"));
    }
}

/// Розібраний `mc.ext.ini`.
#[derive(Clone, Debug, Default)]
pub struct ExtIni {
    groups: Vec<Group>,
    /// Вивід `file` за шляхом, розміром і часом зміни: Enter і F3 на тому
    /// самому файлі не запускають `file` щоразу.
    types: std::cell::RefCell<Vec<(FileKey, String)>>,
    /// Тип, щойно визначений для запиту, що чекає повтору (opening OP-3.1,
    /// R-129): повтор бере його, хоч би файл, що росте, мав уже інші розмір
    /// і час; знімається першим же пошуком для цього шляху.
    fresh: std::cell::RefCell<Option<(std::path::PathBuf, String)>>,
}

type FileKey = (std::path::PathBuf, u64, i64);

/// Що відомо про файл від Opsbox хоста (I-17.0, R-71): правила застосовує
/// Pult, а ім'я належить хосту, тож `ExtIni` сам до файлової системи не
/// звертається — на віддаленому таборі той самий шлях на машині Pult означав
/// би інший файл.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileFacts {
    pub is_dir: bool,
    pub size: u64,
    /// Час зміни, секунди.
    pub mtime: i64,
}

/// Скільки виводів `file` пам'ятати.
const TYPES_CACHE: usize = 64;

impl ExtIni {
    /// Розбір у дусі `GKeyFile`: секції в порядку файлу, коментарі — `#`.
    pub fn parse(text: &str) -> Self {
        let mut groups: Vec<Group> = Vec::new();
        for line in text.lines() {
            let line = line.trim_start().trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.trim_end().strip_suffix(']')) {
                groups.push(Group {
                    name: name.to_string(),
                    keys: Vec::new(),
                    directory: None,
                    type_re: None,
                    regex: None,
                });
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if let Some(group) = groups.last_mut() {
                group
                    .keys
                    .push((key.trim_end().to_string(), unescape(value.trim_start())));
            }
        }
        for group in &mut groups {
            group.compile();
        }
        Self {
            groups,
            types: Default::default(),
            fresh: Default::default(),
        }
    }

    fn group(&self, name: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.name == name)
    }

    /// `load_extension_file`, але без системного файла MC: свій файл у
    /// каталозі конфігу, інакше вшиті правила. Файли MC під час роботи не
    /// читаються (PRD §1.4). Файл без секції `[mc.ext.ini]` — старого
    /// формату, пропускається.
    pub fn load(config_dir: &Path) -> Self {
        std::fs::read_to_string(config_dir.join(FILE_NAME))
            .ok()
            .map(|text| Self::parse(&text))
            .filter(|ini| ini.group(DESCR_GROUP).is_some())
            .unwrap_or_else(|| Self::parse(&Self::builtin_text()))
    }

    /// Вшиті правила з нашим каталогом помічників — і засів для «Edit
    /// extension file».
    /// Каталог помічників — `ZMC_EXT_D` хоста, де виконується дія (його
    /// ставить Opsbox), а без неї — каталог цієї машини: на віддаленому
    /// таборі шлях машини Pult не значить нічого (codeReview261006 #17).
    pub fn builtin_text() -> String {
        BUILTIN.replace("@EXTHELPERSDIR@", &format!("${{ZMC_EXT_D:-{}}}", helpers_dir().to_string_lossy()))
    }

    /// `regex_command_for` без виконання: значення дії для файлу `path`.
    /// `None` — дії нема (порожня теж не дія).
    pub fn command(&self, path: &Path, facts: FileFacts, action: Action) -> Option<String> {
        match self.lookup_with(path, facts, action, |path| Some(describe_file(path))) {
            Lookup::Found(value) => value,
            Lookup::NeedsType => None,
        }
    }

    /// Те саме без запуску `file`: тип — лише з кешу. Правило, якому
    /// потрібен тип, якого ще нема, — `NeedsType`: `file` треба запустити
    /// у фоні (`describe_file`, `remember_type`) і спитати знову.
    pub fn lookup(&self, path: &Path, facts: FileFacts, action: Action) -> Lookup {
        let fresh = self.fresh.borrow_mut().take_if(|(fresh, _)| fresh == path).map(|(_, text)| text);
        self.lookup_with(path, facts, action, |path| self.cached_type(path, facts).or_else(|| fresh.clone()))
    }

    /// Вивід `file` для `path` — у кеш (отриманий у фоні `describe_file`).
    pub fn remember_type(&self, path: &Path, facts: FileFacts, text: String) {
        *self.fresh.borrow_mut() = Some((path.to_path_buf(), text.clone()));
        let key = type_key(path, facts);
        let mut types = self.types.borrow_mut();
        if types.iter().any(|(k, _)| *k == key) {
            return;
        }
        if types.len() >= TYPES_CACHE {
            types.remove(0);
        }
        types.push((key, text));
    }

    fn cached_type(&self, path: &Path, facts: FileFacts) -> Option<String> {
        let key = type_key(path, facts);
        self.types.borrow().iter().find(|(k, _)| *k == key).map(|(_, text)| text.clone())
    }

    fn lookup_with(&self, path: &Path, facts: FileFacts, action: Action, mut type_of: impl FnMut(&Path) -> Option<String>) -> Lookup {
        let is_dir = facts.is_dir;
        let full = path.to_string_lossy();
        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Вивід `file` — один раз на виклик (`have_type`).
        let mut file_type: Option<String> = None;

        let mut found: Option<&Group> = None;
        for group in &self.groups {
            let g = group.name.as_str();
            if g == DESCR_GROUP || g.starts_with("Include/") || g == DEFAULT_GROUP {
                continue;
            }
            // `Directory` виключає решту умов секції.
            if group.get("Directory").is_some() {
                if is_dir && group.directory.as_ref().is_some_and(|re| re.is_match(&full)) {
                    found = Some(group);
                    break;
                }
                continue;
            }
            #[derive(PartialEq)]
            enum TypeState {
                Unused,
                NotFound,
                Found,
            }
            let mut type_state = TypeState::Unused;
            if group.get("Type").is_some() {
                if file_type.is_none() {
                    match type_of(path) {
                        Some(text) => file_type = Some(text),
                        None => return Lookup::NeedsType,
                    }
                }
                let content = file_type.as_deref().unwrap_or_default();
                type_state = if !content.is_empty() && group.type_re.as_ref().is_some_and(|re| re.is_match(content)) {
                    TypeState::Found
                } else {
                    TypeState::NotFound
                };
                if type_state == TypeState::NotFound {
                    continue;
                }
            }
            let hit = if group.get("Regex").is_some() {
                group.regex.as_ref().is_some_and(|re| re.is_match(&filename))
            } else if let Some(pattern) = group.get("Shell") {
                let ignore_case = group.get_bool("ShellIgnoreCase");
                let eq = |a: &str, b: &str| {
                    if ignore_case {
                        a.eq_ignore_ascii_case(b)
                    } else {
                        a == b
                    }
                };
                if pattern.starts_with('.') {
                    // Хвіст імені — лише з межі знака: ім'я файла — текст людини.
                    filename
                        .len()
                        .checked_sub(pattern.len())
                        .and_then(|at| filename.get(at..))
                        .is_some_and(|tail| eq(pattern, tail))
                } else {
                    eq(pattern, &filename)
                }
            } else {
                type_state == TypeState::Found
            };
            if hit {
                found = Some(group);
                break;
            }
        }

        // `Include` сильніший за будь-яку дію секції.
        let current = match found {
            Some(group) => match group.get("Include") {
                Some(include) => self.group(&format!("Include/{include}")),
                None => Some(group),
            },
            None => None,
        };
        let value = current.or_else(|| self.group(DEFAULT_GROUP)).and_then(|current| match current.get(action.key()) {
            Some(value) => Some(value),
            None => self.group(DEFAULT_GROUP)?.get(action.key()),
        });
        Lookup::Found(value.filter(|value| !value.is_empty()).map(str::to_string))
    }
}

/// Екранування значень INI MC (`g_key_file_get_string`, GLib): `\\` — `\`,
/// `\s` — пробіл, `\n`, `\t`, `\r`. Без цього регулярки на кшталт `\\.tar`
/// шукали б буквальну зворотну риску й не збігались.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            // Невідоме екранування GLib відкидає разом зі значенням; лишаємо
            // як є — так видно, що написано.
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}


/// Ключ кешу типів: той самий файл того самого розміру й часу — за даними
/// Opsbox, а не файлової системи Pult (R-71).
fn type_key(path: &Path, facts: FileFacts) -> FileKey {
    (path.to_path_buf(), facts.size, facts.mtime)
}

/// Дія за правилами або «спершу потрібен тип файла».
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Found(Option<String>),
    NeedsType,
}

/// `get_file_type_local`: перший рядок `file -z -b -L`. Запускає програму —
/// для фону.
pub fn describe_file(path: &Path) -> String {
    try_describe_file(path).unwrap_or_default()
}

/// Те саме, але `file`, що не запустився, — помилка (SC-8.2).
pub fn try_describe_file(path: &Path) -> std::io::Result<String> {
    let out = std::process::Command::new("file").args(["-z", "-b", "-L"]).arg(path).stderr(std::process::Stdio::null()).output()?;
    Ok(String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").to_string())
}

/// Прапорці `%view{…}` (`check_format_view`): `Some` — змінити режим.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewFlags {
    pub hex: Option<bool>,
    pub nroff: Option<bool>,
}

/// Розгорнута дія (`exec_make_shell_string` + `exec_extension`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtCommand {
    /// Скрипт для `/bin/sh` із запитами `%{…}`.
    pub script: Script,
    /// `%view`: у переглядач; прапорці режиму.
    pub view: Option<ViewFlags>,
    /// `%cd`: перейти панеллю сюди замість запуску.
    pub cd: Option<String>,
    /// Чи є в команді щось, крім пробілів: `%view` без команди показує сам
    /// файл.
    pub written_nonspace: bool,
}

/// `exec_extension`: `file` — ім'я файлу, як його отримала дія (для Open —
/// повний шлях, для View/Edit — ім'я в каталозі панелі).
pub fn expand(value: &str, file: &str, ctx: &MacroContext) -> ExtCommand {
    let mut pieces = Vec::new();
    let mut shell = String::new();
    let mut cd: Option<String> = None;
    let mut view: Option<ViewFlags> = None;
    let mut written_nonspace = false;

    let line = value.split('\n').next().unwrap_or("");
    let mut rest = line;
    loop {
        let mut chars = rest.chars();
        let Some(c) = chars.next() else { break };
        rest = chars.as_str();
        if c != '%' {
            if !c.is_ascii_whitespace() {
                written_nonspace = true;
            }
            match cd.as_mut() {
                Some(buffer) => buffer.push(c),
                None => shell.push(c),
            }
            continue;
        }
        // `%{…}` — запит параметра; відповідь іде в команду як є.
        if let Some(after) = rest.strip_prefix('{') {
            let (label, tail) = after.split_once('}').unwrap_or((after, ""));
            pieces.push(Piece::Text(std::mem::take(&mut shell)));
            pieces.push(Piece::Prompt {
                label: label.chars().take(79).collect(),
                quote: false,
            });
            written_nonspace = true;
            rest = tail;
            continue;
        }
        if let Some(after) = rest.strip_prefix("view") {
            let mut flags = view.unwrap_or_default();
            rest = after;
            if let Some(inner) = after.strip_prefix('{') {
                let (body, after_body) = inner.split_once('}').unwrap_or((inner, ""));
                let mut tail = body;
                while !tail.is_empty() {
                    tail = if let Some(next) = tail.strip_prefix("ascii") {
                        flags.hex = Some(false);
                        next
                    } else if let Some(next) = tail.strip_prefix("hex") {
                        flags.hex = Some(true);
                        next
                    } else if let Some(next) = tail.strip_prefix("nroff") {
                        flags.nroff = Some(true);
                        next
                    } else if let Some(next) = tail.strip_prefix("unform") {
                        flags.nroff = Some(false);
                        next
                    } else {
                        let mut chars = tail.chars();
                        chars.next();
                        chars.as_str()
                    };
                }
                rest = after_body;
            }
            view = Some(flags);
            continue;
        }
        // `check_format_cd` пропускає «cd» і ще один знак.
        if rest.starts_with("cd") {
            cd = Some(String::new());
            let mut chars = rest.chars();
            for _ in 0..3 {
                chars.next();
            }
            rest = chars.as_str();
            continue;
        }
        if let Some(after) = rest.strip_prefix("var{")
            && let Some((body, tail)) = after.split_once('}')
            && let Some((name, default)) = body.rsplit_once(':')
            && !name.is_empty()
        {
            shell.push_str(&std::env::var(name).unwrap_or_else(|_| default.to_string()));
            rest = tail;
            continue;
        }
        let mut chars = rest.chars();
        let Some(key) = chars.next() else {
            break;
        };
        rest = chars.as_str();
        let text = if key == 'f' {
            Some(if cd.is_some() {
                file.to_string()
            } else {
                name_quote(file)
            })
        } else {
            expand_format(key, cd.is_none(), ctx)
        };
        if let Some(text) = text {
            match cd.as_mut() {
                Some(buffer) => buffer.push_str(&text),
                None => shell.push_str(&text),
            }
        }
        written_nonspace = true;
    }

    // `exec_get_export_variables`.
    let mut header = String::from("#! /bin/sh\n\n");
    header.push_str(&format!(
        "MC_EXT_FILENAME={}\nexport MC_EXT_FILENAME\n",
        name_quote(file)
    ));
    for (key, name, quoted) in [
        ('p', "MC_EXT_BASENAME", false),
        ('d', "MC_EXT_CURRENTDIR", false),
        ('s', "MC_EXT_SELECTED", true),
        ('t', "MC_EXT_ONLYTAGGED", true),
    ] {
        if let Some(text) = expand_format(key, true, ctx) {
            let text = if quoted { format!("\"{text}\"") } else { text };
            header.push_str(&format!("{name}={text}\nexport {name}\n"));
        }
    }
    pieces.insert(0, Piece::Text(header));
    pieces.push(Piece::Text(shell));
    // `exec_extension_cd`: хвостові пробіли геть.
    let cd = cd.map(|b| b.trim_end().to_string());
    ExtCommand {
        script: Script {
            pieces,
            view: view.is_some(),
            unmark_current: false,
            unmark_other: false,
        },
        view,
        cd,
        written_nonspace,
    }
}

#[cfg(test)]
mod tests {
    /// Регулярки вшитих правил — з розекранованим `\\.`: `.tar.gz` має дію View.
    #[test]
    fn екранування_ini() {
        assert_eq!(super::unescape(r"\\.t(ar\\.gz)$ a\sb"), r"\.t(ar\.gz)$ a b");
        let ini = super::ExtIni::parse(&super::ExtIni::builtin_text());
        let view = ini.command(std::path::Path::new("/nonexistent/a.tar.gz"), Default::default(), super::Action::View);
        assert!(view.as_ref().is_some_and(|v| v.contains("archive.sh view tar.gz")), "{view:?}");
    }

    use super::*;
    use crate::macros::PanelInfo;

    const INI: &str = "[mc.ext.ini]\nVersion=4.0\n\n[tar.gzip]\nRegex=\\.t([gp]?z|ar\\.g?[zZ])$\nInclude=tar.gz\n\n[tar]\nShell=.tar\nShellIgnoreCase=true\nOpen=%cd %p/utar://\nView=%view{ascii} archive.sh view tar\n\n[Include/tar.gz]\nOpen=%cd %p/utgz://\nView=%view{ascii} archive.sh view tar.gz\n\n[Default]\nOpen=\nView=\nEdit=vi %f\n";

    /// R-129: файл, що росте, дає повтору інші розмір і час — повтор бере
    /// тип, щойно визначений для цього запиту, і не просить `file` знову.
    #[test]
    fn повтор_бере_щойно_визначений_тип() {
        let ini = ExtIni::parse("[mc.ext.ini]\nVersion=4.0\n\n[log]\nType=text\nView=less %f\n\n[Default]\nView=\n");
        let p = Path::new("/nonexistent/build.log");
        let first = FileFacts { is_dir: false, size: 10, mtime: 1 };
        assert!(matches!(ini.lookup(p, first, Action::View), Lookup::NeedsType));
        ini.remember_type(p, first, "ASCII text".into());
        let grown = FileFacts { is_dir: false, size: 20, mtime: 2 };
        assert!(matches!(ini.lookup(p, grown, Action::View), Lookup::Found(Some(_))));
    }

    #[test]
    fn вшиті_правила_без_змінних_збірки() {
        let text = ExtIni::builtin_text();
        assert!(!text.contains("@EXTHELPERSDIR@"));
        let ini = ExtIni::parse(&text);
        assert!(ini.group(DESCR_GROUP).is_some());
        assert!(ini.groups.len() > 100);
        // Помічники — з нашого каталогу, не з `/usr/lib/mc`.
        assert!(!text.contains("/usr/lib/mc"));
        let tar = ini.command(Path::new("/nonexistent/a.tar"), Default::default(), Action::View).unwrap();
        assert!(tar.contains(&*helpers_dir().to_string_lossy()));
    }

    #[test]
    fn пошук_секції_і_include() {
        let ini = ExtIni::parse(INI);
        let p = Path::new("/nonexistent/a.tar.gz");
        assert_eq!(ini.command(p, Default::default(), Action::Open).as_deref(), Some("%cd %p/utgz://"));
        let p = Path::new("/nonexistent/A.TAR");
        assert_eq!(ini.command(p, Default::default(), Action::View).as_deref(), Some("%view{ascii} archive.sh view tar"));
        // Порожня дія секції не бере запасну з Default.
        assert_eq!(ini.command(Path::new("/nonexistent/x.txt"), Default::default(), Action::Open), None);
        // Дії нема в секції — з Default.
        assert_eq!(ini.command(p, Default::default(), Action::Edit).as_deref(), Some("vi %f"));
    }

    #[test]
    fn розгортання_cd_і_view() {
        let panel = PanelInfo {
            cwd: "/tmp".into(),
            name: Some("a b.tar".into()),
            mode: Some(0o100644),
            marked: vec![],
        };
        let ctx = MacroContext {
            current: &panel,
            other: None,
        };
        let cmd = expand("%cd %p/utar://", "/tmp/a b.tar", &ctx);
        assert_eq!(cmd.cd.as_deref(), Some("a b.tar/utar://"));
        let cmd = expand("%view{hex} cat %f", "a b.tar", &ctx);
        assert_eq!(cmd.view, Some(ViewFlags { hex: Some(true), nroff: None }));
        assert!(cmd.script.text(&[]).ends_with(" cat a\\ b.tar"));
        let cmd = expand("%view{ascii}", "a b.tar", &ctx);
        assert!(!cmd.written_nonspace);
    }
}
