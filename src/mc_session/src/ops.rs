//! Довгі операції в Opsbox очима Pult: той самий контракт, що в
//! `mc_fileops` (канали `Progress` і `Request`, кнопки через `Cancel`), тож
//! вікно прогресу й питання працюють без змін.

use crate::asked::Ask as _;
use crate::Deliver as _;
use std::cell::RefCell;

use futures::StreamExt as _;
use mc_fileops::{Cancel, Masks, Mode, Options, Progress, Request};
use mc_proto::opsbox_capnp::{self as schema, operation, operation_sink};
use mc_proto::{convert, fileops};
use mc_vfs::VfsPath;

type Progresses = futures::channel::mpsc::UnboundedSender<Progress>;
type Requests = futures::channel::mpsc::UnboundedSender<OpAsk>;

/// Питання операції для вікна (SPEC transitions TS-1.6): запит рушія з
/// номером, під яким Opsbox його тримає, чи звістка, що питання закрито
/// (відповіло інше вікно, скасування, кінець). Той самий номер — те саме
/// питання, повторене на новому з'єднанні.
pub enum OpAsk {
    Ask { request: u64, ask: Request },
    Closed { request: u64 },
}

/// Номер питання, якого Opsbox не знає: вікну його ставить сама сесія
/// (`fail_operation`). Opsbox нумерує з одиниці.
pub const LOCAL_ASK: u64 = 0;

/// Довгі операції сесії (SC-9.1).
#[derive(Clone)]
pub struct Operations {
    pub(crate) client: schema::operations::Client,
}

impl Operations {
    /// Копіювання чи переміщення в Opsbox. Повернене майбутнє переказує
    /// кнопки вікна прогресу (`cancel`) в операцію й закінчується з нею;
    /// крутити його — на потоці RPC.
    #[allow(clippy::too_many_arguments)]
    pub fn copy(
        &self,
        sources: &[VfsPath],
        target: &VfsPath,
        mode: Mode,
        masks: &Masks,
        options: Options,
        cancel: Cancel,
        progress: Progresses,
        requests: Requests,
    ) -> impl std::future::Future<Output = ()> + 'static {
        let (progress_fail, requests_fail) = (progress.clone(), requests.clone());
        let (sink, finished) = Sink::client(progress, requests);
        let mut request = self.client.copy_request();
        {
            let mut params = request.get();
            let mut list = params.reborrow().init_sources(sources.len() as u32);
            for (i, source) in sources.iter().enumerate() {
                convert::write_path(list.reborrow().get(i as u32), source);
            }
            convert::write_path(params.reborrow().init_target(), target);
            params.set_mode(match mode {
                Mode::Copy => schema::CopyMode::Copy,
                Mode::Move => schema::CopyMode::Move,
            });
            params.set_source_mask(&masks.source);
            params.set_target_mask(&masks.target);
            write_copy_options(params.reborrow().init_options(), options);
            params.set_sink(sink);
            convert::write_key(params.init_key(), crate::next_key());
        }
        let (pipeline, promise) = request.ask_with();
        let operation = pipeline.get_operation();
        let reply = async move { promise.await.map(drop) };
        once(operation, reply, cancel, finished, fail_operation(progress_fail, requests_fail))
    }

    /// Видалення в Opsbox; як `copy`.
    pub fn delete(
        &self,
        targets: &[VfsPath],
        cancel: Cancel,
        progress: Progresses,
        requests: Requests,
    ) -> impl std::future::Future<Output = ()> + 'static {
        let (progress_fail, requests_fail) = (progress.clone(), requests.clone());
        let (sink, finished) = Sink::client(progress, requests);
        let mut request = self.client.delete_request();
        {
            let mut params = request.get();
            let mut list = params.reborrow().init_targets(targets.len() as u32);
            for (i, target) in targets.iter().enumerate() {
                convert::write_path(list.reborrow().get(i as u32), target);
            }
            params.set_sink(sink);
            convert::write_key(params.init_key(), crate::next_key());
        }
        let (pipeline, promise) = request.ask_with();
        let operation = pipeline.get_operation();
        let reply = async move { promise.await.map(drop) };
        once(operation, reply, cancel, finished, fail_operation(progress_fail, requests_fail))
    }
}

/// Одноразова операція (`copy`, `delete` без дзеркала): після кінця сама
/// забирає свій підсумок в Opsbox (`Operation.forget`, §0.4, п. 5;
/// PT-6.27) — інакше Opsbox тримав би приймач, а з ним і канали ходу й
/// питань. Номера не чекає: `forget` — на об'єкті з відповіді.
fn once(
    operation: operation::Client,
    reply: impl std::future::Future<Output = Result<(), capnp::Error>> + 'static,
    cancel: Cancel,
    finished: futures::channel::oneshot::Receiver<()>,
    fail: Fail,
) -> impl std::future::Future<Output = ()> + 'static {
    let forget = OpHandle(operation.clone());
    async move {
        drive(operation, reply, cancel, finished, fail, false).await;
        forget.forget().await;
    }
}

