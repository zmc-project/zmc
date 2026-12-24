//! Табір вікна (bigjob entities EN-6): незмінні адреса й маршрут до Opsbox,
//! з яким працює вікно. Хто питає «табір на цій машині чи ні», питає його
//! самого, і відповідь — про справу, а не про вид табору: як з'єднатися, як
//! показати місце програмам машини Pult, яке місце означає URI з буфера, як
//! правити файл Pult, де живе файл блоку, де працюють мовні сервери.
//!
//! Факти хоста (`HostFacts`) — не частина табору: відповіді, що їх
//! потребують, беруть факти аргументом, а поки фактів нема (переїзд, до
//! з'єднання), — «невідомо».

use std::path::PathBuf;

use futures::future::LocalBoxFuture;
use mc_paths::PultPath;
use mc_vfs::ssh::{Questions, Ssh};
use mc_vfs::{Server, VfsError, VfsPath, VfsResult};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Camp {
    /// Opsbox на машині вікна.
    #[default]
    Pult,
    /// Хост напряму.
    Direct(Server),
    /// Хост через машину валізи (P-9.2); `host` — у термінах `machine`.
    Via { machine: Server, host: Server },
}

thread_local! {
    /// З'єднання з Opsbox цієї машини, почате найпершою дією процесу
    /// (`preconnect`): поки Pult вантажить шрифти, налаштування й тему,
    /// Opsbox уже піднімається. Бере його перше з'єднання з табором
    /// Pult без своєї сесії; інший табір його закриває.
    static EARLY: std::cell::RefCell<Option<smol::Task<std::io::Result<mc_session::socket::Stream>>>> = const { std::cell::RefCell::new(None) };
}

/// Найперша дія процесу Pult: з'єднання з Opsbox цієї машини, паралельно
/// з рештою старту (на екран — лише готове: перший стан раніше).
pub fn preconnect() {
    EARLY.with(|early| *early.borrow_mut() = Some(smol::spawn(mc_session::socket::local(None))));
}

/// Тип подання буфера обміну з точними місцями ZMC (EN-6.4).
pub(crate) const PLACES_MIME: &str = "application/x-zmc-places";

impl Camp {
    /// Табір за машиною валізи (поінтер) і хостом із валізи чи Move camp
    /// (EN-6.2). Порожній хост і `localhost` — сама машина: машина валізи
    /// чи машина Pult. Адреса, що не розбирається, — помилка для людини.
    pub(crate) fn of(machine: Option<&str>, host: &str) -> Result<Self, String> {
        let parse = |text: &str| Server::parse(text.trim()).ok_or_else(|| format!("Cannot use the camp address \"{text}\""));
        let host = host.trim();
        let own = host.is_empty() || host == "localhost";
        Ok(match (machine, own) {
            (None, true) => Camp::Pult,
            (Some(machine), true) => Camp::Direct(parse(machine)?),
            (None, false) => Camp::Direct(parse(host)?),
            // H = M — той самий обліковий запис на машині (PF-6.1, R-122):
            // адреса, якою Pult уже ходить до M, з тим, що H додає.
            (Some(machine), false) => match (parse(machine)?, parse(host)?) {
                (machine, host) if machine.same_account(&host) => Camp::Direct(Server { user: machine.user.or(host.user), host: machine.host, port: machine.port.or(host.port) }),
                (machine, host) => Camp::Via { machine, host },
            },
        })
    }

