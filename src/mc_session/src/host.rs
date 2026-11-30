//! Хост очима Pult: фасад `mc_vfs`, але через сесію в Opsbox
//! (doc/SPEC-zmc.md §30 P-3.2, P-14.1). Імена й сигнатури ті самі,
//! що в `mc_vfs`, лише асинхронні й без `Send`: RPC крутиться на головному
//! потоці Pult.

use crate::asked::Ask as _;
use std::cell::RefCell;
use std::ffi::OsString;
use std::future::Future;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use mc_proto::convert;
use crate::node::{Node, Writer, found_node, started, write_params};
use mc_proto::opsbox_capnp::{byte_sink, copy, files, history, launch, panel, result, session, vfs, viewer};
use mc_vfs::{DirEntry, Meta, VfsError, VfsPath, VfsResult};

/// Номери й імена користувачів чи груп.
pub type IdNames = Vec<(u32, String)>;

/// Перше читання вікна файла (`ViewFile.window`, SPEC instant-open FO-11.5):
/// байти `[start, end)`; `cut` — `start` посеред рядка, на межі шматка, і
/// тоді `utf8` — сторінка вікна, а `chars` і `bytes` — довжина рядка перед
/// `start` у знаках і байтах файла (FO-2.3, FO-3.2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileWindow {
    pub start: u64,
    pub end: u64,
    pub data: Vec<u8>,
    pub cut: bool,
    pub utf8: bool,
    pub chars: u64,
    pub bytes: u64,
}

/// Початок файла для переглядача (`Viewer.open`, `ViewFile.probe`).
#[derive(Clone)]
pub struct Probe {
    pub size: u64,
    /// Перша сторінка — або весь уміст файла без розміру (`whole`).
    pub head: Vec<u8>,
    pub whole: bool,
    pub mtime: i64,
    /// Файла нема (новий) чи пункт без імені: шматок порожній (SPEC
    /// instant-open FO-7.1).
    pub missing: bool,
}

impl Probe {
    /// У шматку весь файл: файл без розміру, малий файл, порожній, новий.
    /// Першому етапу F4 тоді нема чого прискорювати (FO-7.1).
    pub fn complete(&self) -> bool {
        self.whole || self.head.len() as u64 >= self.size
    }
}

/// Сесія в Opsbox: сама сесія й capability за поняттями (SPEC
/// session-client SC-9.1).
#[derive(Clone)]
pub struct Host {
    session: session::Client,
    files: Files,
    panel: Panel,
    viewer: Viewer,
    documents: crate::document::Documents,
    operations: crate::ops::Operations,
    launch: Launch,
    vfs: Vfs,
    history: History,
    claude: crate::agent::Claude,
    valise: crate::valise::Valise,
    shells: crate::shell::Shells,
}

/// Чи повертати копію на місце на кінці власника.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyPolicy {
    Never,
    AtEnd,
}

/// Копія в реєстрі сесії Opsbox: номер, шлях на хості і чи вона тимчасова
/// (`false` — сам локальний файл).
#[derive(Clone, Debug)]
pub struct CopyInfo {
    pub id: u64,
    pub path: PathBuf,
    pub temporary: bool,
}

impl CopyInfo {
    fn read(info: mc_proto::opsbox_capnp::temp_copy_info::Reader) -> capnp::Result<Self> {
        Ok(Self { id: info.get_id(), path: PathBuf::from(OsString::from_vec(info.get_path()?.to_vec())), temporary: info.get_temporary() })
    }
}

/// Файлова система хоста: фасад `mc_vfs`.
#[derive(Clone)]
pub struct Files {
    client: files::Client,
}

/// Панель: відкриття каталогу (`Dir`), панелізація.
#[derive(Clone)]
pub struct Panel {
    pub(crate) client: panel::Client,
}

/// Переглядач: початок файла, рядки, пошук, Filtered view.
#[derive(Clone)]
pub struct Viewer {
    pub(crate) client: viewer::Client,
}

/// Запуски поза Runner.
#[derive(Clone)]
pub struct Launch {
    pub(crate) client: launch::Client,
}