/// Об'єкт операції в Opsbox (PT-6.27): дія над нею — на ньому, а не номером.
#[derive(Clone)]
pub struct OpHandle(operation::Client);

impl OpHandle {
    /// Підсумок скінченої операції застосовано: Opsbox його забуває.
    pub fn forget(&self) -> impl std::future::Future<Output = ()> + 'static + use<> {
        crate::host::fire("forget", self.0.forget_request().ask())
    }
}

/// Що запустити в Opsbox (Copy, Move, Delete) разом із підписом і планом
/// (bigjob entities EN-10.2).
pub enum OpStart {
    Copy { sources: Vec<VfsPath>, target: VfsPath, mode: Mode, masks: Masks, options: Options },
    Delete { targets: Vec<VfsPath> },
}

/// Дзеркало операції в сесії (EN-10, правило дзеркал §0.4): номер, кнопки
/// (`Cancel`) і канали ходу й питань, що переживають з'єднання. На новому
/// з'єднанні сесія підключає її за номером у ті самі канали.
#[derive(Clone)]
pub struct OpMirror(std::rc::Rc<OpInner>);

pub(crate) struct OpInner {
    /// Номер у сесії; `None` — відповіді на запуск ще нема (обрив між
    /// запуском і відповіддю).
    id: std::cell::Cell<Option<u64>>,
    /// Ключ запиту `copy` чи `delete` (PT-6.1): за ним дзеркало без номера
    /// знаходить свою операцію на поверненні.
    key: crate::RequestKey,
    /// Звірка вже сказала «не дійшло»: удруге не кажеться.
    given_up: std::cell::Cell<bool>,
    /// Об'єкт операції поточного з'єднання: з відповіді запуску чи
    /// `attach` (PT-6.27); `None` — ще не було жодного.
    operation: RefCell<Option<operation::Client>>,
    /// Підсумок забуто вікном (PT-6.27, PT-12.27): `forget` іде на кожному
    /// підключенні, доки Opsbox його не прийняв.
    forgotten: std::cell::Cell<bool>,
    cancel: Cancel,
    progress: Progresses,
    requests: Requests,
    session: crate::Session,
}

/// Запущена операція: дзеркало, канали для вікна й майбутнє, що
/// переказує кнопки в операцію (крутити на потоці RPC).
pub struct Started {
    pub mirror: OpMirror,
    pub progress: futures::channel::mpsc::UnboundedReceiver<Progress>,
    pub requests: futures::channel::mpsc::UnboundedReceiver<OpAsk>,
    pub drive: futures::future::LocalBoxFuture<'static, ()>,
}

impl OpMirror {
    pub(crate) fn new(id: Option<u64>, key: crate::RequestKey, session: crate::Session) -> (Self, futures::channel::mpsc::UnboundedReceiver<Progress>, futures::channel::mpsc::UnboundedReceiver<OpAsk>) {
        let (progress, progressed) = futures::channel::mpsc::unbounded();
        let (requests, asked) = futures::channel::mpsc::unbounded();
        let inner = OpInner {
            id: std::cell::Cell::new(id),
            key,
            given_up: std::cell::Cell::new(false),
            operation: RefCell::new(None),
            forgotten: std::cell::Cell::new(false),
            cancel: Cancel::new(),
            progress,
            requests,
            session,
        };
        (Self(std::rc::Rc::new(inner)), progressed, asked)
    }

    pub(crate) fn downgrade(&self) -> std::rc::Weak<OpInner> {
        std::rc::Rc::downgrade(&self.0)
    }

    pub(crate) fn upgrade(weak: &std::rc::Weak<OpInner>) -> Option<Self> {
        weak.upgrade().map(Self)
    }

    pub fn id(&self) -> Option<u64> {
        self.0.id.get()
    }

    pub(crate) fn set_id(&self, id: u64) {
        self.0.id.set(Some(id));
    }

    pub(crate) fn key(&self) -> crate::RequestKey {
        self.0.key
    }

