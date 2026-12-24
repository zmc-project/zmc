//! Сутність — об'єкт (bigjob opsbox-protocol PT-2.28–PT-2.35): спільне для
//! знаходжень Opsbox.
//!
//! Знаходження повертає capability поза `Result`, і вона ніколи не порожня
//! (PT-2.30): Cap'n Proto не веде конвеєр крізь union, а виклик порожньої
//! capability причини не має. Знаходження, що не вдалося, повертає
//! об'єкт-відмову `Refused`: кожен його метод із результатом відповідає
//! помилкою знаходження з її видом і текстом, методи без результату нічого
//! не роблять. Так помилка першого кроку конвеєра доходить до кожного
//! залежного виклику. Відмова реалізує інтерфейси своїх знаходжень тут же,
//! по одному `impl` на інтерфейс.
//!
//! Capability в параметрі виклику Opsbox упізнає сам (PT-2.35): свій об'єкт —
//! через `Objects` (`CapabilityServerSet`), об'єкт-відмову — з реєстру
//! відмов потоку; решта — відмова `notFound`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use capnp::capability::{FromClientHook, FromServer};
use mc_proto::convert;
use mc_proto::opsbox_capnp::{byte_sink, copy, dir, entry, error, filter, node, operation, unpacked, view_file};
use mc_vfs::VfsError;

/// Об'єкт-відмова: знаходження не вдалося з помилкою `error` (PT-2.30).
pub struct Refused {
    error: VfsError,
}

impl Refused {
    /// Помилка знаходження — у `err` відповіді методу.
    fn put(&self, out: error::Builder<'_>) {
        convert::write_error(out, &self.error);
    }
}

thread_local! {
    /// Об'єкти-відмови цього потоку за адресою сервера — щоб упізнати
    /// відмову в параметрі (PT-2.35). Слабкі: відмова живе, поки її тримає
    /// клієнт; адреса не переходить до іншого об'єкта, поки запис тут.
    static REFUSED: RefCell<HashMap<usize, Weak<Refused>>> = RefCell::new(HashMap::new());
}

/// Об'єкт-відмова інтерфейсу `C` з помилкою `error`.
pub fn refused<C>(error: VfsError) -> C
where
    C: FromServer<Refused> + FromClientHook,
{
    let refused = Rc::new(Refused { error });
    REFUSED.with(|known| {
        let mut known = known.borrow_mut();
        known.retain(|_, weak| weak.strong_count() > 0);
        known.insert(Rc::as_ptr(&refused) as usize, Rc::downgrade(&refused));
    });
    capnp_rpc::CapabilityServerSet::<Refused, C>::new().new_client_from_rc(refused)
}

/// Об'єкти інтерфейсу `C` над сервером `S`, які роздав цей потік: свій
/// об'єкт, що повернувся параметром виклику, впізнається (PT-2.35).
pub struct Objects<S, C>
where
    C: FromServer<S>,
{
    set: RefCell<capnp_rpc::CapabilityServerSet<S, C>>,
}

impl<S, C> Default for Objects<S, C>
where
    C: FromServer<S>,
{
    fn default() -> Self {
        Self { set: RefCell::new(capnp_rpc::CapabilityServerSet::new()) }
    }
}

impl<S, C> Objects<S, C>
where
    C: FromServer<S> + FromClientHook,
{
    /// Новий об'єкт: клієнт, якого цей потік упізнає.
    pub fn client(&self, server: Rc<S>) -> C {
        let mut set = self.set.borrow_mut();
        set.gc();
        set.new_client_from_rc(server)
    }

    /// Сервер capability `client` з параметра виклику. `owned` — чи він цієї
    /// сесії. Відмова в параметрі — її помилка; чужа capability, не Opsbox-а
    /// чи іншої сесії, — `notFound` (`what` — що мало прийти, для журналу).
    pub async fn find(&self, client: &C, owned: impl FnOnce(&S) -> bool, what: &str) -> Result<Rc<S>, VfsError> {
        let resolved: C = capnp::capability::get_resolved_cap(C::new(client.as_client_hook().add_ref())).await;
        if let Some(server) = self.set.borrow().get_local_server_of_resolved(&resolved) {
            if owned(&server) {
                return Ok(server);
            }
            log::warn!("{what}: the object belongs to another session");
            return Err(VfsError::NotFound);
        }
        let ptr = resolved.as_client_hook().get_ptr();
        if let Some(refused) = REFUSED.with(|known| known.borrow().get(&ptr).and_then(Weak::upgrade)) {
            return Err(refused.error.clone());
        }
        log::warn!("{what}: the object is not one of this host process");
        Err(VfsError::NotFound)
    }
}

/// Операція, якої нема (`Operations.attach` невідомого номера): кнопок і
/// забування нема кому переказати — нічого.
impl operation::Server for Refused {
    async fn cancel(self: capnp::capability::Rc<Self>, _: operation::CancelParams, _: operation::CancelResults) -> Result<(), capnp::Error> {
        Ok(())
    }

    async fn skip(self: capnp::capability::Rc<Self>, _: operation::SkipParams, _: operation::SkipResults) -> Result<(), capnp::Error> {
        Ok(())
    }