/// VFS хоста: сервери й архіви.
#[derive(Clone)]
pub struct Vfs {
    client: vfs::Client,
}

/// Позиції у файлах та історія файлів.
#[derive(Clone)]
pub struct History {
    client: history::Client,
}

/// Режим Info панелі (`info_show_info` MC): дані файла, яких нема в записі
/// каталогу, і файлова система під ним.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PathInfo {
    pub dev: u64,
    pub ino: u64,
    pub blocks: u64,
    /// Атрибути ext2 рядком MC; `None` — недоступні.
    pub attrs: Option<String>,
    pub fs: Option<FsInfo>,
}

/// Файлова система під файлом (`my_statfs`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FsInfo {
    pub mount_point: String,
    pub device: String,
    pub fs_type: String,
    pub fs_dev: u64,
    pub avail_kib: u64,
    pub total_kib: u64,
    pub free_nodes: u64,
    pub nodes: u64,
}

/// Прочитаний каталог панелі (P-6.1).
#[derive(Clone, Debug)]
pub struct Listing {
    pub path: VfsPath,
    pub entries: Vec<DirEntry>,
    /// Метадані `..`; `None` — каталог без батька.
    pub parent: Option<Meta>,
    /// Вільне й усе місце; `None` — невідомо.
    pub free: Option<(u64, u64)>,
    /// Що сказати людині про каталог.
    pub notice: Option<String>,
}

/// Виклик без відповіді для людини з `result :Result(Void)` (SC-8.3): і
/// помилка зв'язку, і помилка хоста — у журнал.
pub(crate) async fn fire_result<T: ResultReply + 'static>(what: &'static str, promise: impl Future<Output = capnp::Result<capnp::capability::Response<T>>>) {
    let checked = match promise.await {
        Ok(reply) => T::check(&reply),
        Err(err) => Err(rpc(err)),
    };
    if let Err(err) = checked {
        log::warn!("{what}: {err}");
    }
}

/// Відповідь із полем `result :Result(Void)`.
pub(crate) trait ResultReply: capnp::traits::Owned + Sized {
    fn check(reply: &capnp::capability::Response<Self>) -> VfsResult<()>;
}

macro_rules! result_reply {
    ($($owned:ty),*) => {$(
        impl ResultReply for $owned {
            fn check(reply: &capnp::capability::Response<Self>) -> VfsResult<()> {
                take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))
            }
        }
    )*};
}

result_reply!(history::forget_results::Owned);

/// Виклик без відповіді для людини (SC-8.3): помилка — у журнал, а не
/// мовчки.
pub(crate) async fn fire<T: capnp::traits::Owned + 'static>(what: &'static str, promise: impl Future<Output = capnp::Result<capnp::capability::Response<T>>>) {
    if let Err(err) = promise.await {
        log::warn!("{what}: {err}");
    }
}

use crate::rpc;

/// Знаходження конвеєром (bigjob opsbox-protocol PT-2.29): об'єкт — одразу,
/// і його методи можна кликати до відповіді; сама відповідь — окремим
/// майбутнім. Знаходження, що не вдалося, дає об'єкт-відмову (PT-2.30): кожен
/// його метод із результатом відповідає тією самою помилкою, тож чекати
/// відповіді треба лише тоді, коли наступний крок залежить від її даних.
pub struct Found<O, T = ()> {
    pub object: O,
    pub reply: futures::future::LocalBoxFuture<'static, VfsResult<T>>,
}

/// `Result(T)` відповіді: значення читає `read`.
pub(crate) fn take<'a, O, T>(
    input: capnp::Result<result::Reader<'a, O>>,
    read: impl FnOnce(O::Reader<'a>) -> capnp::Result<T>,
) -> VfsResult<T>
where
    O: capnp::traits::Owned,
{
    match input.map_err(rpc)?.which().map_err(|e| VfsError::Protocol(e.to_string()))? {
        result::Ok(value) => read(value.map_err(rpc)?).map_err(rpc),
        result::Err(err) => Err(convert::read_error(err.map_err(rpc)?).map_err(rpc)?),
    }
}

/// Вид операції сесії (OP-8.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationKind {
    Copy,
    Move,
    Delete,
}