    /// Запит не дійшов до Opsbox (PT-6.2): `Finished` з помилкою, тим самим
    /// шляхом, що невдалий виклик, — вікно прогресу, рядок Background jobs і
    /// чекачі `zmc-cmd` закриваються з причиною. Удруге — нічого.
    pub(crate) fn not_reached(&self) -> Option<futures::future::LocalBoxFuture<'static, ()>> {
        if self.0.given_up.replace(true) {
            return None;
        }
        Some(fail_operation(self.0.progress.clone(), self.0.requests.clone())(mc_vfs::VfsError::Lost(crate::session::OPERATION_NOT_REACHED.into())))
    }

    /// Кнопки вікна прогресу.
    pub fn cancel(&self) -> &Cancel {
        &self.0.cancel
    }

    /// Kill (Ctrl+X J, Abort) — лише прапорець (TS-1.7): є з'єднання —
    /// кнопку переказує `drive`; нема — `drive` нового підключення шле
    /// `cancel` на старті. Відкрите питання закриває Opsbox.
    pub fn abort(&self) {
        self.0.cancel.set_suspended(false);
        self.0.cancel.cancel();
    }

    /// Підсумок скінченої застосовано: Opsbox його забуває (§0.4, п. 5;
    /// PT-6.27) — на об'єкті операції, без номера. Без з'єднання прапорець
    /// лишається, і дзеркало, яке тримає сесія, шле `forget` на першому
    /// підключенні, як Kill, Skip і Suspend (PT-6.3); дзеркало без номера —
    /// щойно знайшло свою операцію за ключем.
    pub fn forget(&self) -> impl std::future::Future<Output = ()> + 'static + use<> {
        self.0.forgotten.set(true);
        self.0.session.keep_forgetting(self);
        let operation = self.0.operation.borrow().clone();
        let this = self.clone();
        async move {
            if let Some(operation) = operation {
                this.forget_on(operation).await;
            }
        }
    }

    /// `forget` на об'єкті `operation`: прийнятий — сесія дзеркала більше
    /// не тримає.
    fn forget_on(&self, operation: operation::Client) -> impl std::future::Future<Output = ()> + 'static + use<> {
        let sent = operation.forget_request().ask();
        let this = self.clone();
        async move {
            match sent.await {
                Ok(_) => this.0.session.forgot(&this),
                Err(err) => log::warn!("forget: {err}"),
            }
        }
    }

    /// Звірка закінчила дзеркало без операції (не дійшло): забувати нічого.
    pub(crate) fn settled(&self) {
        if self.0.forgotten.get() {
            self.0.session.forgot(self);
        }
    }

    pub(crate) fn same(&self, other: &OpMirror) -> bool {
        std::rc::Rc::ptr_eq(&self.0, &other.0)
    }

    /// Ця операція на поточному з'єднанні: хід і питання — у ті самі канали;
    /// майбутнє переказує кнопки, доки вона не скінчилась. Забута вікном —
    /// лише `forget` на знайденому об'єкті (PT-6.27).
    pub(crate) fn attach(&self) -> futures::future::LocalBoxFuture<'static, ()> {
        let Some(id) = self.id() else { return Box::pin(async {}) };
        // З'єднання фази: дзеркало підключається й під час переприв'язки
        // (TS-12.1).
        let operations = self.0.session.link_host().operations().clone();
        let (operation, attached) = operations.attach_found(id, self.0.cancel.clone(), self.0.progress.clone(), self.0.requests.clone());
        *self.0.operation.borrow_mut() = Some(operation.clone());
        if self.0.forgotten.get() {
            return Box::pin(self.forget_on(operation));
        }
        Box::pin(attached)
    }
}

impl Operations {
    /// Запуск операції з підписом і планом: дзеркало для сесії. Номер приходить
    /// відповіддю; обрив до неї лишає дзеркало без номера — після повернення
    /// сесія знайде операцію за ключем запиту (PT-6.2).
    pub(crate) fn start(&self, start: OpStart, label: &str, background: bool, session: crate::Session) -> Started {
        let (mirror, progressed, asked) = OpMirror::new(None, crate::next_key(), session);
        let (progress_fail, requests_fail) = (mirror.0.progress.clone(), mirror.0.requests.clone());
        let (sink, finished) = Sink::client(mirror.0.progress.clone(), mirror.0.requests.clone());
        let (operation, id) = self.send(start, mirror.key(), sink, label, background);
        *mirror.0.operation.borrow_mut() = Some(operation.clone());
        let this = mirror.clone();
        let reply = async move {
            this.set_id(id.await?);
            Ok(())
        };
        let driving = drive(operation, reply, mirror.0.cancel.clone(), finished, fail_operation(progress_fail, requests_fail), true);
        let drive = Box::pin(async move {
            driving.await;
        });
        Started { mirror, progress: progressed, requests: asked, drive }
    }

