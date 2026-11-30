//! Шлях VFS (I-21.2): де лежить запис — на диску, в архіві чи на сервері.
//! Текстова форма сумісна з MC: `/шлях/архів.tar/utar://всередині`,
//! `sftp://користувач@машина:порт/шлях`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Сервер SFTP: хто, куди, який порт. Ім'я машини — як його назвала людина:
/// `~/.ssh/config` розгортає його при підключенні.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Server {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

impl Server {
    /// Розбір `[користувач@]машина[:порт]` — зворотне до [`Server::label`].
    pub fn parse(text: &str) -> Option<Self> {
        parse_authority(text).filter(|(_, password)| password.is_none()).map(|(server, _)| server)
    }

    /// `користувач@машина[:порт]`.
    pub fn label(&self) -> String {
        // Адреса IPv6 — у дужках, як в URI: інакше її двокрапки не
        // відрізнити від порту.
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        let mut label = match &self.user {
            Some(user) => format!("{user}@{host}"),
            None => host,
        };
        if let Some(port) = self.port {
            label.push_str(&format!(":{port}"));
        }
        label
    }
}

/// Місце документа (SPEC transitions TS-9.1): файл чи документ без імені,
/// що ще не має файла (`edit_cmd_new`) — окремим видом, а не порожнім
/// шляхом.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DocPlace {
    Path(VfsPath),
    Unnamed,
}

impl DocPlace {
    /// Файл документа; `None` — без імені.
    pub fn path(&self) -> Option<&VfsPath> {
        match self {
            DocPlace::Path(path) => Some(path),
            DocPlace::Unnamed => None,
        }
    }

    pub fn is_unnamed(&self) -> bool {
        matches!(self, DocPlace::Unnamed)
    }

    /// Для показу: шлях; без імені — порожньо.
    pub fn display(&self) -> String {
        self.path().map(VfsPath::display).unwrap_or_default()
    }

    /// Для заголовків і питань: шлях; без імені — `[NoName]`, як у MC
    /// (`editcmd.c:1521`).
    pub fn title(&self) -> String {
        self.path().map_or_else(|| "[NoName]".to_string(), VfsPath::display)
    }

    /// Файл на цій машині; без імені — `None`.
    pub fn as_local(&self) -> Option<&Path> {
        self.path().and_then(VfsPath::as_local)
    }

    pub fn parent(&self) -> Option<VfsPath> {
        self.path().and_then(VfsPath::parent)
    }

    pub fn file_name(&self) -> Option<OsString> {
        self.path().and_then(VfsPath::file_name)
    }
}

impl From<VfsPath> for DocPlace {
    fn from(path: VfsPath) -> Self {
        DocPlace::Path(path)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum VfsPath {
    Local(PathBuf),
    /// Архів і каталог усередині (без `/` по краях). Сам архів — будь-де:
    /// на диску, на сервері, в іншому архіві.
    Archive { file: Box<VfsPath>, inner: String },
    /// Markdown-документ як каталог розділів (SPEC §21.5b) і шлях усередині
    /// (без `/` по краях). Документ — будь-де, як і архів.
    Markdown { file: Box<VfsPath>, inner: String },
    /// Абсолютний шлях на сервері SFTP.
    Sftp { server: Server, path: String },
    /// Абсолютний шлях на хості, де працює інший Opsbox (`ops://`, SPEC
    /// pult-opsbox розділ 14).
    Ops { server: Server, path: String },
}

/// Простір шляху (OP-7.1): носій, у межах якого мають сенс тотожність
/// файлів і вкладеність каталогів. Сервер SFTP чи хост Opsbox — разом із
/// користувачем і портом: інший обліковий запис — інше з'єднання й інший
/// Opsbox. Архів і документ Markdown — кожен сам собі простір, названий
/// файлом, у якому лежить.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Space {
    Local,
    Sftp { server: Server },
    Ops { server: Server },
    Archive { outer: Box<VfsPath> },
    Markdown { file: Box<VfsPath> },
}

/// Префікс шляху SFTP у синтаксисі MC.
pub const SFTP_PREFIX: &str = "sftp://";
/// Префікс шляху Opsbox іншого хоста.
pub const OPS_PREFIX: &str = "ops://";
/// Префікс шляху всередині tar у синтаксисі MC.
pub const TAR_PREFIX: &str = "/utar://";
/// Префікс шляху всередині Markdown-документа (MD-2.1).
pub const MD_PREFIX: &str = "/md://";

impl From<PathBuf> for VfsPath {
    fn from(path: PathBuf) -> Self {
        VfsPath::Local(path)
    }
}

impl From<&Path> for VfsPath {
    fn from(path: &Path) -> Self {
        VfsPath::Local(path.to_path_buf())
    }
}

impl VfsPath {
    /// Розбір текстової форми MC. Звичайний шлях — локальний.
    pub fn parse(text: &str) -> Option<Self> {
        Self::parse_with_password(text).map(|(path, _)| path)
    }

