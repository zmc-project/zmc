//! `ops://host/шлях` (doc/SPEC-zmc.md §30 розділ 14): файли хоста
//! через Opsbox, що там працює. Протокол Opsbox знає табір, а не `mc_vfs`
//! (`mc_proto` сам залежить від `mc_vfs`), тож тут лише диспетчер до
//! бекенда, якого ставить табір при старті. Без бекенда (Pult) шлях
//! `ops://` нікуди не веде.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::OnceLock;

use crate::ssh::Questions;
use crate::{DirEntry, Meta, Server, VfsError, VfsPath, VfsResult, WriteMode};

pub type BoxFut<T> = Pin<Box<dyn Future<Output = VfsResult<T>> + Send>>;
/// Вільне й загальне місце.
pub type FreeFut = Pin<Box<dyn Future<Output = Option<(u64, u64)>> + Send>>;

/// Opsbox хостів за `ops://`: підключення й файлові виклики. Місця — як їх
/// бачить хост (`on_host`): файл на хості чи архів, що там лежить (TS-8.1).
pub trait Backend: Send + Sync {
    /// Підключитися: питання `ssh` — через `questions`, як для SFTP
    /// (I-21.15a).
    fn connect(&self, server: &Server, questions: Questions) -> BoxFut<()>;
    fn read_dir(&self, server: &Server, path: &VfsPath) -> BoxFut<Vec<DirEntry>>;
    fn metadata(&self, server: &Server, path: &VfsPath, follow: bool) -> BoxFut<Meta>;
    fn read_link(&self, server: &Server, path: &VfsPath) -> BoxFut<PathBuf>;
    /// `count` байтів від `offset` — шматок джерела `ops://` (EN-2.1).
    fn read_range(&self, server: &Server, path: &VfsPath, offset: u64, count: usize) -> BoxFut<Vec<u8>>;
    /// Відкрити ціль на хості (EN-2.2): хост пише її потоком тією самою
    /// функцією запису місця (`Files.write`) і перевіряє право сам; ціль
    /// відкриває перший шматок. `sync` — `fsync` перед кінцем, `sparse` —
    /// нулі стануть дірками.
    /// `create_mode` — права нової цілі (`TransferOptions::create_mode`).
    fn open_target(&self, server: &Server, path: &VfsPath, how: WriteMode, sync: bool, sparse: bool, create_mode: Option<u32>) -> BoxFut<Box<dyn RemoteTarget>>;
    fn create_dir(&self, server: &Server, path: &VfsPath) -> BoxFut<()>;
    fn remove_file(&self, server: &Server, path: &VfsPath) -> BoxFut<()>;
    fn remove_dir(&self, server: &Server, path: &VfsPath) -> BoxFut<()>;
    fn rename(&self, server: &Server, from: &VfsPath, to: &VfsPath) -> BoxFut<()>;
    fn symlink(&self, server: &Server, target: &str, link: &VfsPath) -> BoxFut<()>;
    fn hard_link(&self, server: &Server, from: &VfsPath, to: &VfsPath) -> BoxFut<()>;
    /// Зняти дописаний шматок цілі Append (R-01; `crate::undo_append`).
    fn undo_append(&self, server: &Server, path: &VfsPath, anchor: crate::Anchor) -> BoxFut<()>;
    /// Власник, права, часи одним викликом на хості (`crate::set_attributes`,
    /// bigjob opsbox-protocol PT-6.15): збої кроків — переліком.
    fn set_attributes(&self, server: &Server, path: &VfsPath, attributes: crate::Attributes) -> BoxFut<Vec<crate::AttributeFailure>>;
    fn mknod(&self, server: &Server, path: &VfsPath, mode: u32, rdev: u64) -> BoxFut<()>;
    fn statfs(&self, server: &Server, path: &VfsPath) -> FreeFut;
    fn tree_size(&self, server: &Server, path: &VfsPath) -> BoxFut<(u64, usize)>;
    fn canonicalize(&self, server: &Server, path: &VfsPath) -> BoxFut<String>;
    /// Ключ машини хоста з рукостискання (`/etc/machine-id`, EN-7.1).
    fn machine_id(&self, server: &Server) -> BoxFut<Option<String>>;
    /// Чи файл хоста розріджений (EN-2.1, R-133); не знає — ні.
    fn is_sparse(&self, _server: &Server, _path: &VfsPath) -> BoxFut<bool> {
        Box::pin(async { Ok(false) })
    }
    /// Чи можна писати місце на хості (SPEC §45.2).
    fn writable(&self, server: &Server, path: &VfsPath) -> BoxFut<crate::Writable>;
    /// Користувачі й групи хоста — списки діалогу chown (TS-9.4).
    fn owner_tables(&self, server: &Server) -> BoxFut<OwnerTables>;
}