    /// Запит `copy` чи `delete` з ключем `key`: об'єкт операції — конвеєром,
    /// її номер — відповіддю.
    fn send(&self, start: OpStart, key: crate::RequestKey, sink: operation_sink::Client, label: &str, background: bool) -> (operation::Client, futures::future::LocalBoxFuture<'static, Result<u64, capnp::Error>>) {
        match start {
            OpStart::Copy { sources, target, mode, masks, options } => {
                let mut request = self.client.copy_request();
                {
                    let mut params = request.get();
                    let mut list = params.reborrow().init_sources(sources.len() as u32);
                    for (i, source) in sources.iter().enumerate() {
                        convert::write_path(list.reborrow().get(i as u32), source);
                    }
                    convert::write_path(params.reborrow().init_target(), &target);
                    params.set_mode(match mode {
                        Mode::Copy => schema::CopyMode::Copy,
                        Mode::Move => schema::CopyMode::Move,
                    });
                    params.set_source_mask(&masks.source);
                    params.set_target_mask(&masks.target);
                    write_copy_options(params.reborrow().init_options(), options);
                    params.set_sink(sink);
                    params.set_label(label);
                    params.set_background(background);
                    convert::write_key(params.init_key(), key);
                }
                let (pipeline, promise) = request.ask_with();
                let operation = pipeline.get_operation();
                (operation, Box::pin(async move { Ok(promise.await?.get()?.get_id()) }))
            }
            OpStart::Delete { targets } => {
                let mut request = self.client.delete_request();
                {
                    let mut params = request.get();
                    let mut list = params.reborrow().init_targets(targets.len() as u32);
                    for (i, target) in targets.iter().enumerate() {
                        convert::write_path(list.reborrow().get(i as u32), target);
                    }
                    params.set_sink(sink);
                    params.set_label(label);
                    params.set_background(background);
                    convert::write_key(params.init_key(), key);
                }
                let (pipeline, promise) = request.ask_with();
                let operation = pipeline.get_operation();
                (operation, Box::pin(async move { Ok(promise.await?.get()?.get_id()) }))
            }
        }
    }

    /// Операція, яку веде клієнт без `Session`, — служба `ops://` табору
    /// (PT-6.4): запуск із ключем `key`, номер — у `on_id`, щойно прийшла
    /// відповідь. Обрив до кінця — `Driven::Lost`: операція живе в сесії, і
    /// клієнт підключає її наново (`follow`) за номером чи за ключем у
    /// `Session.state`. Разом із кінцем — об'єкт операції для `forget`.
    /// Крутити на потоці RPC.
    pub fn start_keyed(
        &self,
        start: OpStart,
        key: crate::RequestKey,
        cancel: Cancel,
        progress: Progresses,
        requests: Requests,
        on_id: impl FnOnce(u64) + 'static,
    ) -> impl std::future::Future<Output = (Driven, OpHandle)> + 'static {
        let (progress_fail, requests_fail) = (progress.clone(), requests.clone());
        let (sink, finished) = Sink::client(progress, requests);
        let (operation, id) = self.send(start, key, sink, "", false);
        let handle = OpHandle(operation.clone());
        let reply = async move {
            on_id(id.await?);
            Ok(())
        };
        let driving = drive(operation, reply, cancel, finished, fail_operation(progress_fail, requests_fail), true);
        async move { (driving.await, handle) }
    }

    /// Операцію `id` — цьому клієнтові знову (PT-6.4): як `attach`, але чим
    /// скінчилось — відповіддю; `Missing` — операції в сесії вже нема.
    /// Разом із кінцем — об'єкт операції для `forget`.
    pub fn follow(&self, id: u64, cancel: Cancel, progress: Progresses, requests: Requests) -> impl std::future::Future<Output = (Driven, OpHandle)> + 'static {
        let (progress_fail, requests_fail) = (progress.clone(), requests.clone());
        let (sink, finished) = Sink::client(progress, requests);
        let found = self.found(id, sink);
        let handle = OpHandle(found.object.clone());
        async move {
            let driven = match found.reply.await {
                Ok(()) => drive(found.object, futures::future::pending(), cancel, finished, fail_operation(progress_fail, requests_fail), true).await,
                Err(mc_vfs::VfsError::NotFound) => Driven::Missing,
                Err(_) => Driven::Lost,
            };
            (driven, handle)
        }
    }

    /// Знаходження операції `id` з приймачем `sink` (PT-2.29, PT-2.30):
    /// об'єкт — одразу, конвеєром; невідома — об'єкт-відмова, а відповідь —
    /// `NotFound`.
    fn found(&self, id: u64, sink: operation_sink::Client) -> crate::Found<operation::Client> {
        let mut request = self.client.attach_request();
        request.get().set_id(id);
        request.get().set_sink(sink);
        let (pipeline, promise) = request.ask_with();
        let object = pipeline.get_operation();
        let reply = async move {
            let reply = promise.await.map_err(crate::rpc_error)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))
        };
        crate::Found { object, reply: Box::pin(reply) }
    }
}

