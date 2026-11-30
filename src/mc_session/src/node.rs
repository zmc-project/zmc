//! Файл чи каталог на хості очима Pult — `Node` (bigjob opsbox-protocol
//! PT-6.13–PT-6.17, R-132): `Files` лише знаходить і створює, а дії над
//! знайденим — методи вузла. Знаходження конвеєром (PT-2.29): вузол — одразу,
//! його методи можна кликати до відповіді; не знайдено — кожен метод
//! відповідає тією самою помилкою (PT-2.30).
//!
//! Одиночні дії над шляхом (`Files::metadata`, `remove`, `statfs`,
//! `read_all`…) — допоміжні функції клієнта: знаходження і дія одним
//! конвеєром, одним очікуванням.

use crate::asked::{Ask as _, AskStream as _};
use std::cell::RefCell;
use std::future::Future;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use mc_proto::convert::{self, Written};
use mc_proto::opsbox_capnp::{byte_sink, node};
use mc_vfs::{AttributeFailure, Attributes, Meta, VfsError, VfsPath, VfsResult};

use crate::host::{Collect, Found, IdNames, take};
use crate::rpc;

/// Файл чи каталог хоста з тотожністю (PT-6.14): кожен виклик спершу
/// звіряє, що шлях досі називає ту саму сутність, інакше — `Changed`.
#[derive(Clone)]
pub struct Node {
    client: node::Client,
}

/// Запис файла на хості потоком (SC-2.2, FL-2.2, PT-6.16): шматки —
/// `write`, ціль їх пише одразу; `finish` — дописано (з атрибутами після
/// закриття), `abort` — кинуто. Обидва відповідають звітом хоста: чи ціль
/// відкривалась і чим скінчився запис. Помилка `write` — запис на хості
/// зупинився: справжню причину каже `abort`. Відмовлений запис — помилка
/// першого `write` і звіт з `touched` = false.
pub struct Writer {
    sink: byte_sink::Client,
    node: Node,
    offset: u64,
    /// Скільки байтів послано `write`: `end` каже це хосту (PT-6.18).
    sent: std::cell::Cell<u64>,
}

/// Знаходження вузла з відповіді запиту з полями `node` і `result`.
macro_rules! found_node {
    ($request:expr) => {{
        let (pipeline, promise) = $request.ask_with();
        let object = $crate::node::Node::new(pipeline.get_node());
        $crate::host::Found {
            object,
            reply: Box::pin(async move {
                let reply = promise.await.map_err($crate::rpc)?;
                $crate::host::take(reply.get().and_then(|r| r.get_result()), mc_proto::convert::read_meta)
            }),
        }
    }};
}
pub(crate) use found_node;

/// Початий запис з відповіді запиту з полями `sink`, `node` і `result`:
/// відповідь — з якого місця джерела слати.
macro_rules! started {
    ($request:expr) => {{
        let (pipeline, promise) = $request.ask_with();
        let object = $crate::node::Writer::new(pipeline.get_sink(), pipeline.get_node());
        $crate::host::Found {
            object,
            reply: Box::pin(async move {
                let reply = promise.await.map_err($crate::rpc)?;
                $crate::host::take(reply.get().and_then(|r| r.get_result()), |start| Ok(start.get_offset()))
            }),
        }
    }};
}
pub(crate) use started;

/// Параметри запису в запит: спосіб, `sync`, `sparse`, права нової цілі.
macro_rules! write_params {
    ($request:expr, $how:expr, $sync:expr, $sparse:expr, $create_mode:expr) => {{
        let mut params = $request.get();
        params.set_mode(mc_proto::convert::write_mode($how));
        params.set_sync($sync);
        params.set_sparse($sparse);
        if let Some(mode) = $create_mode {
            params.set_create_mode(mode);
            params.set_has_create_mode(true);
        }
    }};
}
pub(crate) use write_params;

/// Відповідь `result :Result(Void)`.
async fn void(promise: impl Future<Output = capnp::Result<capnp::capability::Response<impl ResultVoid>>> + 'static) -> VfsResult<()> {
    let reply = promise.await.map_err(rpc)?;
    ResultVoid::check(&reply)
}

/// Відповідь з полем `result :Result(Void)`.
trait ResultVoid: capnp::traits::Owned + Sized {
    fn check(reply: &capnp::capability::Response<Self>) -> VfsResult<()>;
}