    /// З'єднання з Opsbox табору (своя сесія — `resume`). Помилка — `Connect`
    /// з текстом для людини чи `Cancelled`, коли вона відмовилась відповідати
    /// `ssh`; `step` — хід установки Opsbox на хост (P-9.3).
    pub(crate) fn connect(&self, resume: Option<u64>, questions: Questions, step: impl Fn(mc_session::remote::Step) + 'static) -> LocalBoxFuture<'static, VfsResult<(mc_session::Connection, mc_session::Driver)>> {
        let (ssh, label) = (self.ssh(), self.label());
        let early = EARLY.with(|early| early.borrow_mut().take());
        Box::pin(async move {
            let Some(ssh) = ssh else {
                let stream = match early.filter(|_| resume.is_none()) {
                    Some(early) => early.await,
                    None => mc_session::socket::local(resume).await,
                };
                let stream = stream.map_err(|err| VfsError::Connect(format!("Cannot start the host process\n{err}")))?;
                return Ok(mc_session::socket::connection(stream));
            };
            let connected = async {
                ssh.open(&questions).await?;
                mc_session::remote::connect(&ssh, resume, &step).await.map_err(VfsError::Connect)
            };
            connected.await.map_err(|err| match err {
                VfsError::Cancelled => err,
                err => VfsError::Connect(format!("Cannot connect to {label}\n{err}")),
            })
        })
    }

    /// Повідомлення на час з'єднання: на машині вікна воно миттєве.
    pub(crate) fn connecting(&self) -> Option<String> {
        match self {
            Camp::Pult => None,
            Camp::Direct(host) | Camp::Via { host, .. } => Some(format!("Connecting to {}", host.label())),
        }
    }

    /// Підпис очікування, поки на хост ставиться Opsbox: з'єднання вже є, а
    /// довго — через передачу.
    pub(crate) fn installing(&self, percent: usize) -> String {
        format!("Installing the host process on {}, {percent}%", self.label())
    }

    /// Підпис табору людині: адреса хоста (без імені користувача, поки
    /// фактів нема).
    pub(crate) fn label(&self) -> String {
        match self {
            Camp::Pult => "the host process".into(),
            Camp::Direct(host) | Camp::Via { host, .. } => host.label(),
        }
    }

    /// Ім'я машини табору: chat Claude Code (CS-4.5), хост, куди ставити
    /// lscode (LC-2.6).
    pub(crate) fn machine_name(&self) -> String {
        match self {
            Camp::Pult => crate::pickup::machine_name(),
            Camp::Direct(host) | Camp::Via { host, .. } => host.label(),
        }
    }

    /// Чи логін Claude Code брати з цієї машини (A-6.2): табір на іншому
    /// хості свого логіну не має.
    pub(crate) fn claude_login_from_pult(&self) -> bool {
        !matches!(self, Camp::Pult)
    }

    /// Каталоги панелей нової сесії: на машині вікна — ті, що в панелях; на
    /// іншому хості каталогів Pult нема — домівка хоста.
    pub(crate) fn panel_dirs(&self, current: [VfsPath; 2], home: &std::path::Path) -> [VfsPath; 2] {
        match self {
            Camp::Pult => current,
            _ => [VfsPath::Local(home.to_path_buf()), VfsPath::Local(home.to_path_buf())],
        }
    }

    /// Каталог панелі, з яким вікно переїздить сюди (Move camp, P-13.3).
    /// Локальний лишається; адреса самого цього хоста — його локальний
    /// каталог; інший хост — `None`: ключі, `known_hosts` і мережа тут чужі, і
    /// підключатися до нього людина не просила. Архів і документ — за місцем
    /// свого файла.
    pub(crate) fn carried(&self, dir: &VfsPath) -> Option<VfsPath> {
        match dir {
            VfsPath::Local(_) => Some(dir.clone()),
            VfsPath::Archive { file, inner } => self.carried(file).map(|file| VfsPath::Archive { file: Box::new(file), inner: inner.clone() }),
            VfsPath::Markdown { file, inner } => self.carried(file).map(|file| VfsPath::Markdown { file: Box::new(file), inner: inner.clone() }),
            VfsPath::Sftp { server, path } | VfsPath::Ops { server, path } => match self {
                Camp::Direct(host) | Camp::Via { host, .. } if server.same_account(host) => Some(VfsPath::Local(mc_vfs::name::to_path(path))),
                _ => None,
            },
        }
    }

    /// Файл Pult як місце табору — лише на таборі цієї машини (EN-6.5).
    pub(crate) fn pult_as_camp(&self, path: &PultPath) -> Option<VfsPath> {
        match self {
            Camp::Pult => Some(VfsPath::Local(path.fs_path().to_path_buf())),
            _ => None,
        }
    }

    /// Файл хоста як файл машини Pult — лише на таборі цієї машини: тоді
    /// Enter відкриває його програмою Pult напряму.
    pub(crate) fn camp_as_pult(&self, path: &VfsPath) -> Option<PultPath> {
        match (self, path) {
            (Camp::Pult, VfsPath::Local(local)) => Some(PultPath::new(local.clone())),
            _ => None,
        }
    }

    /// Файл обміну блоками (`EDIT_HOME_CLIP_FILE`) на хості табору: його
    /// пише й читає Opsbox. На машині вікна — у конфігу Pult; на іншому хості
    /// — у стані ZMC там (`~/.local/state/zmc`). Хоста ще не знаємо —
    /// нема й файла: шлях Pult на хості був би чужим файлом.
    pub(crate) fn clip_file(&self, facts: &mc_panel::Host) -> Option<PathBuf> {
        match self {
            Camp::Pult => self.pult_as_camp(&mc_config::config_dir().join("mcedit.clip")).and_then(|path| path.as_local().map(PathBuf::from)),
            _ => facts.home().map(|home| home.join(".local/state/zmc/mcedit.clip")),
        }
    }

    /// Своя сесія вікна у списку сесій табору цієї машини.
    pub(crate) fn own_local_session(&self, id: Option<u64>) -> Option<u64> {
        id.filter(|_| matches!(self, Camp::Pult))
    }

    /// Чи нова валіза з табором `camp` бачить каталоги панелей цього вікна:
    /// той самий табір.
    pub(crate) fn same_as(&self, camp: &str) -> bool {
        Camp::of(None, camp).is_ok_and(|other| other == *self)
    }

    /// Дорога `ssh` до хоста табору (P-9.2); на машині вікна її нема. Нею ж
    /// ходить lscode (LC-2.3a).
    pub(crate) fn ssh(&self) -> Option<Ssh> {
        match self {
            Camp::Pult => None,
            Camp::Direct(host) => Some(Ssh::to(host)),
            Camp::Via { machine, host } => Some(Ssh::through(machine, host)),
        }
    }

    /// Адреса табору в поданні буфера: вставка бере точні місця лише в той
    /// самий табір.
    fn address(&self) -> String {
        match self {
            Camp::Pult => format!("pult {}", crate::pickup::machine_name()),
            Camp::Direct(host) => format!("direct {}", host.label()),
            Camp::Via { machine, host } => format!("via {} {}", machine.label(), host.label()),
        }
    }

    /// Ctl-c у панелі: подання для програм машини Pult — пари «текст —
    /// URI», або лише текст, коли програми Pult хоста не бачать (`Via`), — і
    /// подання з точними місцями для вставки в ZMC (EN-6.4).
    pub(crate) fn to_clipboard(&self, places: &[VfsPath]) -> Clip {
        let mut files = Vec::new();
        for place in places {
            let pair = match place {
                VfsPath::Local(path) => {
                    let text = path.to_string_lossy().into_owned();
                    match self {
                        Camp::Pult => Some((text, mc_clipboard::file_uri(path))),
                        Camp::Direct(host) => Some((text.clone(), mc_clipboard::sftp_uri(&host.label(), &text))),
                        Camp::Via { .. } => Some((text.clone(), String::new())),
                    }
                }
                // Файл сервера чи хоста `ops://` — `sftp://` адресою, як її
                // бачить хост табору; програма машини Pult бачить його, коли
                // ходить туди сама.
                VfsPath::Sftp { server, path } | VfsPath::Ops { server, path } => Some((place.display(), mc_clipboard::sftp_uri(&server.label(), path))),
                VfsPath::Archive { .. } | VfsPath::Markdown { .. } => None,
            };
            files.extend(pair);
        }
        let mut exact = format!("{}\n", self.address()).into_bytes();
        for place in places {
            if let Some(line) = encode_place(place) {
                exact.extend_from_slice(line.as_bytes());
                exact.push(b'\n');
            }
        }
        Clip { text_only: matches!(self, Camp::Via { .. }), files, exact }
    }

    /// Точні місця свого запису в буфер — лише з того самого табору.
    pub(crate) fn exact_places(&self, bytes: &[u8]) -> Option<Vec<VfsPath>> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.lines();
        if lines.next()? != self.address() {
            return None;
        }
        lines.filter(|line| !line.is_empty()).map(decode_place).collect()
    }