/// Чим скінчилось ведення операції (`drive`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driven {
    /// Операція скінчилась (і вікно отримало `Finished`) чи її виклик впав з
    /// помилкою, яку вікно вже побачило.
    Ended,
    /// З'єднання обірвалось до кінця: операція живе в сесії.
    Lost,
    /// Операції в сесії нема (`follow`).
    Missing,
}

fn write_copy_options(mut out: schema::copy_options::Builder<'_>, options: Options) {
    out.set_follow_links(options.follow_links);
    out.set_preserve(options.preserve);
    out.set_dive_into_existing(options.dive_into_existing);
    out.set_shell_patterns(options.shell_patterns);
    out.set_stable_symlinks(options.stable_symlinks);
    out.set_skip_zero_length(options.skip_zero_length);
    out.set_cloning(options.cloning);
    out.set_preallocate(options.preallocate);
    out.set_confirm_overwrite(options.confirm_overwrite);
}

impl Operations {
    /// Операція сесії `id` — цьому вікну (повторне підключення,
    /// підхоплення, S-3.2): той самий контракт, що в `copy`.
    pub fn attach(&self, id: u64, cancel: Cancel, progress: Progresses, requests: Requests) -> impl std::future::Future<Output = ()> + 'static {
        self.attach_found(id, cancel, progress, requests).1
    }

    /// `attach` з об'єктом операції — одразу, конвеєром (PT-2.29): на ньому
    /// дзеркало шле `forget`.
    fn attach_found(&self, id: u64, cancel: Cancel, progress: Progresses, requests: Requests) -> (operation::Client, impl std::future::Future<Output = ()> + 'static + use<>) {
        let (progress_fail, requests_fail) = (progress.clone(), requests.clone());
        let (sink, finished) = Sink::client(progress, requests);
        let found = self.found(id, sink);
        let object = found.object.clone();
        let attached = async move {
            match found.reply.await {
                Ok(()) => {
                    drive(found.object, futures::future::pending(), cancel, finished, fail_operation(progress_fail, requests_fail), true).await;
                }
                // Операція вже скінчилась: вікну — кінець.
                Err(mc_vfs::VfsError::NotFound) => {
                    progress_fail.deliver(Progress::Finished { errors: 0, aborted: false });
                }
                // Збій зв'язку: дзеркало підключить наступна переприв'язка
                // (codeReview261012 R-04).
                Err(_) => {}
            }
        };
        (object, attached)
    }
}

/// Виклик операції впав (старий Opsbox не знає методу, обрив): помилка —
/// питанням вікна прогресу, далі операція закінчується з помилкою.
fn fail_operation(progress: Progresses, requests: Requests) -> Fail {
    Box::new(move |err| {
        Box::pin(async move {
            let (reply, answer) = futures::channel::oneshot::channel();
            requests.deliver(OpAsk::Ask { request: LOCAL_ASK, ask: Request::Error { text: err.to_string(), reply } });
            // Вікна вже нема — операція однаково закінчується з помилкою.
            let _ = answer.await;
            progress.deliver(Progress::Finished { errors: 1, aborted: false });
        })
    })
}

type Fail = Box<dyn FnOnce(mc_vfs::VfsError) -> futures::future::LocalBoxFuture<'static, ()>>;

impl Operations {
    /// Пошук файлів в Opsbox (P-6.5): знахідки — у `found`, як від
    /// `mc_find::search`; кнопки вікна (`cancel`) — в операцію. Повернене
    /// майбутнє крутити на потоці RPC.
    pub fn find(
        &self,
        query: &mc_find::Query,
        cancel: Cancel,
        found: futures::channel::mpsc::UnboundedSender<mc_find::Found>,
    ) -> impl std::future::Future<Output = ()> + 'static {
        let (done, finished) = futures::channel::oneshot::channel();
        let failed = found.clone();
        let sink: schema::find_sink::Client = capnp_rpc::new_client(FindSink { found, done: RefCell::new(Some(done)) });
        let mut request = self.client.find_request();
        mc_proto::find::write_query(request.get().init_query(), query);
        request.get().set_sink(sink);
        let (pipeline, promise) = request.ask_with();
        let operation = pipeline.get_operation();
        let reply = async move { promise.await.map(drop) };
        let fail: Fail = Box::new(move |err| {
            Box::pin(async move {
                failed.deliver(mc_find::Found::Failed(err.to_string()));
            })
        });
        let driving = drive(operation, reply, cancel, finished, fail, false);
        async move {
            driving.await;
        }
    }
}