/// Користувачі й групи машини: номер і ім'я.
pub type OwnerTables = (Vec<(u32, String)>, Vec<(u32, String)>);

/// Ціль на хості `ops://`, відкрита `Backend::open_target`.
pub trait RemoteTarget: Send {
    /// З якого місця джерела слати: для Resume — довжина цілі.
    fn offset(&self) -> u64;
    /// Шматок; помилка — запис на хості зупинився, причину каже `abort`.
    fn write(&mut self, chunk: Vec<u8>) -> BoxFut<()>;
    /// Дописано: звіт хоста; `attributes` хост ставить після закриття
    /// (`ByteSink.end`, PT-6.16), збої — у звіті.
    fn finish(self: Box<Self>, attributes: crate::Attributes) -> BoxFut<crate::Written>;
    /// Кинуто: звіт хоста.
    fn abort(self: Box<Self>) -> BoxFut<crate::Written>;
}

static BACKEND: OnceLock<Box<dyn Backend>> = OnceLock::new();

/// Бекенд табору; ставиться один раз.
pub fn install(backend: Box<dyn Backend>) {
    let _ = BACKEND.set(backend);
}

pub(crate) fn backend() -> VfsResult<&'static dyn Backend> {
    BACKEND.get().map(|b| b.as_ref()).ok_or(VfsError::Unsupported)
}

/// Підключення (P-14.2); без бекенда нема куди.
pub async fn connect(server: &Server, questions: Questions) -> VfsResult<()> {
    match BACKEND.get() {
        Some(backend) => backend.connect(server, questions).await,
        None => Err(VfsError::Connect("ops:// works only in the host process".into())),
    }
}

/// Як місце бачить хост `ops://` (OP-8.4, TS-8.1): хост і те саме місце
/// там — для його Opsbox локальне, разом з архівами, що там лежать. Одна
/// відповідь на всі питання: лістинг, F3, пошук, розмір, стеження, таблиці
/// власників і операції. Решта місць — `None`: їх рахує той, хто питає.
pub fn on_host(path: &VfsPath) -> Option<(Server, VfsPath)> {
    match executor(&[path]) {
        Executor::Host(server, mut local) => local.pop().map(|place| (server, place)),
        Executor::Here => None,
    }
}

/// Місце хоста `ops://` для шляху на ньому.
pub(crate) fn host_local(path: &str) -> VfsPath {
    VfsPath::Local(crate::name::to_path(path))
}

/// Хто виконує операцію над місцями (bigjob entities EN-3): той, хто
/// питає, чи Opsbox одного хоста `ops://`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Executor {
    Here,
    /// Хост і шляхи на ньому, в порядку питання.
    Host(Server, Vec<VfsPath>),
}

