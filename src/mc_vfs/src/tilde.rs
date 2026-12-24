//! Форма шляху з тильдою (SPEC path-forms PF-2, DR-507): для людини й hotlist
//! (DR-447) — локальний шлях у домівці хоста від неї (`~`, `~/proj`), решта —
//! сам шлях. Пара одна: згорнути домівками хоста, розгорнути домівкою хоста;
//! без домівки `~` шляху не дає, а не стає відносним каталогом `~` (R-266).

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use crate::{Stored, VfsPath};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tilde {
    /// Локальний шлях у домівці: решта від неї, без `/` на початку; порожня —
    /// сама домівка.
    Home(PathBuf),
    /// Решта шляхів — як є.
    Path(VfsPath),
}

impl Tilde {
    /// Згорнути домівками хоста (`homes` — як є і справжня, якщо домівка за
    /// симлінком: шлях панелі канонізований). Порівнюються складники шляху,
    /// тож байти не в UTF-8 не губляться, а домівка зі слешем у кінці теж
    /// згортається (R-422). Корінь домівкою не вважається.
    pub fn collapse(path: &VfsPath, homes: &[PathBuf]) -> Tilde {
        if let VfsPath::Local(local) = path {
            for home in homes {
                if home.as_os_str().is_empty() || home.parent().is_none() {
                    continue;
                }
                if let Ok(rest) = local.strip_prefix(home) {
                    return Tilde::Home(rest.to_path_buf());
                }
            }
        }
        Tilde::Path(path.clone())
    }

    /// Розгорнути домівкою хоста; `None` — домівки не знаємо (R-266).
    pub fn expand(&self, home: Option<&Path>) -> Option<VfsPath> {
        match self {
            Tilde::Home(rest) if rest.as_os_str().is_empty() => home.map(|home| VfsPath::Local(home.to_path_buf())),
            Tilde::Home(rest) => home.map(|home| VfsPath::Local(home.join(rest))),
            Tilde::Path(path) => Some(path.clone()),
        }
    }

    /// Для людини: заголовок панелі, підписи.
    pub fn display(&self) -> String {
        match self {
            Tilde::Home(rest) if rest.as_os_str().is_empty() => "~".to_string(),
            Tilde::Home(rest) => format!("~/{}", rest.to_string_lossy()),
            Tilde::Path(path) => path.display(),
        }
    }

    /// Оборотний текст для hotlist; читається [`Tilde::parse`].
    pub fn stored(&self) -> Stored {
        match self {
            Tilde::Home(rest) => {
                let rest = VfsPath::Local(rest.clone()).stored();
                Stored::encoded(if rest.is_empty() { "~".to_string() } else { format!("~/{}", rest.as_str()) })
            }
            Tilde::Path(path) => path.stored(),
        }
    }

    /// Текст hotlist чи набраний у полі запису: `~` і `~/…` — домівка; `~ім'я`
    /// — домівка іншого користувача, якої тут не знаємо, лишається шляхом як
    /// є (як у MC з невідомим користувачем); решта — `VfsPath::parse_stored`.
    pub fn parse(text: &str) -> Option<Tilde> {
        match text.strip_prefix('~') {
            Some("") => Some(Tilde::Home(PathBuf::new())),
            Some(rest) if rest.starts_with('/') => {
                let rest = rest.trim_start_matches('/');
                match VfsPath::parse_stored(rest)? {
                    VfsPath::Local(rest) => Some(Tilde::Home(rest)),
                    // `~/a.tar/utar://x` — шлях усередині файла в домівці:
                    // ця форма лише для каталогів на диску.
                    _ => None,
                }
            }
            _ => VfsPath::parse_stored(text).map(Tilde::Path),
        }
    }

    /// Слово для рядка bash (PF-2.2): `~` і `~/` лишаються, щоб bash розгорнув
    /// тильду, решта — `name_quote` байтів (R-05).
    pub fn shell_word(&self) -> String {
        match self {
            Tilde::Home(rest) if rest.as_os_str().is_empty() => "~".to_string(),
            Tilde::Home(rest) => format!("~/{}", mc_paths::shell::name_quote(rest.as_os_str().as_bytes())),
            Tilde::Path(path) => mc_paths::shell::name_quote(path.to_os_string().as_bytes()),
        }
    }
}

/// `~` чи `~/решта` на початку тексту — решта без `/`; інакше `None`.
/// `~ім'я` сюди не належить.
pub fn home_rest(text: &str) -> Option<&OsStr> {
    match text.strip_prefix('~')? {
        "" => Some(OsStr::new("")),
        rest if rest.starts_with('/') => Some(OsStr::new(rest.trim_start_matches('/'))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(bytes: &[u8]) -> VfsPath {
        VfsPath::Local(PathBuf::from(OsStr::from_bytes(bytes)))
    }

    #[test]
    fn згорнути_й_розгорнути() {
        let homes = [PathBuf::from("/home/u/")];
        assert_eq!(Tilde::collapse(&local(b"/home/u/x"), &homes).display(), "~/x");
        assert_eq!(Tilde::collapse(&local(b"/home/u"), &homes).display(), "~");
        assert_eq!(Tilde::collapse(&local(b"/home/ux"), &homes).display(), "/home/ux");
        assert_eq!(Tilde::collapse(&local(b"/x"), &[PathBuf::from("/")]).display(), "/x");
        // Байти не в UTF-8 — туди й назад.
        let odd = local(b"/home/u/caf\xe9");
        let tilde = Tilde::collapse(&odd, &homes);
        assert_eq!(Tilde::parse(tilde.stored().as_str()), Some(tilde.clone()));
        assert_eq!(tilde.expand(Some(Path::new("/home/u"))), Some(odd));
        // R-266: без домівки `~` шляху не дає.
        assert_eq!(Tilde::parse("~/x").unwrap().expand(None), None);
        assert_eq!(Tilde::parse("~").unwrap().expand(Some(Path::new("/root"))), Some(local(b"/root")));
        assert_eq!(Tilde::parse("~bob/x"), Some(Tilde::Path(local(b"~bob/x"))));
        assert!(matches!(Tilde::parse("sftp://h/x"), Some(Tilde::Path(VfsPath::Sftp { .. }))));
    }

    /// R-05: тильда лишається тильдою, решта екранована.
    #[test]
    fn слово_shell() {
        assert_eq!(Tilde::parse("~/My Docs").unwrap().shell_word(), "~/My\\ Docs");
        assert_eq!(Tilde::parse("~").unwrap().shell_word(), "~");
        assert_eq!(Tilde::parse("/a b").unwrap().shell_word(), "/a\\ b");
        assert_eq!(home_rest("~/x/y"), Some(OsStr::new("x/y")));
        assert_eq!(home_rest("~x"), None);
    }
}
