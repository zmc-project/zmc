//! Каталог панелі очима Pult — `Dir` (bigjob opsbox-protocol PT-6.19–PT-6.21,
//! R-133): `Panel.open` відкриває каталог, а перечитування, стеження, дії
//! вузла-каталогу й Info запису — методи відкритого. Знаходження конвеєром
//! (PT-2.29): каталог — одразу, `watch` і `Shell.hide` на ньому йдуть до
//! відповіді `open`; не відкрився — кожен метод з результатом відповідає
//! тією самою помилкою, а `watch` мовчить (PT-2.30). Стеження Opsbox ставить
//! ще до читання (PT-6.20), тож зміна між читанням і `watch` не губиться.

use crate::asked::Ask as _;
use std::future::Future;

use mc_proto::convert;
use mc_proto::opsbox_capnp::{dir, dir_listener, listing, node};
use mc_vfs::{Meta, VfsPath, VfsResult};

use crate::Deliver as _;
use crate::host::{DirChange, DirWatch, Found, Listing, PathInfo, take};
use crate::node::Node;
use crate::rpc;

/// Відкритий каталог панелі в Opsbox. Кинутий — Opsbox знімає стеження.
#[derive(Clone)]
pub struct Dir {
    client: dir::Client,
}

pub(crate) fn read_listing(input: listing::Reader<'_>) -> capnp::Result<Listing> {
    let notice = convert::text(input.get_notice()?)?;
    let path = convert::read_path(input.get_path()?)?;
    let mut entries = input.get_entries()?.iter().map(convert::read_entry).collect::<capnp::Result<Vec<_>>>()?;
    // Список від Opsbox хоста `ops://` — від іншої машини, як список SFTP:
    // ім'я стане частиною шляху цілі при копіюванні, тож недопустимі
    // відкидаються тим самим правилом (I-21.15a, N-5.4).
    entries.retain(|entry| {
        let safe = mc_vfs::is_safe_name(&entry.name);
        if !safe {
            log::warn!("пропущено небезпечне ім'я {:?} у {}", entry.name, path.display());
        }
        safe
    });
    Ok(Listing {
        path,
        entries,
        parent: input.get_has_parent().then(|| convert::read_meta(input.get_parent()?)).transpose()?,
        free: input.get_has_free().then(|| (input.get_free_avail(), input.get_free_total())),
        notice: (!notice.is_empty()).then_some(notice),
    })
}

impl crate::host::Panel {
    /// Відкрити каталог панелі (P-6.1, PT-6.19); `follow_links` — «Cd
    /// follows links» (логічний шлях замість справжнього, SC-2.6). Каталог —
    /// одразу, відповідь — прочитане.
    pub fn open(&self, path: &VfsPath, follow_links: bool) -> Found<Dir, Listing> {
        let mut request = self.client.open_request();
        convert::write_path(request.get().init_path(), path);
        request.get().set_follow_links(follow_links);
        let (pipeline, promise) = request.ask_with();
        let object = Dir { client: pipeline.get_dir() };
        Found {
            object,
            reply: Box::pin(async move {
                let reply = promise.await.map_err(rpc)?;
                take(reply.get().and_then(|r| r.get_result()), read_listing)
            }),
        }
    }

    /// Прочитати каталог один раз — відкрити й кинути (обхід дерева на
    /// хості, допоміжне для `ops://`).
    pub fn read_dir(&self, path: &VfsPath, follow_links: bool) -> impl Future<Output = VfsResult<Listing>> + 'static + use<> {
        self.open(path, follow_links).reply
    }
}

impl Dir {
    /// Перечитати той самий каталог; шлях називає вже інший — `Changed`.
    pub fn list(&self) -> impl Future<Output = VfsResult<Listing>> + 'static + use<> {
        let sent = self.client.list_request().ask();
        async move {
            let reply = sent.await.map_err(rpc)?;
            take(reply.get().and_then(|r| r.get_result()), read_listing)
        }
    }

    /// Стежити за каталогом (PT-6.20): кожна зміна — `Changed` у приймач,
    /// кінець стеження — `Gone` (PT-6.8); зміни від відкриття до цього
    /// виклику — першою подією. Стеження триває, поки живе `DirWatch`.
    pub fn watch(&self) -> (DirWatch, futures::channel::mpsc::UnboundedReceiver<DirChange>) {
        let (changes, received) = futures::channel::mpsc::unbounded();
        let listener: dir_listener::Client = capnp_rpc::new_client(DirChanges(changes));
        let mut request = self.client.watch_request();
        request.get().set_listener(listener);
        let watch = request.pipe().get_watch();
        (DirWatch::new(watch), received)
    }

    /// Каталог як вузол (`Dir extends(Node)`): права, вільне місце, F7.
    pub fn node(&self) -> Node {
        Node::new(node::Client { client: self.client.client.clone() })
    }

    /// Запис каталогу як вузол.
    pub fn child(&self, name: &std::ffi::OsStr, follow: bool) -> Found<Node, Meta> {
        self.node().child(name, follow)
    }

    /// Режим Info запису `name` (F-1.18, PT-6.19): вузол запису й `info`
    /// конвеєром — одне очікування.
    pub fn info(&self, name: &std::ffi::OsStr) -> impl Future<Output = VfsResult<PathInfo>> + 'static + use<> {
        let Found { object, reply } = self.child(name, false);
        let info = object.info();
        async move { futures::join!(reply, info).1 }
    }

    /// Capability для параметра (`Shell.hide`).
    pub(crate) fn client(&self) -> dir::Client {
        self.client.clone()
    }
}

struct DirChanges(futures::channel::mpsc::UnboundedSender<DirChange>);

impl dir_listener::Server for DirChanges {
    async fn changed(self: capnp::capability::Rc<Self>, _: dir_listener::ChangedParams, _: dir_listener::ChangedResults) -> Result<(), capnp::Error> {
        self.0.deliver(DirChange::Changed);
        Ok(())
    }

    async fn gone(self: capnp::capability::Rc<Self>, _: dir_listener::GoneParams, _: dir_listener::GoneResults) -> Result<(), capnp::Error> {
        self.0.deliver(DirChange::Gone);
        Ok(())
    }
}