/// Операція сесії очима Pult (bigjob entities EN-10.2).
#[derive(Clone, Debug)]
pub struct OperationInfo {
    pub id: u64,
    pub kind: OperationKind,
    /// Підпис, який склав Pult, що її запустив.
    pub label: String,
    /// План: у фоні, а не на екрані.
    pub background: bool,
    pub suspended: bool,
    /// Час старту, секунди Unix.
    pub started_at: i64,
    /// Скінчена: кількість помилок і чи перервано.
    pub summary: Option<(usize, bool)>,
    /// Ключ запиту `copy` чи `delete` (PT-6.1).
    pub key: crate::RequestKey,
}

/// Що живе в сесії (S-3.1).
#[derive(Clone, Debug, Default)]
pub struct SessionState {
    /// Список відкритих файлів сесії (bigjob screen-cache EK-2.1).
    pub entries: Vec<crate::document::EntryInfo>,
    /// Операції сесії: і ті, що йдуть, і скінчені з підсумком.
    pub operations: Vec<OperationInfo>,
}

impl Host {
    /// Сесія й усі її capability — конвеєром, без обходів (SC-9.1).
    pub(crate) fn new(session: session::Client) -> Self {
        Self {
            files: Files { client: session.files_request().pipe().get_files() },
            panel: Panel { client: session.panel_request().pipe().get_panel() },
            viewer: Viewer { client: session.viewer_request().pipe().get_viewer() },
            documents: crate::document::Documents { client: session.documents_request().pipe().get_documents() },
            operations: crate::ops::Operations { client: session.operations_request().pipe().get_operations() },
            launch: Launch { client: session.launch_request().pipe().get_launch() },
            vfs: Vfs { client: session.vfs_request().pipe().get_vfs() },
            history: History { client: session.history_request().pipe().get_history() },
            claude: crate::agent::Claude { client: session.claude_request().pipe().get_claude() },
            valise: crate::valise::Valise::new(session.valise_request().pipe().get_valise()),
            shells: crate::shell::Shells { client: session.shells_request().pipe().get_shells() },
            session,
        }
    }

    pub(crate) fn session(&self) -> &session::Client {
        &self.session
    }

    pub fn files(&self) -> &Files {
        &self.files
    }

    pub fn panel(&self) -> &Panel {
        &self.panel
    }

    pub fn viewer(&self) -> &Viewer {
        &self.viewer
    }

    pub fn documents(&self) -> &crate::document::Documents {
        &self.documents
    }

    pub fn operations(&self) -> &crate::ops::Operations {
        &self.operations
    }

    pub fn launch(&self) -> &Launch {
        &self.launch
    }

    pub fn vfs(&self) -> &Vfs {
        &self.vfs
    }

    pub fn history(&self) -> &History {
        &self.history
    }

    pub fn claude(&self) -> &crate::agent::Claude {
        &self.claude
    }

    pub fn valise(&self) -> &crate::valise::Valise {
        &self.valise
    }

    /// Shells сесії (shell-layer SL-15.1).
    pub fn shells(&self) -> &crate::shell::Shells {
        &self.shells
    }