    /// Розбір текстової форми MC разом із паролем: пароль стоїть лише в
    /// адресі сервера, з якої шлях починається (`sftp://u:пароль@h/d/a.tar/utar://x`,
    /// I-21.2), повертається окремо й у шлях не потрапляє.
    pub fn parse_with_password(text: &str) -> Option<(Self, Option<String>)> {
        // Останній `utar://` чи `md://` — найглибший архів чи документ;
        // ліворуч від нього — шлях до самого файла, хоч і в іншому архіві чи
        // на сервері (MD-2.1).
        let tar = text.rfind(TAR_PREFIX);
        let md = text.rfind(MD_PREFIX);
        if let Some(at) = md.filter(|md| tar.is_none_or(|tar| *md > tar)) {
            let (file, inner) = text.split_at_checked(at)?;
            let (file, password) = Self::parse_with_password(file)?;
            let inner = normalize_inner(inner.strip_prefix(MD_PREFIX)?);
            return Some((VfsPath::Markdown { file: Box::new(file), inner }, password));
        }
        if let Some(at) = tar {
            let (file, inner) = text.split_at_checked(at)?;
            let (file, password) = Self::parse_with_password(file)?;
            let inner = normalize_inner(inner.strip_prefix(TAR_PREFIX)?);
            return Some((VfsPath::Archive { file: Box::new(file), inner }, password));
        }
        let trimmed = text.trim_start_matches('/');
        if let Some(rest) = trimmed.strip_prefix(SFTP_PREFIX) {
            return Self::parse_sftp_with_password(rest);
        }
        if let Some(rest) = trimmed.strip_prefix(OPS_PREFIX) {
            return match Self::parse_sftp_with_password(rest)? {
                (VfsPath::Sftp { server, path }, password) => Some((VfsPath::Ops { server, path }, password)),
                _ => None,
            };
        }
        Some((VfsPath::Local(PathBuf::from(text)), None))
    }

    /// `[користувач[:пароль]@]машина[:порт][/шлях]` — пароль повертається
    /// окремо: у шлях він не потрапляє.
    pub fn parse_sftp_with_password(rest: &str) -> Option<(Self, Option<String>)> {
        let (authority, path) = match rest.find('/') {
            Some(i) => rest.split_at_checked(i)?,
            None => (rest, "/"),
        };
        let (server, password) = parse_authority(authority)?;
        Some((VfsPath::Sftp { server, path: normalize_remote(path) }, password))
    }

    /// Текстова форма MC (F-11.10).
    pub fn display(&self) -> String {
        match self {
            VfsPath::Local(path) => path.to_string_lossy().into_owned(),
            VfsPath::Archive { file, inner } => format!("{}{TAR_PREFIX}{inner}", file.display()),
            VfsPath::Markdown { file, inner } => format!("{}{MD_PREFIX}{inner}", file.display()),
            VfsPath::Sftp { server, path } => format!("{SFTP_PREFIX}{}{path}", server.label()),
            VfsPath::Ops { server, path } => format!("{OPS_PREFIX}{}{path}", server.label()),
        }
    }

    pub fn as_local(&self) -> Option<&Path> {
        match self {
            VfsPath::Local(path) => Some(path),
            _ => None,
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, VfsPath::Local(_))
    }