impl ResultVoid for node::undo_append_results::Owned {
    fn check(reply: &capnp::capability::Response<Self>) -> VfsResult<()> {
        take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))
    }
}

impl ResultVoid for node::remove_results::Owned {
    fn check(reply: &capnp::capability::Response<Self>) -> VfsResult<()> {
        take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))
    }
}

impl Node {
    pub(crate) fn new(client: node::Client) -> Self {
        Self { client }
    }

    /// Поточні дані вузла.
    pub fn metadata(&self) -> impl Future<Output = VfsResult<Meta>> + 'static + use<> {
        let sent = self.client.metadata_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), convert::read_meta)
        }
    }

    /// Ціль симлінка.
    pub fn read_link(&self) -> impl Future<Output = VfsResult<PathBuf>> + 'static + use<> {
        let sent = self.client.read_link_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |data| Ok(PathBuf::from(std::ffi::OsStr::from_bytes(data))))
        }
    }

    /// Режим Info (F-1.18, PT-6.19): блоки, атрибути й файлова система під
    /// вузлом; лише локальний файл хоста.
    pub fn info(&self) -> impl Future<Output = VfsResult<crate::PathInfo>> + 'static + use<> {
        let sent = self.client.info_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), crate::host::read_path_info)
        }
    }

    /// Байти від `offset` (`count` = 0 — до кінця) потоком у приймач (SC-9.2).
    pub fn read(&self, offset: u64, count: u64) -> impl Future<Output = VfsResult<Vec<u8>>> + 'static + use<> {
        let collected = Rc::new(RefCell::new(Vec::new()));
        let sink: byte_sink::Client = capnp_rpc::new_client(Collect(collected.clone()));
        let mut request = self.client.read_request();
        request.get().set_offset(offset);
        request.get().set_count(count);
        request.get().set_sink(sink);
        let sent = request.ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))?;
            Ok(std::mem::take(&mut *collected.borrow_mut()))
        }
    }

    /// Файл цілком.
    pub fn read_all(&self) -> impl Future<Output = VfsResult<Vec<u8>>> + 'static + use<> {
        self.read(0, 0)
    }

    /// Файл цілком потоком у файл `file` машини Pult: шматок пишеться, щойно
    /// прийшов, і цілком у пам'яті файл не збирається.
    pub fn read_into(&self, file: std::fs::File) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        let sink = Rc::new(WriteTo { file: RefCell::new(file), error: RefCell::new(None) });
        let client: byte_sink::Client = capnp_rpc::new_client(WriteToClient(sink.clone()));
        let mut request = self.client.read_request();
        request.get().set_offset(0);
        request.get().set_count(0);
        request.get().set_sink(client);
        let sent = request.ask();
        async move {
            let reply = sent.await.map_err(rpc);
            // Збій запису на диск Pult — справжня причина, хоч би що
            // відповів хост на зупинений приймач.
            if let Some(err) = sink.error.borrow_mut().take() {
                return Err(VfsError::from(err));
            }
            take(reply?.get().and_then(|r| r.get_result()), |_| Ok(()))
        }
    }

    /// Переписати цей файл потоком (PT-6.16); `unchanged` — відмова
    /// `Changed`, якщо розмір чи час зміни вже не ті, що вузол бачив у мить
    /// знаходження чи після свого останнього запису (PT-12.19).
    pub fn rewrite(&self, how: mc_vfs::WriteMode, sync: bool, sparse: bool, unchanged: bool) -> Found<Writer, u64> {
        let mut request = self.client.rewrite_request();
        {
            let mut params = request.get();
            params.set_mode(convert::write_mode(how));
            params.set_sync(sync);
            params.set_sparse(sparse);
            params.set_unchanged(unchanged);
        }
        started!(request)
    }

    /// Власник, права, часи одним викликом (PT-6.15): дані вузла після
    /// кроків і збої кроків; помилка самого вузла — помилка всього виклику.
    pub fn set_attributes(&self, attributes: &Attributes) -> impl Future<Output = VfsResult<(Meta, Vec<AttributeFailure>)>> + 'static + use<> {
        let mut request = self.client.set_attributes_request();
        convert::write_attributes(request.get().init_attributes(), attributes);
        let sent = request.ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |set| {
                let failures = if set.has_failures() { convert::read_failures(set.get_failures()?)? } else { Vec::new() };
                Ok((convert::read_meta(set.get_meta()?)?, failures))
            })
        }
    }

    /// Користувачі й групи машини, де лежить вузол (діалог chown).
    pub fn owner_tables(&self) -> impl Future<Output = VfsResult<(IdNames, IdNames)>> + 'static + use<> {
        let sent = self.client.owner_tables_request().ask();
        async move {
            let names = |list: capnp::struct_list::Reader<mc_proto::opsbox_capnp::id_name::Owned>| {
                list.iter().map(|item| Ok((item.get_id(), convert::text(item.get_name()?)?))).collect::<capnp::Result<Vec<_>>>()
            };
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |tables| Ok((names(tables.get_users()?)?, names(tables.get_groups()?)?)))
        }
    }

    /// Чи можна писати вузол до запису (SPEC §45.2).
    pub fn writable(&self) -> impl Future<Output = mc_vfs::Writable> + 'static + use<> {
        let sent = self.client.writable_request().ask();
        async move {
            let answer = async { sent.await.map_err(rpc)?.get().map_err(rpc)?.get_answer().map_err(|_| VfsError::Unsupported) }.await;
            answer.map_or(mc_vfs::Writable::Unknown, convert::writable_from)
        }
    }

    /// Вільне й усе місце; не дізнатися — помилка.
    pub fn statfs(&self) -> impl Future<Output = VfsResult<(u64, u64)>> + 'static + use<> {
        let sent = self.client.statfs_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |free| Ok((free.get_avail(), free.get_total())))
        }
    }

    pub fn dir_size(&self) -> impl Future<Output = VfsResult<u64>> + 'static + use<> {
        let sent = self.client.dir_size_request().long();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), |count| Ok(count.get_value()))
        }
    }

    pub fn canonicalize(&self) -> impl Future<Output = VfsResult<VfsPath>> + 'static + use<> {
        let sent = self.client.canonicalize_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), convert::read_path)
        }
    }

    /// Зняти дописаний шматок перед повтором Append (SPEC §45.2, R-01).
    pub fn undo_append(&self, anchor: mc_vfs::Anchor) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        let mut request = self.client.undo_append_request();
        convert::write_anchor(request.get().init_anchor(), anchor);
        void(request.ask())
    }

    /// Файл, симлінк, спецфайл чи порожній каталог — за видом вузла.
    pub fn remove(&self) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        void(self.client.remove_request().ask())
    }

    /// Той самий вузол на новому місці.
    pub fn rename(&self, to: &VfsPath) -> Found<Node, Meta> {
        let mut request = self.client.rename_request();
        convert::write_path(request.get().init_to(), to);
        found_node!(request)
    }

    /// Дитина `name` каталогу; `follow` — вузол того, куди веде симлінк.
    pub fn child(&self, name: &std::ffi::OsStr, follow: bool) -> Found<Node, Meta> {
        let mut request = self.client.child_request();
        request.get().set_name(name.as_bytes());
        request.get().set_follow(follow);
        found_node!(request)
    }

    /// Новий каталог `name` у цьому.
    pub fn create_dir(&self, name: &std::ffi::OsStr) -> Found<Node, Meta> {
        let mut request = self.client.create_dir_request();
        request.get().set_name(name.as_bytes());
        found_node!(request)
    }

    /// Новий симлінк `name` у цьому каталозі, що веде на `target`.
    pub fn symlink(&self, name: &std::ffi::OsStr, target: &Path) -> Found<Node, Meta> {
        let mut request = self.client.symlink_request();
        request.get().set_name(name.as_bytes());
        request.get().set_target(target.as_os_str().as_bytes());
        found_node!(request)
    }

    /// Новий файл `name` у цьому каталозі потоком (PT-6.16).
    pub fn write(&self, name: &std::ffi::OsStr, how: mc_vfs::WriteMode, sync: bool, sparse: bool, create_mode: Option<u32>) -> Found<Writer, u64> {
        let mut request = self.client.write_request();
        request.get().set_name(name.as_bytes());
        write_params!(request, how, sync, sparse, create_mode);
        started!(request)
    }
}