    /// Усе, що живе в сесії, з подробицями (підхоплення сесії, S-3.1).
    pub fn session_state(&self) -> impl Future<Output = VfsResult<SessionState>> + 'static + use<> {
        let sent = self.session.state_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            let reply = reply.get().map_err(rpc)?;
            let entries = crate::document::read_entries(reply.get_entries().map_err(rpc)?)?;
            let mut operations = Vec::new();
            for op in reply.get_operations().map_err(rpc)?.iter() {
                let kind = match op.get_kind().map_err(|_| mc_vfs::VfsError::Protocol("unknown operation kind".into()))? {
                    mc_proto::opsbox_capnp::OperationKind::Copy => OperationKind::Copy,
                    mc_proto::opsbox_capnp::OperationKind::Move => OperationKind::Move,
                    mc_proto::opsbox_capnp::OperationKind::Delete => OperationKind::Delete,
                };
                operations.push(OperationInfo {
                    id: op.get_id(),
                    kind,
                    label: convert::text(op.get_label().map_err(rpc)?).unwrap_or_default(),
                    background: op.get_background(),
                    suspended: op.get_suspended(),
                    started_at: op.get_started_at(),
                    summary: op.get_finished().then(|| (op.get_errors() as usize, op.get_aborted())),
                    key: convert::read_key(op.get_key()),
                });
            }
            Ok(SessionState { entries, operations })
        }
    }

    /// Закрити свою сесію (PT-5.14): відповідь — коли Opsbox її справді
    /// закрив; `Gone` — з'єднання її вже не тримає.
    pub fn close(&self) -> impl Future<Output = VfsResult<crate::SessionClose>> + 'static + use<> {
        let sent = self.session.close_request().ask();
        async move {
            use mc_proto::opsbox_capnp::session_close;
            let reply = sent.await.map_err(rpc)?;
            let result = reply.get().and_then(|r| r.get_result()).map_err(rpc)?;
            Ok(match result.which().map_err(|err| mc_vfs::VfsError::Protocol(err.to_string()))? {
                session_close::Closed(_) => crate::SessionClose::Closed,
                session_close::Gone(_) => crate::SessionClose::Gone,
            })
        }
    }

    /// Точка повернення вікна — у сесію (S-2.3).
    pub fn set_return_point(&self, text: &str) -> impl Future<Output = ()> + 'static + use<> {
        let mut request = self.session.set_return_point_request();
        request.get().set_text(text.as_bytes());
        fire("setReturnPoint", request.ask())
    }
}

impl Files {
    /// Знайти файл чи каталог (PT-6.13); `follow` — вузол того, куди веде
    /// симлінк.
    pub fn node(&self, path: &VfsPath, follow: bool) -> Found<Node, Meta> {
        let mut request = self.client.node_request();
        convert::write_path(request.get().init_path(), path);
        request.get().set_follow(follow);
        found_node!(request)
    }

    /// Каталог; `all` — з батьками (`mkdir -p`). Наявний каталог —
    /// `AlreadyExists` у відповіді (MC, `cmd.c:776`), а вузол — його.
    pub fn create_dir(&self, path: &VfsPath, all: bool) -> Found<Node, Meta> {
        let mut request = self.client.create_dir_request();
        convert::write_path(request.get().init_path(), path);
        request.get().set_all(all);
        found_node!(request)
    }

    /// Симлінк `link`, що веде на `target`.
    pub fn symlink(&self, target: &Path, link: &VfsPath) -> Found<Node, Meta> {
        let mut request = self.client.symlink_request();
        request.get().set_target(target.as_os_str().as_bytes());
        convert::write_path(request.get().init_link(), link);
        found_node!(request)
    }

    pub fn hard_link(&self, from: &VfsPath, to: &VfsPath) -> Found<Node, Meta> {
        let mut request = self.client.hard_link_request();
        convert::write_path(request.get().init_from(), from);
        convert::write_path(request.get().init_to(), to);
        found_node!(request)
    }

    /// Спецфайл з тим самим типом і номером (VO-2.4).
    pub fn mknod(&self, path: &VfsPath, mode: u32, rdev: u64) -> Found<Node, Meta> {
        let mut request = self.client.mknod_request();
        convert::write_path(request.get().init_path(), path);
        request.get().set_mode(mode);
        request.get().set_rdev(rdev);
        found_node!(request)
    }

    /// Запис файла `path` на хості потоком (SC-9.2, PT-6.16) способом `how`;
    /// `sync` — `fsync` перед кінцем (SPEC §45.2); `sparse` — джерело
    /// розріджене, нулі стануть дірками (DR-204). Приймач і вузол — одразу,
    /// відповідь — з якого місця слати. Нема права писати — відмова до
    /// передачі (FL-2.2, крок 1): помилка відповіді, першого шматка й звіт
    /// кінця з `touched` = false.
    pub fn write(&self, path: &VfsPath, how: mc_vfs::WriteMode, sync: bool, sparse: bool, create_mode: Option<u32>) -> Found<Writer, u64> {
        let mut request = self.client.write_request();
        convert::write_path(request.get().init_path(), path);
        write_params!(request, how, sync, sparse, create_mode);
        started!(request)
    }