    pub fn join(&self, name: impl AsRef<OsStr>) -> Self {
        let name = name.as_ref();
        match self {
            VfsPath::Local(path) => VfsPath::Local(path.join(name)),
            VfsPath::Archive { file, inner } => VfsPath::Archive {
                file: file.clone(),
                inner: normalize_inner(&join_str(inner, &name.to_string_lossy())),
            },
            VfsPath::Markdown { file, inner } => VfsPath::Markdown {
                file: file.clone(),
                inner: normalize_inner(&join_str(inner, &name.to_string_lossy())),
            },
            VfsPath::Sftp { server, path } => VfsPath::Sftp {
                server: server.clone(),
                path: normalize_remote(&format!("{}/{}", path.trim_end_matches('/'), name.to_string_lossy())),
            },
            VfsPath::Ops { server, path } => VfsPath::Ops {
                server: server.clone(),
                path: normalize_remote(&format!("{}/{}", path.trim_end_matches('/'), name.to_string_lossy())),
            },
        }
    }

    /// Батьківський каталог; з кореня архіву — каталог, де лежить архів;
    /// у корені сервера — нема.
    pub fn parent(&self) -> Option<Self> {
        match self {
            VfsPath::Local(path) => path.parent().map(|p| VfsPath::Local(p.to_path_buf())),
            VfsPath::Archive { file, inner } if inner.is_empty() => file.parent(),
            VfsPath::Archive { file, inner } => Some(VfsPath::Archive {
                file: file.clone(),
                inner: inner.rsplit_once('/').map_or(String::new(), |(p, _)| p.to_string()),
            }),
            VfsPath::Markdown { file, inner } if inner.is_empty() => file.parent(),
            VfsPath::Markdown { file, inner } => Some(VfsPath::Markdown {
                file: file.clone(),
                inner: inner.rsplit_once('/').map_or(String::new(), |(p, _)| p.to_string()),
            }),
            VfsPath::Sftp { path, .. } | VfsPath::Ops { path, .. } if path == "/" => None,
            VfsPath::Sftp { server, path } => Some(VfsPath::Sftp { server: server.clone(), path: remote_parent(path) }),
            VfsPath::Ops { server, path } => Some(VfsPath::Ops { server: server.clone(), path: remote_parent(path) }),
        }
    }

    /// Останній компонент.
    pub fn file_name(&self) -> Option<OsString> {
        match self {
            VfsPath::Local(path) => path.file_name().map(OsStr::to_os_string),
            VfsPath::Archive { file, inner } if inner.is_empty() => file.file_name(),
            VfsPath::Archive { inner, .. } => inner.rsplit('/').next().map(OsString::from),
            VfsPath::Markdown { file, inner } if inner.is_empty() => file.file_name(),
            VfsPath::Markdown { inner, .. } => inner.rsplit('/').next().map(OsString::from),
            VfsPath::Sftp { path, .. } | VfsPath::Ops { path, .. } => path
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|n| !n.is_empty())
                .map(OsString::from),
        }
    }

    /// Простір, у якому лежить шлях (OP-7.1): той самий простір — той самий
    /// носій для тотожності файлів, вкладеності каталогів і посилань. Одне
    /// визначення на всіх: рушій, MakeLink, пошук.
    pub fn space(&self) -> Space {
        match self {
            VfsPath::Local(_) => Space::Local,
            VfsPath::Sftp { server, .. } => Space::Sftp { server: server.clone() },
            VfsPath::Ops { server, .. } => Space::Ops { server: server.clone() },
            VfsPath::Archive { file, .. } => Space::Archive { outer: file.clone() },
            VfsPath::Markdown { file, .. } => Space::Markdown { file: file.clone() },
        }
    }

    /// З кореня цього місця є куди вийти (OP-7.3): корінь сервера чи
    /// іншого хоста виводить туди, звідки підключились. Панель показує `..`,
    /// коли є [`parent`](Self::parent) чи ця ознака.
    pub fn leaves_root(&self) -> bool {
        matches!(self, VfsPath::Sftp { .. } | VfsPath::Ops { .. })
    }

    /// Сервер місця (SPEC transitions TS-9.1): SFTP чи хост `ops://`; архів
    /// і документ — сервер файла, у якому вони лежать. `None` — ця машина.
    pub fn server(&self) -> Option<&Server> {
        match self.outermost() {
            VfsPath::Sftp { server, .. } | VfsPath::Ops { server, .. } => Some(server),
            _ => None,
        }
    }