    /// Файли з чужого запису в буфер (Nautilus, Dolphin) — місця цього
    /// табору (EN-6.4). Одне для вставки на панель, у Main log і в діалог.
    pub(crate) fn places_of_uris(&self, uris: &[String]) -> Result<Vec<VfsPath>, String> {
        let mut paths = Vec::with_capacity(uris.len());
        for uri in uris {
            if let Some(path) = mc_clipboard::uri_path(uri) {
                // Файли машини Pult бачить лише табір цієї машини.
                if !matches!(self, Camp::Pult) {
                    return Err("Files of this computer can't be pasted on the remote host.\nCopy them with an SFTP panel".into());
                }
                paths.push(VfsPath::Local(path));
                continue;
            }
            let place = mc_clipboard::sftp_uri_text(uri).and_then(|text| VfsPath::parse(&text));
            let place = match (place, self) {
                // Адреса самого хоста табору — його локальний шлях; «сама» — та
                // сама рівність, що й для табору (PF-6.1, R-123).
                (Some(VfsPath::Sftp { server, path }), Camp::Direct(host)) if server.same_account(host) => VfsPath::Local(PathBuf::from(path)),
                (Some(place @ VfsPath::Sftp { .. }), _) => place,
                _ => return Err(format!("Only local files and files on SFTP servers can be pasted:\n{uri}")),
            };
            paths.push(place);
        }
        Ok(paths)
    }
}

