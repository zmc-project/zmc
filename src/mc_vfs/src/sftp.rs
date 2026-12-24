//! Провайдер sftp (F-11.4, §21.5): протокол — `russh-sftp`, дорога до
//! сервера — системний `ssh` (`crate::ssh`, DR-537): підсистема `sftp`
//! каналом його спільного з'єднання. Сесія SFTP на сервер одна, жива, поки
//! живе ZMC.
//!
//! `russh-sftp` працює на `tokio`, тож провайдер тримає свій рушій на два
//! потоки, а назовні віддає звичайні `Future`, які можна чекати будь-де.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use russh_sftp::client::SftpSession;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::ssh::{Questions, Ssh};
use crate::{DirEntry, Meta, Server, VfsError, VfsResult};

pub use crate::path::SFTP_PREFIX as PREFIX;

/// Рушій `tokio` для `russh-sftp`.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("zmc-sftp")
            .enable_all()
            .build()
            .expect("рушій tokio для SFTP")
    })
}

/// Виконує `future` на рушії `tokio` і чекає його звідки завгодно.
async fn on_runtime<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> T {
    match runtime().spawn(future).await {
        Ok(value) => value,
        Err(err) => std::panic::resume_unwind(err.into_panic()),
    }
}

/// Підключення: сесія SFTP у процесі `ssh`, таблиці імен сервера. Кинуте
/// — кінець процесу `ssh`, а з ним і каналу.
struct Conn {
    ssh: Ssh,
    _child: smol::process::Child,
    sftp: SftpSession,
    /// Чи відповідає сервер на запити цієї сесії (I-21.18).
    answers: Arc<Answers>,
    ids: tokio::sync::OnceCell<Arc<IdTables>>,
    /// Чи виконує сервер команди (не `ForceCommand internal-sftp`).
    exec_ok: tokio::sync::OnceCell<bool>,
}

/// Користувачі й групи сервера (`/etc/passwd`, `/etc/group` там): власник
/// файла на сервері — ім'я з сервера, а не з локальних таблиць.
#[derive(Default, Debug)]
pub struct IdTables {
    pub users: Vec<(u32, String)>,
    pub groups: Vec<(u32, String)>,
}

impl IdTables {
    fn user(&self, uid: u32) -> Option<String> {
        self.users.iter().find(|(id, _)| *id == uid).map(|(_, n)| n.clone())
    }

    fn group(&self, gid: u32) -> Option<String> {
        self.groups.iter().find(|(id, _)| *id == gid).map(|(_, n)| n.clone())
    }
}

fn parse_id_table(text: &str) -> Vec<(u32, String)> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?.to_string();
            let id = fields.nth(1)?.parse().ok()?;
            Some((id, name))
        })
        .collect()
}

async fn ids(conn: &Conn) -> Arc<IdTables> {
    conn.ids
        .get_or_init(|| async {
            let read = |path: &'static str| async move {
                conn.sftp.read(path).await.map(|b| parse_id_table(&String::from_utf8_lossy(&b))).unwrap_or_default()
            };
            Arc::new(IdTables {
                users: read("/etc/passwd").await,
                groups: read("/etc/group").await,
            })
        })
        .await
        .clone()
}

/// Таблиці користувачів і груп сервера — для Chown.
pub async fn id_tables(server: &Server) -> VfsResult<Arc<IdTables>> {
    with_sftp(server, move |c| async move { Ok(ids(&c).await) }).await
}


fn connections() -> &'static Mutex<HashMap<Server, Arc<Conn>>> {
    static CONNS: OnceLock<Mutex<HashMap<Server, Arc<Conn>>>> = OnceLock::new();
    CONNS.get_or_init(Default::default)
}

/// Межа відповіді на запит SFTP, секунди: її ж дає `set_timeout` сесії.
const REQUEST_TIMEOUT: u64 = 10;

/// Чи відповідає сервер: з якої миті клієнт надіслав байти, на які ще
/// нічого не прийшло. SFTP — запит і відповідь, тож тиша після надісланого
/// довша за межу запиту означає мертве з'єднання: тихий обрив без RST (сон
/// ноутбука, падіння VPN) `ssh` помічає лише за 20 с (`ServerAliveInterval`). Позначку ставить сам потік сесії (`Watched`), тож її
/// бачить кожна операція — і запит, і читання чи запис файла.
#[derive(Default)]
struct Answers {
    unanswered_since: Mutex<Option<std::time::Instant>>,
    /// Потік скінчився: процесу `ssh` чи каналу вже нема.
    ended: AtomicBool,
}

impl Answers {
    fn sent(&self) {
        if let Ok(mut since) = self.unanswered_since.lock() {
            since.get_or_insert_with(std::time::Instant::now);
        }
    }

    fn received(&self) {
        if let Ok(mut since) = self.unanswered_since.lock() {
            *since = None;
        }
    }