    /// `write`, дочекавшись відповіді: відмова — тут, місце — у `Writer`.
    pub fn open_writer(&self, path: &VfsPath, how: mc_vfs::WriteMode, sync: bool, sparse: bool, create_mode: Option<u32>) -> impl Future<Output = VfsResult<Writer>> + 'static + use<> {
        let Found { object, reply } = self.write(path, how, sync, sparse, create_mode);
        async move { reply.await.map(|offset| object.at(offset)) }
    }

    /// Файл цілком — потоком у Opsbox, який пише його на місце з `fsync`
    /// (P-8.2, SPEC §45.2); шматки йдуть, не чекаючи відповіді запису.
    pub fn write_stream(&self, path: &VfsPath, data: Vec<u8>) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        let Found { object, reply } = self.write(path, mc_vfs::WriteMode::Replace, true, false, None);
        object.send_all(data, reply)
    }

    /// Невеликий файл цілком (скрипт меню, блок редактора).
    pub fn write_all(&self, path: &VfsPath, data: &[u8]) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        self.write_stream(path, data.to_vec())
    }

    // Допоміжні функції над шляхом (PT-6.13): знаходження і дія одним
    // конвеєром, одним очікуванням.

    /// Дія `act` над вузлом `path` конвеєром: помилку знаходження несе сама
    /// дія (об'єкт-відмова, PT-2.30).
    fn on<T, F, A>(&self, path: &VfsPath, follow: bool, act: A) -> impl Future<Output = VfsResult<T>> + 'static + use<T, F, A>
    where
        F: Future<Output = VfsResult<T>> + 'static,
        A: FnOnce(&Node) -> F,
    {
        let Found { object, reply } = self.node(path, follow);
        let done = act(&object);
        async move { futures::join!(reply, done).1 }
    }

    pub fn metadata(&self, path: &VfsPath, follow: bool) -> impl Future<Output = VfsResult<Meta>> + 'static + use<> {
        self.node(path, follow).reply
    }

    pub fn read_link(&self, path: &VfsPath) -> impl Future<Output = VfsResult<PathBuf>> + 'static + use<> {
        self.on(path, false, Node::read_link)
    }

    /// Файл, симлінк, спецфайл чи порожній каталог — за видом.
    pub fn remove(&self, path: &VfsPath) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        self.on(path, false, Node::remove)
    }

    pub fn rename(&self, from: &VfsPath, to: &VfsPath) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        let to = to.clone();
        self.on(from, false, move |node| {
            let renamed = node.rename(&to).reply;
            async move { renamed.await.map(drop) }
        })
    }

    /// Власник, права, часи одним викликом (PT-6.15).
    pub fn set_attributes(&self, path: &VfsPath, attributes: &mc_vfs::Attributes) -> impl Future<Output = VfsResult<(Meta, Vec<mc_vfs::AttributeFailure>)>> + 'static + use<> {
        let attributes = *attributes;
        self.on(path, true, move |node| node.set_attributes(&attributes))
    }

    pub fn undo_append(&self, path: &VfsPath, anchor: mc_vfs::Anchor) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        self.on(path, true, move |node| node.undo_append(anchor))
    }

    /// Вільне й усе місце; не дізнатися — помилка.
    pub fn statfs(&self, path: &VfsPath) -> impl Future<Output = VfsResult<(u64, u64)>> + 'static + use<> {
        self.on(path, true, Node::statfs)
    }

    pub fn dir_size(&self, path: &VfsPath) -> impl Future<Output = VfsResult<u64>> + 'static + use<> {
        self.on(path, true, Node::dir_size)
    }

    pub fn canonicalize(&self, path: &VfsPath) -> impl Future<Output = VfsResult<VfsPath>> + 'static + use<> {
        self.on(path, false, Node::canonicalize)
    }

    /// Режим Info (F-1.18, PT-6.19) за повним шляхом — для панелізованого
    /// списку: вузол і `info` конвеєром, одне очікування.
    pub fn info(&self, path: &VfsPath) -> impl Future<Output = VfsResult<PathInfo>> + 'static + use<> {
        self.on(path, false, Node::info)
    }

    /// Чи можна писати місце на хості до запису (SPEC §45.2): наявне — його
    /// вузол, нове — каталог, де воно з'явиться.
    pub fn writable(&self, path: &VfsPath) -> impl Future<Output = mc_vfs::Writable> + 'static + use<> {
        let Found { object, reply } = self.node(path, true);
        let answer = object.writable();
        let parent = path.parent().map(|dir| self.node(&dir, true).object);
        async move {
            let (found, answer) = futures::join!(reply, answer);
            match (found, parent) {
                (Err(VfsError::NotFound), Some(dir)) => dir.writable().await,
                _ => answer,
            }
        }
    }

    /// `count` байтів від `offset` (переглядач, P-6.2).
    pub fn read_range(&self, path: &VfsPath, offset: u64, count: usize) -> impl Future<Output = VfsResult<Vec<u8>>> + 'static + use<> {
        self.on(path, true, move |node| node.read(offset, count.max(1) as u64))
    }

    /// Файл цілком: Opsbox шле його шматками в приймач (P-5.3).
    pub fn read_all(&self, path: &VfsPath) -> impl Future<Output = VfsResult<Vec<u8>>> + 'static + use<> {
        self.on(path, true, Node::read_all)
    }

    /// Файл цілком потоком у файл `file` машини Pult (копія для програми
    /// робочого столу): у пам'яті він не збирається.
    pub fn read_into(&self, path: &VfsPath, file: std::fs::File) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        self.on(path, true, move |node| node.read_into(file))
    }

    /// Користувачі й групи машини, де лежить `path` (діалог chown).
    pub fn owner_tables(&self, path: &VfsPath) -> impl Future<Output = VfsResult<(IdNames, IdNames)>> + 'static + use<> {
        self.on(path, true, Node::owner_tables)
    }

    /// Тимчасовий файл `name` з умістом `data` на хості — копія вікна
    /// (bigjob entities EN-4); `executable` — команда користувача,
    /// привезена з машини Pult (P-8.1). Копія — з об'єктом `Copy` (PT-6.26).
    pub fn temp_file(&self, name: &std::ffi::OsStr, data: &[u8], executable: bool) -> impl Future<Output = VfsResult<(CopyInfo, copy::Client)>> + 'static + use<> {
        let mut request = self.client.temp_file_request();
        request.get().set_name(name.as_bytes());
        request.get().set_data(data);
        request.get().set_executable(executable);
        let sent = request.ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            let info = take(reply.get().and_then(|r| r.get_result()), CopyInfo::read)?;
            Ok((info, reply.get().and_then(|r| r.get_copy()).map_err(rpc)?))
        }
    }

    /// Місце — у локальну копію вікна на хості Opsbox; `policy` — чи
    /// повертати змінене на кінці власника (EN-4.1). Копія — з об'єктом
    /// `Copy` (PT-6.26).
    pub fn local_copy(&self, path: &VfsPath, policy: CopyPolicy) -> impl Future<Output = VfsResult<(CopyInfo, copy::Client)>> + 'static + use<> {
        let mut request = self.client.local_copy_request();
        convert::write_path(request.get().init_path(), path);
        request.get().set_policy(match policy {
            CopyPolicy::Never => mc_proto::opsbox_capnp::CopyPolicy::Never,
            CopyPolicy::AtEnd => mc_proto::opsbox_capnp::CopyPolicy::AtEnd,
        });
        let sent = request.ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            let info = take(reply.get().and_then(|r| r.get_result()), CopyInfo::read)?;
            Ok((info, reply.get().and_then(|r| r.get_copy()).map_err(rpc)?))
        }
    }

    /// Копія вікна `id` за номером — конвеєром, без очікування (PT-5.13):
    /// для черги звільнень після переприв'язки. Невідомий номер —
    /// об'єкт-відмова, `release` на якому нічого не робить.
    pub fn get_copy(&self, id: u64) -> copy::Client {
        let mut request = self.client.get_copy_request();
        request.get().set_id(id);
        request.pipe().get_copy()
    }
}