/// Запис у буфер обміну.
pub(crate) struct Clip {
    /// Лише текст: програми машини Pult хоста не бачать.
    pub text_only: bool,
    /// Пари «шлях текстом — URI».
    pub files: Vec<(String, String)>,
    /// Подання `PLACES_MIME`.
    pub exact: Vec<u8>,
}

/// Місце рядком подання: локальний шлях — байтами (hex), щоб ім'я не в UTF-8
/// не загубилось; сервер і хост — адресою.
fn encode_place(place: &VfsPath) -> Option<String> {
    use std::os::unix::ffi::OsStrExt as _;
    match place {
        VfsPath::Local(path) => Some(format!("local {}", path.as_os_str().as_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>())),
        VfsPath::Sftp { .. } | VfsPath::Ops { .. } => Some(format!("place {}", place.display())),
        VfsPath::Archive { .. } | VfsPath::Markdown { .. } => None,
    }
}

fn decode_place(line: &str) -> Option<VfsPath> {
    use std::os::unix::ffi::OsStringExt as _;
    if let Some(hex) = line.strip_prefix("local ") {
        let bytes: Option<Vec<u8>> = (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok()).collect();
        return Some(VfsPath::Local(PathBuf::from(std::ffi::OsString::from_vec(bytes?))));
    }
    VfsPath::parse(line.strip_prefix("place ")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(text: &str) -> Server {
        Server::parse(text).unwrap()
    }

    /// P-13.3: Move camp нікуди, крім нового табору, не підключається.
    #[test]
    fn каталоги_панелей_на_новому_таборі() {
        let path = |text: &str| VfsPath::parse(text).unwrap();
        let carried = |camp: &str, dir: &str| Camp::of(None, camp).unwrap().carried(&path(dir)).map(|dir| dir.display());
        assert_eq!(carried("forge", "/var/log").as_deref(), Some("/var/log"));
        assert_eq!(carried("forge", "/tmp/a.tar/utar://x").as_deref(), Some("/tmp/a.tar/utar://x"));
        // Сам новий табір — локальний каталог, хоч би яким способом панель туди ходила.
        assert_eq!(carried("forge", "sftp://forge/root").as_deref(), Some("/root"));
        assert_eq!(carried("root@forge", "ops://forge:22/root/x").as_deref(), Some("/root/x"));
        assert_eq!(carried("forge", "sftp://forge/root/a.tar/utar://x").as_deref(), Some("/root/a.tar/utar://x"));
        // Інший хост, інший порт чи інший користувач — не їде.
        assert_eq!(carried("forge", "sftp://files/srv"), None);
        assert_eq!(carried("forge", "ops://forge:2222/root"), None);
        assert_eq!(carried("root@forge", "sftp://bob@forge/home/bob"), None);
        assert_eq!(carried("forge", "sftp://files/srv/a.tar/utar://x"), None);
        // Назад на свою машину.
        assert_eq!(carried("localhost", "ops://forge/root"), None);
        // Через машину валізи.
        let via = Camp::of(Some("pc"), "forge").unwrap();
        assert_eq!(via.carried(&path("ops://forge/root")), Some(path("/root")));
        assert_eq!(via.carried(&path("sftp://pc/srv")), None);
    }

    /// EN-6.2: таблиця табору; «Move camp to localhost» поінтерної валізи —
    /// хост напряму, а не через машину сам на себе.
    #[test]
    fn табір_за_машиною_й_хостом() {
        assert_eq!(Camp::of(None, ""), Ok(Camp::Pult));
        assert_eq!(Camp::of(None, " localhost "), Ok(Camp::Pult));
        assert_eq!(Camp::of(Some("pc"), "localhost"), Ok(Camp::Direct(server("pc"))));
        assert_eq!(Camp::of(None, "user@h:2222"), Ok(Camp::Direct(server("user@h:2222"))));
        assert_eq!(Camp::of(Some("h"), "h"), Ok(Camp::Direct(server("h"))));
        assert_eq!(Camp::of(Some("pc"), "h:2200"), Ok(Camp::Via { machine: server("pc"), host: server("h:2200") }));
        // R-122: та сама машина, названа інакше, — не Via сам на себе.
        assert_eq!(Camp::of(Some("alice@h"), "h"), Ok(Camp::Direct(server("alice@h"))));
        assert_eq!(Camp::of(Some("h"), "h:22"), Ok(Camp::Direct(server("h:22"))));
        assert_eq!(Camp::of(Some("h"), "bob@h"), Ok(Camp::Direct(server("bob@h"))));
        assert_eq!(Camp::of(Some("alice@h"), "bob@h"), Ok(Camp::Via { machine: server("alice@h"), host: server("bob@h") }));
        assert_eq!(Camp::of(Some("h"), "h:2222"), Ok(Camp::Via { machine: server("h"), host: server("h:2222") }));
        assert!(Camp::of(None, "h:порт").unwrap_err().contains("h:порт"), "адреса, що не розбирається, — помилка з текстом");
    }

    /// EN-6.4: свої місця — точно й лише в той самий табір; ім'я не в
    /// UTF-8 не губиться.
    #[test]
    fn точні_місця_туди_й_назад() {
        use std::os::unix::ffi::OsStrExt as _;
        let host = server("h");
        let camp = Camp::Direct(host.clone());
        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/a/\xffb"));
        let places = vec![VfsPath::Local(odd), VfsPath::Ops { server: host.clone(), path: "/x".into() }, VfsPath::Sftp { server: server("u@s:22"), path: "/y".into() }];
        let clip = camp.to_clipboard(&places);
        assert_eq!(camp.exact_places(&clip.exact), Some(places));
        assert_eq!(Camp::Pult.exact_places(&clip.exact), None, "інший табір — не точні місця");
        assert!(!clip.text_only);
        assert!(Camp::Via { machine: server("pc"), host }.to_clipboard(&[]).text_only);
    }

    /// EN-6.3: файли Pult — місця табору лише на таборі цієї машини: на
    /// віддаленому той самий шлях — файл хоста, не конфіг Pult; `~` —
    /// домівка хоста, а до фактів — як є.
    #[test]
    fn файли_pult_і_домівка() {
        let config = PultPath::new("/home/u/.config/zmc/panels.conf".into());
        assert_eq!(Camp::Pult.pult_as_camp(&config), Some(VfsPath::Local("/home/u/.config/zmc/panels.conf".into())));
        let direct = Camp::Direct(server("h"));
        assert_eq!(direct.pult_as_camp(&config), None);
        assert_eq!(direct.camp_as_pult(&VfsPath::Local("/home/u/.config/zmc/panels.conf".into())), None, "файл хоста за шляхом конфігу Pult — не конфіг");
    }

    /// EN-6.4: чужий запис — адреса самого хоста стає його шляхом, файли
    /// машини Pult на віддаленому таборі — відмова.
    #[test]
    fn чужий_запис_у_табір() {
        let camp = Camp::Direct(server("h"));
        assert_eq!(camp.places_of_uris(&["sftp://h/a/b".into()]), Ok(vec![VfsPath::Local("/a/b".into())]));
        assert_eq!(camp.places_of_uris(&["sftp://other/a".into()]), Ok(vec![VfsPath::Sftp { server: server("other"), path: "/a".into() }]));
        // R-123: користувач чи порт, записані інакше, — та сама адреса.
        assert_eq!(camp.places_of_uris(&["sftp://alice@h/a".into()]), Ok(vec![VfsPath::Local("/a".into())]));
        assert_eq!(camp.places_of_uris(&["sftp://h:22/a".into()]), Ok(vec![VfsPath::Local("/a".into())]));
        let alice = Camp::Direct(server("alice@h"));
        assert!(matches!(alice.places_of_uris(&["sftp://bob@h/a".into()]).as_deref(), Ok([VfsPath::Sftp { .. }])));
        assert!(camp.places_of_uris(&["file:///etc/hosts".into()]).is_err());
        assert_eq!(Camp::Pult.places_of_uris(&["file:///etc/hosts".into()]), Ok(vec![VfsPath::Local("/etc/hosts".into())]));
    }
}