    /// Сервер мовчить у відповідь довше за `limit` на мить `now`.
    fn silent_at(&self, now: std::time::Instant, limit: std::time::Duration) -> bool {
        self.unanswered_since.lock().is_ok_and(|since| since.is_some_and(|t| now.saturating_duration_since(t) >= limit))
    }
}

/// Потік каналу SFTP, що позначає в `Answers` надіслане й отримане.
struct Watched<S> {
    inner: S,
    answers: Arc<Answers>,
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Watched<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let poll = std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        match &poll {
            std::task::Poll::Ready(Ok(())) if buf.filled().len() > before => self.answers.received(),
            std::task::Poll::Ready(_) => self.answers.ended.store(true, Ordering::Relaxed),
            std::task::Poll::Pending => {}
        }
        poll
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Watched<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        // До передачі: відповідь, прочитана іншим потоком раніше, ніж
        // повернувся запис, не лишить позначки без запиту.
        if !data.is_empty() {
            self.answers.sent();
        }
        std::pin::Pin::new(&mut self.inner).poll_write(cx, data)
    }

    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl Conn {
    /// Живе: `ssh` не скінчився й сервер не мовчить у відповідь на запит.
    fn alive(&self) -> bool {
        !self.answers.ended.load(Ordering::Relaxed)
            && !self.answers.silent_at(std::time::Instant::now(), std::time::Duration::from_secs(REQUEST_TIMEOUT))
    }
}

/// Живе підключення до сервера з таблиці. Мертве (сервер мовчить на запит)
/// — геть із таблиці, а з ним і його `ssh`: наступна дія відкриє нове
/// (I-21.18).
fn live(server: &Server) -> Option<Arc<Conn>> {
    let mut conns = connections().lock().ok()?;
    let conn = conns.get(server)?.clone();
    if conn.alive() {
        return Some(conn);
    }
    conns.remove(server);
    None
}

/// Підключається до сервера; питання `ssh` — через `questions`. Уже
/// підключений сервер — нічого не робить.
pub async fn connect(server: &Server, questions: &Questions) -> VfsResult<()> {
    if live(server).is_some() {
        return Ok(());
    }
    let ssh = Ssh::to(server);
    ssh.open(questions).await?;
    let conn = on_runtime(open(ssh)).await?;
    if let Ok(mut conns) = connections().lock() {
        conns.insert(server.clone(), Arc::new(conn));
    }
    Ok(())
}

/// Сесія SFTP каналом відкритого з'єднання `ssh`.
async fn open(ssh: Ssh) -> VfsResult<Conn> {
    let failed = |err: std::io::Error| VfsError::Connect(format!("ssh: {err}"));
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().map_err(failed)?;
    let mut child = ssh.subsystem("sftp", theirs).map_err(failed)?;
    ours.set_nonblocking(true).map_err(failed)?;
    let answers = Arc::new(Answers::default());
    let stream = Watched { inner: tokio::net::UnixStream::from_std(ours).map_err(failed)?, answers: answers.clone() };
    let sftp = match SftpSession::new(stream).await {
        Ok(sftp) => sftp,
        // Сервер не дав SFTP: слова `ssh`, а мовчить — причина протоколу.
        Err(err) => {
            let _ = child.kill();
            let ran = child.output().await.map(|out| String::from_utf8_lossy(&out.stderr).trim().to_string()).unwrap_or_default();
            return Err(VfsError::Connect(if ran.is_empty() { err.to_string() } else { ran }));
        }
    };
    sftp.set_timeout(REQUEST_TIMEOUT).await;
    Ok(Conn { ssh, _child: child, sftp, answers, ids: tokio::sync::OnceCell::new(), exec_ok: tokio::sync::OnceCell::new() })
}

/// Підключення до сервера; нема — спроба без людини: ключем чи агентом.
async fn conn(server: &Server) -> VfsResult<Arc<Conn>> {
    if let Some(conn) = live(server) {
        return Ok(conn);
    }
    connect(server, &crate::ssh::nobody()).await?;
    connections().lock().ok().and_then(|c| c.get(server).cloned()).ok_or(VfsError::Connect("not connected".into()))
}

/// Чи сервер підключено.
pub fn is_connected(server: &Server) -> bool {
    live(server).is_some()
}

/// Підключені сервери (Active VFS, B-045).
pub fn connected_servers() -> Vec<Server> {
    let mut servers: Vec<Server> = connections()
        .lock()
        .map(|c| c.iter().filter(|(_, conn)| conn.alive()).map(|(server, _)| server.clone()).collect())
        .unwrap_or_default();
    servers.sort();
    servers
}

