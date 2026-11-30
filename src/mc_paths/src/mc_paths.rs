//! Розташування й процеси ZMC: сокети екземплярів (CI-3.1), каталоги
//! команд і меню (`user-menu-commands.md`), даних і кешу, сокети Opsbox і
//! мультиплексора SSH; запуск від'єднаних процесів (`process`); запис
//! службових файлів (`atomic`, `append`, `lock`, `scratch` — bigjob place-io
//! OP-1.4: поза ними й `mc_vfs::target` прямий запис заборонено). Спільне для
//! Pult, Opsbox, `zmc-cmd` і `zmc-ssh-mux` — без командного інтерфейсу.

use std::path::{Path, PathBuf};

pub mod append;
pub mod atomic;
pub mod lock;
pub mod process;
pub mod scratch;
pub mod searchpath;

/// Каталог системних команд.
pub const SYSTEM_COMMANDS: &str = "/usr/lib/zmc/commands";

/// Uid процесу.
pub fn uid() -> u32 {
    // SAFETY: getuid не має передумов і не падає.
    unsafe { libc::getuid() }
}

/// Uid співрозмовника на Unix-сокеті (`SO_PEERCRED`).
pub fn peer_uid(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    peer_cred(stream).map(|cred| cred.uid)
}

/// Pid співрозмовника на Unix-сокеті (`SO_PEERCRED`).
pub fn peer_pid(stream: &std::os::unix::net::UnixStream) -> Option<i32> {
    peer_cred(stream).map(|cred| cred.pid)
}

fn peer_cred(stream: &std::os::unix::net::UnixStream) -> Option<libc::ucred> {
    use std::os::fd::AsRawFd as _;
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: буфер — `ucred` потрібного розміру, дескриптор живий, поки
    // живий `stream`.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    (rc == 0).then_some(cred)
}

/// Каталог сокетів команд: `/tmp/zmc-<uid>/cmd/` (чи `$ZMC_TMPDIR/cmd/`).
/// Не `$XDG_RUNTIME_DIR`: logind стирає його разом з останнім входом, а
/// сесія Opsbox переживає обриви SSH, і її сокети мусять жити з нею.
pub fn socket_dir() -> PathBuf {
    private_base().join("cmd")
}

/// Приватний каталог: створюється з правами `0700`; наявний мусить бути
/// каталогом (не посиланням) цього користувача, закритим для інших. Каталоги
/// лежать у спільному `/tmp`, і чужий, створений заздалегідь, підсунув би нам
/// свої команди.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != uid() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is not a private directory", dir.display()),
        ));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Сокет екземпляра.
pub fn socket_path(pid: u32) -> PathBuf {
    socket_dir().join(format!("{pid}.sock"))
}

/// Pid живого процесу з імені сокета `<pid>.sock`.
pub fn socket_pid(path: &Path) -> Option<u32> {
    // Сокет сесії Opsbox — `<pid>-<сесія>.sock` (bigjob pult-opsbox P-6.7).
    let stem = path.file_name()?.to_str()?.strip_suffix(".sock")?;
    stem.split('-').next()?.parse().ok()
}

/// Сокети каталогу, чиї процеси живі.
pub fn live_sockets() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(socket_dir()) else {
        return Vec::new();
    };
    let mut sockets: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| socket_pid(p).is_some_and(|pid| Path::new("/proc").join(pid.to_string()).exists()))
        .collect();
    sockets.sort();
    sockets
}

/// Прибирає сокети мертвих процесів (CI-3.4).
pub fn clean_stale() {
    let Ok(entries) = std::fs::read_dir(socket_dir()) else {
        return;
    };
    for path in entries.flatten().map(|e| e.path()) {
        if let Some(pid) = socket_pid(&path)
            && !Path::new("/proc").join(pid.to_string()).exists()
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Каталог даних ZMC: `$XDG_DATA_HOME/zmc`, типово `~/.local/share/zmc`.
pub fn data_dir() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("zmc"),
        None => {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join(".local/share/zmc")
        }
    }
}

/// Кеш ZMC: `$XDG_CACHE_HOME/zmc`, типово `~/.cache/zmc` — те, що ZMC
/// завантажує сам (Node, адаптер агента): його можна
/// завантажити знову, і бекап його не тягне (bigjob language-servers L-5.2).
/// Створюється з `CACHEDIR.TAG`.
pub fn cache_dir() -> PathBuf {
    let dir = match std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("zmc"),
        None => {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join(".cache/zmc")
        }
    };
    let tag = dir.join("CACHEDIR.TAG");
    if !tag.exists() && std::fs::create_dir_all(&dir).is_ok() {
        let _ = atomic::write_atomic(&tag, CACHEDIR_TAG.as_bytes());
    }
    dir
}

/// Позначка «не бекапити» (https://bford.info/cachedir/).
pub const CACHEDIR_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# ZMC cache: everything here is downloaded again when needed.\n";

/// Каталог `name` файлів пакета ZMC (DR-145): поруч із бінарником, у
/// `../share/zmc/<name>` (`/usr/bin` → `/usr/share/zmc`). Без пакета
/// (запуск із `target/`) — `source`, каталог у сирцях, звідки зібрано.
pub fn package_path(name: &str, source: &str) -> PathBuf {
    let packaged = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("share/zmc").join(name)));
    match packaged {
        Some(path) if path.exists() => path,
        _ => PathBuf::from(source),
    }
}