    /// Інший абсолютний шлях `path` на тій самій машині, що й це місце
    /// (TS-9.1): на сервері — того самого сервера, інакше — локальний.
    pub fn with_path_on_machine(&self, path: &Path) -> VfsPath {
        let text = || path.to_string_lossy().into_owned();
        match self.outermost() {
            VfsPath::Sftp { server, .. } => VfsPath::Sftp { server: server.clone(), path: text() },
            VfsPath::Ops { server, .. } => VfsPath::Ops { server: server.clone(), path: text() },
            _ => VfsPath::Local(path.to_path_buf()),
        }
    }

    /// Для архіву — найзовнішній архів як файл на диску чи сервері; решта —
    /// сам шлях.
    pub fn outermost(&self) -> &VfsPath {
        match self {
            VfsPath::Archive { file, .. } | VfsPath::Markdown { file, .. } => file.outermost(),
            other => other,
        }
    }

    /// Шлях лежить у `base` чи дорівнює йому.
    pub fn starts_with(&self, base: &Self) -> bool {
        match (self, base) {
            (VfsPath::Local(a), VfsPath::Local(b)) => a.starts_with(b),
            (VfsPath::Archive { file: fa, inner: a }, VfsPath::Archive { file: fb, inner: b })
            | (VfsPath::Markdown { file: fa, inner: a }, VfsPath::Markdown { file: fb, inner: b }) => {
                fa == fb && (b.is_empty() || a == b || a.starts_with(&format!("{b}/")))
            }
            (VfsPath::Sftp { server: sa, path: a }, VfsPath::Sftp { server: sb, path: b })
            | (VfsPath::Ops { server: sa, path: a }, VfsPath::Ops { server: sb, path: b }) => {
                sa == sb && (b == "/" || a == b || a.starts_with(&format!("{}/", b.trim_end_matches('/'))))
            }
            _ => false,
        }
    }
}

/// Єдиний розбір `[користувач[:пароль]@]машина[:порт]` (OP-7.4): ім'я
/// користувача — до останньої `@` (буває з `@` і `+`: пошта, LDAP), адреса
/// IPv6 — у дужках, як в URI.
fn parse_authority(authority: &str) -> Option<(Server, Option<String>)> {
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((userinfo, hostport)) => (Some(userinfo), hostport),
        None => (None, authority),
    };
    let (user, password) = match userinfo {
        Some(info) => match info.split_once(':') {
            Some((user, password)) => (Some(user.to_string()), Some(password.to_string())),
            None => (Some(info.to_string()), None),
        },
        None => (None, None),
    };
    // `[адреса IPv6]` з портом чи без (codeReview260929 WGF #92).
    let (host, port, ipv6) = match hostport.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((host, "")) => (host, None, true),
        Some((host, port)) => (host, Some(port.strip_prefix(':')?.parse().ok()?), true),
        None => match hostport.rsplit_once(':') {
            Some((host, port)) => (host, Some(port.parse().ok()?), false),
            None => (hostport, None, false),
        },
    };
    let valid = |s: &str, extra: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || "._-".contains(c) || extra.contains(c));
    let host_ok = if ipv6 { valid(host, ":") && host.contains(':') } else { valid(host, "") };
    if !host_ok || user.as_deref().is_some_and(|u| !valid(u, "@+")) {
        return None;
    }
    let server = Server {
        user: user.filter(|u| !u.is_empty()),
        host: host.to_string(),
        port,
    };
    Some((server, password))
}

fn join_str(base: &str, name: &str) -> String {
    if base.is_empty() { name.to_string() } else { format!("{base}/{name}") }
}

/// Шлях усередині архіву чи документа: `.` і порожні частини геть, `..`
/// знімає частину й вище кореня не веде (I-21.3), як `normalize_remote`;
/// без `/` по краях.
fn normalize_inner(inner: &str) -> String {
    normalize_remote(inner).trim_start_matches('/').to_string()
}