/// «Free VFSs now» (B-045, bigjob opsbox-protocol PT-6.22): закриває
/// підключення, крім утриманих живими об'єктами сесій (`crate::hold`) і тих,
/// на яких саме йде робота (копіювання, Find, інше вікно): кожна дія тримає
/// своє посилання на підключення, тож зайняте — те, на яке посилається ще
/// хтось, крім таблиці. MC так само звільняє лише VFS, якими ніхто не
/// користується.
pub fn disconnect_unheld() {
    // Сервери під живими об'єктами будь-якої сесії (`crate::hold`).
    let held: Vec<Server> = crate::open::held()
        .into_iter()
        .filter_map(|path| match path {
            crate::VfsPath::Sftp { server, .. } => Some(server),
            _ => None,
        })
        .collect();
    if let Ok(mut conns) = connections().lock() {
        conns.retain(|server, conn| held.contains(server) || Arc::strong_count(conn) > 1);
    }
}

fn map_err(err: russh_sftp::client::error::Error) -> VfsError {
    use russh_sftp::client::error::Error as E;
    use russh_sftp::protocol::StatusCode as S;
    match err {
        E::Status(status) => match status.status_code {
            S::NoSuchFile => VfsError::NotFound,
            S::PermissionDenied => VfsError::PermissionDenied,
            S::OpUnsupported => VfsError::Unsupported,
            _ => VfsError::Protocol(status.error_message),
        },
        E::Timeout => VfsError::Io("Timeout".into()),
        other => VfsError::Protocol(other.to_string()),
    }
}

fn meta_of(attrs: &russh_sftp::protocol::FileAttributes) -> Meta {
    let mode = attrs.permissions.unwrap_or(0);
    Meta {
        file_type: Meta::type_of_mode(mode),
        size: attrs.size.unwrap_or(0),
        mode,
        nlink: 1,
        uid: attrs.uid.unwrap_or(0),
        gid: attrs.gid.unwrap_or(0),
        user: attrs.user.clone(),
        group: attrs.group.clone(),
        mtime: i64::from(attrs.mtime.unwrap_or(0)),
        atime: i64::from(attrs.atime.unwrap_or(0)),
        ctime: i64::from(attrs.mtime.unwrap_or(0)),
        inode: 0,
        dev: 0,
        rdev: 0,
        atime_nsec: 0,
        mtime_nsec: 0,
    }
}