impl Writer {
    pub(crate) fn new(sink: byte_sink::Client, node: node::Client) -> Self {
        Self { sink, node: Node::new(node), offset: 0, sent: std::cell::Cell::new(0) }
    }

    /// З якого місця джерела слати: для Resume — довжина цілі (відповідь
    /// запису), інакше 0.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Те саме з відомим місцем (відповідь запису).
    pub fn at(self, offset: u64) -> Self {
        Self { offset, ..self }
    }

    /// Вузол записаного файла: тотожність — коли перший шматок відкрив ціль.
    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Шматок; виклик іде одразу, а кінчається, коли хост його забрав.
    pub fn write(&self, chunk: &[u8]) -> impl Future<Output = VfsResult<()>> + 'static + use<> {
        self.sent.set(self.sent.get() + chunk.len() as u64);
        let mut write = self.sink.write_request();
        write.get().set_chunk(chunk);
        let sent = write.ask();
        async move { sent.await.map_err(rpc) }
    }

    /// Дописано: атрибути хост ставить після закриття (PT-6.16).
    pub fn finish(&self, attributes: &Attributes) -> impl Future<Output = VfsResult<Written>> + 'static + use<> {
        let mut request = self.sink.end_request();
        convert::write_attributes(request.get().init_attributes(), attributes);
        request.get().set_count(self.sent.get());
        let sent = request.ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            reply.get().and_then(|r| convert::read_written(r.get_result()?)).map_err(rpc)
        }
    }

    pub fn abort(&self) -> impl Future<Output = VfsResult<Written>> + 'static + use<> {
        let sent = self.sink.abort_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            reply.get().and_then(|r| convert::read_written(r.get_result()?)).map_err(rpc)
        }
    }
}

