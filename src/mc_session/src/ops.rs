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

/// Скільки рядків переліку кінця (`Progress::Failed`) уже доставлено в
/// канал ходу. Знімок операції несе перелік цілком (RM-1.4), тож приймач
/// нового підключення того самого каналу пропускає вже доставлені рядки, а
/// не подвоює їх (RM-1.5, R-102).
pub type FailedSeen = std::sync::Arc<std::sync::atomic::AtomicUsize>;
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
        let (sink, finished) = Sink::client(progress, requests, Default::default());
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
        let (pipeline, reply) = request.ask_with(|reply| reply.map(drop));
        let operation = pipeline.get_operation();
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
        let (sink, finished) = Sink::client(progress, requests, Default::default());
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
        let (pipeline, reply) = request.ask_with(|reply| reply.map(drop));
        let operation = pipeline.get_operation();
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
    let driving = drive(operation, reply, cancel, finished, fail, false);
    async move {
        driving.await;
        forget.forget().await;
    }
}

/// Об'єкт операції в Opsbox (PT-6.27): дія над нею — на ньому, а не номером.
#[derive(Clone)]
pub struct OpHandle(operation::Client);

impl OpHandle {
    /// Підсумок скінченої операції застосовано: Opsbox його забуває.
    pub fn forget(&self) -> crate::Reply<()> {
        self.0.forget_request().ask(crate::host::fire("forget"))
    }
}

/// Що запустити в Opsbox (Copy, Move, Delete) разом із підписом і планом
/// (bigjob entities EN-10.2).
pub enum OpStart {
    Copy { sources: Vec<VfsPath>, target: VfsPath, mode: Mode, masks: Masks, options: Options },
    /// `trash` — у кошик хоста, а не назовсім (B-213, DR-521).
    Delete { targets: Vec<VfsPath>, trash: bool },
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
    /// Доставлені вікну рядки переліку кінця — за всіма підключеннями.
    failed_seen: FailedSeen,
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
            failed_seen: Default::default(),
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

    /// Kill (Ctl-x j, Abort) — лише прапорець (TS-1.5): є з'єднання —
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
    pub fn forget(&self) -> crate::Reply<()> {
        self.0.forgotten.set(true);
        self.0.session.keep_forgetting(self);
        let operation = self.0.operation.borrow().clone();
        match operation {
            Some(operation) => self.forget_on(operation),
            None => crate::Reply::ready(()),
        }
    }