/// Операція над сесією SFTP на рушії `tokio`.
async fn with_sftp<T, F>(server: &Server, op: impl FnOnce(Arc<Conn>) -> F + Send + 'static) -> VfsResult<T>
where
    T: Send + 'static,
    F: Future<Output = VfsResult<T>> + Send + 'static,
{
    let server = server.clone();
    on_runtime(async move {
        let conn = conn(&server).await?;
        op(conn).await
    })
    .await
}

pub(crate) async fn read_dir(server: &Server, path: &str) -> VfsResult<Vec<DirEntry>> {
    let path = path.to_string();
    with_sftp(server, move |c| async move {
        let entries = c.sftp.read_dir(path.clone()).await.map_err(map_err)?;
        let ids = ids(&c).await;
        let mut out = Vec::new();
        for entry in entries {
            let name = entry.file_name();
            // Ім'я від сервера стає частиною локального шляху при копіюванні:
            // `/`, `..` чи нульовий байт вивели б запис за межі цілі (I-21.3,
            // N-5.4; CVE-2019-6111 у `scp`).
            if !crate::is_safe_name(std::ffi::OsStr::new(&name)) {
                log::warn!("sftp: пропущено небезпечне ім'я {name:?} у {path}");
                continue;
            }
            let mut meta = meta_of(&entry.metadata());
            if meta.user.is_none() {
                meta.user = ids.user(meta.uid);
            }
            if meta.group.is_none() {
                meta.group = ids.group(meta.gid);
            }
            let full = format!("{}/{}", path.trim_end_matches('/'), name);
            let (link_target, link_is_dir, stale_link, link_is_exe) = if meta.is_symlink() {
                let target = c.sftp.read_link(full.clone()).await.ok().map(PathBuf::from);
                match c.sftp.metadata(full).await {
                    Ok(resolved) => (target, resolved.is_dir(), false, resolved.permissions.is_none_or(|mode| mode & 0o111 != 0)),
                    Err(_) => (target, false, true, true),
                }
            } else {
                (None, false, false, false)
            };
            out.push(DirEntry {
                name: OsString::from(name),
                meta,
                link_target,
                link_is_dir,
                stale_link,
                link_is_exe,
            });
        }
        Ok(out)
    })
    .await
}

pub(crate) async fn metadata(server: &Server, path: &str, follow: bool) -> VfsResult<Meta> {
    let path = path.to_string();
    with_sftp(server, move |c| async move {
        let attrs = if follow {
            c.sftp.metadata(path).await
        } else {
            c.sftp.symlink_metadata(path).await
        };
        let mut meta = meta_of(&attrs.map_err(map_err)?);
        let ids = ids(&c).await;
        if meta.user.is_none() {
            meta.user = ids.user(meta.uid);
        }
        if meta.group.is_none() {
            meta.group = ids.group(meta.gid);
        }
        Ok(meta)
    })
    .await
}

pub(crate) async fn read_link(server: &Server, path: &str) -> VfsResult<PathBuf> {
    let path = path.to_string();
    with_sftp(server, move |c| async move { Ok(PathBuf::from(c.sftp.read_link(path).await.map_err(map_err)?)) }).await
}

/// `realpath` на сервері — симлінки розкрито.
pub(crate) async fn canonicalize(server: &Server, path: &str) -> VfsResult<String> {
    let path = path.to_string();
    with_sftp(server, move |c| async move { c.sftp.canonicalize(path).await.map_err(map_err) }).await
}

/// `count` байтів від `offset`.
/// Розмір шматка читання з сервера: більший за пакет SFTP, щоб ціль не
/// писала крихтами.
const READ_BLOCK: usize = 256 * 1024;

type SftpFile = russh_sftp::client::fs::File;

/// Читання файла сервера (bigjob entities EN-2.5): один дескриптор на весь
/// час читання на рушії `tokio`, а не відкриття на кожен шматок. Тримає
/// з'єднання — «Free VFSs now» не рве його посеред передачі (`sftp.rs`
/// `disconnect_unheld`, `strong_count`).
pub(crate) struct Reader {
    file: Arc<tokio::sync::Mutex<SftpFile>>,
    _conn: Arc<Conn>,
}

impl Reader {
    /// Лише звичайний файл (`mcview_load`); читання — від `offset`.
    pub(crate) async fn open(server: &Server, path: &str, offset: u64) -> VfsResult<Self> {
        let (server, path) = (server.clone(), path.to_string());
        on_runtime(async move {
            use tokio::io::AsyncSeekExt as _;
            let conn = conn(&server).await?;
            let meta = conn.sftp.metadata(path.clone()).await.map_err(map_err)?;
            if Meta::type_of_mode(meta.permissions.unwrap_or(0)) != crate::FileType::File {
                return Err(VfsError::Unsupported);
            }
            let mut file = conn.sftp.open(path).await.map_err(map_err)?;
            if offset > 0 {
                file.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| VfsError::Io(e.to_string()))?;
            }
            Ok(Self { file: Arc::new(tokio::sync::Mutex::new(file)), _conn: conn })
        })
        .await
    }

    /// Наступні до `max` байтів; коротше — лише на кінці файла.
    pub(crate) async fn read(&self, max: usize) -> VfsResult<Vec<u8>> {
        let file = self.file.clone();
        on_runtime(async move {
            let mut file = file.lock().await;
            let mut buf = vec![0u8; max];
            let mut read = 0;
            while read < max {
                let n = file.read(&mut buf[read..read + (max - read).min(READ_BLOCK)]).await.map_err(|e| VfsError::Io(e.to_string()))?;
                if n == 0 {
                    break;
                }
                read += n;
            }
            buf.truncate(read);
            Ok(buf)
        })
        .await
    }

    /// `count` байтів від `offset` (переглядач Opsbox).
    pub(crate) async fn read_at(&self, offset: u64, count: usize) -> VfsResult<Vec<u8>> {
        let file = self.file.clone();
        on_runtime(async move {
            use tokio::io::AsyncSeekExt as _;
            let mut file = file.lock().await;
            file.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| VfsError::Io(e.to_string()))?;
            let mut buf = vec![0u8; count];
            let mut read = 0;
            while read < count {
                let n = file.read(&mut buf[read..]).await.map_err(|e| VfsError::Io(e.to_string()))?;
                if n == 0 {
                    break;
                }
                read += n;
            }
            buf.truncate(read);
            Ok(buf)
        })
        .await
    }
}

/// Запис файла сервера: один дескриптор, суцільно (дірок SFTP не вміє).
pub(crate) struct Writer {
    file: Arc<tokio::sync::Mutex<SftpFile>>,
    _conn: Arc<Conn>,
    /// Append: довжина цілі до запису — `fstat` хендла (R-01).
    appended: Option<crate::Anchor>,
}