/// Хто виконує операцію (Copy, Move, Delete, Compare) над `paths`: хост,
/// коли всі місця — на одному хості `ops://`, разом з архівами, що там
/// лежать (`Archive { file: Ops{h, p} }` — `Archive { file: Local(p) }` на
/// `h`). Документ Markdown на хості — `Here` (EN-3.2): знімок, який бачила
/// людина, будує табір. `Sftp{h}` і `Ops{h}` — різні хости (рішення
/// §12.8).
pub fn executor(paths: &[&VfsPath]) -> Executor {
    fn place(path: &VfsPath) -> Option<(Server, VfsPath)> {
        match path {
            // Ім'я на хості — назад байтами, як `host_local` (DR-414,
            // stored-path SP-2.2, R-94).
            VfsPath::Ops { server, path } => Some((server.clone(), host_local(path))),
            VfsPath::Archive { file, inner } => {
                let (server, file) = place(file)?;
                Some((server, VfsPath::Archive { file: Box::new(file), inner: inner.clone() }))
            }
            VfsPath::Markdown { .. } | VfsPath::Sftp { .. } | VfsPath::Local(_) => None,
        }
    }
    let mut server: Option<Server> = None;
    let mut local = Vec::with_capacity(paths.len());
    for path in paths {
        let Some((s, path)) = place(path) else { return Executor::Here };
        if *server.get_or_insert_with(|| s.clone()) != s {
            return Executor::Here;
        }
        local.push(path);
    }
    match server {
        Some(server) => Executor::Host(server, local),
        None => Executor::Here,
    }
}

/// Місце, що його дав Opsbox хоста `server`, — назад у простір `ops://`
/// цього хоста; обернене до `on_host` (TS-8.1): файл архіву й документа
/// загортається рекурсивно. Сервер чи інший хост у відповіді хоста — не його
/// місце, а помилка.
pub fn from_host(server: &Server, path: VfsPath) -> VfsResult<VfsPath> {
    match path {
        VfsPath::Local(local) => Ok(VfsPath::Ops { server: server.clone(), path: crate::name::encode(local.as_os_str().as_encoded_bytes()) }),
        VfsPath::Archive { file, inner } => Ok(VfsPath::Archive { file: Box::new(from_host(server, *file)?), inner }),
        VfsPath::Markdown { file, inner } => Ok(VfsPath::Markdown { file: Box::new(from_host(server, *file)?), inner }),
        VfsPath::Sftp { .. } | VfsPath::Ops { .. } => Err(VfsError::Protocol("the host answered with a place of another machine".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn місце_хоста_вертає_байти_імені() {
        use std::os::unix::ffi::OsStrExt as _;
        let name = crate::name::encode(b"/srv/\xc4\xd2\xd5\xc7");
        let server = Server { user: None, host: "h".into(), port: None };
        let Some((_, VfsPath::Local(local))) = on_host(&VfsPath::Ops { server, path: name }) else { panic!("not a host place") };
        assert_eq!(local.as_os_str().as_bytes(), b"/srv/\xc4\xd2\xd5\xc7");
    }

    fn server(text: &str) -> Server {
        let VfsPath::Sftp { server, .. } = VfsPath::parse(&format!("sftp://{text}/")).unwrap() else { panic!() };
        server
    }

    /// SPEC transitions TS-8: архів на хості `ops://` хост бачить своїм
    /// локальним архівом; відповідь хоста повертається вкладеним місцем
    /// `ops://` рекурсивно; сервер у відповіді хоста — помилка.
    #[test]
    fn місце_хоста_туди_й_назад() {
        let h = server("h");
        let archive = VfsPath::Archive { file: Box::new(VfsPath::Ops { server: h.clone(), path: "/a.tar".into() }), inner: "x/y".into() };
        let (on, host) = on_host(&archive).unwrap();
        assert_eq!(on, h);
        assert_eq!(host, VfsPath::Archive { file: Box::new(VfsPath::Local("/a.tar".into())), inner: "x/y".into() });
        let nested = VfsPath::Archive {
            file: Box::new(VfsPath::Markdown { file: Box::new(VfsPath::Local("/d.md".into())), inner: "01 One".into() }),
            inner: "f".into(),
        };
        let back = from_host(&h, nested).unwrap();
        assert_eq!(
            back,
            VfsPath::Archive {
                file: Box::new(VfsPath::Markdown { file: Box::new(VfsPath::Ops { server: h.clone(), path: "/d.md".into() }), inner: "01 One".into() }),
                inner: "f".into(),
            }
        );
        assert!(from_host(&h, VfsPath::Sftp { server: h.clone(), path: "/x".into() }).is_err());
        assert_eq!(on_host(&VfsPath::Local("/x".into())), None);
    }
}
