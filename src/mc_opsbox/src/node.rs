//! Файл чи каталог на хості — об'єкт `Node` (bigjob opsbox-protocol
//! PT-6.13–PT-6.16, R-132): шлях і тотожність, узята в мить знаходження, а
//! не відкритий дескриптор (PT-12.18). Кожен виклик спершу звіряє, що шлях
//! досі називає ту саму сутність (PT-2.34): ні — відмова `changed`, нічого не
//! зроблено.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures::FutureExt as _;
use mc_proto::convert;
use mc_proto::opsbox_capnp::node;
use mc_vfs::{Meta, Stamp, VfsError, VfsPath, VfsResult};

use crate::server::{SessionCtx, write_id_names};
use crate::vfs_calls::{FileWriter, blocking, os_path, path_bytes, put, put_data, put_void};

/// Тотожність сутності: ще невідома (вузол записаного файла до першого
/// шматка) чи відома; `None` — провайдер її не знає, і звіряти нема чим.
enum Ident {
    Pending(futures::future::Shared<futures::channel::oneshot::Receiver<()>>),
    Known(Option<(u64, u64)>),
}

/// Сервер `Node`.
pub struct NodeImpl {
    ctx: Rc<SessionCtx>,
    path: VfsPath,
    /// Вузол того, куди веде симлінк (`stat`), а не самого симлінка.
    follow: bool,
    ident: RefCell<Ident>,
    /// Розмір і час зміни в мить знаходження чи після свого останнього
    /// запису: для `rewrite` з `unchanged` (PT-12.19).
    stamp: Cell<Option<Stamp>>,
    /// Підключення й архіви під вузлом — утримані, поки вузол живий
    /// (PT-6.22, «Free VFSs now»).
    _hold: mc_vfs::Hold,
}

/// Знайдений вузол і його дані — у відповідь знаходження.
pub type Found = VfsResult<(node::Client, Meta)>;

/// Відмова запису, що спирається на прочитаний вміст (PT-12.19): слова — з
/// питання F2 (I-19.13a).
const MODIFIED: &str = "The file has been modified in the meantime";

/// Запис, що спирається на прочитаний вміст (PT-12.19): місце з даними
/// `meta` досі має розмір і час зміни `seen`, з якими його прочитано чи
/// востаннє записано; ні — `Changed`. Одна звірка на `rewrite` вузла (копія
/// робочого столу, злиття порівняння) і на повернення копії Run (EN-4.1).
pub(crate) fn unchanged(meta: &Meta, seen: Option<Stamp>) -> VfsResult<()> {
    if seen == Some(Stamp::of(meta)) { Ok(()) } else { Err(VfsError::Changed(MODIFIED.into())) }
}

/// Тотожність сутності за шляхом і її даними (PT-2.34): пристрій і inode
/// там, де вони є; на SFTP — `stat` на сервері, як «той самий файл» рушія
/// (SPEC §45.3); в архіві й документі — тотожність їхнього файла.
pub(crate) async fn identity(path: &VfsPath, meta: &Meta) -> Option<(u64, u64)> {
    match path {
        VfsPath::Archive { file, .. } | VfsPath::Markdown { file, .. } => {
            let outer = mc_vfs::metadata(file, true).await.ok()?;
            Box::pin(identity(file, &outer)).await
        }
        _ if mc_vfs::caps(path).inodes && meta.inode != 0 => Some((meta.dev, meta.inode)),
        VfsPath::Sftp { .. } => mc_vfs::server_identity(path).await,
        _ => None,
    }
}

/// Дані за шляхом і, з `with_identity`, тотожність — у пулі потоків.
async fn probe(path: &VfsPath, follow: bool, with_identity: bool) -> VfsResult<(Meta, Option<(u64, u64)>)> {
    let path = path.clone();
    blocking(move || {
        mc_vfs::block_on(async {
            // На SFTP без inode тотожність — окремий `stat` на сервері: разом
            // із даними, а не після них — один обіг замість двох (PT-2.34,
            // R-112).
            if with_identity && matches!(path, VfsPath::Sftp { .. }) && !mc_vfs::caps(&path).inodes {
                let (meta, id) = futures::join!(mc_vfs::metadata(&path, follow), mc_vfs::server_identity(&path));
                return Ok((meta?, id));
            }
            let meta = mc_vfs::metadata(&path, follow).await?;
            let id = if with_identity { identity(&path, &meta).await } else { None };
            Ok((meta, id))
        })
    })
    .await
}