impl Writer {
    /// Відкрити ціль способом `how`: Replace обрізає, Append і Resume пишуть
    /// у кінець.
    pub(crate) async fn open(server: &Server, path: &str, how: crate::WriteMode, create_mode: Option<u32>) -> VfsResult<Self> {
        let (server, path) = (server.clone(), path.to_string());
        on_runtime(async move {
            use russh_sftp::protocol::OpenFlags;
            use tokio::io::AsyncSeekExt as _;
            let conn = conn(&server).await?;
            let flags = match how {
                crate::WriteMode::Replace => OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
                crate::WriteMode::Create => OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
                _ => OpenFlags::CREATE | OpenFlags::WRITE,
            };
            // Нова ціль — з правами джерела (R-28); наявній сервер прав не міняє.
            let mut file = match create_mode {
                Some(mode) => {
                    let mut attrs = attrs();
                    attrs.permissions = Some(mode & 0o7777);
                    conn.sftp.open_with_flags_and_attributes(path, flags, attrs).await.map_err(map_err)?
                }
                None => conn.sftp.open_with_flags(path, flags).await.map_err(map_err)?,
            };
            if !matches!(how, crate::WriteMode::Replace | crate::WriteMode::Create) {
                file.seek(std::io::SeekFrom::End(0)).await.map_err(|e| VfsError::Io(e.to_string()))?;
            }
            // SFTP v3 тотожності файла не дає: лише розмір того самого хендла.
            let appended = match how {
                crate::WriteMode::Append => Some(crate::Anchor { size: file.metadata().await.map_err(map_err)?.size.unwrap_or(0), id: None }),
                _ => None,
            };
            Ok(Self { file: Arc::new(tokio::sync::Mutex::new(file)), _conn: conn, appended })
        })
        .await
    }

    /// Append: що було в цілі до запису.
    pub(crate) fn anchor(&self) -> Option<crate::Anchor> {
        self.appended
    }

    pub(crate) async fn write(&self, chunk: Vec<u8>) -> VfsResult<()> {
        let file = self.file.clone();
        on_runtime(async move { file.lock().await.write_all(&chunk).await.map_err(|e| VfsError::Io(e.to_string())) }).await
    }

    /// Перевірене закриття; `sync` — `fsync@openssh.com` (сервер без
    /// розширення — прийнята межа, SPEC §45.2).
    pub(crate) async fn finish(self, sync: bool) -> VfsResult<()> {
        let file = self.file.clone();
        on_runtime(async move {
            let mut file = file.lock().await;
            if sync {
                file.sync_all().await.map_err(map_err)?;
            }
            file.shutdown().await.map_err(|e| VfsError::Io(e.to_string()))
        })
        .await
    }

    /// Запис кинуто: дескриптор закривається без перевірки.
    pub(crate) async fn abort(self) {
        let file = self.file.clone();
        on_runtime(async move {
            let _ = file.lock().await.shutdown().await;
        })
        .await;
    }
}

/// Зняти дописаний шматок (R-01): ціль відкривається на запис без обрізання,
/// довжина ставиться через той самий хендл (`fsetstat`).
pub(crate) async fn undo_append(server: &Server, path: &str, anchor: crate::Anchor) -> VfsResult<()> {
    let (server, path) = (server.clone(), path.to_string());
    on_runtime(async move {
        use russh_sftp::protocol::OpenFlags;
        let conn = conn(&server).await?;
        let file = conn.sftp.open_with_flags(path, OpenFlags::WRITE).await.map_err(map_err)?;
        let mut attrs = attrs();
        attrs.size = Some(anchor.size);
        file.set_metadata(attrs).await.map_err(map_err)?;
        let mut file = file;
        file.shutdown().await.map_err(|e| VfsError::Io(e.to_string()))
    })
    .await
}

pub(crate) async fn create_dir(server: &Server, path: &str) -> VfsResult<()> {
    let path = path.to_string();
    with_sftp(server, move |c| async move { c.sftp.create_dir(path).await.map_err(map_err) }).await
}

pub(crate) async fn remove_file(server: &Server, path: &str) -> VfsResult<()> {
    let path = path.to_string();
    with_sftp(server, move |c| async move { c.sftp.remove_file(path).await.map_err(map_err) }).await
}

pub(crate) async fn remove_dir(server: &Server, path: &str) -> VfsResult<()> {
    let path = path.to_string();
    with_sftp(server, move |c| async move { c.sftp.remove_dir(path).await.map_err(map_err) }).await
}

pub(crate) async fn rename(server: &Server, from: &str, to: &str) -> VfsResult<()> {
    let (from, to) = (from.to_string(), to.to_string());
    with_sftp(server, move |c| async move { c.sftp.rename(from, to).await.map_err(map_err) }).await
}

pub(crate) async fn symlink(server: &Server, target: &str, link: &str) -> VfsResult<()> {
    let (target, link) = (target.to_string(), link.to_string());
    // `SSH_FXP_SYMLINK` в OpenSSH приймає аргументи навпаки від RFC:
    // першою — ціль. Бібліотека кладе першим свій перший аргумент.
    with_sftp(server, move |c| async move { c.sftp.symlink(target, link).await.map_err(map_err) }).await
}

pub(crate) async fn hard_link(server: &Server, from: &str, to: &str) -> VfsResult<()> {
    let (from, to) = (from.to_string(), to.to_string());
    with_sftp(server, move |c| async move {
        match c.sftp.hardlink(from, to).await.map_err(map_err)? {
            true => Ok(()),
            false => Err(VfsError::Unsupported),
        }
    })
    .await
}