/// Копію вікна відпущено (`Copy.release`); `keep` — лишити людині.
/// Результат — черзі звільнень (PT-5.1): помилку транспорту вона відрізняє.
pub(crate) fn release_copy(copy: &copy::Client, keep: bool) -> impl Future<Output = capnp::Result<()>> + 'static + use<> {
    let mut request = copy.release_request();
    request.get().set_keep(keep);
    let sent = request.ask();
    async move { sent.await.map(drop) }
}

impl Panel {
    pub fn entry(&self, name: OsString, path: &VfsPath) -> impl Future<Output = VfsResult<DirEntry>> + 'static + use<> {
        let mut request = self.client.entry_request();
        request.get().set_name(name.as_bytes());
        convert::write_path(request.get().init_path(), path);
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), convert::read_entry)
        }
    }

    /// Панелізація на хості: корінь списку й записи з позиціями.
    #[allow(clippy::type_complexity)]
    pub fn panelize(
        &self,
        root: &VfsPath,
        names: &[String],
    ) -> impl Future<Output = VfsResult<(VfsPath, Vec<(DirEntry, Option<mc_textfile::position::Position>)>)>> + 'static + use<> {
        let mut request = self.client.panelize_request();
        convert::write_path(request.get().init_root(), root);
        {
            let mut list = request.get().init_names(names.len() as u32);
            for (i, name) in names.iter().enumerate() {
                list.set(i as u32, name);
            }
        }
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |panelized: mc_proto::opsbox_capnp::panelized::Reader<'_>| {
                let root = convert::read_path(panelized.get_root()?)?;
                let items = panelized.get_items()?.iter().map(convert::read_panel_item).collect::<capnp::Result<Vec<_>>>()?;
                Ok((root, items))
            })
        }
    }

    /// Перечитати записи панелізованого списку.
    #[allow(clippy::type_complexity)]
    pub fn restat(
        &self,
        root: &VfsPath,
        names: &[(OsString, Option<mc_textfile::position::Position>)],
    ) -> impl Future<Output = VfsResult<Vec<(DirEntry, Option<mc_textfile::position::Position>)>>> + 'static + use<> {
        let mut request = self.client.restat_request();
        convert::write_path(request.get().init_root(), root);
        {
            let mut list = request.get().init_names(names.len() as u32);
            for (i, (name, position)) in names.iter().enumerate() {
                let mut item = list.reborrow().get(i as u32);
                item.set_name(name.as_bytes());
                if let Some(position) = position {
                    convert::write_position(item.reborrow().init_position(), position);
                    item.set_has_position(true);
                }
            }
        }
        async move {
            let reply = request.ask().await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |items: mc_proto::opsbox_capnp::panel_items::Reader<'_>| {
                items.get_items()?.iter().map(convert::read_panel_item).collect::<capnp::Result<Vec<_>>>()
            })
        }
    }
}