    /// `forget` на об'єкті `operation`: прийнятий — сесія дзеркала більше
    /// не тримає.
    fn forget_on(&self, operation: operation::Client) -> crate::Reply<()> {
        let this = self.clone();
        operation.forget_request().ask(move |sent| match sent {
            Ok(_) => this.0.session.forgot(&this),
            Err(err) => log::warn!("forget: {err}"),
        })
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
        let (operation, attached) = operations.attach_found(id, self.0.cancel.clone(), self.0.progress.clone(), self.0.requests.clone(), self.0.failed_seen.clone());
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
        let (sink, finished) = Sink::client(mirror.0.progress.clone(), mirror.0.requests.clone(), mirror.0.failed_seen.clone());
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
                let (pipeline, id) = request.ask_with(|reply| Ok(reply?.get()?.get_id()));
                (pipeline.get_operation(), Box::pin(id))
            }
            OpStart::Delete { targets, trash } => {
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
                    params.set_trash(trash);
                    convert::write_key(params.init_key(), key);
                }
                let (pipeline, id) = request.ask_with(|reply| Ok(reply?.get()?.get_id()));
                (pipeline.get_operation(), Box::pin(id))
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
        seen: FailedSeen,
        on_id: impl FnOnce(u64) + 'static,
    ) -> impl std::future::Future<Output = (Driven, OpHandle)> + 'static {
        let (progress_fail, requests_fail) = (progress.clone(), requests.clone());
        let (sink, finished) = Sink::client(progress, requests, seen);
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
    pub fn follow(&self, id: u64, cancel: Cancel, progress: Progresses, requests: Requests, seen: FailedSeen) -> impl std::future::Future<Output = (Driven, OpHandle)> + 'static {
        let (progress_fail, requests_fail) = (progress.clone(), requests.clone());
        let (sink, finished) = Sink::client(progress, requests, seen);
        let found = self.found(id, sink);
        let handle = OpHandle(found.object.clone());
        async move {
            let driven = match found.reply.await {
                Ok(()) => drive(found.object, futures::future::pending(), cancel, finished, fail_operation(progress_fail, requests_fail), true).await,
                Err(mc_vfs::VfsError::NotFound) => Driven::Missing,
                // Чекати наступного повернення — лише після обриву (CE-1.2);
                // відмова Opsbox кінчає операцію з причиною.
                Err(mc_vfs::VfsError::Lost(_)) => Driven::Lost,
                Err(err) => {
                    fail_operation(progress_fail, requests_fail)(err).await;
                    Driven::Ended
                }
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
        let (pipeline, reply) = request.ask_with(|reply| {
            let reply = reply.map_err(crate::call_error)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |_| Ok(()))
        });
        crate::Found { object: pipeline.get_operation(), reply }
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
        self.attach_found(id, cancel, progress, requests, Default::default()).1
    }

    /// `attach` з об'єктом операції — одразу, конвеєром (PT-2.29): на ньому
    /// дзеркало шле `forget`.
    fn attach_found(&self, id: u64, cancel: Cancel, progress: Progresses, requests: Requests, seen: FailedSeen) -> (operation::Client, impl std::future::Future<Output = ()> + 'static + use<>) {
        let (progress_fail, requests_fail) = (progress.clone(), requests.clone());
        let (sink, finished) = Sink::client(progress, requests, seen);
        let found = self.found(id, sink);
        let object = found.object.clone();
        let attached = async move {
            match found.reply.await {
                Ok(()) => {
                    drive(found.object, futures::future::pending(), cancel, finished, fail_operation(progress_fail, requests_fail), true).await;
                }
                // Opsbox операції не знає (перезапускався, підсумок уже
                // забуто): як скінчилась — невідомо, тож кінець не вигадується
                // успіхом, а з однією помилкою й причиною (R-620).
                Err(mc_vfs::VfsError::NotFound) => {
                    progress_fail.deliver(Progress::Failed { path: Default::default(), error: OPERATION_UNKNOWN.into() });
                    progress_fail.deliver(Progress::Finished { errors: 1, aborted: false, skipped: false });
                }
                // Збій зв'язку: дзеркало підключить наступна переприв'язка
                // (codeReview261012 R-04).
                Err(mc_vfs::VfsError::Lost(_)) => {}
                // Відмова Opsbox — не обрив (CE-1.2): операція кінчається з
                // причиною, а не чекає повернення, якого не буде.
                Err(err) => fail_operation(progress_fail, requests_fail)(err).await,
            }
        };
        (object, attached)
    }
}

/// Виклик операції впав (старий Opsbox не знає методу, обрив): помилка —
/// питанням вікна прогресу, далі операція закінчується з помилкою. Повтор
/// тут нічого не повторив би, тож кнопки — Skip і Abort (R-134).
fn fail_operation(progress: Progresses, requests: Requests) -> Fail {
    Box::new(move |err| {
        Box::pin(async move {
            let (reply, answer) = futures::channel::oneshot::channel();
            let ask = Request::Query { kind: mc_fileops::QueryKind::Failed, text: err.to_string(), reply };
            requests.deliver(OpAsk::Ask { request: LOCAL_ASK, ask });
            // Вікна вже нема — операція однаково закінчується з помилкою.
            let aborted = answer.await.is_ok_and(|answer| answer == 1);
            progress.deliver(Progress::Finished { errors: 1, aborted, skipped: false });
        })
    })
}