impl Operations {
    /// Порівняння вмісту пар `items` каталогів `left` і `right` в Opsbox
    /// (Compare directories, Thorough; OP-8.1): хід — у `progress` для
    /// вікна прогресу, разом із кінцевим `Finished`; кнопки вікна
    /// (`cancel`) — в операцію. Майбутнє закінчується підсумком; крутити
    /// його — на потоці RPC.
    pub fn compare(
        &self,
        left: &VfsPath,
        right: &VfsPath,
        items: &[(std::ffi::OsString, u64)],
        cancel: Cancel,
        progress: Progresses,
    ) -> impl std::future::Future<Output = mc_fileops::Compared> + 'static {
        let (done, finished) = futures::channel::oneshot::channel();
        let outcome = std::rc::Rc::new(RefCell::new(None));
        let sink: schema::compare_sink::Client = capnp_rpc::new_client(CompareSink {
            progress: progress.clone(),
            outcome: outcome.clone(),
            done: RefCell::new(Some(done)),
        });
        let mut request = self.client.compare_request();
        {
            let mut params = request.get();
            convert::write_path(params.reborrow().init_left(), left);
            convert::write_path(params.reborrow().init_right(), right);
            fileops::write_compare_items(params.reborrow().init_items(items.len() as u32), items);
            params.set_sink(sink);
        }
        let (pipeline, promise) = request.ask_with();
        let operation = pipeline.get_operation();
        let reply = async move { promise.await.map(drop) };
        let failed = outcome.clone();
        let fail: Fail = Box::new(move |err| {
            Box::pin(async move {
                failed.borrow_mut().get_or_insert(mc_fileops::Compared::Failed(err));
                progress.deliver(Progress::Finished { errors: 0, aborted: false });
            })
        });
        let driving = drive(operation, reply, cancel, finished, fail, false);
        async move {
            driving.await;
            // Кінця без підсумку не буває; якщо все ж так — нічого не позначати.
            outcome.borrow_mut().take().unwrap_or(mc_fileops::Compared::Cancelled)
        }
    }
}

/// Приймач порівняння: хід — у вікно прогресу, підсумок — тому, хто чекає
/// майбутнього `compare`.
struct CompareSink {
    progress: Progresses,
    outcome: std::rc::Rc<RefCell<Option<mc_fileops::Compared>>>,
    done: RefCell<Option<futures::channel::oneshot::Sender<()>>>,
}

impl CompareSink {
    fn finish(&self, outcome: mc_fileops::Compared) {
        let aborted = matches!(outcome, mc_fileops::Compared::Cancelled);
        self.outcome.borrow_mut().get_or_insert(outcome);
        self.progress.deliver(Progress::Finished { errors: 0, aborted });
        if let Some(done) = self.done.borrow_mut().take() {
            // Той, хто чекав кінця, уже не чекає.
            let _ = done.send(());
        }
    }
}

impl schema::compare_sink::Server for CompareSink {
    async fn progress(self: capnp::capability::Rc<Self>, params: schema::compare_sink::ProgressParams) -> Result<(), capnp::Error> {
        let event = fileops::read_progress(params.get()?.get_event()?)?;
        // Кінець вікну дає лише `finished`: до нього підсумок має бути на місці.
        if !matches!(event, Progress::Finished { .. }) {
            self.progress.deliver(event);
        }
        Ok(())
    }

    async fn finished(
        self: capnp::capability::Rc<Self>,
        params: schema::compare_sink::FinishedParams,
        _: schema::compare_sink::FinishedResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let outcome = if params.get_cancelled() {
            mc_fileops::Compared::Cancelled
        } else {
            mc_fileops::Compared::Done(fileops::read_names(params.get_differ()?)?)
        };
        self.finish(outcome);
        Ok(())
    }

    async fn failed(
        self: capnp::capability::Rc<Self>,
        params: schema::compare_sink::FailedParams,
        _: schema::compare_sink::FailedResults,
    ) -> Result<(), capnp::Error> {
        let err = convert::read_error(params.get()?.get_error()?)?;
        self.finish(mc_fileops::Compared::Failed(err));
        Ok(())
    }
}

/// Приймач пошуку: знахідки — у канал, який уже слухає вікно результатів.
struct FindSink {
    found: futures::channel::mpsc::UnboundedSender<mc_find::Found>,
    done: RefCell<Option<futures::channel::oneshot::Sender<()>>>,
}

impl schema::find_sink::Server for FindSink {
    async fn scanning(
        self: capnp::capability::Rc<Self>,
        params: schema::find_sink::ScanningParams,
        _: schema::find_sink::ScanningResults,
    ) -> Result<(), capnp::Error> {
        let path = convert::read_path(params.get()?.get_path()?)?;
        self.found.deliver(mc_find::Found::Scanning(path));
        Ok(())
    }