/// Дія над вузлом у пулі потоків: `mc_vfs` блокує на диску чи мережі.
async fn run<T, F>(path: &VfsPath, work: impl FnOnce(VfsPath) -> F + Send + 'static) -> VfsResult<T>
where
    T: Send + 'static,
    F: std::future::Future<Output = VfsResult<T>>,
{
    let path = path.clone();
    blocking(move || mc_vfs::block_on(work(path))).await
}

impl NodeImpl {
    fn new(ctx: Rc<SessionCtx>, path: VfsPath, follow: bool, ident: Ident, stamp: Option<Stamp>) -> Rc<Self> {
        let hold = mc_vfs::hold(&path);
        Rc::new(Self { ctx, path, follow, ident: RefCell::new(ident), stamp: Cell::new(stamp), _hold: hold })
    }

    /// Знайти вузол `path` (PT-6.13): дані й тотожність — у мить знаходження.
    pub async fn find(ctx: &Rc<SessionCtx>, path: VfsPath, follow: bool) -> VfsResult<(Rc<Self>, Meta)> {
        let (meta, id) = probe(&path, follow, true).await?;
        let node = Self::new(ctx.clone(), path, follow, Ident::Known(id), Some(Stamp::of(&meta)));
        Ok((node, meta))
    }

    /// `find` у відповідь знаходження.
    pub async fn found(ctx: &Rc<SessionCtx>, path: VfsPath, follow: bool) -> Found {
        Self::find(ctx, path, follow).await.map(|(node, meta)| (client(node), meta))
    }

    /// Вузол файла, який зараз пишеться (PT-6.16): тотожність — коли перший
    /// шматок відкрив ціль (`opened`), виклики до того чекають.
    pub fn pending(ctx: &Rc<SessionCtx>, path: VfsPath, opened: futures::channel::oneshot::Receiver<()>) -> Rc<Self> {
        Self::new(ctx.clone(), path, true, Ident::Pending(opened.shared()), None)
    }

    /// Звірка тотожності перед дією (PT-2.34): поточні дані вузла або
    /// `changed`, якщо шлях називає вже іншу сутність.
    pub async fn check(&self) -> VfsResult<Meta> {
        let pending = match &*self.ident.borrow() {
            Ident::Pending(opened) => Some(opened.clone()),
            Ident::Known(_) => None,
        };
        if let Some(opened) = pending {
            let _ = opened.await;
            if matches!(*self.ident.borrow(), Ident::Pending(_)) {
                let probed = probe(&self.path, self.follow, true).await;
                *self.ident.borrow_mut() = Ident::Known(probed.as_ref().ok().and_then(|(_, id)| *id));
                let (meta, _) = probed?;
                self.stamp.set(Some(Stamp::of(&meta)));
                return Ok(meta);
            }
        }
        let expected = match &*self.ident.borrow() {
            Ident::Known(id) => *id,
            Ident::Pending(_) => None,
        };
        let (meta, current) = probe(&self.path, self.follow, expected.is_some()).await?;
        if expected.is_some() && current != expected {
            return Err(VfsError::Changed(format!("{} is another file now", self.path.display())));
        }
        Ok(meta)
    }

    /// Дія, що лише читає й повертає значення (PT-2.34, R-112): звірка
    /// тотожності й сама дія — разом, а не поспіль; шлях, що вже називає іншу
    /// сутність, — `changed`, і прочитане відкидається.
    async fn reading<T>(&self, action: impl std::future::Future<Output = VfsResult<T>>) -> VfsResult<T> {
        let (checked, done) = futures::join!(self.check(), action);
        checked?;
        done
    }

    /// Свій запис скінчився (PT-6.17): відбиток вузла — нові розмір і час,
    /// тож наступний `rewrite` з `unchanged` на ньому не відмовляє. Квиток,
    /// який дала сама ціль (`given`: розділ Markdown, SPEC section-write
    /// SW-1.4), — він, а не перечитані метадані: ті — вже нового знімка, і
    /// розділ, що розпався, дав би відбиток своєї першої частини (R-24).
    pub async fn wrote(&self, given: Option<Stamp>) {
        if given.is_some() {
            self.stamp.set(given);
        } else if let Ok((meta, _)) = probe(&self.path, self.follow, false).await {
            self.stamp.set(Some(Stamp::of(&meta)));
        }
    }

    /// Каталог для дії над дитиною: вузол не каталог — `notADirectory`.
    async fn dir(&self) -> VfsResult<()> {
        let meta = self.check().await?;
        let is_dir = match self.follow || !meta.is_symlink() {
            true => meta.is_dir(),
            false => probe(&self.path, true, false).await.is_ok_and(|(meta, _)| meta.is_dir()),
        };
        if is_dir { Ok(()) } else { Err(VfsError::NotADirectory) }
    }

    /// Дитина `name` каталогу.
    fn child_path(&self, name: &[u8]) -> VfsPath {
        self.path.join(os_path(name).as_os_str())
    }
}

/// Клієнт вузла.
pub fn client(node: Rc<NodeImpl>) -> node::Client {
    capnp_rpc::new_client_from_rc(node)
}

/// Відповідь знаходження (`results` з полями `node` і `result`): вузол поза
/// `Result`, не знайдено — об'єкт-відмова з тією самою помилкою (PT-2.30).
macro_rules! write_found {
    ($results:expr, $found:expr) => {{
        let mut out = $results.get();
        match $found {
            Ok((node, meta)) => {
                out.set_node(node);
                mc_proto::convert::write_meta(out.init_result().init_ok(), &meta);
            }
            Err(err) => {
                out.set_node(crate::objects::refused(err.clone()));
                mc_proto::convert::write_error(out.init_result().init_err(), &err);
            }
        }
    }};
}
pub(crate) use write_found;

/// Початий запис: приймач, вузол записаного файла і з якого місця слати.
pub type Started = VfsResult<(FileWriter, node::Client, u64)>;

/// Відповідь запису (`results` з полями `sink`, `node`, `result`; PT-6.16):
/// приймач і вузол — поза `Result`; відмова — об'єкти-відмови з тією самою
/// помилкою.
macro_rules! write_started {
    ($results:expr, $started:expr) => {{
        let mut out = $results.get();
        match $started {
            Ok((writer, node, offset)) => {
                out.set_sink(capnp_rpc::new_client(writer));
                out.set_node(node);
                out.init_result().init_ok().set_offset(offset);
            }
            Err(err) => {
                out.set_sink(crate::objects::refused(err.clone()));
                out.set_node(crate::objects::refused(err.clone()));
                mc_proto::convert::write_error(out.init_result().init_err(), &err);
            }
        }
    }};
}
pub(crate) use write_started;

/// Запис нового файла `path` (`Files.write`, `Node.write`): вузол дістає
/// тотожність, коли перший шматок відкрив ціль.
pub async fn write_new(ctx: &Rc<SessionCtx>, path: VfsPath, how: mc_vfs::WriteMode, sync: bool, sparse: bool, create_mode: Option<u32>) -> Started {
    let (opened, signal) = futures::channel::oneshot::channel();
    let node = NodeImpl::pending(ctx, path.clone(), signal);
    let (writer, offset) = FileWriter::open(path, how, sync, sparse, create_mode, None, Some(opened), node.clone()).await?;
    Ok((writer, client(node), offset))
}

/// Параметри запису з виклику: спосіб, `sync`, `sparse`, права нової цілі.
macro_rules! write_params {
    ($params:expr) => {
        (
            convert::read_mode($params.get_mode()?),
            $params.get_sync(),
            $params.get_sparse(),
            $params.get_has_create_mode().then(|| $params.get_create_mode()),
        )
    };
}
pub(crate) use write_params;

impl node::Server for NodeImpl {
    async fn metadata(self: capnp::capability::Rc<Self>, _: node::MetadataParams, mut results: node::MetadataResults) -> Result<(), capnp::Error> {
        let meta = self.check().await;
        put(results.get().init_result(), meta, |out, meta| convert::write_meta(out, &meta));
        Ok(())
    }

    async fn read_link(self: capnp::capability::Rc<Self>, _: node::ReadLinkParams, mut results: node::ReadLinkResults) -> Result<(), capnp::Error> {
        let target = self.reading(run(&self.path, |path| async move { mc_vfs::read_link(&path).await })).await;
        put_data(results.get().init_result(), target.map(|t| path_bytes(&t)));
        Ok(())
    }

    async fn read(self: capnp::capability::Rc<Self>, params: node::ReadParams, mut results: node::ReadResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (offset, count, sink) = (params.get_offset(), params.get_count(), params.get_sink()?);
        let size = match self.check().await {
            Ok(_) => send(self.path.clone(), offset, count, sink).await,
            Err(err) => Err(err),
        };
        put(results.get().init_result(), size, |mut out, size| out.set_value(size));
        Ok(())
    }

    async fn rewrite(self: capnp::capability::Rc<Self>, params: node::RewriteParams, mut results: node::RewriteResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (how, sync, sparse) = (convert::read_mode(params.get_mode()?), params.get_sync(), params.get_sparse());
        let unchanged = params.get_unchanged();
        let started = async {
            let meta = self.check().await?;
            let seen = self.stamp.get();
            // Правило цілі розділу — раніше за звірку `unchanged`: його відмову
            // перезаписом не обійти, тож і питати людину нема про що (SPEC
            // section-write SW-1.3).
            run(&self.path, move |path| async move { mc_vfs::may_write(&path, seen).await }).await?;
            // Розмір і час зміни — ті, що вузол бачив (PT-12.19).
            if unchanged {
                crate::node::unchanged(&meta, seen)?;
            }
            // Квиток вузла йде в ціль і без `unchanged` (SW-1.1).
            let (writer, offset) = FileWriter::open(self.path.clone(), how, sync, sparse, None, seen, None, self.clone()).await?;
            Ok::<_, VfsError>((writer, client(self.clone()), offset))
        }
        .await;
        write_started!(results, started);
        Ok(())
    }

    async fn set_attributes(self: capnp::capability::Rc<Self>, params: node::SetAttributesParams, mut results: node::SetAttributesResults) -> Result<(), capnp::Error> {
        let attributes = convert::read_attributes(params.get()?.get_attributes()?);
        let done = async {
            self.check().await?;
            let follow = self.follow;
            run(&self.path, move |path| async move {
                let failures = mc_vfs::set_attributes(&path, attributes).await?;
                let meta = mc_vfs::metadata(&path, follow).await?;
                Ok((meta, failures))
            })
            .await
        }
        .await;
        put(results.get().init_result(), done, |mut out, (meta, failures)| {
            convert::write_meta(out.reborrow().init_meta(), &meta);
            if !failures.is_empty() {
                convert::write_failures(out.init_failures(failures.len() as u32), &failures);
            }
        });
        Ok(())
    }

    async fn owner_tables(self: capnp::capability::Rc<Self>, _: node::OwnerTablesParams, mut results: node::OwnerTablesResults) -> Result<(), capnp::Error> {
        // Таблиці дає провайдер місця (TS-9.4); сервер — мережею, у пулі.
        let tables = self.reading(run(&self.path, |path| async move { mc_vfs::owner_tables(&path).await })).await;
        put(results.get().init_result(), tables, |mut out, (users, groups)| {
            write_id_names(out.reborrow().init_users(users.len() as u32), &users);
            write_id_names(out.init_groups(groups.len() as u32), &groups);
        });
        Ok(())
    }

    async fn writable(self: capnp::capability::Rc<Self>, _: node::WritableParams, mut results: node::WritableResults) -> Result<(), capnp::Error> {
        let answer = match self.check().await {
            Ok(_) => run(&self.path, |path| async move { Ok(mc_vfs::writable(&path).await) }).await.unwrap_or(mc_vfs::Writable::Unknown),
            Err(_) => mc_vfs::Writable::Unknown,
        };
        results.get().set_answer(convert::writable_to(answer));
        Ok(())
    }

    async fn statfs(self: capnp::capability::Rc<Self>, _: node::StatfsParams, mut results: node::StatfsResults) -> Result<(), capnp::Error> {
        let free = self.reading(run(&self.path, |path| async move { mc_vfs::statfs(&path).await.ok_or(VfsError::Unsupported) })).await;
        put(results.get().init_result(), free, |mut out, (avail, total)| {
            out.set_avail(avail);
            out.set_total(total);
        });
        Ok(())
    }

    async fn dir_size(self: capnp::capability::Rc<Self>, _: node::DirSizeParams, mut results: node::DirSizeResults) -> Result<(), capnp::Error> {
        let size = match self.check().await {
            Ok(_) => run(&self.path, |path| async move { mc_vfs::dir_size(&path).await }).await,
            Err(err) => Err(err),
        };
        put(results.get().init_result(), size, |mut out, size| out.set_value(size));
        Ok(())
    }

    async fn is_sparse(self: capnp::capability::Rc<Self>, _: node::IsSparseParams, mut results: node::IsSparseResults) -> Result<(), capnp::Error> {
        let sparse = self.reading(run(&self.path, |path| async move { mc_vfs::is_sparse(&path).await })).await;
        put(results.get().init_result(), sparse, |mut out, sparse| out.set_sparse(sparse));
        Ok(())
    }

    async fn canonicalize(self: capnp::capability::Rc<Self>, _: node::CanonicalizeParams, mut results: node::CanonicalizeResults) -> Result<(), capnp::Error> {
        let canonical = self.reading(run(&self.path, |path| async move { mc_vfs::canonicalize(&path).await })).await;
        put(results.get().init_result(), canonical, |out, path| convert::write_path(out, &path));
        Ok(())
    }

    async fn undo_append(self: capnp::capability::Rc<Self>, params: node::UndoAppendParams, mut results: node::UndoAppendResults) -> Result<(), capnp::Error> {
        let anchor = convert::read_anchor(params.get()?.get_anchor()?);
        let done = match self.check().await {
            Ok(_) => run(&self.path, move |path| async move { mc_vfs::undo_append(&path, anchor).await }).await,
            Err(err) => Err(err),
        };
        put_void(results.get().init_result(), done);
        Ok(())
    }

    async fn remove(self: capnp::capability::Rc<Self>, _: node::RemoveParams, mut results: node::RemoveResults) -> Result<(), capnp::Error> {
        let done = match self.check().await {
            // Вид — самого імені (`lstat`): симлінк на каталог прибирається
            // як симлінк.
            Ok(_) => {
                run(&self.path, |path| async move {
                    match mc_vfs::metadata(&path, false).await?.is_dir() {
                        true => mc_vfs::remove_dir(&path).await,
                        false => mc_vfs::remove_file(&path).await,
                    }
                })
                .await
            }
            Err(err) => Err(err),
        };
        put_void(results.get().init_result(), done);
        Ok(())
    }

    async fn rename(self: capnp::capability::Rc<Self>, params: node::RenameParams, mut results: node::RenameResults) -> Result<(), capnp::Error> {
        let to = convert::read_path(params.get()?.get_to()?)?;
        let found: Found = async {
            self.check().await?;
            let target = to.clone();
            run(&self.path, move |path| async move { mc_vfs::rename(&path, &target).await }).await?;
            // Той самий вузол на новому місці: тотожність перейменування не
            // міняє.
            let (meta, _) = probe(&to, self.follow, false).await?;
            let id = match &*self.ident.borrow() {
                Ident::Known(id) => *id,
                Ident::Pending(_) => None,
            };
            let node = NodeImpl::new(self.ctx.clone(), to, self.follow, Ident::Known(id), self.stamp.get());
            Ok((client(node), meta))
        }
        .await;
        write_found!(results, found);
        Ok(())
    }

    async fn child(self: capnp::capability::Rc<Self>, params: node::ChildParams, mut results: node::ChildResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (path, follow) = (self.child_path(params.get_name()?), params.get_follow());
        let found = match self.dir().await {
            Ok(()) => NodeImpl::found(&self.ctx, path, follow).await,
            Err(err) => Err(err),
        };
        write_found!(results, found);
        Ok(())
    }

    async fn create_dir(self: capnp::capability::Rc<Self>, params: node::CreateDirParams, mut results: node::CreateDirResults) -> Result<(), capnp::Error> {
        let path = self.child_path(params.get()?.get_name()?);
        let found = async {
            self.dir().await?;
            run(&path, |path| async move { mc_vfs::create_dir(&path).await }).await?;
            NodeImpl::found(&self.ctx, path, true).await
        }
        .await;
        write_found!(results, found);
        Ok(())
    }

    async fn symlink(self: capnp::capability::Rc<Self>, params: node::SymlinkParams, mut results: node::SymlinkResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (path, target) = (self.child_path(params.get_name()?), os_path(params.get_target()?));
        let found = async {
            self.dir().await?;
            run(&path, move |path| async move { mc_vfs::symlink(&target, &path).await }).await?;
            NodeImpl::found(&self.ctx, path, false).await
        }
        .await;
        write_found!(results, found);
        Ok(())
    }

    async fn write(self: capnp::capability::Rc<Self>, params: node::WriteParams, mut results: node::WriteResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let path = self.child_path(params.get_name()?);
        let (how, sync, sparse, create_mode) = write_params!(params);
        let started = async {
            self.dir().await?;
            write_new(&self.ctx, path, how, sync, sparse, create_mode).await
        }
        .await;
        write_started!(results, started);
        Ok(())
    }

    async fn info(self: capnp::capability::Rc<Self>, _: node::InfoParams, mut results: node::InfoResults) -> Result<(), capnp::Error> {
        // Info — лише локальний файл хоста (`info.c`: `my_statfs`, атрибути
        // ext2); решта — `unsupported`, як і досі.
        let info = match self.check().await {
            Ok(_) => match self.path.as_local().map(std::path::Path::to_path_buf).filter(|_| self.path.is_local()) {
                Some(local) => smol::unblock(move || crate::pathinfo::read(&local)).await.map_err(VfsError::from),
                None => Err(VfsError::Unsupported),
            },
            Err(err) => Err(err),
        };
        put(results.get().init_result(), info, |out, info| crate::pathinfo::write(out, &info));
        Ok(())
    }
}

/// Шматок потоку байтів (P-5.3).
const PIECE: usize = 64 * 1024;

/// `count` байтів файла від `offset` (0 — до кінця) — шматками в `sink`
/// (`Node.read`, P-5.3, SC-9.2): джерело місця й ціль-канал під насосом у
/// пулі потоків, а шматки з каналу — у `ByteSink` на потоці RPC (`mc_vfs`
/// не знає протоколу). Помилка читання посеред файла — помилка виклику, а
/// не кінець потоку (OP-2.3).
async fn send(path: VfsPath, offset: u64, count: u64, sink: mc_proto::opsbox_capnp::byte_sink::Client) -> Result<u64, VfsError> {
    use futures::StreamExt as _;
    let source = blocking(move || mc_vfs::block_on(mc_vfs::read(&path, offset, count))).await?;
    let (target, mut chunks) = mc_vfs::Target::channel(4);
    let pumping = smol::unblock(move || mc_vfs::block_on(mc_vfs::pump(source, target, &mc_vfs::Transfer::quiet())));
    let mut sent = 0u64;
    while let Some(chunk) = chunks.next().await {
        sent += chunk.len() as u64;
        // Насос читає великими шматками, а в потік вони йдуть по 64 КіБ
        // (P-5.3): інакше інший виклик вікна стоїть за цілим мегабайтом.
        for piece in chunk.chunks(PIECE) {
            let mut write = sink.write_request();
            write.get().set_chunk(piece);
            // Приймач пішов — канал закривається, і насос зупиняється.
            write.send().await.map_err(|err| VfsError::Protocol(err.to_string()))?;
        }
    }
    pumping.await.map_err(|err| err.error)?;
    sink.end_request().send().promise.await.map_err(|e| VfsError::Protocol(e.to_string()))?;
    Ok(sent)
}