pub(crate) async fn set_attrs(server: &Server, path: &str, attrs: russh_sftp::protocol::FileAttributes) -> VfsResult<()> {
    let path = path.to_string();
    with_sftp(server, move |c| async move { c.sftp.set_metadata(path, attrs).await.map_err(map_err) }).await
}

/// Порожні атрибути для `SETSTAT`: лише задані поля міняються. Не
/// `default()` — там розмір 0 і права 0777, і файл обрізався б.
pub(crate) fn attrs() -> russh_sftp::protocol::FileAttributes {
    russh_sftp::protocol::FileAttributes::empty()
}

pub(crate) async fn statfs(server: &Server, path: &str) -> VfsResult<Option<(u64, u64)>> {
    let path = path.to_string();
    with_sftp(server, move |c| async move {
        let info = c.sftp.fs_info(path).await.map_err(map_err)?;
        Ok(info.map(|s| (s.blocks_avail * s.fragment_size, s.blocks * s.fragment_size)))
    })
    .await
}

/// Команда на самому сервері (`cp -R`, `du`, `grep`): код виходу, stdout,
/// stderr.
pub async fn exec(server: &Server, command: &str) -> VfsResult<(u32, Vec<u8>, Vec<u8>)> {
    exec_with(server, command, Arc::new(|| false)).await
}

/// Команда на сервері, яку можна перервати: `cancelled` питається раз на
/// 200 мс, і `true` гасить команду на сервері (SIGTERM її групі).
pub async fn exec_with(
    server: &Server,
    command: &str,
    cancelled: crate::ssh::Cancelled,
) -> VfsResult<(u32, Vec<u8>, Vec<u8>)> {
    let command = command.to_string();
    with_sftp(server, move |c| async move { exec_on(&c, command, cancelled).await }).await
}

async fn exec_on(c: &Conn, command: String, cancelled: crate::ssh::Cancelled) -> VfsResult<(u32, Vec<u8>, Vec<u8>)> {
    let ran = c.ssh.run_until(&command, &*cancelled).await?;
    let code = ran.code as u32;
    // Обрив — своєю причиною, а не «exit code 255» (R-274).
    let err = if code == 0 { ran.stderr } else { ran.reason().into_bytes() };
    Ok((code, ran.stdout, err))
}

const EXEC_MARKER: &str = "zmc-command-done";

fn has_marker(out: &[u8]) -> bool {
    String::from_utf8_lossy(out).lines().any(|l| l == EXEC_MARKER)
}

/// Чи виконує сервер команди: раз на з'єднання. Сервер лише з SFTP
/// (`ForceCommand internal-sftp`) — ні, тоді все робиться через SFTP.
pub async fn can_exec(server: &Server) -> bool {
    with_sftp(server, |c| async move {
        let ok = *c
            .exec_ok
            .get_or_init(|| async {
                exec_on(&c, format!("echo {EXEC_MARKER}"), Arc::new(|| false))
                    .await
                    .is_ok_and(|(code, out, _)| code == 0 && has_marker(&out))
            })
            .await;
        Ok(ok)
    })
    .await
    .unwrap_or(false)
}

/// Команда, успіх якої підтверджує сама: код нуль і маркер у виводі — не
/// лише код, який міг прийти від обгортки чи обірваного каналу. Помилка —
/// текст зі stderr.
pub async fn exec_checked(
    server: &Server,
    command: &str,
    cancelled: crate::ssh::Cancelled,
) -> VfsResult<()> {
    let (code, out, err) = exec_with(server, &format!("{command} && echo {EXEC_MARKER}"), cancelled).await?;
    if code == 0 && has_marker(&out) {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&err).trim().to_string();
    Err(VfsError::Io(if err.is_empty() { format!("exit code {code}") } else { err }))
}

/// Шлях у лапках для `sh` на сервері.
pub fn shell_quote(path: &str) -> String {
    mc_paths::shell::quote(path)
}

/// Розмір дерева командою shell на сервері чи хості — тим самим правилом,
/// що локальний обхід і `do_compute_dir_size` MC (`file.c:656-665`): сума
/// `st_size` усього, що не каталог, кожен жорсткий лінк окремо (host-rule
/// HR-2.1, R-79). Друкує байти й кількість; `find` без `-printf` (BusyBox)
/// не дає нічого, і тоді — запасний обхід. Нечитаний підкаталог лише
/// пропускається, як локально.
pub fn tree_size_command(quoted: &str) -> String {
    format!("{{ find {quoted} ! -type d -printf '%s\\n' 2>/dev/null || echo FAIL; }} | awk '/^FAIL$/ {{ f = 1; next }} {{ s += $1; n++ }} END {{ if (f && n == 0) exit 1; printf \"%.0f\\n%d\\n\", s, n }}'")
}