/// `..` і `.` у віддаленому шляху розв'язуються тут: сервер не має бачити
/// шлях, що виходить за корінь (I-21.3).
fn normalize_remote(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn текстова_форма_туди_й_назад() {
        for text in ["/home/u", "/a/b.tar/utar://x/y", "sftp://u@h:2222/var/log"] {
            assert_eq!(VfsPath::parse(text).unwrap().display(), text);
        }
        assert_eq!(VfsPath::parse("sftp://h").unwrap().display(), "sftp://h/");
    }

    /// Пароль сервера — із зовнішньої частини, архів в архіві на сервері
    /// розбирається тим самим розбором, що й без пароля (I-21.2, R-28).
    #[test]
    fn пароль_зовнішньої_адреси_й_архів_усередині() {
        let (path, password) = VfsPath::parse_with_password("sftp://u:secret@h/d/a.tar/utar://x/b.tgz/utar://y").unwrap();
        assert_eq!(password.as_deref(), Some("secret"));
        assert_eq!(path, VfsPath::parse("sftp://u@h/d/a.tar/utar://x/b.tgz/utar://y").unwrap());
        let (path, password) = VfsPath::parse_with_password("ops://u:p@h/n.md/md://01 A").unwrap();
        assert_eq!(password.as_deref(), Some("p"));
        assert_eq!(path.display(), "ops://u@h/n.md/md://01 A");
        assert!(matches!(path.outermost(), VfsPath::Ops { .. }));
        assert_eq!(VfsPath::parse_with_password("/a.tar/utar://x").unwrap().1, None);
    }

    #[test]
    fn пароль_не_потрапляє_в_шлях() {
        let (path, password) = VfsPath::parse_sftp_with_password("u:secret@h/x").unwrap();
        assert_eq!(password.as_deref(), Some("secret"));
        assert_eq!(path.display(), "sftp://u@h/x");
    }

    #[test]
    fn батьки_й_імена() {
        let root = VfsPath::parse("sftp://h/").unwrap();
        assert_eq!(root.parent(), None);
        let log = root.join("var").join("log");
        assert_eq!(log.display(), "sftp://h/var/log");
        assert_eq!(log.parent().unwrap().display(), "sftp://h/var");
        assert_eq!(log.file_name().unwrap(), "log");
        assert_eq!(root.join("..").display(), "sftp://h/");
        let arc = VfsPath::parse("/d/a.tar/utar://").unwrap();
        assert_eq!(arc.parent(), Some(VfsPath::Local(PathBuf::from("/d"))));
        assert_eq!(arc.join("x").join("y").parent().unwrap().display(), "/d/a.tar/utar://x");
    }

    /// `..` і `.` в архіві й документі розв'язуються при розборі й
    /// приєднанні і з кореня провайдера не виводять (I-21.3).
    #[test]
    fn крапки_в_архіві() {
        assert_eq!(VfsPath::parse("/a.tar/utar://../../etc").unwrap().display(), "/a.tar/utar://etc");
        assert_eq!(VfsPath::parse("/a.tar/utar://x/./y/../z/").unwrap().display(), "/a.tar/utar://x/z");
        assert_eq!(VfsPath::parse("/d.md/md://01 A/..").unwrap().display(), "/d.md/md://");
        let dir = VfsPath::parse("/a.tar/utar://x/y").unwrap();
        assert_eq!(dir.join("../..").display(), "/a.tar/utar://");
        assert_eq!(dir.join("../../..").display(), "/a.tar/utar://");
        assert_eq!(dir.join("..").join("w").display(), "/a.tar/utar://x/w");
    }

    #[test]
    fn архів_в_архіві_й_на_сервері() {
        let text = "sftp://h/d/a.tar/utar://x/b.tgz/utar://y";
        let nested = VfsPath::parse(text).unwrap();
        assert_eq!(nested.display(), text);
        let VfsPath::Archive { file, inner } = &nested else { panic!() };
        assert_eq!(inner, "y");
        assert_eq!(file.display(), "sftp://h/d/a.tar/utar://x/b.tgz");
        let root = nested.parent().unwrap();
        assert_eq!(root.display(), "sftp://h/d/a.tar/utar://x/b.tgz/utar://");
        assert_eq!(root.parent().unwrap().display(), "sftp://h/d/a.tar/utar://x");
        assert_eq!(nested.outermost().display(), "sftp://h/d/a.tar");
    }

    #[test]
    fn документ_markdown_як_каталог() {
        let text = "/doc/spec.md/md://03 VFS/02 tarfs.md";
        let path = VfsPath::parse(text).unwrap();
        assert_eq!(path.display(), text);
        let VfsPath::Markdown { file, inner } = &path else { panic!() };
        assert_eq!(inner, "03 VFS/02 tarfs.md");
        assert_eq!(file.display(), "/doc/spec.md");
        let root = path.parent().unwrap().parent().unwrap();
        assert_eq!(root.display(), "/doc/spec.md/md://");
        assert_eq!(root.parent().unwrap().display(), "/doc");
        assert_eq!(root.file_name().unwrap(), "spec.md");
        // Документ в архіві: найглибший префікс — `md://`.
        let nested = VfsPath::parse("/d/a.tar/utar://x/doc.md/md://01 A.md").unwrap();
        let VfsPath::Markdown { file, .. } = &nested else { panic!() };
        assert!(matches!(**file, VfsPath::Archive { .. }));
    }
}

