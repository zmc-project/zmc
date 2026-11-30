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

/// `~` і `$ЗМІННІ`; `\~` на початку — буквальна тильда. `home` і `env` —
/// хоста, де лежать файли.
fn expand(raw: &str, home: Option<&Path>, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let mut text = raw.trim().to_string();
    if let Some(rest) = text.strip_prefix("\\~") {
        return PathBuf::from(format!("~{rest}"));
    }
    if let Some(rest) = text.strip_prefix('~')
        && let Some(home) = home
    {
        text = format!("{}{rest}", home.display());
    }
    // Один прохід зліва направо: підставлене не переглядається, тож
    // `A='x$A'` не росте без кінця, а `$` без імені лишається знаком і не
    // зупиняє решти (codeReview261008 WGF #50).
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some((before, after)) = rest.split_once('$') {
        out.push_str(before);
        let len = after.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(after.len());
        let (name, tail) = after.split_at_checked(len).unwrap_or((after, ""));
        if name.is_empty() {
            out.push('$');
        } else {
            out.push_str(&env(name).unwrap_or_default());
        }
        rest = tail;
    }
    out.push_str(rest);
    PathBuf::from(out)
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
fn resolve(raw: &str, base: &VfsPath, absolute: Absolute, home: Option<&Path>, env: &dyn Fn(&str) -> Option<String>) -> Result<VfsPath, BadAddress> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(base.clone());
    }
    if is_address(raw) {
        let path = VfsPath::parse(raw).ok_or_else(|| BadAddress(raw.to_string()))?;
        // Файл архіву чи документа, набраний відносно чи з `~`, — від
        // каталогу панелі, як звичайний шлях (`vfs_canon` MC): інакше
        // Opsbox шукав би його від власного робочого каталогу.
        return Ok(resolve_outermost(path, &|file| match file.to_str() {
            Some(text) if !text.is_empty() => resolve_plain(text, base, absolute, home, env),
            _ => VfsPath::Local(file.to_path_buf()),
        }));
    }
    Ok(resolve_plain(raw, base, absolute, home, env))
}

/// Звичайний шлях (не адреса) → шлях VFS відносно `base`.
fn resolve_plain(raw: &str, base: &VfsPath, absolute: Absolute, home: Option<&Path>, env: &dyn Fn(&str) -> Option<String>) -> VfsPath {
    let path = expand(raw, home, env);
    if !path.is_absolute() {
        return base.join(path);
    }
    match absolute {
        Absolute::SameHost => base.with_path_on_machine(&path),
        _ => VfsPath::Local(path),
    }
}

/// Шлях усередині файла, де найзовнішній локальний файл замінено на
/// `local(файл)`; решта — як є.
fn resolve_outermost(path: VfsPath, local: &dyn Fn(&Path) -> VfsPath) -> VfsPath {
    match path {
        VfsPath::Archive { file, inner } => VfsPath::Archive { file: Box::new(resolve_outermost(*file, local)), inner },
        VfsPath::Markdown { file, inner } => VfsPath::Markdown { file: Box::new(resolve_outermost(*file, local)), inner },
        VfsPath::Local(file) => local(&file),
        other => other,
    }
}

impl McShell {
    /// Рядок людини → шлях VFS відносно `base`. Порожній — сама `base`.
    pub(crate) fn resolve_user_path(&self, raw: &str, base: &VfsPath, absolute: Absolute) -> Result<VfsPath, BadAddress> {
        resolve(raw, base, absolute, self.host_facts().home().as_deref(), &|name| self.host_var(name))
    }

    /// Ціль Copy / Move: лише `~`, без `$ЗМІННИХ` — як MC, де ціль
    /// копіювання розгортає тільки тильду: `price$1` лишається `price$1`
    /// (codeReview260927 WGF #64).
    pub(crate) fn resolve_copy_target(&self, raw: &str, side: Side) -> Result<VfsPath, BadAddress> {
        let base = self.list(side).cwd.clone();
        resolve(raw, &base, Absolute::Local, self.host_facts().home().as_deref(), &|name| Some(format!("${name}")))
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

/// Збережений рядок шляху (історія файлів, hotlist, валіза) → шлях VFS:
/// адреса розбирається, решта — локальний шлях. Адреса, що не
/// розбирається, — `None`, а не локальний файл з іменем `sftp:`.
pub(crate) fn parse_stored_path(text: &str) -> Option<VfsPath> {
    VfsPath::parse(text)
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

    /// archReview261011 §9.4: адреса розділу Markdown — адреса, як і архів.
    #[test]
    fn адреса_розділу_markdown() {
        assert!(is_address("/doc/spec.md/md://01 A"));
        assert!(is_address("/a.tar/utar://x"));
        assert!(!is_address("/home/u/md"));
    }

    fn sftp() -> VfsPath {
        VfsPath::parse("sftp://u@h/home/u").unwrap()
    }

    fn r(raw: &str, base: &VfsPath, absolute: Absolute) -> VfsPath {
        resolve(raw, base, absolute, Some(Path::new("/home/me")), &env).unwrap()
    }

    /// 260929 #82: адреса, що не розбирається, — помилка, а не каталог панелі.
    #[test]
    fn bad_address_is_an_error() {
        let base = local("/work");
        assert_eq!(resolve("sftp://", &base, Absolute::Local, None, &env), Err(BadAddress("sftp://".into())));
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

    #[test]
    fn stored() {
        assert_eq!(parse_stored_path("/a/b"), Some(local("/a/b")));
        assert!(matches!(parse_stored_path("sftp://u@h/a"), Some(VfsPath::Sftp { .. })));
    }
}