    async fn batch(
        self: capnp::capability::Rc<Self>,
        params: schema::find_sink::BatchParams,
        _: schema::find_sink::BatchResults,
    ) -> Result<(), capnp::Error> {
        let mut hits = Vec::new();
        for hit in params.get()?.get_hits()?.iter() {
            hits.push(mc_proto::find::read_hit(hit)?);
        }
        self.found.deliver(mc_find::Found::Batch(hits));
        Ok(())
    }

    async fn finished(
        self: capnp::capability::Rc<Self>,
        params: schema::find_sink::FinishedParams,
        _: schema::find_sink::FinishedResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.found.deliver(mc_find::Found::Finished {
            total: params.get_total() as usize,
            ignored: params.get_ignored() as usize,
        });
        if let Some(done) = self.done.borrow_mut().take() {
            // Той, хто чекав кінця, уже не чекає.
            let _ = done.send(());
        }
        Ok(())
    }

    async fn failed(
        self: capnp::capability::Rc<Self>,
        params: schema::find_sink::FailedParams,
        _: schema::find_sink::FailedResults,
    ) -> Result<(), capnp::Error> {
        let text = convert::text(params.get()?.get_text()?)?;
        self.found.deliver(mc_find::Found::Failed(text));
        if let Some(done) = self.done.borrow_mut().take() {
            // Той, хто чекав кінця, уже не чекає.
            let _ = done.send(());
        }
        Ok(())
    }
}

/// Кнопки вікна прогресу → операція, доки вона не скінчилась. Відповідь
/// самого виклику (`reply`) — паралельно: помилка йде людині через `fail`.
/// `mirrored` — операція з дзеркалом сесії: обрив її не кінчає (§0.4, п. 2),
/// дзеркало підключить переприв'язка, тож збій зв'язку — тихий вихід
/// (codeReview261012 R-04).
async fn drive(
    operation: operation::Client,
    reply: impl std::future::Future<Output = Result<(), capnp::Error>>,
    cancel: Cancel,
    finished: futures::channel::oneshot::Receiver<()>,
    fail: Fail,
    mirrored: bool,
) -> Driven {
    use futures::FutureExt as _;
    let (tx, mut changes) = futures::channel::mpsc::unbounded();
    cancel.set_notify(tx);
    let mut finished = finished;
    let reply = reply.fuse();
    futures::pin_mut!(reply);
    // Стан кнопок — з `cancel` на кожному підключенні (PT-6.3, TS-1.5):
    // Kill, Skip і Suspend, натиснуті без з'єднання, сповіщення не мали
    // (codeReview261012 R-06). Призупинення шлеться завжди: виклик
    // ідемпотентний, а в підхопленої операції прапорець — стан Opsbox.
    let mut suspended = cancel.is_suspended();
    if cancel.is_cancelled() {
        let _ = operation.cancel_request().ask().await;
    } else {
        if cancel.take_skip() {
            let _ = operation.skip_request().ask().await;
        }
        let mut request = operation.suspend_request();
        request.get().set_on(suspended);
        let _ = request.ask().await;
    }
    loop {
        futures::select! {
            done = finished => {
                // Приймач відпущено без `Finished`: запуск не вдався чи
                // операцію загублено — кінця вікно інакше не дочекається.
                if done.is_err() {
                    use futures::future::FusedFuture as _;
                    let replied = if reply.is_terminated() { Ok(()) } else { reply.await };
                    let err = match replied {
                        Err(err) if mirrored && err.kind == capnp::ErrorKind::Disconnected => return Driven::Lost,
                        Err(err) => crate::rpc_error(err),
                        Ok(()) => {
                            // Приймач кинуто: чи з'єднання ще живе, каже той
                            // самий стан призупинення — він операції нічого
                            // не міняє.
                            if mirrored {
                                let mut request = operation.suspend_request();
                                request.get().set_on(suspended);
                                if let Err(err) = request.ask().await
                                    && err.kind == capnp::ErrorKind::Disconnected
                                {
                                    return Driven::Lost;
                                }
                            }
                            mc_vfs::VfsError::Protocol("operation lost".into())
                        }
                    };
                    fail(err).await;
                }
                return Driven::Ended;
            }
            replied = reply => {
                if let Err(err) = replied {
                    // Обрив між запуском і відповіддю: дзеркало без номера
                    // знайде свою операцію за ключем на поверненні (PT-6.2).
                    if mirrored && err.kind == capnp::ErrorKind::Disconnected {
                        return Driven::Lost;
                    }
                    fail(crate::rpc_error(err)).await;
                    return Driven::Ended;
                }
            }
            change = changes.next() => {
                // Кнопки взяло інше підключення тієї самої операції.
                if change.is_none() {
                    return Driven::Lost;
                }
                if cancel.is_cancelled() {
                    // Керування операцією, якої в таборі вже нема, — нічим.
                    let _ = operation.cancel_request().ask().await;
                    continue;
                }
                if cancel.take_skip() {
                    let _ = operation.skip_request().ask().await;
                }
                if cancel.is_suspended() != suspended {
                    suspended = cancel.is_suspended();
                    let mut request = operation.suspend_request();
                    request.get().set_on(suspended);
                    let _ = request.ask().await;
                }
            }
        }
    }
}