impl Vfs {
    /// Підключення SFTP-панелі з хоста Opsbox (P-8.4).
    /// Підключення до машини SFTP-панелі чи `ops://` (`ops`).
    pub fn connect(&self, server: &mc_vfs::Server, ops: bool, password: Option<&str>, trust: bool) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        let mut request = self.client.connect_request();
        convert::write_server(request.get().init_server(), server);
        request.get().set_ops(ops);
        if let Some(password) = password {
            request.get().set_password(password);
            request.get().set_has_password(true);
        }
        request.get().set_trust(trust);
        async move {
            let reply = request.long().await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))
        }
    }

    /// Active VFS (B-045): архіви в кеші й сервери SFTP Opsbox.
    pub fn active(&self) -> impl Future<Output = VfsResult<Vec<String>>> + 'static + use<> {
        let sent = self.client.active_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            let paths = reply.get().and_then(|r| r.get_paths()).map_err(rpc)?;
            paths.iter().map(|p| p.map(|p| String::from_utf8_lossy(p).into_owned())).collect::<capnp::Result<Vec<_>>>().map_err(rpc)
        }
    }

    /// «Free VFSs now» (PT-6.22): усе, чого не тримає жоден живий об'єкт
    /// сесій табору (каталог панелі, вузол, файл переглядача, пункт списку).
    pub fn free(&self) -> impl Future<Output = ()> + 'static + use<> {
        fire("freeVfs", self.client.free_request().ask())
    }
}