    async fn suspend(self: capnp::capability::Rc<Self>, _: operation::SuspendParams, _: operation::SuspendResults) -> Result<(), capnp::Error> {
        Ok(())
    }

    async fn forget(self: capnp::capability::Rc<Self>, _: operation::ForgetParams, _: operation::ForgetResults) -> Result<(), capnp::Error> {
        Ok(())
    }
}

/// Копія, якої нема (`Files.getCopy` невідомого номера, PT-6.26): відпускати
/// нічого.
impl copy::Server for Refused {
    async fn release(self: capnp::capability::Rc<Self>, _: copy::ReleaseParams, _: copy::ReleaseResults) -> Result<(), capnp::Error> {
        Ok(())
    }
}

/// Команда, якої нема (`Viewer.getFilter` невідомого номера, команда, що не
/// запустилась, PT-6.25): зупиняти нічого, вивід — відмова з тією самою
/// помилкою.
impl filter::Server for Refused {
    async fn forget(self: capnp::capability::Rc<Self>, _: filter::ForgetParams, _: filter::ForgetResults) -> Result<(), capnp::Error> {
        Ok(())
    }

    async fn output(self: capnp::capability::Rc<Self>, _: filter::OutputParams, mut results: filter::OutputResults) -> Result<(), capnp::Error> {
        let mut out = results.get();
        out.set_file(refused(self.error.clone()));
        self.put(out.init_result().init_err());
        Ok(())
    }
}

/// Пункт, якого нема (`Documents.entry` чи `attach` невідомого номера,
/// PT-5.8): закривати, перемикати й писати позицію нічого (PT-2.15);
/// відкрити й переглянути — помилка знаходження.
impl entry::Server for Refused {
    async fn open(self: capnp::capability::Rc<Self>, _: entry::OpenParams, mut results: entry::OpenResults) -> Result<(), capnp::Error> {
        self.put(results.get().init_result().init_err());
        Ok(())
    }

    async fn view(self: capnp::capability::Rc<Self>, _: entry::ViewParams, mut results: entry::ViewResults) -> Result<(), capnp::Error> {
        let mut out = results.get();
        out.set_file(refused(self.error.clone()));
        self.put(out.init_result().init_err());
        Ok(())
    }

    async fn set_how(self: capnp::capability::Rc<Self>, _: entry::SetHowParams, _: entry::SetHowResults) -> Result<(), capnp::Error> {
        Ok(())
    }

    async fn save_pos(self: capnp::capability::Rc<Self>, _: entry::SavePosParams, _: entry::SavePosResults) -> Result<(), capnp::Error> {
        Ok(())
    }

    async fn close(self: capnp::capability::Rc<Self>, _: entry::CloseParams, _: entry::CloseResults) -> Result<(), capnp::Error> {
        Ok(())
    }
}

/// Валіза, що не розпакувалась (PT-5.15): змін нема кому передати, історії
/// нема звідки взяти — помилка розпакування.
impl unpacked::Server for Refused {
    async fn changed(self: capnp::capability::Rc<Self>, _: unpacked::ChangedParams, _: unpacked::ChangedResults) -> Result<(), capnp::Error> {
        Ok(())
    }

    async fn pack_bash_history(self: capnp::capability::Rc<Self>, _: unpacked::PackBashHistoryParams, mut results: unpacked::PackBashHistoryResults) -> Result<(), capnp::Error> {
        self.put(results.get().init_result().init_err());
        Ok(())
    }
}

/// Файл, якого не знайдено чи не створено (PT-2.30): кожна дія — помилка
/// знаходження; знайдене від нього — знову відмова.
macro_rules! refused_result {
    ($($method:ident: $params:ident, $results:ident;)*) => {$(
        async fn $method(self: capnp::capability::Rc<Self>, _: node::$params, mut results: node::$results) -> Result<(), capnp::Error> {
            self.put(results.get().init_result().init_err());
            Ok(())
        }
    )*};
}

macro_rules! refused_found {
    ($($method:ident: $params:ident, $results:ident;)*) => {$(
        async fn $method(self: capnp::capability::Rc<Self>, _: node::$params, mut results: node::$results) -> Result<(), capnp::Error> {
            let mut out = results.get();
            out.set_node(refused(self.error.clone()));
            self.put(out.init_result().init_err());
            Ok(())
        }
    )*};
}

macro_rules! refused_started {
    ($($method:ident: $params:ident, $results:ident;)*) => {$(
        async fn $method(self: capnp::capability::Rc<Self>, _: node::$params, mut results: node::$results) -> Result<(), capnp::Error> {
            let mut out = results.get();
            out.set_sink(refused(self.error.clone()));
            out.set_node(refused(self.error.clone()));
            self.put(out.init_result().init_err());
            Ok(())
        }
    )*};
}