/// Відповідь `tree_size_command`: байти й кількість.
pub fn parse_tree_size(out: &[u8]) -> Option<(u64, usize)> {
    let out = String::from_utf8_lossy(out);
    let mut lines = out.lines();
    let bytes = lines.next()?.trim().parse().ok()?;
    let count = lines.next()?.trim().parse().ok()?;
    Some((bytes, count))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    /// Мертве з'єднання видно з потоку сесії, хоч би якою операцією й з
    /// яким текстом помилки дійшов запит: надіслане без відповіді довше
    /// за межу — мовчить; будь-яка відповідь знімає позначку (R-30).
    #[test]
    fn тиша_на_запит_мертве_зєднання() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let limit = std::time::Duration::from_secs(REQUEST_TIMEOUT);
        runtime().block_on(async {
            let (ours, mut server) = tokio::io::duplex(64);
            let answers = Arc::new(Answers::default());
            let mut stream = Watched { inner: ours, answers: answers.clone() };
            let later = || std::time::Instant::now() + limit;
            assert!(!answers.silent_at(later(), limit), "без запитів — живе");

            stream.write_all(b"request").await.unwrap();
            let mut got = [0u8; 7];
            server.read_exact(&mut got).await.unwrap();
            assert!(answers.silent_at(later(), limit), "запит без відповіді довше за межу");
            assert!(!answers.silent_at(std::time::Instant::now(), limit), "у межах — ще живе");

            server.write_all(b"reply").await.unwrap();
            let mut reply = [0u8; 5];
            stream.read_exact(&mut reply).await.unwrap();
            assert!(!answers.silent_at(later(), limit), "відповідь прийшла — живе");
        });
    }

    /// Живий сервер: `ZMC_TEST_SFTP=користувач@127.0.0.1:2222`, ключ і
    /// машина — у конфізі `ssh`, який бере `ssh` з `PATH`.
    #[test]
    fn живий_сервер() {
        let Ok(target) = std::env::var("ZMC_TEST_SFTP") else {
            return;
        };
        let (path, _) = crate::VfsPath::parse_sftp_with_password(&target).unwrap();
        let crate::VfsPath::Sftp { server, .. } = path else {
            panic!()
        };
        smol::block_on(async {
            connect(&server, &crate::ssh::nobody()).await.unwrap();
            let dir = format!("/tmp/zmc-sftp-test-{}", std::process::id());
            let _ = create_dir(&server, &dir).await;
            let a = crate::VfsPath::Sftp { server: server.clone(), path: format!("{dir}/a.txt") };
            crate::write_all(&a, b"hello".to_vec(), None).await.unwrap();
            let entries = read_dir(&server, &dir).await.unwrap();
            assert!(entries.iter().any(|e| e.name == "a.txt" && e.meta.size == 5));
            assert_eq!(crate::read_all(&a).await.unwrap(), b"hello");
            assert_eq!(crate::read(&a, 1, 3).await.unwrap().read_to_end().await.unwrap(), b"ell");
            assert_eq!(crate::Window::open(&a).await.unwrap().read_at(1, 3).await.unwrap(), b"ell");
            let path = crate::VfsPath::Sftp { server: server.clone(), path: format!("{dir}/a.txt") };
            crate::set_mode(&path, 0o600).await.unwrap();
            crate::set_times(&path, crate::Times::secs(1000, 2000)).await.unwrap();
            let meta = metadata(&server, &format!("{dir}/a.txt"), false).await.unwrap();
            assert_eq!((meta.size, meta.mode & 0o777, meta.mtime), (5, 0o600, 2000));
            // Append і Resume (Reget) на насосі: на сервер і з сервера
            // (EN-2.8).
            let local = tempfile::tempdir().unwrap();
            let source = local.path().join("up.txt");
            let up = crate::VfsPath::Sftp { server: server.clone(), path: format!("{dir}/up.txt") };
            let copy = async |from: &std::path::Path, to: &crate::VfsPath, how| {
                crate::copy_file(&crate::VfsPath::Local(from.to_path_buf()), to, how, crate::TransferOptions::default(), &crate::Transfer::quiet()).await
            };
            std::fs::write(&source, b"uploaded").unwrap();
            copy(&source, &up, crate::WriteMode::Replace).await.unwrap();
            assert_eq!(crate::read_all(&up).await.unwrap(), b"uploaded");
            std::fs::write(&source, b"++").unwrap();
            copy(&source, &up, crate::WriteMode::Append).await.unwrap();
            assert_eq!(crate::read_all(&up).await.unwrap(), b"uploaded++");
            std::fs::write(&source, b"uploaded++tail").unwrap();
            copy(&source, &up, crate::WriteMode::Resume).await.unwrap();
            assert_eq!(crate::read_all(&up).await.unwrap(), b"uploaded++tail");
            let back = local.path().join("back.txt");
            std::fs::write(&back, b"upl").unwrap();
            crate::copy_file(&up, &crate::VfsPath::Local(back.clone()), crate::WriteMode::Resume, crate::TransferOptions::default(), &crate::Transfer::quiet()).await.unwrap();
            assert_eq!(std::fs::read(&back).unwrap(), b"uploaded++tail");
            // Append з сервера на диск.
            std::fs::write(&back, b">").unwrap();
            crate::copy_file(&up, &crate::VfsPath::Local(back.clone()), crate::WriteMode::Append, crate::TransferOptions::default(), &crate::Transfer::quiet()).await.unwrap();
            assert_eq!(std::fs::read(&back).unwrap(), b">uploaded++tail");
            remove_file(&server, &format!("{dir}/up.txt")).await.unwrap();
            // Симлінк: ціль і ім'я не переставлені (OpenSSH читає їх навпаки
            // від RFC).
            symlink(&server, "a.txt", &format!("{dir}/lnk")).await.unwrap();
            assert_eq!(read_link(&server, &format!("{dir}/lnk")).await.unwrap(), PathBuf::from("a.txt"));
            let lnk = crate::VfsPath::Sftp { server: server.clone(), path: format!("{dir}/lnk") };
            assert_eq!(crate::read_all(&lnk).await.unwrap(), b"hello");
            remove_file(&server, &format!("{dir}/lnk")).await.unwrap();
            assert!(can_exec(&server).await);
            let (code, out, _) = exec(&server, &format!("cat {}", shell_quote(&format!("{dir}/a.txt")))).await.unwrap();
            assert_eq!((code, out.as_slice()), (0, &b"hello"[..]));
            // Скасована команда гине й на сервері, а не лише тут.
            let mark = format!("{dir}/still-running");
            let start = std::time::Instant::now();
            let cancelled = exec_with(&server, &format!("sleep 3; touch {mark}"), Arc::new(move || start.elapsed().as_millis() > 500)).await;
            assert_eq!(cancelled.err(), Some(VfsError::Cancelled));
            smol::Timer::after(std::time::Duration::from_secs(4)).await;
            assert_eq!(metadata(&server, &mark, false).await.err(), Some(VfsError::NotFound));
            remove_file(&server, &format!("{dir}/a.txt")).await.unwrap();
            remove_dir(&server, &dir).await.unwrap();
        });
    }
}