/// Причина кінця операції, якої Opsbox уже не знає.
const OPERATION_UNKNOWN: &str = "The operation is no longer known to Opsbox: how it ended is unknown";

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
        let (pipeline, reply) = request.ask_with(|reply| reply.map(drop));
        let operation = pipeline.get_operation();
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
        let (pipeline, reply) = request.ask_with(|reply| reply.map(drop));
        let operation = pipeline.get_operation();
        let failed = outcome.clone();
        let fail: Fail = Box::new(move |err| {
            Box::pin(async move {
                failed.borrow_mut().get_or_insert(mc_fileops::Compared::Failed(err));
                progress.deliver(Progress::Finished { errors: 0, aborted: false, skipped: false });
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
        self.progress.deliver(Progress::Finished { errors: 0, aborted, skipped: false });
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
fn drive(
    operation: operation::Client,
    reply: impl std::future::Future<Output = Result<(), capnp::Error>> + 'static,
    cancel: Cancel,
    finished: futures::channel::oneshot::Receiver<()>,
    fail: Fail,
    mirrored: bool,
) -> impl std::future::Future<Output = Driven> + 'static {
    let (tx, changes) = futures::channel::mpsc::unbounded();
    cancel.set_notify(tx);
    // Стан кнопок — з `cancel` на кожному підключенні (PT-6.3, TS-1.5):
    // Kill, Skip і Suspend, натиснуті без з'єднання, сповіщення не мали
    // (codeReview261012 R-06). Призупинення шлеться завжди: виклик
    // ідемпотентний, а в підхопленої операції прапорець — стан Opsbox.
    // Запити — у виклику, по черзі на тому самому об'єкті.
    let suspended = cancel.is_suspended();
    let mut buttons = Vec::new();
    if cancel.is_cancelled() {
        buttons.push(op_cancel(&operation));
    } else {
        if cancel.take_skip() {
            buttons.push(op_skip(&operation));
        }
        buttons.push(op_suspend(&operation, suspended).map(drop));
    }
    let buttons = crate::Reply::all(buttons);
    drive_on(operation, reply, cancel, finished, fail, mirrored, changes, suspended, buttons)
}

/// Kill операції: відповідь нікому не потрібна.
fn op_cancel(operation: &operation::Client) -> crate::Reply<()> {
    operation.cancel_request().ask(|_| ())
}

/// Skip операції.
fn op_skip(operation: &operation::Client) -> crate::Reply<()> {
    operation.skip_request().ask(|_| ())
}

/// Suspend операції: помилка — чи з'єднання ще живе.
fn op_suspend(operation: &operation::Client, on: bool) -> crate::Reply<capnp::Result<()>> {
    let mut request = operation.suspend_request();
    request.get().set_on(on);
    request.ask(|reply| reply.map(drop))
}

/// Ведення операції після запитів стану кнопок (`drive`).
#[allow(clippy::too_many_arguments)]
async fn drive_on(
    operation: operation::Client,
    reply: impl std::future::Future<Output = Result<(), capnp::Error>>,
    cancel: Cancel,
    finished: futures::channel::oneshot::Receiver<()>,
    fail: Fail,
    mirrored: bool,
    mut changes: futures::channel::mpsc::UnboundedReceiver<()>,
    mut suspended: bool,
    buttons: crate::Reply<Vec<()>>,
) -> Driven {
    use futures::FutureExt as _;
    let mut finished = finished;
    let reply = reply.fuse();
    futures::pin_mut!(reply);
    buttons.await;
    loop {
        futures::select! {
            done = finished => {
                // Приймач відпущено без `Finished`: запуск не вдався чи
                // операцію загублено — кінця вікно інакше не дочекається.
                if done.is_err() {
                    use futures::future::FusedFuture as _;
                    let replied = if reply.is_terminated() { Ok(()) } else { reply.await };
                    let err = match replied {
                        Err(err) if mirrored && crate::is_lost(&err) => return Driven::Lost,
                        Err(err) => crate::call_error(err),
                        Ok(()) => {
                            // Приймач кинуто: чи з'єднання ще живе, каже той
                            // самий стан призупинення — він операції нічого
                            // не міняє.
                            if mirrored
                                && let Err(err) = op_suspend(&operation, suspended).await
                                && crate::is_lost(&err)
                            {
                                return Driven::Lost;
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
                    if mirrored && crate::is_lost(&err) {
                        return Driven::Lost;
                    }
                    fail(crate::call_error(err)).await;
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
                    op_cancel(&operation).await;
                    continue;
                }
                if cancel.take_skip() {
                    op_skip(&operation).await;
                }
                if cancel.is_suspended() != suspended {
                    suspended = cancel.is_suspended();
                    let _ = op_suspend(&operation, suspended).await;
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
    /// Доставлені в канал рядки переліку — за всіма підключеннями.
    seen: FailedSeen,
    /// Рядки переліку, що прийшли цьому приймачеві.
    failed_here: std::cell::Cell<usize>,
}

impl Sink {
    fn client(progress: Progresses, requests: Requests, seen: FailedSeen) -> (operation_sink::Client, futures::channel::oneshot::Receiver<()>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        let sink = Sink {
            seen,
            failed_here: std::cell::Cell::new(0),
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
        if matches!(event, Progress::Failed { .. }) {
            use std::sync::atomic::Ordering;
            let nth = self.failed_here.get() + 1;
            self.failed_here.set(nth);
            if nth <= self.seen.load(Ordering::SeqCst) {
                return Ok(());
            }
            self.seen.store(nth, Ordering::SeqCst);
        }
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
