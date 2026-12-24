//! Каталог панелі — об'єкт `Dir` (bigjob opsbox-protocol PT-6.19–PT-6.21,
//! R-133): вузол-каталог (`Node`, тотожність у мить відкриття) і ще
//! перечитування й стеження. `Panel.open` ставить стеження ще до читання і
//! копить зміни, доки не прийде `watch` (PT-12.21): виклик, посланий
//! конвеєром на `Dir`, сервер отримує лише після відповіді `open`, тож
//! стеження, поставлене ним, стояло б уже після читання. Порядок «стеження,
//! тоді читання» тримає сам `open`, а не порядок викликів.
//!
//! Шлях каталогу — логічний, яким панель його показує (`Listing.path`); його
//! бере `Shell.hide` (PT-3.24), упізнаючи свій `Dir` у параметрі (PT-2.35).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use mc_proto::opsbox_capnp::{dir, dir_listener, node, watch};
use mc_vfs::{VfsError, VfsPath, VfsResult};

use crate::listing::Listing;
use crate::node::NodeImpl;
use crate::objects::Objects;
use crate::server::{SessionCtx, spawn_local, write_listing};
use crate::vfs_calls::{blocking, put};

/// Зміни каталогу, що чекають приймача (PT-6.20): до `watch` вони
/// копляться, після — ідуть у приймач.
#[derive(Default)]
struct Watching {
    listener: RefCell<Option<dir_listener::Client>>,
    /// Каталог змінився, поки приймача не було.
    changed: Cell<bool>,
    /// Стеженню кінець (PT-6.8): каталог видалено чи переміщено.
    gone: Cell<bool>,
}

impl Watching {
    fn changed(&self) {
        match self.listener.borrow().as_ref() {
            Some(listener) => {
                let request = listener.changed_request();
                spawn_local(async move {
                    let _ = request.send().promise.await;
                });
            }
            None => self.changed.set(true),
        }
    }

    fn gone(&self) {
        self.gone.set(true);
        if let Some(listener) = self.listener.borrow_mut().take() {
            send_gone(&listener);
        }
    }

    /// Приймач прийшов: накопичене — першою подією.
    fn attach(&self, listener: dir_listener::Client) {
        if self.gone.get() {
            send_gone(&listener);
            return;
        }
        if self.changed.replace(false) {
            let request = listener.changed_request();
            spawn_local(async move {
                let _ = request.send().promise.await;
            });
        }
        *self.listener.borrow_mut() = Some(listener);
    }
}

fn send_gone(listener: &dir_listener::Client) {
    let request = listener.gone_request();
    spawn_local(async move {
        let _ = request.send().promise.await;
    });
}

/// Сервер `Dir`.
pub struct DirImpl {
    /// Вузол каталогу: тотожність і дії вузла (`Dir extends(Node)`);
    /// утримує архів і сервер під каталогом (PT-6.22).
    node: Rc<NodeImpl>,
    /// Логічний шлях каталогу (`Listing.path`).
    path: VfsPath,
    follow_links: bool,
    /// Сесія, що відкрила каталог (PT-2.35).
    session: u64,
    watching: Rc<Watching>,
    /// Стеження inotify за локальним каталогом: кинутий `Dir` — геть.
    _guard: Option<crate::watch::Guard>,
    /// Каталог хоста `ops://` зі стеженням там.
    _host: Option<crate::ops_client::HostWatchGuard>,
}

thread_local! {
    /// Каталоги, які роздав цей потік: свій `Dir` у параметрі `Shell.hide`
    /// упізнається (PT-2.35).
    static DIRS: Rc<Objects<DirImpl, dir::Client>> = Rc::default();
}

fn dirs() -> Rc<Objects<DirImpl, dir::Client>> {
    DIRS.with(Rc::clone)
}

/// Відкрити каталог панелі (`Panel.open`, PT-6.19, PT-6.20): стеження — до
/// читання; тотожність — разом із читанням.
pub async fn open(ctx: &Rc<SessionCtx>, path: VfsPath, follow_links: bool) -> VfsResult<(dir::Client, Listing)> {
    let watching = Rc::new(Watching::default());
    let (path, guard, host, listing) = match mc_vfs::on_host(&path) {
        // Каталог хоста `ops://`: хост відкриває його так само — стеження
        // там до читання (`Panel.open` хоста і конвеєром `watch`), а
        // прочитане — з того самого відкриття.
        Some((server, on_host)) => {
            let (changed, changes) = futures::channel::mpsc::unbounded::<mc_session::DirChange>();
            let (guard, placing, first) = crate::ops_client::backend().open_dir(&server, on_host, follow_links, changed);
            spawn_local(async move {
                let _ = placing.await;
            });
            spawn_local(forward(changes, Rc::downgrade(&watching)));
            let listing = async move {
                let listing = first.await.map_err(|_| VfsError::Lost(format!("{}: the connection was lost", server.label())))??;
                Ok(Listing {
                    path: mc_vfs::ops::from_host(&server, listing.path)?,
                    entries: listing.entries,
                    parent: listing.parent,
                    free: listing.free,
                    notice: listing.notice,
                })
            };
            (path, None, Some(guard), futures::future::Either::Left(listing))
        }
        None => {
            // Логічний шлях спершу: за ним стежать і його читають.
            let path = match path {
                VfsPath::Local(local) => VfsPath::Local(smol::unblock(move || crate::listing::panel_path(&local, follow_links)).await),
                other => other,
            };
            let guard = path.as_local().filter(|_| path.is_local()).and_then(|dir| {
                let (changed, gone) = (Rc::downgrade(&watching), Rc::downgrade(&watching));
                crate::watch::dir(
                    dir,
                    move || {
                        if let Some(watching) = changed.upgrade() {
                            watching.changed();
                        }
                    },
                    move || {
                        if let Some(watching) = gone.upgrade() {
                            watching.gone();
                        }
                    },
                )
            });
            let read = path.clone();
            let listing = blocking(move || crate::listing::read(&read, follow_links));
            (path, guard, None, futures::future::Either::Right(listing))
        }
    };
    let (listing, found) = futures::join!(listing, NodeImpl::find(ctx, path, true));
    let listing = listing?;
    let (node, _) = found?;
    let dir = Rc::new(DirImpl { node, path: listing.path.clone(), follow_links, session: ctx.session.id, watching, _guard: guard, _host: host });
    Ok((dirs().client(dir), listing))
}