/// Шлях на машині Pult (bigjob entities EN-6.5): конфіг, валізи, команди,
/// теми — файли самої машини вікна. `VfsPath::Local` — завжди файл хоста
/// табору, а на віддаленому таборі той самий шлях — інший файл. Тому тип
/// не перетворюється на `Path` ні `Deref`, ні `AsRef`, ні `Into`: вихід один,
/// `fs_path()`, для файлового вводу-виводу самого Pult; місце табору з нього
/// дає лише табір (`Camp::pult_as_camp`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PultPath(PathBuf);

impl PultPath {
    /// Шлях, який вже відомо як файл машини Pult (джерела каталогів Pult,
    /// тести).
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn join(&self, part: impl AsRef<Path>) -> Self {
        Self(self.0.join(part))
    }

    pub fn parent(&self) -> Option<Self> {
        self.0.parent().map(|parent| Self(parent.to_path_buf()))
    }

    pub fn file_name(&self) -> Option<&std::ffi::OsStr> {
        self.0.file_name()
    }

    /// Текст шляху для людини.
    pub fn display(&self) -> std::path::Display<'_> {
        self.0.display()
    }

    /// Файловий ввід-вивід самого Pult — єдиний вихід до `Path`.
    pub fn fs_path(&self) -> &Path {
        &self.0
    }
}

/// Каталог команд пакета — найзагальніший рівень команд (CI-6.1).
/// `source` — каталог у сирцях для запуску без пакета; його знає крейт, що
/// тримає команди (`mc_cmd::SOURCE_COMMANDS`).
pub fn package_commands_dir(source: &str) -> PultPath {
    PultPath(package_path("commands", source))
}

/// Каталог команд користувача.
pub fn user_commands_dir() -> PultPath {
    PultPath(data_dir().join("commands"))
}

/// Корінь приватних сокетів ZMC на машині: `/tmp/zmc-<uid>`. Тести й
/// живі прогони ставлять `ZMC_TMPDIR` на свій каталог, щоб не
/// під'єднуватися до Opsbox і мультиплексорів людини.
fn private_base() -> PathBuf {
    match std::env::var_os("ZMC_TMPDIR").map(PathBuf::from).filter(|dir| dir.is_absolute()) {
        Some(dir) => dir,
        None => PathBuf::from(format!("/tmp/zmc-{}", uid())),
    }
}

/// Каталог службових файлів Runners і Shells Opsbox (`runner/`, `shells/`):
/// `/tmp/zmc-<uid>/opsbox/`, приватний. Сокет Opsbox — не тут, а в
/// каталозі стану (`opsbox_socket`, P-4.4).
pub fn opsbox_dir() -> std::io::Result<PathBuf> {
    let base = private_base();
    ensure_private_dir(&base)?;
    let dir = base.join("opsbox");
    ensure_private_dir(&dir)?;
    Ok(dir)
}

/// База коренів тимчасових каталогів процесів (bigjob entities EN-1.3):
/// приватний каталог `/tmp/zmc-<uid>`, а не спільний `/tmp` — ім'я
/// кореня там не створить заздалегідь інший користувач.
pub fn temp_root_base() -> std::io::Result<PathBuf> {
    let base = private_base();
    ensure_private_dir(&base)?;
    Ok(base)
}

/// Перший рядок `attach` у сокеті Opsbox: нова сесія — `ATTACH_NEW`,
/// повторне підключення — `ATTACH_RESUME` і номер сесії: головний потік
/// Opsbox віддає з'єднання потоку тієї сесії.
pub const ATTACH_NEW: &str = "zmc-attach new";
pub const ATTACH_RESUME: &str = "zmc-attach resume ";

/// Перший рядок Opsbox у з'єднанні, до рядка `attach`: `OPSBOX_GREETING` і
/// збірка Opsbox. За ним `attach` бачить Opsbox іншої збірки й ставить на
/// його місце свій (P-5.5).
pub const OPSBOX_GREETING: &str = "zmc-opsbox ";

/// Каталог стану ZMC на машині: `$XDG_STATE_HOME/zmc`, інакше
/// `~/.local/state/zmc`. Тут сесії Opsbox, чернетки, журнал — і сокет
/// Opsbox поруч із ними (P-4.4).
pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into())).join(".local/state"));
    base.join("zmc")
}

/// Сокет Opsbox облікового запису (P-4.4): у каталозі стану, поруч із
/// сесіями, які Opsbox тримає, — чистильник `/tmp` його не прибере.
pub fn opsbox_socket() -> PathBuf {
    state_dir().join("opsbox.sock")
}

/// Чи працює на цій машині Opsbox: його сокет приймає з'єднання. Лише
/// перевірка — розмовляти з ним Pult ходить через `attach` (P-4.5).
pub fn opsbox_running() -> bool {
    std::os::unix::net::UnixStream::connect(opsbox_socket()).is_ok()
}

/// Сокет і замок мультиплексора SSH машини `host` (bigjob pult-opsbox
/// P-4.2): `/tmp/zmc-<uid>/ssh/<хеш імені>.sock` — фіксованої довжини,
/// у приватному каталозі.
pub fn ssh_mux(host: &str) -> std::io::Result<(PathBuf, PathBuf)> {
    let base = private_base();
    ensure_private_dir(&base)?;
    let dir = base.join("ssh");
    ensure_private_dir(&dir)?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in host.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Ok((dir.join(format!("{hash:016x}.sock")), dir.join(format!("{hash:016x}.lock"))))
}