impl History {
    /// Записи історії файлів — геть (B-015).
    pub fn forget(&self, paths: &[String]) -> impl Future<Output = ()> + 'static + use<> {
        let mut request = self.client.forget_request();
        let mut list = request.get().init_paths(paths.len() as u32);
        for (index, path) in paths.iter().enumerate() {
            list.set(index as u32, path.as_bytes());
        }
        fire_result("forgetFiles", request.ask())
    }

    /// Історія переглянутих і редагованих файлів, від старих до свіжих.
    pub fn files(&self) -> impl Future<Output = VfsResult<Vec<String>>> + 'static + use<> {
        let sent = self.client.files_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |list| {
                list.get_paths()?.iter().map(|p| p.map(|p| String::from_utf8_lossy(p).into_owned())).collect()
            })
        }
    }
}

impl Launch {
    /// `sh -c command` на хості в каталозі `cwd`: stdout, stderr, код
    /// (`None` — процес убито сигналом).
    pub fn capture(&self, command: &str, cwd: &Path) -> impl Future<Output = VfsResult<(Vec<u8>, Vec<u8>, Option<i32>)>> + 'static + use<> {
        let mut request = self.client.run_request();
        {
            let mut params = request.get();
            params.set_program(b"sh");
            let mut args = params.reborrow().init_args(2);
            args.set(0, b"-c");
            args.set(1, command.as_bytes());
            params.set_cwd(cwd.as_os_str().as_bytes());
            params.set_capture_stdout(true);
        }
        async move {
            let reply = request.long().await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |out| {
                Ok((out.get_stdout()?.to_vec(), out.get_stderr()?.to_vec(), out.get_has_code().then(|| out.get_code())))
            })
        }
    }
}

/// Приймач потоку, що складає шматки в пам'ять. Шматок дописується одразу
/// на вході у виклик: порядок викликів одного об'єкта — порядок шматків.
pub(crate) struct Collect(pub(crate) Rc<RefCell<Vec<u8>>>);

impl byte_sink::Server for Collect {
    async fn write(self: capnp::capability::Rc<Self>, params: byte_sink::WriteParams) -> Result<(), capnp::Error> {
        self.0.borrow_mut().extend_from_slice(params.get()?.get_chunk()?);
        Ok(())
    }

    async fn end(
        self: capnp::capability::Rc<Self>,
        _: byte_sink::EndParams,
        _: byte_sink::EndResults,
    ) -> Result<(), capnp::Error> {
        Ok(())
    }
}

/// Стеження за каталогом в Opsbox: кинутий — стеження скінчилось.
pub struct DirWatch {
    _watch: mc_proto::opsbox_capnp::watch::Client,
}

impl DirWatch {
    pub(crate) fn new(watch: mc_proto::opsbox_capnp::watch::Client) -> Self {
        Self { _watch: watch }
    }
}

/// Подія стеження за каталогом (P-6.1, PT-6.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirChange {
    /// Каталог змінився: перечитати.
    Changed,
    /// Стеженню кінець: каталог видалено, переміщено чи його нема; далі
    /// подій нема.
    Gone,
}

/// Дані Info з відповіді (`Node.info`).
pub(crate) fn read_path_info(input: mc_proto::opsbox_capnp::path_info::Reader<'_>) -> capnp::Result<PathInfo> {
    let fs = if input.get_has_fs() {
        Some(FsInfo {
            mount_point: convert::text(input.get_mount_point()?)?,
            device: convert::text(input.get_device()?)?,
            fs_type: convert::text(input.get_fs_type()?)?,
            fs_dev: input.get_fs_dev(),
            avail_kib: input.get_avail_kib(),
            total_kib: input.get_total_kib(),
            free_nodes: input.get_free_nodes(),
            nodes: input.get_nodes(),
        })
    } else {
        None
    };
    Ok(PathInfo {
        dev: input.get_dev(),
        ino: input.get_ino(),
        blocks: input.get_blocks(),
        attrs: input.get_has_attrs().then(|| convert::text(input.get_attrs()?)).transpose()?,
        fs,
    })
}