/// Приймач операції: хід і питання — у канали, які вже слухає вікно.
struct Sink {
    progress: Progresses,
    requests: Requests,
    finished: RefCell<Option<futures::channel::oneshot::Sender<()>>>,
}

impl Sink {
    fn client(progress: Progresses, requests: Requests) -> (operation_sink::Client, futures::channel::oneshot::Receiver<()>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        let sink = Sink {
            progress,
            requests,
            finished: RefCell::new(Some(tx)),
        };
        (capnp_rpc::new_client(sink), rx)
    }
}

impl operation_sink::Server for Sink {
    async fn progress(self: capnp::capability::Rc<Self>, params: operation_sink::ProgressParams) -> Result<(), capnp::Error> {
        let event = fileops::read_progress(params.get()?.get_event()?)?;
        let done = matches!(event, Progress::Finished { .. });
        self.progress.deliver(event);
        if done && let Some(tx) = self.finished.borrow_mut().take() {
            // Той, хто чекав кінця, уже не чекає.
            let _ = tx.send(());
        }
        Ok(())
    }

    async fn conflict(
        self: capnp::capability::Rc<Self>,
        params: operation_sink::ConflictParams,
        mut results: operation_sink::ConflictResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (reply, answer) = futures::channel::oneshot::channel();
        let ask = Request::Conflict {
            source: fileops::read_info(params.get_source()?)?,
            target: fileops::read_info(params.get_target()?)?,
            reply,
        };
        self.requests.deliver(OpAsk::Ask { request: params.get_request(), ask });
        // Канал кинуто (діалог знято ззовні) — питання лишається відкритим
        // в Opsbox (TS-1.5).
        if let Ok(answer) = answer.await {
            let mut results = results.get();
            results.set_overwrite(fileops::overwrite_to(answer.overwrite));
            results.set_skip_zero_length(answer.skip_zero_length);
            results.set_answered(true);
        }
        Ok(())
    }

    async fn error(
        self: capnp::capability::Rc<Self>,
        params: operation_sink::ErrorParams,
        mut results: operation_sink::ErrorResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let text = convert::text(params.get_text()?)?;
        let (reply, answer) = futures::channel::oneshot::channel();
        self.requests.deliver(OpAsk::Ask { request: params.get_request(), ask: Request::Error { text, reply } });
        if let Ok(answer) = answer.await {
            let mut results = results.get();
            results.set_answer(fileops::on_error_to(answer));
            results.set_answered(true);
        }
        Ok(())
    }

    async fn query(
        self: capnp::capability::Rc<Self>,
        params: operation_sink::QueryParams,
        mut results: operation_sink::QueryResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let kind = mc_proto::fileops::query_kind_from(params.get_kind());
        let text = convert::text(params.get_text()?)?;
        let (reply, answer) = futures::channel::oneshot::channel();
        self.requests.deliver(OpAsk::Ask { request: params.get_request(), ask: Request::Query { kind, text, reply } });
        if let Ok(answer) = answer.await {
            let mut results = results.get();
            results.set_answer(i32::try_from(answer).unwrap_or(-1));
            results.set_answered(true);
        }
        Ok(())
    }

    async fn recursive(
        self: capnp::capability::Rc<Self>,
        params: operation_sink::RecursiveParams,
        mut results: operation_sink::RecursiveResults,
    ) -> Result<(), capnp::Error> {
        use std::os::unix::ffi::OsStringExt as _;
        let params = params.get()?;
        let path = std::path::PathBuf::from(std::ffi::OsString::from_vec(params.get_path()?.to_vec()));
        let (reply, answer) = futures::channel::oneshot::channel();
        self.requests.deliver(OpAsk::Ask { request: params.get_request(), ask: Request::Recursive { path, reply } });
        if let Ok(answer) = answer.await {
            let mut results = results.get();
            results.set_answer(fileops::recursive_to(answer));
            results.set_answered(true);
        }
        Ok(())
    }

    async fn closed(self: capnp::capability::Rc<Self>, params: operation_sink::ClosedParams, _: operation_sink::ClosedResults) -> Result<(), capnp::Error> {
        self.requests.deliver(OpAsk::Closed { request: params.get()?.get_request() });
        Ok(())
    }
}