impl Writer {
    /// `data` цілком: перший шматок — не чекаючи відповіді запису `start`
    /// (PT-2.29), решта — після неї, коли приймач уже є і шматки йдуть по
    /// порядку; потім кінець. Причина відмови — з відповіді запису.
    pub fn send_all(self, data: Vec<u8>, start: futures::future::LocalBoxFuture<'static, VfsResult<u64>>) -> impl Future<Output = VfsResult<()>> + 'static {
        stream(self, data, start)
    }
}

/// `data` цілком у початий запис. Збій шматка — причина зі звіту `abort`;
/// відмовлений запис ламає потік на першому шматку, і `abort` тоді приходить
/// помилкою потоку, тож справжню причину несе відповідь запису.
async fn stream(writer: Writer, data: Vec<u8>, start: futures::future::LocalBoxFuture<'static, VfsResult<u64>>) -> VfsResult<()> {
    let mut chunks = data.chunks(64 * 1024);
    let first = chunks.next().map(|chunk| writer.write(chunk));
    start.await?;
    let mut sent = match first {
        Some(first) => first.await,
        None => Ok(()),
    };
    for chunk in chunks {
        if sent.is_err() {
            break;
        }
        sent = writer.write(chunk).await;
    }
    if let Err(err) = sent {
        return Err(writer.abort().await.ok().and_then(|written| written.error).unwrap_or(err));
    }
    match writer.finish(&Attributes::default()).await?.error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Приймач потоку, що пише шматки у файл машини Pult; перша помилка запису
/// зупиняє потік і лишається для відповіді.
struct WriteTo {
    file: RefCell<std::fs::File>,
    error: RefCell<Option<std::io::Error>>,
}

struct WriteToClient(Rc<WriteTo>);

impl byte_sink::Server for WriteToClient {
    async fn write(self: capnp::capability::Rc<Self>, params: byte_sink::WriteParams) -> Result<(), capnp::Error> {
        use std::io::Write as _;
        if self.0.error.borrow().is_some() {
            return Err(convert::rpc_failure("write to the copy failed"));
        }
        if let Err(err) = self.0.file.borrow_mut().write_all(params.get()?.get_chunk()?) {
            let text = err.to_string();
            *self.0.error.borrow_mut() = Some(err);
            return Err(convert::rpc_failure(text));
        }
        Ok(())
    }

    async fn end(self: capnp::capability::Rc<Self>, _: byte_sink::EndParams, _: byte_sink::EndResults) -> Result<(), capnp::Error> {
        Ok(())
    }
}