impl node::Server for Refused {
    refused_result! {
        metadata: MetadataParams, MetadataResults;
        read_link: ReadLinkParams, ReadLinkResults;
        read: ReadParams, ReadResults;
        set_attributes: SetAttributesParams, SetAttributesResults;
        owner_tables: OwnerTablesParams, OwnerTablesResults;
        statfs: StatfsParams, StatfsResults;
        dir_size: DirSizeParams, DirSizeResults;
        canonicalize: CanonicalizeParams, CanonicalizeResults;
        undo_append: UndoAppendParams, UndoAppendResults;
        remove: RemoveParams, RemoveResults;
        info: InfoParams, InfoResults;
        is_sparse: IsSparseParams, IsSparseResults;
    }

    refused_found! {
        rename: RenameParams, RenameResults;
        child: ChildParams, ChildResults;
        create_dir: CreateDirParams, CreateDirResults;
        symlink: SymlinkParams, SymlinkResults;
    }

    refused_started! {
        rewrite: RewriteParams, RewriteResults;
        write: WriteParams, WriteResults;
    }

    /// Вузла нема — певної відповіді теж.
    async fn writable(self: capnp::capability::Rc<Self>, _: node::WritableParams, mut results: node::WritableResults) -> Result<(), capnp::Error> {
        results.get().set_answer(mc_proto::opsbox_capnp::Writable::Unknown);
        Ok(())
    }
}

/// Каталог, що не відкрився (`Panel.open`, PT-6.19): перечитування — та сама
/// помилка, стеження мовчить; дії вузла — як у вузла-відмови.
impl dir::Server for Refused {
    async fn list(self: capnp::capability::Rc<Self>, _: dir::ListParams, mut results: dir::ListResults) -> Result<(), capnp::Error> {
        self.put(results.get().init_result().init_err());
        Ok(())
    }

    async fn watch(self: capnp::capability::Rc<Self>, _: dir::WatchParams, mut results: dir::WatchResults) -> Result<(), capnp::Error> {
        results.get().set_watch(capnp_rpc::new_client(crate::dir::NoWatch));
        Ok(())
    }
}

/// Файл переглядача, який не відкрився (PT-6.23): кожен виклик — помилка
/// відкриття.
macro_rules! refused_view {
    ($($method:ident: $params:ident, $results:ident;)*) => {$(
        async fn $method(self: capnp::capability::Rc<Self>, _: view_file::$params, mut results: view_file::$results) -> Result<(), capnp::Error> {
            self.put(results.get().init_result().init_err());
            Ok(())
        }
    )*};
}

impl view_file::Server for Refused {
    refused_view! {
        read: ReadParams, ReadResults;
        line_offset: LineOffsetParams, LineOffsetResults;
        line_of: LineOfParams, LineOfResults;
        search: SearchParams, SearchResults;
        probe: ProbeParams, ProbeResults;
        lines: LinesParams, LinesResults;
        window: WindowParams, WindowResults;
        markdown: MarkdownParams, MarkdownResults;
    }
}

/// Запис, якому відмовлено (PT-6.16): перший шматок — помилка, кінець — звіт
/// «ціль не відкривалась» з тією самою помилкою.
impl byte_sink::Server for Refused {
    async fn write(self: capnp::capability::Rc<Self>, _: byte_sink::WriteParams) -> Result<(), capnp::Error> {
        Err(convert::rpc_failure(&self.error))
    }

    async fn end(self: capnp::capability::Rc<Self>, _: byte_sink::EndParams, mut results: byte_sink::EndResults) -> Result<(), capnp::Error> {
        self.put(results.get().init_result().init_error());
        Ok(())
    }

    async fn abort(self: capnp::capability::Rc<Self>, _: byte_sink::AbortParams, mut results: byte_sink::AbortResults) -> Result<(), capnp::Error> {
        self.put(results.get().init_result().init_error());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Тестовий сервер операції, що пам'ятає свою сесію.
    struct Owned(u64);

    impl operation::Server for Owned {}

    /// PT-2.35: свій об'єкт своєї сесії — сервер; іншої сесії — `notFound`;
    /// відмова — її помилка; чужа capability — `notFound`.
    #[test]
    fn об_єкт_у_параметрі_впізнається() {
        let objects: Objects<Owned, operation::Client> = Objects::default();
        let own = objects.client(Rc::new(Owned(1)));
        let refusal: operation::Client = refused(VfsError::PermissionDenied);
        let foreign: operation::Client = capnp_rpc::new_client(Owned(1));
        futures::executor::block_on(async {
            assert_eq!(objects.find(&own, |s| s.0 == 1, "test").await.map(|s| s.0), Ok(1));
            assert_eq!(objects.find(&own, |s| s.0 == 2, "test").await.map(|s| s.0), Err(VfsError::NotFound));
            assert_eq!(objects.find(&refusal, |_| true, "test").await.map(|s| s.0), Err(VfsError::PermissionDenied));
            assert_eq!(objects.find(&foreign, |_| true, "test").await.map(|s| s.0), Err(VfsError::NotFound));
        });
    }

    /// PT-2.30: методи відмови без результату нічого не роблять і не падають.
    #[test]
    fn відмова_операції_мовчить() {
        let refusal: operation::Client = refused(VfsError::NotFound);
        futures::executor::block_on(async {
            assert!(refusal.forget_request().send().promise.await.is_ok());
            assert!(refusal.cancel_request().send().promise.await.is_ok());
        });
    }
}