/// Батько абсолютного шляху на сервері.
fn remote_parent(path: &str) -> String {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
    }
}

#[cfg(test)]
mod address_tests {
    use super::*;

    #[test]
    fn ipv6_і_користувач_з_собачкою() {
        let VfsPath::Sftp { server, path } = VfsPath::parse("sftp://[::1]:2222/x").unwrap() else { panic!() };
        assert_eq!((server.host.as_str(), server.port, path.as_str()), ("::1", Some(2222), "/x"));
        assert_eq!(server.label(), "[::1]:2222");
        let VfsPath::Sftp { server, .. } = VfsPath::parse("sftp://a+b@corp@host/").unwrap() else { panic!() };
        assert_eq!(server.user.as_deref(), Some("a+b@corp"));
        assert_eq!(VfsPath::parse(&VfsPath::parse("sftp://[fe80::1]/a").unwrap().display()), VfsPath::parse("sftp://[fe80::1]/a"));
    }

    #[test]
    fn розбір_адреси_сервера() {
        let server = Server::parse("user@[::1]:22").unwrap();
        assert_eq!((server.user.as_deref(), server.host.as_str(), server.port), (Some("user"), "::1", Some(22)));
        let server = Server::parse("a@b@host").unwrap();
        assert_eq!((server.user.as_deref(), server.host.as_str(), server.port), (Some("a@b"), "host", None));
        let server = Server::parse("h:2222").unwrap();
        assert_eq!((server.user, server.host.as_str(), server.port), (None, "h", Some(2222)));
        // Пароль в адресі мультиплексора не буває.
        assert_eq!(Server::parse("u:secret@h"), None);
        for text in ["u@h", "[fe80::1]:22", "a+b@corp@h:1"] {
            assert_eq!(Server::parse(text).unwrap().label(), text);
        }
    }
}

#[cfg(test)]
mod space_tests {
    use super::*;

    fn space(text: &str) -> Space {
        VfsPath::parse(text).unwrap().space()
    }

    #[test]
    fn простір_кожного_виду() {
        assert_eq!(space("/a"), Space::Local);
        assert_eq!(space("/a"), space("/b/c"));
        let server = Server { user: Some("u".into()), host: "h".into(), port: Some(22) };
        assert_eq!(space("sftp://u@h:22/x"), Space::Sftp { server: server.clone() });
        assert_eq!(space("sftp://u@h:22/x"), space("sftp://u@h:22/"));
        assert_ne!(space("sftp://u@h:22/x"), space("sftp://h:22/x"));
        assert_ne!(space("sftp://h/x"), space("sftp://h:2222/x"));
        assert_eq!(space("ops://u@h:22/x"), Space::Ops { server });
        assert_ne!(space("ops://h/x"), space("sftp://h/x"));
        assert_eq!(space("/d/a.tar/utar://x"), Space::Archive { outer: Box::new(VfsPath::parse("/d/a.tar").unwrap()) });
        assert_eq!(space("/d/a.tar/utar://x"), space("/d/a.tar/utar://y/z"));
        assert_ne!(space("/d/a.tar/utar://x"), space("/d/a.tar/utar://x/b.tgz/utar://"));
        assert_eq!(space("/d/s.md/md://A"), Space::Markdown { file: Box::new(VfsPath::parse("/d/s.md").unwrap()) });
        assert_ne!(space("/d/s.md/md://"), space("/d/t.md/md://"));
    }

    #[test]
    fn з_кореня_сервера_є_куди_вийти() {
        for root in ["ops://h/", "sftp://h/"] {
            let root = VfsPath::parse(root).unwrap();
            assert!(root.parent().is_none() && root.leaves_root());
        }
        assert!(!VfsPath::parse("/").unwrap().leaves_root());
        assert!(!VfsPath::parse("/d/a.tar/utar://").unwrap().leaves_root());
    }
}