#[cfg(test)]
mod speed {
    /// Швидкість передачі (`ZMC_TEST_SFTP_SPEED=1`): 1 ГБ на сервер і назад.
    #[test]
    fn швидкість_1гб() {
        #![allow(clippy::disallowed_methods)]
        let (Ok(target), Ok(_)) = (std::env::var("ZMC_TEST_SFTP"), std::env::var("ZMC_TEST_SFTP_SPEED")) else { return };
        let (path, _) = crate::VfsPath::parse_sftp_with_password(&target).unwrap();
        let crate::VfsPath::Sftp { server, .. } = path else { panic!() };
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big");
        std::fs::write(&src, vec![0x5au8; 1 << 30]).unwrap();
        smol::block_on(async {
            super::connect(&server, &crate::ssh::nobody()).await.unwrap();
            let remote = crate::VfsPath::Sftp { server: server.clone(), path: format!("/tmp/zmc-speed-{}", std::process::id()) };
            let t = crate::Transfer::quiet();
            let start = std::time::Instant::now();
            crate::copy_file(&crate::VfsPath::Local(src.clone()), &remote, crate::WriteMode::Replace, crate::TransferOptions::default(), &t).await.unwrap();
            let up = start.elapsed();
            let back = dir.path().join("back");
            let start = std::time::Instant::now();
            crate::copy_file(&remote, &crate::VfsPath::Local(back.clone()), crate::WriteMode::Replace, crate::TransferOptions::default(), &t).await.unwrap();
            let down = start.elapsed();
            eprintln!("SPEED up {:.1}s down {:.1}s", up.as_secs_f64(), down.as_secs_f64());
            crate::remove_file(&remote).await.unwrap();
        });
    }
}

#[cfg(test)]
mod tree_size_tests {
    #![allow(clippy::disallowed_methods)]
    use super::*;

    #[test]
    fn розмір_дерева_командою_як_локально() {
        let dir = std::env::temp_dir().join(format!("zmc-tree-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a"), b"12345").unwrap();
        std::fs::write(dir.join("sub/b"), b"123").unwrap();
        std::fs::hard_link(dir.join("a"), dir.join("sub/a2")).unwrap();
        let command = tree_size_command(&shell_quote(&dir.to_string_lossy()));
        let out = std::process::Command::new("sh").arg("-c").arg(&command).output().unwrap();
        assert_eq!(parse_tree_size(&out.stdout), Some((13, 3)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