/// Зміни каталогу хоста `ops://` — у стеження каталогу табору.
async fn forward(mut changes: futures::channel::mpsc::UnboundedReceiver<mc_session::DirChange>, watching: std::rc::Weak<Watching>) {
    use futures::StreamExt as _;
    while let Some(change) = changes.next().await {
        let Some(watching) = watching.upgrade() else { return };
        match change {
            mc_session::DirChange::Changed => watching.changed(),
            mc_session::DirChange::Gone => {
                watching.gone();
                return;
            }
        }
    }
}

/// Локальний каталог хоста, який називає `dir` з параметра `Shell.hide`
/// сесії `session` (PT-3.24): каталог, що не відкрився, чужий чи не
/// локальний, — `None` (відмова `noDir`). Чекає, доки `Panel.open`, з якого
/// `dir` узято конвеєром, відповість.
pub async fn local_path(dir: &dir::Client, session: u64) -> Option<std::path::PathBuf> {
    let found = dirs().find(dir, |dir| dir.session == session, "Shell.hide").await;
    match found {
        Ok(dir) if dir.path.is_local() => dir.path.as_local().map(std::path::Path::to_path_buf),
        Ok(dir) => {
            log::info!("Shell.hide: {} is not a directory of this host", dir.path.display());
            None
        }
        Err(err) => {
            log::info!("Shell.hide: the directory did not open: {err}");
            None
        }
    }
}

/// Стеження, поки клієнт тримає об'єкт `Watch`: тримає й свій каталог.
struct WatchImpl {
    dir: Rc<DirImpl>,
}

impl watch::Server for WatchImpl {}

impl Drop for WatchImpl {
    fn drop(&mut self) {
        self.dir.watching.listener.borrow_mut().take();
    }
}

/// Стеження каталогу, що не відкрився (об'єкт-відмова, PT-2.30): подій нема.
pub struct NoWatch;

impl watch::Server for NoWatch {}

impl dir::Server for DirImpl {
    async fn list(self: capnp::capability::Rc<Self>, _: dir::ListParams, mut results: dir::ListResults) -> Result<(), capnp::Error> {
        // Тотожність і читання — разом; інший каталог під тим самим шляхом —
        // `changed`, і його прочитане не віддається.
        let (path, follow) = (self.path.clone(), self.follow_links);
        let (checked, listing) = futures::join!(self.node.check(), blocking(move || crate::listing::read(&path, follow)));
        let listing = checked.and(listing);
        put(results.get().init_result(), listing, |out, listing| write_listing(out, &listing));
        Ok(())
    }

    async fn watch(self: capnp::capability::Rc<Self>, params: dir::WatchParams, mut results: dir::WatchResults) -> Result<(), capnp::Error> {
        self.watching.attach(params.get()?.get_listener()?);
        results.get().set_watch(capnp_rpc::new_client(WatchImpl { dir: self.clone() }));
        Ok(())
    }
}

/// Дії вузла на каталозі — дії його вузла (`Dir extends(Node)`, PT-12.20).
macro_rules! node_methods {
    ($($method:ident: $params:ident, $results:ident;)*) => {$(
        async fn $method(self: capnp::capability::Rc<Self>, params: node::$params, results: node::$results) -> Result<(), capnp::Error> {
            <NodeImpl as node::Server>::$method(self.node.clone(), params, results).await
        }
    )*};
}

impl node::Server for DirImpl {
    node_methods! {
        metadata: MetadataParams, MetadataResults;
        read_link: ReadLinkParams, ReadLinkResults;
        read: ReadParams, ReadResults;
        rewrite: RewriteParams, RewriteResults;
        set_attributes: SetAttributesParams, SetAttributesResults;
        owner_tables: OwnerTablesParams, OwnerTablesResults;
        writable: WritableParams, WritableResults;
        statfs: StatfsParams, StatfsResults;
        dir_size: DirSizeParams, DirSizeResults;
        canonicalize: CanonicalizeParams, CanonicalizeResults;
        undo_append: UndoAppendParams, UndoAppendResults;
        remove: RemoveParams, RemoveResults;
        rename: RenameParams, RenameResults;
        child: ChildParams, ChildResults;
        create_dir: CreateDirParams, CreateDirResults;
        symlink: SymlinkParams, SymlinkResults;
        write: WriteParams, WriteResults;
        info: InfoParams, InfoResults;
        is_sparse: IsSparseParams, IsSparseResults;
    }
}
