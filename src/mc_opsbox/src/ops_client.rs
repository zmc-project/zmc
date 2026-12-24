//! `ops://` у таборі (doc/SPEC-zmc.md §30 розділ 14): бекенд
//! провайдера `mc_vfs::ops`. На кожен хост — одне з'єднання табору: системний
//! `ssh` табору, установка Opsbox там, його прокинутий сокет і службова сесія
//! без валізи й shells (P-14.2, P-14.3). Об'єкти Cap'n Proto живуть в
//! окремому потоці з'єднання; виклики провайдера приходять туди задачами.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::LocalBoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use mc_session::Host;
use mc_vfs::ops::BoxFut;
use mc_vfs::ssh::{Questions, Ssh};
use mc_vfs::{DirEntry, Meta, Server, VfsError, VfsPath, VfsResult, WriteMode};

/// Скільки з'єднання живе без роботи (P-14.5).
const IDLE: Duration = Duration::from_secs(5 * 60);
/// Скільки байтів за раз іде в `ByteSink` хоста.
const PIECE: usize = 64 * 1024;
/// Найдовша пауза між спробами підключитись наново, поки дзеркала чекають.
const RECONNECT_PAUSE: Duration = Duration::from_secs(30);
/// Як часто задача операції табору без з'єднання дивиться на Abort.
const CANCEL_LOOK: Duration = Duration::from_millis(250);

type Job = Box<dyn FnOnce(Host) -> LocalBoxFuture<'static, ()> + Send>;

#[derive(Clone)]
struct Client {
    jobs: futures::channel::mpsc::UnboundedSender<Job>,
    alive: Arc<AtomicBool>,
    /// Задачі, що йдуть з'єднанням (операція, стеження): поки вони є,
    /// Free VFSs now з'єднання не рве (TS-9.1).
    busy: Arc<AtomicUsize>,
    /// Ключ машини хоста з рукостискання (EN-7.1).
    machine: Option<String>,
}

/// Бекенд `ops://` табору.
#[derive(Clone, Default)]
pub struct Backend {
    clients: Arc<Mutex<HashMap<Server, Client>>>,
    /// Службові сесії, чиє з'єднання обірвалось: нове з'єднання бере ту
    /// саму сесію, а не лишає її на хості сиротою.
    sessions: Arc<Mutex<HashMap<Server, u64>>>,
    /// Потоки з'єднань, що ще не закрили своєї сесії.
    threads: Arc<Mutex<Vec<Arc<AtomicBool>>>>,
    /// Дзеркала операцій і стеження на хостах (PT-6.4, PT-6.7): живуть поза
    /// з'єднанням і на поверненні службової сесії підключаються наново.
    mirrors: Registry,
    /// Відкриття з'єднання — по одному на хост: виклик, що прийшов під час
    /// відкриття, бере те саме з'єднання, а не відкриває друге. Замок
    /// тримає потік з'єднання, доки не покладе клієнта в `clients` (AO-2.2).
    opening: Arc<Mutex<HashMap<Server, Arc<smol::lock::Mutex<()>>>>>,
    /// Хости, до яких іде повторне підключення.
    reconnecting: Arc<Mutex<HashSet<Server>>>,
    /// Табір виходить: повторних підключень нема.
    closing: Arc<AtomicBool>,
}

type Registry = Arc<Mutex<HashMap<Server, Mirrors>>>;

/// Дзеркала одного хоста.
#[derive(Default)]
struct Mirrors {
    ops: Vec<Arc<HostOp>>,
    watches: Vec<Arc<HostWatch>>,
}

/// Операція табору, доручена хосту (PT-6.4): дзеркало з ключем запиту, що
/// переживає з'єднання з хостом, як дзеркало операції в Pult.
struct HostOp {
    key: mc_session::RequestKey,
    /// Що запустити; забирає перший запуск.
    start: Mutex<Option<mc_session::OpStart>>,
    /// Номер операції на хості; `None` — відповіді на запуск ще не було.
    id: Mutex<Option<u64>>,
    /// Запит запуску пішов на хост.
    dispatched: AtomicBool,
    /// Дзеркало підключене до операції хоста на живому з'єднанні.
    attached: AtomicBool,
    /// Операцію табору закінчено без з'єднання (людина скасувала її): хід і
    /// питання хоста нікому не йдуть, дзеркало лише доносить скасування.
    orphan: AtomicBool,
    /// Рядки переліку, уже доставлені операції табору, — за всіма
    /// підключеннями дзеркала (R-102).
    failed_seen: mc_session::FailedSeen,
    cancel: mc_fileops::Cancel,
    progress: Progresses,
    requests: Requests,
    /// Звістки задачі операції табору (`Backend::mirrored`).
    events: futures::channel::mpsc::UnboundedSender<OpEvent>,
}

enum OpEvent {
    Attached,
    Lost,
    Ended,
}

impl HostOp {
    fn id(&self) -> Option<u64> {
        self.id.lock().ok().and_then(|id| *id)
    }

    fn set_id(&self, id: u64) {
        if let Ok(mut slot) = self.id.lock() {
            *slot = Some(id);
        }
    }

    /// Канали ходу й питань: операції табору, поки вона йде; скінченої — у
    /// нікуди.
    fn channels(&self) -> (Progresses, Requests) {
        if self.orphan.load(Ordering::SeqCst) {
            (futures::channel::mpsc::unbounded().0, futures::channel::mpsc::unbounded().0)
        } else {
            (self.progress.clone(), self.requests.clone())
        }
    }
}

/// Підключення дзеркала операції: кинуте без кінця (обрив, з'єднання
/// закрито) — дзеркало чекає наступного з'єднання.
struct OpAttachment {
    op: Arc<HostOp>,
    ended: bool,
}

impl Drop for OpAttachment {
    fn drop(&mut self) {
        self.op.attached.store(false, Ordering::SeqCst);
        if !self.ended {
            let _ = self.op.events.unbounded_send(OpEvent::Lost);
        }
    }
}

/// Каталог хоста, відкритий для каталогу табору (PT-6.7, PT-6.20): живе,
/// доки його тримає `Dir` табору (`HostWatchGuard`), а не з'єднання.
struct HostWatch {
    path: VfsPath,
    /// «Cd follows links» відкриття.
    follow: bool,
    /// Перше відкриття ще чекає прочитаного: лістинг табору — з нього.
    first: Mutex<Option<futures::channel::oneshot::Sender<VfsResult<mc_session::Listing>>>>,
    changed: futures::channel::mpsc::UnboundedSender<mc_session::DirChange>,
    /// Стеження стоїть на живому з'єднанні.
    attached: AtomicBool,
    stop: Mutex<WatchStop>,
}

/// Чи стеження ще потрібне і як зупинити його поточне підключення.
#[derive(Default)]
struct WatchStop {
    stopped: bool,
    current: Option<futures::channel::oneshot::Sender<()>>,
}

impl HostWatch {
    /// Прочитане першим відкриттям — каталогу табору; далі нікому.
    fn answer(&self, listing: VfsResult<mc_session::Listing>) {
        if let Some(first) = self.first.lock().ok().and_then(|mut first| first.take()) {
            let _ = first.send(listing);
        }
    }
}

/// Підключення стеження: кинуте — стеження чекає наступного з'єднання.
struct WatchAttachment(Arc<HostWatch>);

impl Drop for WatchAttachment {
    fn drop(&mut self) {
        self.0.attached.store(false, Ordering::SeqCst);
    }
}

/// Стеження на хості `ops://`, поки живе: відпущене — стеженню кінець і на
/// хості.
pub struct HostWatchGuard {
    server: Server,
    watch: Arc<HostWatch>,
    mirrors: Registry,
}

impl Drop for HostWatchGuard {
    fn drop(&mut self) {
        if let Ok(mut stop) = self.watch.stop.lock() {
            stop.stopped = true;
            stop.current.take();
        }
        forget_watch(&self.mirrors, &self.server, &self.watch);
    }
}

fn forget_op(mirrors: &Registry, server: &Server, op: &Arc<HostOp>) {
    if let Ok(mut mirrors) = mirrors.lock()
        && let Some(of) = mirrors.get_mut(server)
    {
        of.ops.retain(|other| !Arc::ptr_eq(other, op));
    }
}

/// Перше відкриття не дійшло до хоста: каталог табору — з помилкою, а
/// стеження — геть (без каталогу табору його нікому тримати).
fn lost_first(mirrors: &Registry, server: &Server, watch: &Arc<HostWatch>) {
    forget_watch(mirrors, server, watch);
    watch.answer(Err(VfsError::Lost(format!("{}: the connection was lost", server.label()))));
}

fn forget_watch(mirrors: &Registry, server: &Server, watch: &Arc<HostWatch>) {
    if let Ok(mut mirrors) = mirrors.lock()
        && let Some(of) = mirrors.get_mut(server)
    {
        of.watches.retain(|other| !Arc::ptr_eq(other, watch));
    }
}

/// Дзеркала хоста: операції й стеження.
fn mirrors_of(mirrors: &Registry, server: &Server) -> (Vec<Arc<HostOp>>, Vec<Arc<HostWatch>>) {
    mirrors.lock().ok().and_then(|mirrors| mirrors.get(server).map(|of| (of.ops.clone(), of.watches.clone()))).unwrap_or_default()
}

static BACKEND: std::sync::OnceLock<Backend> = std::sync::OnceLock::new();

/// Бекенд табору: провайдерові `mc_vfs::ops` і операціям на хості.
pub fn backend() -> &'static Backend {
    BACKEND.get_or_init(Backend::default)
}

/// Табір виходить: службові сесії на хостах закриваються, а не чекають там
/// добу (P-4.7). Чекати — недовго: хост може бути недосяжним.
pub fn shutdown() {
    let Some(backend) = BACKEND.get() else {
        return;
    };
    backend.closing.store(true, Ordering::SeqCst);
    // Без відправників черги задач потік з'єднання закриває сесію й виходить.
    if let Ok(mut clients) = backend.clients.lock() {
        clients.clear();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let running = backend.threads.lock().map(|threads| threads.iter().any(|done| !done.load(Ordering::Relaxed))).unwrap_or(false);
        if !running {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Хост, що виконує операцію над усіма шляхами, і шляхи на ньому
/// (`mc_vfs::executor`, bigjob entities EN-3.5): місця одного хоста `ops://`,
/// разом з архівами, що там лежать.
pub fn same_host(paths: &[&VfsPath]) -> Option<(Server, Vec<VfsPath>)> {
    match mc_vfs::executor(paths) {
        mc_vfs::Executor::Host(server, local) => Some((server, local)),
        mc_vfs::Executor::Here => None,
    }
}

type Progresses = futures::channel::mpsc::UnboundedSender<mc_fileops::Progress>;
type Requests = futures::channel::mpsc::UnboundedSender<mc_fileops::Request>;

/// Операція на хості, чиї питання — питання операції цієї сесії: запит
/// рушія хоста йде в канал своєї операції, а та дає йому свій номер
/// (SPEC transitions TS-1.6). `closed` хоста тут не потрібен: своє питання
/// закриває своя операція — кінцем чи скасуванням, що доходить і до хоста.
async fn bridged<F: std::future::Future>(requests: Requests, start: impl FnOnce(futures::channel::mpsc::UnboundedSender<mc_session::OpAsk>) -> F) -> F::Output {
    use futures::StreamExt as _;
    let (asks, mut asked) = futures::channel::mpsc::unbounded();
    let working = start(asks);
    let bridge = async move {
        while let Some(ask) = asked.next().await {
            if let mc_session::OpAsk::Ask { ask, .. } = ask {
                let _ = requests.unbounded_send(ask);
            }
        }
    };
    futures::pin_mut!(working, bridge);
    match futures::future::select(working, bridge).await {
        futures::future::Either::Left((output, _)) => output,
        futures::future::Either::Right((_, working)) => working.await,
    }
}

/// Питання «Error» вікну операції табору про невдале підключення
/// (PT-6.6): тим самим діалогом, що й решта помилок операції, і Retry
/// справді пробує знову (R-134). Відповідь закрито — Abort.
async fn ask_connect(requests: &Requests, text: String) -> mc_fileops::OnError {
    let (reply, answer) = futures::channel::oneshot::channel();
    let _ = requests.unbounded_send(mc_fileops::Request::Error { text, reply });
    answer.await.unwrap_or(mc_fileops::OnError::Abort)
}

/// Кінець операції табору з причиною, яку повтор не виправить (операції
/// вже нема, PT-6.4): питання Skip чи Abort, після відповіді — кінець з
/// однією помилкою. Retry тут не пропонується: повторювати нічого (R-134).
async fn end_with_reason(requests: &Requests, progress: &Progresses, text: String) {
    let (reply, answer) = futures::channel::oneshot::channel();
    let _ = requests.unbounded_send(mc_fileops::Request::Query { kind: mc_fileops::QueryKind::Failed, text, reply });
    let aborted = answer.await.is_ok_and(|answer| answer == 1);
    let _ = progress.unbounded_send(mc_fileops::Progress::Finished { errors: 1, aborted, skipped: false });
}

/// Причина невдалого підключення для людини (PT-6.6), як у панелі.
fn connect_text(server: &Server, err: &VfsError) -> String {
    format!("Cannot connect to {}: {err}", server.label())
}

impl Backend {
    /// Копіювання чи переміщення в межах одного хоста — робить Opsbox того
    /// хоста, дані не виходять за хост (P-14.4).
    #[allow(clippy::too_many_arguments)]
    pub async fn copy(
        &self,
        server: &Server,
        sources: Vec<VfsPath>,
        target: VfsPath,
        mode: mc_fileops::Mode,
        masks: mc_fileops::Masks,
        options: mc_fileops::Options,
        cancel: mc_fileops::Cancel,
        progress: Progresses,
        requests: Requests,
    ) {
        self.mirrored(server, mc_session::OpStart::Copy { sources, target, mode, masks, options }, cancel, progress, requests).await;
    }

    /// Видалення на хості — там само, і в кошик того хоста.
    pub async fn delete(&self, server: &Server, targets: Vec<VfsPath>, trash: bool, cancel: mc_fileops::Cancel, progress: Progresses, requests: Requests) {
        self.mirrored(server, mc_session::OpStart::Delete { targets, trash }, cancel, progress, requests).await;
    }

    /// Операція табору на хості — дзеркалом (PT-6.4): запуск із ключем;
    /// обрив операцію табору не кінчає — вона чекає нового з'єднання, на
    /// якому звірка службової сесії підключає її знову. Підключитись не
    /// вдалось — причина питанням (PT-6.6). Abort без з'єднання закінчує
    /// операцію табору одразу, а скасування доносить на хост дзеркало, щойно
    /// з'єднання буде.
    async fn mirrored(&self, server: &Server, start: mc_session::OpStart, cancel: mc_fileops::Cancel, progress: Progresses, requests: Requests) {
        let (events, mut heard) = futures::channel::mpsc::unbounded();
        let op = Arc::new(HostOp {
            key: mc_session::next_key(),
            start: Mutex::new(Some(start)),
            id: Mutex::new(None),
            dispatched: AtomicBool::new(false),
            attached: AtomicBool::new(false),
            orphan: AtomicBool::new(false),
            failed_seen: Default::default(),
            cancel: cancel.clone(),
            progress: progress.clone(),
            requests: requests.clone(),
            events,
        });
        if let Ok(mut mirrors) = self.mirrors.lock() {
            mirrors.entry(server.clone()).or_default().ops.push(op.clone());
        }
        // Підключення чекається разом зі скасуванням, тим самим тактом, що й
        // цикл нижче (TS-1.5, PT-2.20): Abort до підключення закінчує
        // операцію без питання про операцію, якої вже нема (R-177).
        let client = loop {
            let connecting = futures::FutureExt::fuse(self.connected(server));
            futures::pin_mut!(connecting);
            let connected = loop {
                let look = futures::FutureExt::fuse(smol::Timer::after(CANCEL_LOOK));
                futures::pin_mut!(look);
                futures::select! {
                    connected = connecting => break Some(connected),
                    _ = look => {
                        if cancel.is_cancelled() {
                            break None;
                        }
                    }
                }
            };
            match connected {
                Some(Ok(client)) => break client,
                Some(Err(err)) if !cancel.is_cancelled() => {
                    // Поки питання висить, дзеркала в реєстрі нема: звірка
                    // іншого з'єднання не запустить його повз відповідь.
                    forget_op(&self.mirrors, server, &op);
                    let answer = ask_connect(&requests, connect_text(server, &err)).await;
                    if answer == mc_fileops::OnError::Retry && !cancel.is_cancelled() {
                        if let Ok(mut mirrors) = self.mirrors.lock() {
                            mirrors.entry(server.clone()).or_default().ops.push(op.clone());
                        }
                        continue;
                    }
                    let aborted = answer == mc_fileops::OnError::Abort || cancel.is_cancelled();
                    let _ = progress.unbounded_send(mc_fileops::Progress::Finished { errors: 1, aborted, skipped: false });
                    return;
                }
                _ => {
                    forget_op(&self.mirrors, server, &op);
                    let _ = progress.unbounded_send(mc_fileops::Progress::Finished { errors: 0, aborted: true, skipped: false });
                    return;
                }
            }
        };
        let (job_op, mirrors, job_server) = (op.clone(), self.mirrors.clone(), server.clone());
        let job: Job = Box::new(move |host| Box::pin(run_op(host, job_op, mirrors, job_server)));
        if client.jobs.unbounded_send(job).is_err() {
            // З'єднання щойно скінчилось: запуск — на наступному.
            self.reconnect(server);
        }
        let mut attached = false;
        loop {
            let look = futures::FutureExt::fuse(smol::Timer::after(CANCEL_LOOK));
            futures::pin_mut!(look);
            futures::select! {
                event = heard.next() => match event {
                    Some(OpEvent::Attached) => attached = true,
                    Some(OpEvent::Lost) => {
                        attached = false;
                        self.reconnect(server);
                    }
                    Some(OpEvent::Ended) | None => return,
                },
                _ = look => {
                    // Abort без з'єднання (PT-2.20): вікно закривається
                    // одразу, дзеркало лишається, щоб донести скасування.
                    if !attached && cancel.is_cancelled() && !op.orphan.swap(true, Ordering::SeqCst) {
                        let _ = progress.unbounded_send(mc_fileops::Progress::Finished { errors: 0, aborted: true, skipped: false });
                        return;
                    }
                }
            }
        }
    }

    /// Порівняння вмісту двох каталогів хоста — там само (OP-8.1): мережею
    /// йдуть лише хід і імена різних пар.
    pub async fn compare(
        &self,
        server: &Server,
        left: VfsPath,
        right: VfsPath,
        items: Vec<(std::ffi::OsString, u64)>,
        cancel: mc_fileops::Cancel,
        progress: Progresses,
    ) -> mc_fileops::Compared {
        let compared = self
            .call(server, move |host| {
                Box::pin(async move { Ok(host.operations().compare(&left, &right, &items, cancel, progress).await) })
            })
            .await;
        compared.unwrap_or_else(mc_fileops::Compared::Failed)
    }

    /// Відкрити каталог хоста для каталогу табору (P-14.3, PT-6.7, PT-6.20):
    /// `Panel.open` хоста і конвеєром `watch` на його `Dir` — хост ставить
    /// стеження до читання; прочитане — в повернений приймач, зміни — у
    /// `changed`, доки живе повернений `HostWatchGuard`. Повернене майбутнє
    /// відкриває (крутити на потоці RPC). Стеження переживає з'єднання: на
    /// поверненні службової сесії каталог відкривається знову, і в `changed`
    /// іде одне `Changed`. Каталог, якого не відкрити (нема з'єднання, сесію
    /// хоста закрито, каталогу нема), — `Gone`, а перше відкриття — ще й
    /// помилкою в приймач. З'єднання, за яким стежать, не закривається за
    /// простоєм (P-14.5).
    #[allow(clippy::type_complexity)]
    pub fn open_dir(
        &self,
        server: &Server,
        path: VfsPath,
        follow: bool,
        changed: futures::channel::mpsc::UnboundedSender<mc_session::DirChange>,
    ) -> (HostWatchGuard, BoxFut<()>, futures::channel::oneshot::Receiver<VfsResult<mc_session::Listing>>) {
        let (first, listing) = futures::channel::oneshot::channel();
        let watch = Arc::new(HostWatch { path, follow, first: Mutex::new(Some(first)), changed, attached: AtomicBool::new(false), stop: Mutex::default() });
        if let Ok(mut mirrors) = self.mirrors.lock() {
            mirrors.entry(server.clone()).or_default().watches.push(watch.clone());
        }
        let guard = HostWatchGuard { server: server.clone(), watch: watch.clone(), mirrors: self.mirrors.clone() };
        let (this, server, first_watch) = (self.clone(), server.clone(), watch.clone());
        let placing = Box::pin(async move {
            let client = match this.connected(&server).await {
                Ok(client) => client,
                // Сервер просить пароль чи довіри до ключа — питання людині,
                // як для будь-якого місця на ньому.
                Err(err) => {
                    forget_watch(&this.mirrors, &server, &watch);
                    watch.answer(Err(err));
                    let _ = watch.changed.unbounded_send(mc_session::DirChange::Gone);
                    return Ok(());
                }
            };
            let (mirrors, job_server) = (this.mirrors.clone(), server.clone());
            let job: Job = Box::new(move |host| Box::pin(attach_watch(host, watch, false, mirrors, job_server)));
            if let Err(refused) = client.jobs.unbounded_send(job) {
                // З'єднання щойно скінчилось: перше відкриття не чекає
                // нового, каталог табору каже причину сам.
                drop(refused);
                lost_first(&this.mirrors, &server, &first_watch);
                this.reconnect(&server);
            }
            Ok(())
        });
        (guard, placing, listing)
    }

    /// Пошук файлів на хості (P-14.3): знахідки — у `found` зі шляхами хоста.
    pub fn find(&self, server: &Server, query: mc_find::Query, cancel: mc_fileops::Cancel, found: futures::channel::mpsc::UnboundedSender<mc_find::Found>) -> BoxFut<()> {
        self.call(server, move |host| {
            Box::pin(async move {
                host.operations().find(&query, cancel, found).await;
                Ok(())
            })
        })
    }

    /// Файл переглядача на хості (PT-6.24): `ViewFile` хоста, відкритий
    /// один раз, живе задачею в потоці з'єднання, а табір шле йому виклики.
    /// Сторінки, далекі переходи й пошук рахує хост на своєму файлі —
    /// мережею йде лише знайдене. Відповідь — файл і його перша сторінка.
    pub fn view(&self, server: &Server, path: VfsPath) -> BoxFut<(HostView, crate::view::Probe)> {
        let (opened_tx, opened) = futures::channel::oneshot::channel::<VfsResult<crate::view::Probe>>();
        let (commands, received) = futures::channel::mpsc::unbounded::<ViewCommand>();
        // `ViewFile` хоста — об'єкт протоколу й не покидає свого потоку.
        let job = self.call(server, move |host| {
            Box::pin(async move {
                let mc_session::Found { object: file, reply } = host.viewer().open(&path);
                match reply.await {
                    Ok(probe) => {
                        let _ = opened_tx.send(Ok(host_probe(probe)));
                    }
                    Err(err) => {
                        let _ = opened_tx.send(Err(err));
                        return Ok(());
                    }
                }
                // Виклики незалежні (PT-2.3): кожен — окремо, кинутий у
                // таборі кидає й запит на хості.
                received.for_each_concurrent(None, |command| command.serve(&file)).await;
                Ok(())
            })
        });
        Box::pin(async move {
            match futures::future::select(job, opened).await {
                futures::future::Either::Right((Ok(Ok(probe)), job)) => Ok((HostView { commands, _job: job }, probe)),
                futures::future::Either::Right((Ok(Err(err)), _)) => Err(err),
                futures::future::Either::Right((Err(_), _)) => Err(gone()),
                futures::future::Either::Left((done, _)) => Err(done.err().unwrap_or_else(gone)),
            }
        })
    }

}

/// Чим табір дістається до Opsbox хоста.
enum Channel {
    /// Системний `ssh` табору: установка, запуск, прокинутий сокет.
    Ssh(Ssh),
    /// Тестовий канал (`ZMC_TEST_OPS_LOCAL`, PT-10.1): Opsbox «хоста» —
    /// цей самий бінарник на цій машині з власними каталогами в цьому
    /// каталозі, без `ssh` і установки.
    Local(PathBuf),
}

/// Змінна оточення тестового каналу `ops://` (PT-10.1): каталог, у якому
/// живе Opsbox «хоста». Поза тестами її нема.
const LOCAL_TEST: &str = "ZMC_TEST_OPS_LOCAL";

/// З'єднання з Opsbox «хоста» тестового каналу. Файл `cut` у його каталозі —
/// обрив: з'єднання, що є, кінчається, а файл зникає.
async fn local_host(root: &Path, resume: Option<u64>) -> Result<(mc_session::Connection, mc_session::Driver), String> {
    use mc_session::socket;
    let exe = mc_paths::install::exe().ok_or("cannot find the zmc-opsbox binary")?;
    let out = smol::process::Command::new(exe)
        .arg("ensure")
        .env("ZMC_TMPDIR", root.join("run"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env_remove(LOCAL_TEST)
        .output()
        .await
        .map_err(|err| err.to_string())?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let socket::Knock::Same(stream) = socket::knock(Path::new(&path), socket::LOCAL_KNOCK).await else {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    };
    let (connection, driver) = socket::connection(socket::enter(stream, resume).await.map_err(|err| err.to_string())?);
    let cut = root.join("cut");
    let driver = async move {
        let broken = async {
            while std::fs::remove_file(&cut).is_err() {
                smol::Timer::after(Duration::from_millis(20)).await;
            }
        };
        futures::future::select(driver, std::pin::pin!(broken)).await;
    };
    Ok((connection, Box::pin(driver)))
}

/// Номер «вікна» служби (S-5.3, SC-4.3): свій на процес Opsbox, щоб сесія
/// на тому хості знала, хто її тримає; той самий — у ключах її запитів
/// (PT-2.13).
fn window() -> u64 {
    mc_session::window_number()
}

fn gone() -> VfsError {
    VfsError::Lost("the connection to the host process has ended".into())
}

impl Backend {
    /// Хости `ops://` з живим з'єднанням (Active VFS, TS-9.1).
    pub fn connected_servers(&self) -> Vec<Server> {
        self.clients.lock().map(|clients| clients.iter().filter(|(_, client)| client.alive.load(Ordering::Relaxed)).map(|(server, _)| server.clone()).collect()).unwrap_or_default()
    }

    /// Free VFSs now (TS-9.1, PT-6.22): з'єднання, крім утриманих живими
    /// об'єктами сесій (`mc_vfs::hold`) і зайнятих (операція чи стеження
    /// йде), — геть: без відправника черги задач потік з'єднання закриває
    /// службову сесію й виходить.
    pub fn disconnect_unheld(&self) {
        let keep: Vec<Server> = mc_vfs::held()
            .into_iter()
            .filter_map(|path| match path {
                VfsPath::Ops { server, .. } => Some(server),
                _ => None,
            })
            .collect();
        if let Ok(mut clients) = self.clients.lock() {
            clients.retain(|server, client| keep.contains(server) || client.busy.load(Ordering::SeqCst) > 0);
        }
    }

    fn client(&self, server: &Server) -> Option<Client> {
        let mut clients = self.clients.lock().ok()?;
        match clients.get(server) {
            Some(client) if client.alive.load(Ordering::Relaxed) => Some(client.clone()),
            Some(_) => {
                clients.remove(server);
                None
            }
            None => None,
        }
    }

    /// Черга відкриття з'єднання з хостом `server`: замок, який відкриття
    /// передає потоку з'єднання.
    async fn turn(&self, server: &Server) -> Turn {
        let gate = self.opening.lock().map(|mut opening| opening.entry(server.clone()).or_default().clone()).unwrap_or_default();
        gate.lock_arc().await
    }

    /// З'єднання з хостом: наявне чи нове без питань (ключем); відкривається
    /// по одному на хост.
    async fn connected(&self, server: &Server) -> VfsResult<Client> {
        if let Some(client) = self.client(server) {
            return Ok(client);
        }
        let turn = self.turn(server).await;
        if let Some(client) = self.client(server) {
            return Ok(client);
        }
        self.open(server.clone(), &mc_vfs::ssh::nobody(), turn).await
    }

    /// Дзеркала хоста чекають з'єднання (обрив): підключатися наново, доки
    /// воно їм потрібне (PT-6.4, PT-6.7). Мережа не відповіла — ще раз після
    /// паузи; хост просить людину (пароль, ключ) — стеженням кінець, а
    /// операції чекають, доки людина не підключиться сама чи не скасує їх.
    fn reconnect(&self, server: &Server) {
        if self.closing.load(Ordering::SeqCst) {
            return;
        }
        if !self.reconnecting.lock().is_ok_and(|mut reconnecting| reconnecting.insert(server.clone())) {
            return;
        }
        let (this, target) = (self.clone(), server.clone());
        let spawned = std::thread::Builder::new()
            .name(format!("ops reconnect {}", server.label()))
            .spawn(move || smol::block_on(this.reconnecting_to(target)));
        if spawned.is_err()
            && let Ok(mut reconnecting) = self.reconnecting.lock()
        {
            reconnecting.remove(server);
        }
    }

    async fn reconnecting_to(self, server: Server) {
        let mut pause = Duration::from_secs(1);
        // Хост хоче людину (пароль, ключ): повтор без неї — лише ще одна
        // невдала спроба в журналі sshd (PT-6.4, CE-4.7, R-63).
        let mut wants_human = false;
        while self.needs_link(&server) {
            match self.connected(&server).await {
                Ok(_) => break,
                Err(VfsError::ConnectAsks) => {
                    self.watches_gone(&server);
                    wants_human = true;
                    break;
                }
                Err(_) => {}
            }
            smol::Timer::after(pause).await;
            pause = (pause * 2).min(RECONNECT_PAUSE);
        }
        if let Ok(mut reconnecting) = self.reconnecting.lock() {
            reconnecting.remove(&server);
        }
        // З'єднання могло обірватись знову, поки прапорець ще стояв. Хост,
        // що хоче людину, — ні: операції чекають, доки людина підключиться
        // сама чи скасує їх; наново почне наступний обрив чи нове дзеркало.
        if !wants_human && self.needs_link(&server) {
            self.reconnect(&server);
        }
    }

    /// Дзеркала хоста чекають з'єднання, а його нема: операція, що йде, чи
    /// стеження, не підключені до хоста.
    fn needs_link(&self, server: &Server) -> bool {
        if self.closing.load(Ordering::SeqCst) || self.client(server).is_some() {
            return false;
        }
        let (ops, watches) = mirrors_of(&self.mirrors, server);
        ops.iter().any(|op| !op.orphan.load(Ordering::SeqCst) && !op.attached.load(Ordering::SeqCst)) || watches.iter().any(|watch| !watch.attached.load(Ordering::SeqCst))
    }

    /// Стеження хоста, що чекають з'єднання, — кінець (PT-6.7): панель
    /// перечитається й спитає людину сама.
    fn watches_gone(&self, server: &Server) {
        let (_, watches) = mirrors_of(&self.mirrors, server);
        for watch in watches.iter().filter(|watch| !watch.attached.load(Ordering::SeqCst)) {
            forget_watch(&self.mirrors, server, watch);
            watch.answer(Err(VfsError::ConnectAsks));
            let _ = watch.changed.unbounded_send(mc_session::DirChange::Gone);
        }
    }

    /// З'єднання з хостом: `ssh`, установка, сокет Opsbox, службова сесія.
    ///
    /// Після `ssh` відкриття — дія потоку з'єднання, а не викликача (AO-2.1,
    /// AO-2.2): потік бере службову сесію, сам кладе готового клієнта в
    /// `clients` і лише тоді відпускає чергу хоста (`turn`) і віддає
    /// готовність. Кинутий викликач (Abort, заміна запиту) нічого не рве —
    /// з'єднання дістається наступним викликам (R-07).
    async fn open(&self, server: Server, questions: &Questions, turn: Turn) -> VfsResult<Client> {
        let channel = match std::env::var_os(LOCAL_TEST) {
            Some(root) => Channel::Local(PathBuf::from(root)),
            None => {
                let ssh = Ssh::to(&server);
                ssh.open(questions).await?;
                Channel::Ssh(ssh)
            }
        };
        let (ready_tx, ready) = futures::channel::oneshot::channel::<Result<Client, String>>();
        let (jobs, received) = futures::channel::mpsc::unbounded::<Job>();
        let alive = Arc::new(AtomicBool::new(true));
        let busy = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        if let Ok(mut threads) = self.threads.lock() {
            threads.retain(|done| !done.load(Ordering::Relaxed));
            threads.push(done.clone());
        }
        // Номер забирає з'єднання, коли спробує його взяти: з'єднання, що не
        // дійшло до сесії, лишає його наступному.
        let resume = self.sessions.lock().ok().and_then(|sessions| sessions.get(&server).copied());
        let client = Client { jobs, alive: alive.clone(), busy: busy.clone(), machine: None };
        let opening = Opening { client, clients: self.clients.clone(), _turn: turn };
        let service = Service { alive, busy, done, resume, sessions: self.sessions.clone(), mirrors: self.mirrors.clone(), server: server.clone() };
        std::thread::Builder::new()
            .name(format!("ops {}", server.label()))
            .spawn(move || connection(channel, received, ready_tx, opening, service))
            .map_err(|err| VfsError::Connect(err.to_string()))?;
        match ready.await {
            Ok(Ok(client)) => Ok(client),
            Ok(Err(message)) => Err(VfsError::Connect(message)),
            Err(_) => Err(VfsError::Connect("the host process did not start".into())),
        }
    }

    /// Виклик на хості: з'єднання — наявне чи нове без питань (ключем);
    /// потрібні питання — помилка `ConnectAsks`, і Pult спитає людину (I-21.15a).
    fn call<T: Send + 'static>(
        &self,
        server: &Server,
        job: impl FnOnce(Host) -> LocalBoxFuture<'static, VfsResult<T>> + Send + 'static,
    ) -> BoxFut<T> {
        let (this, server) = (self.clone(), server.clone());
        Box::pin(async move {
            let client = this.connected(&server).await?;
            let (mut reply, answer) = futures::channel::oneshot::channel();
            // Виклик кинули (Abort у переглядачі, Pult зник) — задача в
            // потоці з'єднання теж кидається, а з нею й запит на хості:
            // capnp-rpc шле туди `Finish`, і хост кидає свою роботу.
            let job: Job = Box::new(move |host| {
                Box::pin(async move {
                    let work = job(host).fuse();
                    futures::pin_mut!(work);
                    let result = futures::select! {
                        result = work => Some(result),
                        _ = reply.cancellation().fuse() => None,
                    };
                    if let Some(result) = result {
                        let _ = reply.send(result);
                    }
                })
            });
            client.jobs.unbounded_send(job).map_err(|_| gone())?;
            answer.await.map_err(|_| gone())?
        })
    }
}

/// Черга відкриття хоста, взята викликачем і передана потоку з'єднання.
type Turn = smol::lock::MutexGuardArc<()>;

/// Відкриття, яке веде потік з'єднання (AO-2.2): клієнт, якого він покладе в
/// `clients`, і черга хоста — її відпускає лише покладений клієнт чи кінець
/// невдалого відкриття.
struct Opening {
    client: Client,
    clients: Arc<Mutex<HashMap<Server, Client>>>,
    _turn: Turn,
}

impl Opening {
    /// Службова сесія взята: клієнт — у `clients`, черга хоста вільна.
    /// Відправник задач тепер тримає лише реєстр (і викликачі), тож прибраний
    /// звідти клієнт закриває з'єднання, як і раніше.
    fn install(self, server: &Server, machine: String) -> Client {
        let client = Client { machine: Some(machine).filter(|id| !id.is_empty()), ..self.client };
        if let Ok(mut clients) = self.clients.lock() {
            clients.insert(server.clone(), client.clone());
        }
        client
    }
}

/// Службова сесія потоку з'єднання: чи живе з'єднання, чи закрито сесію,
/// яку сесію взяти знову і куди записати свою після обриву.
struct Service {
    alive: Arc<AtomicBool>,
    busy: Arc<AtomicUsize>,
    done: Arc<AtomicBool>,
    resume: Option<u64>,
    sessions: Arc<Mutex<HashMap<Server, u64>>>,
    mirrors: Registry,
    server: Server,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        self.done.store(true, Ordering::Relaxed);
    }
}

/// Потік з'єднання: Opsbox на хості, службова сесія, задачі провайдера.
fn connection(
    channel: Channel,
    mut jobs: futures::channel::mpsc::UnboundedReceiver<Job>,
    ready: futures::channel::oneshot::Sender<Result<Client, String>>,
    opening: Opening,
    service: Service,
) {
    let executor = Rc::new(smol::LocalExecutor::new());
    let runner = executor.clone();
    let server = service.server.clone();
    let broken = smol::block_on(runner.run(async move {
        let connected = match channel {
            Channel::Ssh(ssh) => mc_session::remote::connect(&ssh, service.resume, &|_| {}).await,
            Channel::Local(root) => local_host(&root, service.resume).await,
        };
        let (connection, driver) = match connected {
            Ok(connected) => connected,
            Err(err) => {
                let _ = ready.send(Err(err));
                return false;
            }
        };
        let mut driver = executor.spawn(driver).fuse();
        let camp = match mc_session::CampLink::hello(connection, "").await {
            Ok(camp) => camp,
            Err(err) => {
                let _ = ready.send(Err(err.to_string()));
                return false;
            }
        };
        // Сесія, покинута обривом, — та сама; її нема (Opsbox хоста
        // перезапускався, сесію закрито) — нова, а дзеркала старої дістають
        // кінець з причиною (SC-3.1, PT-6.4).
        let mut taken = None;
        let mut resumed = None;
        if let Some(id) = service.resume {
            match camp.take(mc_session::Take::Resume(id), window()).await {
                Ok(again) => {
                    taken = Some(again);
                    resumed = Some(Ok(()));
                }
                // Зв'язок обірвався посеред узяття — номер лишається
                // наступному з'єднанню.
                Err(mc_session::TakeError::Connect(err)) => {
                    let _ = ready.send(Err(err.to_string()));
                    return false;
                }
                Err(err) => resumed = Some(Err(err.to_string())),
            }
            if let Ok(mut sessions) = service.sessions.lock() {
                sessions.remove(&service.server);
            }
        }
        let taken = match taken {
            Some(taken) => taken,
            None => match camp.take(mc_session::Take::New, window()).await {
                Ok(taken) => taken,
                Err(err) => {
                    let _ = ready.send(Err(err.to_string()));
                    return false;
                }
            },
        };
        let taken_id = taken.id;
        let id = Some(taken_id);
        let host = taken.host;
        let busy = service.busy.clone();
        // Задачі з'єднання — з лічбою зайнятості; виконавця не тримають, щоб
        // кінець з'єднання їх кинув.
        let spawn: Spawn = {
            let (executor, busy) = (Rc::downgrade(&executor), busy.clone());
            Rc::new(move |work| {
                let Some(executor) = executor.upgrade() else { return };
                busy.fetch_add(1, Ordering::SeqCst);
                let busy = busy.clone();
                executor
                    .spawn(async move {
                        work.await;
                        busy.fetch_sub(1, Ordering::SeqCst);
                    })
                    .detach();
            })
        };
        spawn(Box::pin(reconcile(host.clone(), resumed, service.mirrors.clone(), service.server.clone(), spawn.clone())));
        // Клієнта кладе сам потік: викликач, якого вже кинули, готовності не
        // дочекається, а з'єднання й сесія лишаються наступним (R-07).
        let client = opening.install(&service.server, camp.info().machine_id.clone());
        let _ = ready.send(Ok(client));
        let mut last = Instant::now();
        let mut broken = false;
        loop {
            let tick = futures::FutureExt::fuse(smol::Timer::after(Duration::from_secs(30)));
            futures::pin_mut!(tick);
            futures::select! {
                job = jobs.next() => match job {
                    Some(job) => {
                        last = Instant::now();
                        spawn(job(host.clone()));
                    }
                    None => break,
                },
                _ = driver => {
                    broken = true;
                    break;
                }
                _ = tick => {
                    // Простій рахується від кінця роботи (P-14.5): поки
                    // задача йде (стеження панелі — довга) чи операція
                    // табору тримає службову сесію, хоч її дзеркало ще не
                    // підключене (PT-6.5), робота триває зараз.
                    if busy.load(Ordering::SeqCst) != 0 || !mirrors_of(&service.mirrors, &service.server).0.is_empty() {
                        last = Instant::now();
                    } else if last.elapsed() > IDLE {
                        break;
                    }
                }
            }
        }
        service.alive.store(false, Ordering::Relaxed);
        if broken {
            // Обрив: сесія лишилась на хості — наступне з'єднання візьме її.
            if let (Some(id), Ok(mut sessions)) = (id, service.sessions.lock()) {
                sessions.insert(service.server.clone(), id);
            }
            return true;
        }
        // Свою сесію закриває метод самої сесії: метод табору сесію, яку
        // тримає це ж з'єднання, не закриває (SC-4.5), і вона лишилась би на
        // хості покинутою на добу (R-39).
        let close = host.close();
        let timeout = smol::Timer::after(Duration::from_millis(1500));
        futures::select! {
            _ = close.fuse() => {}
            _ = futures::FutureExt::fuse(timeout) => {}
        }
        false
    }));
    // Задачі з'єднання кидаються разом із виконавцем: дзеркала знають, що
    // відключені, — і лише тоді їм потрібне нове з'єднання.
    drop(runner);
    if broken {
        backend().reconnect(&server);
    }
}

type Spawn = Rc<dyn Fn(LocalBoxFuture<'static, ()>)>;

/// Звірка дзеркал хоста на новому з'єднанні (PT-6.4, PT-6.7). `resumed` —
/// чи взято службову сесію, покинуту обривом: `None` — сесія свіжа.
/// Незапущені операції запускаються на будь-якій сесії. На взятій знову —
/// операції, запущені раніше, підключаються за номером чи знаходяться за
/// ключем у `Session.state`, а стеження стають знову з одним `Changed`. Сесії
/// нема — операціям кінець з причиною, стеженням `Gone`.
async fn reconcile(host: Host, resumed: Option<Result<(), String>>, mirrors: Registry, server: Server, spawn: Spawn) {
    let (ops, watches) = mirrors_of(&mirrors, &server);
    let ops: Vec<_> = ops.into_iter().filter(|op| !op.attached.load(Ordering::SeqCst)).collect();
    let watches: Vec<_> = watches.into_iter().filter(|watch| !watch.attached.load(Ordering::SeqCst)).collect();
    let run = |op: Arc<HostOp>| spawn(Box::pin(run_op(host.clone(), op, mirrors.clone(), server.clone())));
    let (started, fresh): (Vec<_>, Vec<_>) = ops.into_iter().partition(|op| op.dispatched.load(Ordering::SeqCst));
    for op in fresh {
        run(op);
    }
    match resumed {
        None => {
            for watch in watches {
                spawn(Box::pin(attach_watch(host.clone(), watch, false, mirrors.clone(), server.clone())));
            }
        }
        Some(Err(reason)) => {
            let reason = format!("{}: {reason}", server.label());
            for op in started {
                spawn(Box::pin(give_up(op, mirrors.clone(), server.clone(), reason.clone())));
            }
            for watch in watches {
                forget_watch(&mirrors, &server, &watch);
                watch.answer(Err(VfsError::Lost(reason.clone())));
                let _ = watch.changed.unbounded_send(mc_session::DirChange::Gone);
            }
        }
        Some(Ok(())) => {
            for watch in watches {
                spawn(Box::pin(attach_watch(host.clone(), watch, true, mirrors.clone(), server.clone())));
            }
            if started.is_empty() {
                return;
            }
            // Обрив знову — дзеркала дочекаються наступного з'єднання.
            let Ok(state) = host.session_state().await else { return };
            for op in started {
                let found = match op.id() {
                    Some(id) => state.operations.iter().any(|known| known.id == id).then_some(id),
                    None => state.operations.iter().find(|known| known.key == op.key).map(|known| known.id),
                };
                match found {
                    Some(id) => {
                        op.set_id(id);
                        run(op);
                    }
                    None => {
                        let text = if op.id().is_some() { OPERATION_GONE } else { mc_session::OPERATION_NOT_REACHED };
                        spawn(Box::pin(give_up(op, mirrors.clone(), server.clone(), text.to_string())));
                    }
                }
            }
        }
    }
}

/// Операції дзеркала вже нема в службовій сесії хоста.
const OPERATION_GONE: &str = "the operation is no longer in the host process";

/// Дзеркало `op` — на з'єднанні `host`: перший раз — запуск із ключем, далі
/// — підключення за номером. Скінчилась — підсумок забуто на хості, дзеркало
/// знято; обрив — дзеркало чекає наступного з'єднання (PT-6.4).
async fn run_op(host: Host, op: Arc<HostOp>, mirrors: Registry, server: Server) {
    if op.attached.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut attachment = OpAttachment { op: op.clone(), ended: false };
    let _ = op.events.unbounded_send(OpEvent::Attached);
    let (progress, requests) = op.channels();
    let driven = if !op.dispatched.swap(true, Ordering::SeqCst) {
        let Some(start) = op.start.lock().ok().and_then(|mut start| start.take()) else { return };
        let got = op.clone();
        bridged(requests, |asks| host.operations().start_keyed(start, op.key, op.cancel.clone(), progress, asks, op.failed_seen.clone(), move |id| got.set_id(id))).await
    } else if let Some(id) = op.id() {
        bridged(requests, |asks| host.operations().follow(id, op.cancel.clone(), progress, asks, op.failed_seen.clone())).await
    } else {
        // Запуск пішов, а номера нема: операцію знайде звірка за ключем.
        return;
    };
    let (driven, operation) = driven;
    match driven {
        mc_session::Driven::Lost => {}
        mc_session::Driven::Ended => {
            attachment.ended = true;
            drop(attachment);
            forget_op(&mirrors, &server, &op);
            // Підсумок — на об'єкті операції хоста (PT-6.27).
            operation.forget().await;
            let _ = op.events.unbounded_send(OpEvent::Ended);
        }
        mc_session::Driven::Missing => {
            attachment.ended = true;
            drop(attachment);
            give_up(op, mirrors, server, OPERATION_GONE.to_string()).await;
        }
    }
}

/// Дзеркалу кінець з причиною (PT-6.4): питання «Error» вікну операції
/// табору, після відповіді — кінець з помилкою.
async fn give_up(op: Arc<HostOp>, mirrors: Registry, server: Server, text: String) {
    forget_op(&mirrors, &server, &op);
    // Кінець операції табору — один: хто перший позначив її закінченою
    // (тут чи Abort без з'єднання в `mirrored`), той і шле (R-501).
    if !op.orphan.swap(true, Ordering::SeqCst) {
        end_with_reason(&op.requests, &op.progress, text).await;
    }
    let _ = op.events.unbounded_send(OpEvent::Ended);
}

/// Каталог `watch` — відкритий на з'єднанні `host` зі стеженням (`Panel.open`
/// і конвеєром `watch`, PT-6.7), доки його не відпустили, хост не сказав
/// `Gone` чи з'єднання не скінчилось. `again` — каталог відкривається знову
/// після обриву: зміни за час обриву невідомі, тож спершу одне `Changed`.
async fn attach_watch(host: Host, watch: Arc<HostWatch>, again: bool, mirrors: Registry, server: Server) {
    if watch.attached.swap(true, Ordering::SeqCst) {
        return;
    }
    let _attachment = WatchAttachment(watch.clone());
    let (stop, stopped) = futures::channel::oneshot::channel::<()>();
    {
        let Ok(mut state) = watch.stop.lock() else { return };
        if state.stopped {
            return;
        }
        state.current = Some(stop);
    }
    if again {
        let _ = watch.changed.unbounded_send(mc_session::DirChange::Changed);
    }
    let mc_session::Found { object: dir, reply } = host.panel().open(&watch.path, watch.follow);
    let (_watching, mut changes) = dir.watch();
    let opened = reply.await;
    let failed = opened.is_err();
    watch.answer(opened);
    // Каталог не відкрився (його нема, сесію хоста закрито): стеженню кінець.
    if failed {
        forget_watch(&mirrors, &server, &watch);
        let _ = watch.changed.unbounded_send(mc_session::DirChange::Gone);
        return;
    }
    let mut stopped = stopped.fuse();
    loop {
        futures::select! {
            change = changes.next() => match change {
                Some(mc_session::DirChange::Changed) => {
                    let _ = watch.changed.unbounded_send(mc_session::DirChange::Changed);
                }
                Some(mc_session::DirChange::Gone) => {
                    forget_watch(&mirrors, &server, &watch);
                    let _ = watch.changed.unbounded_send(mc_session::DirChange::Gone);
                    return;
                }
                None => return,
            },
            _ = stopped => return,
        }
    }
}

impl mc_vfs::ops::Backend for Backend {
    fn connect(&self, server: &Server, questions: Questions) -> BoxFut<()> {
        let (this, server) = (self.clone(), server.clone());
        Box::pin(async move {
            // Живе з'єднання — те саме: нове закрило б службову сесію з
            // операціями й стеженнями, що в ній ідуть.
            let turn = this.turn(&server).await;
            if this.client(&server).is_some() {
                return Ok(());
            }
            this.open(server, &questions, turn).await.map(|_| ())
        })
    }

    fn read_dir(&self, server: &Server, path: &VfsPath) -> BoxFut<Vec<DirEntry>> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.panel().read_dir(&path, true).map(|listing| listing.map(|listing| listing.entries))))
    }

    fn metadata(&self, server: &Server, path: &VfsPath, follow: bool) -> BoxFut<Meta> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.files().metadata(&path, follow)))
    }

    fn read_link(&self, server: &Server, path: &VfsPath) -> BoxFut<PathBuf> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.files().read_link(&path)))
    }

    fn read_range(&self, server: &Server, path: &VfsPath, offset: u64, count: usize) -> BoxFut<Vec<u8>> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.files().read_range(&path, offset, count)))
    }

    fn is_sparse(&self, server: &Server, path: &VfsPath) -> BoxFut<bool> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.files().is_sparse(&path)))
    }

    fn open_target(&self, server: &Server, path: &VfsPath, how: WriteMode, sync: bool, sparse: bool, create_mode: Option<u32>) -> BoxFut<Box<dyn mc_vfs::ops::RemoteTarget>> {
        let path = path.clone();
        let (opened_tx, opened) = futures::channel::oneshot::channel::<VfsResult<u64>>();
        let (commands, mut received) = futures::channel::mpsc::unbounded::<Command>();
        // Запис живе задачею в потоці з'єднання: `Writer` — об'єкт протоколу
        // і не покидає свого потоку; ціль шле йому команди.
        let job = self.call(server, move |host| {
            Box::pin(async move {
                // Запис, перший шматок і для одношматкового файла `end` — одним
                // пакетом (PT-6.18): приймач — конвеєром, відповіді запису не
                // чекаємо; далі шматки йдуть після неї, тож відмовлений запис
                // коштує мережі не більше одного шматка. Resume чекає
                // відповіді заради місця.
                let mc_session::Found { object: writer, reply } = host.files().write(&path, how, sync, sparse, create_mode);
                let start = match how {
                    WriteMode::Resume => match reply.await {
                        Ok(offset) => {
                            let _ = opened_tx.send(Ok(offset));
                            None
                        }
                        Err(err) => {
                            let _ = opened_tx.send(Err(err));
                            return Ok(());
                        }
                    },
                    _ => {
                        let _ = opened_tx.send(Ok(0));
                        Some(reply)
                    }
                };
                let mut first = start.is_some();
                let mut early = Early { start, refused: None, chunks: Vec::new() };
                while let Some(command) = received.next().await {
                    match command {
                        // Перший шматок — одним викликом: до відповіді запису
                        // приймача ще нема, і кілька викликів Cap'n Proto міг
                        // би віддати хосту не по порядку (кінець — з лічбою
                        // байтів, `ByteSink.end`).
                        Command::Write(chunk, reply) if first => {
                            first = false;
                            // Шматки — по 64 КіБ і тут (P-5.3, R-237): до
                            // відповіді запису йде лише перший, а решта першого
                            // шматка насоса — після неї.
                            let (head, rest) = chunk.split_at(chunk.len().min(PIECE));
                            early.chunks.push(writer.write(head).boxed_local());
                            if rest.is_empty() {
                                let _ = reply.send(Ok(()));
                            } else {
                                let mut sent = early.settle().await;
                                for piece in rest.chunks(PIECE) {
                                    if sent.is_err() {
                                        break;
                                    }
                                    sent = writer.write(piece).await;
                                }
                                let _ = reply.send(sent);
                            }
                        }
                        Command::Write(chunk, reply) => {
                            let mut sent = early.settle().await;
                            for piece in chunk.chunks(PIECE) {
                                if sent.is_err() {
                                    break;
                                }
                                sent = writer.write(piece).await;
                            }
                            let _ = reply.send(sent);
                        }
                        Command::Finish(attributes, reply) => {
                            let end = writer.finish(&attributes);
                            let refused = early.refusal().await;
                            let _ = reply.send(refused.unwrap_or(end.await));
                            break;
                        }
                        Command::Abort(reply) => {
                            let end = writer.abort();
                            let refused = early.refusal().await;
                            let _ = reply.send(refused.unwrap_or(end.await));
                            break;
                        }
                    }
                }
                Ok(())
            })
        });
        Box::pin(async move {
            match futures::future::select(job, opened).await {
                futures::future::Either::Right((Ok(Ok(offset)), job)) => Ok(Box::new(HostTarget { offset, commands, job }) as Box<dyn mc_vfs::ops::RemoteTarget>),
                futures::future::Either::Right((Ok(Err(err)), _)) => Err(err),
                futures::future::Either::Right((Err(_), _)) => Err(gone()),
                futures::future::Either::Left((done, _)) => Err(done.err().unwrap_or_else(gone)),
            }
        })
    }

    fn create_dir(&self, server: &Server, path: &VfsPath) -> BoxFut<()> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.files().create_dir(&path, false).reply.map(|made| made.map(drop))))
    }

    fn remove_file(&self, server: &Server, path: &VfsPath) -> BoxFut<()> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.files().remove(&path)))
    }

    fn remove_dir(&self, server: &Server, path: &VfsPath) -> BoxFut<()> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.files().remove(&path)))
    }

    fn rename(&self, server: &Server, from: &VfsPath, to: &VfsPath) -> BoxFut<()> {
        let (from, to) = (from.clone(), to.clone());
        self.call(server, move |host| Box::pin(host.files().rename(&from, &to)))
    }

    fn symlink(&self, server: &Server, target: &str, link: &VfsPath) -> BoxFut<()> {
        let (target, link) = (PathBuf::from(target), link.clone());
        self.call(server, move |host| Box::pin(host.files().symlink(&target, &link).reply.map(|made| made.map(drop))))
    }

    fn hard_link(&self, server: &Server, from: &VfsPath, to: &VfsPath) -> BoxFut<()> {
        let (from, to) = (from.clone(), to.clone());
        self.call(server, move |host| Box::pin(host.files().hard_link(&from, &to).reply.map(|made| made.map(drop))))
    }

    fn undo_append(&self, server: &Server, path: &VfsPath, anchor: mc_vfs::Anchor) -> BoxFut<()> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.files().undo_append(&path, anchor)))
    }

    fn set_attributes(&self, server: &Server, path: &VfsPath, attributes: mc_vfs::Attributes) -> BoxFut<Vec<mc_vfs::AttributeFailure>> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.files().set_attributes(&path, &attributes).map(|set| set.map(|(_, failures)| failures))))
    }

    fn mknod(&self, server: &Server, path: &VfsPath, mode: u32, rdev: u64) -> BoxFut<()> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(host.files().mknod(&path, mode, rdev).reply.map(|made| made.map(drop))))
    }

    fn statfs(&self, server: &Server, path: &VfsPath) -> mc_vfs::ops::FreeFut {
        let path = path.clone();
        let call = self.call(server, move |host| Box::pin(host.files().statfs(&path)));
        Box::pin(async move { call.await.ok() })
    }

    fn tree_size(&self, server: &Server, path: &VfsPath) -> BoxFut<(u64, usize)> {
        // Файл хоста: підрахунок на хості, без обходу мережею (P-14.3), тим
        // самим правилом, що локально й на SFTP (HR-2.1, R-79). Архів, що там
        // лежить, ім'я не в UTF-8 (у команду shell не лягає, R-94) чи хост
        // без `find -printf` — обхід каталог за каталогом (TS-8.1).
        let command = match path {
            VfsPath::Local(local) => local.to_str().map(|local| mc_vfs::sftp::tree_size_command(&mc_vfs::sftp::shell_quote(local))),
            _ => None,
        };
        let root = path.clone();
        self.call(server, move |host| {
            Box::pin(async move {
                if let Some(command) = command
                    && let Ok((out, _, _)) = host.launch().capture(&command, Path::new("/")).await
                    && let Some(size) = mc_vfs::sftp::parse_tree_size(&out)
                {
                    return Ok(size);
                }
                let (mut bytes, mut count) = (0u64, 0usize);
                let mut dirs = vec![root];
                while let Some(dir) = dirs.pop() {
                    // Нечитаний підкаталог пропускається, як локально.
                    let Ok(listing) = host.panel().read_dir(&dir, true).await else { continue };
                    for entry in listing.entries {
                        if entry.meta.is_dir() {
                            dirs.push(dir.join(&entry.name));
                        } else {
                            bytes += entry.meta.size;
                            count += 1;
                        }
                    }
                }
                Ok((bytes, count))
            })
        })
    }

    fn writable(&self, server: &Server, path: &VfsPath) -> BoxFut<mc_vfs::Writable> {
        let path = path.clone();
        self.call(server, move |host| Box::pin(async move { Ok(host.files().writable(&path).await) }))
    }

    fn owner_tables(&self, server: &Server) -> BoxFut<mc_vfs::ops::OwnerTables> {
        self.call(server, move |host| Box::pin(host.files().owner_tables(&VfsPath::Local("/".into()))))
    }

    fn machine_id(&self, server: &Server) -> BoxFut<Option<String>> {
        let (this, server) = (self.clone(), server.clone());
        Box::pin(async move {
            let client = this.connected(&server).await?;
            Ok(client.machine)
        })
    }

    fn canonicalize(&self, server: &Server, path: &VfsPath) -> BoxFut<String> {
        let path = path.clone();
        self.call(server, move |host| {
            Box::pin(async move {
                match host.files().canonicalize(&path).await? {
                    VfsPath::Local(real) => Ok(real.to_string_lossy().into_owned()),
                    other => Ok(other.display()),
                }
            })
        })
    }
}

/// Відповідь запису й перший шматок, послані до неї (PT-6.18).
struct Early {
    start: Option<mc_session::Reply<VfsResult<u64>>>,
    /// Хост відмовив у записі: причина з відповіді.
    refused: Option<VfsError>,
    chunks: Vec<LocalBoxFuture<'static, VfsResult<()>>>,
}

impl Early {
    /// Дочекатися відповіді запису й шматків до неї: перша помилка.
    async fn settle(&mut self) -> VfsResult<()> {
        if let Some(start) = self.start.take()
            && let Err(err) = start.await
        {
            self.refused = Some(err);
        }
        let mut sent = Ok(());
        for chunk in self.chunks.drain(..) {
            let done = chunk.await;
            if sent.is_ok() {
                sent = done;
            }
        }
        match &self.refused {
            Some(err) => Err(err.clone()),
            None => sent,
        }
    }

    /// Запис, якому хост відмовив (PT-6.16): звіт «ціль не відкривалась» з
    /// причиною з відповіді запису. Шматок, посланий у відмовлений приймач,
    /// ламає потік, і кінець на ньому приходить уже помилкою потоку.
    async fn refusal(&mut self) -> Option<VfsResult<mc_vfs::Written>> {
        let _ = self.settle().await;
        let error = self.refused.clone()?;
        Some(Ok(mc_vfs::Written { touched: false, written: 0, appended: None, error: Some(error), attributes: Vec::new() }))
    }
}

/// Команда цілі на хості — задачі запису в потоці з'єднання.
enum Command {
    Write(Vec<u8>, futures::channel::oneshot::Sender<VfsResult<()>>),
    Finish(mc_vfs::Attributes, futures::channel::oneshot::Sender<VfsResult<mc_vfs::Written>>),
    Abort(futures::channel::oneshot::Sender<VfsResult<mc_vfs::Written>>),
}

/// Ціль на хості (`Files.write`): хост пише її потоком тією самою функцією
/// запису місця, що й локальні маршрути, перевіряє право сам і звітує, чи
/// ціль відкривалась (OP-1.6).
struct HostTarget {
    offset: u64,
    commands: futures::channel::mpsc::UnboundedSender<Command>,
    /// Виклик, що несе задачу запису: поки він живий, задача в потоці
    /// з'єднання не кидається.
    job: BoxFut<()>,
}

impl HostTarget {
    fn ask<T: Send + 'static>(&self, command: impl FnOnce(futures::channel::oneshot::Sender<VfsResult<T>>) -> Command) -> BoxFut<T> {
        let (reply, answer) = futures::channel::oneshot::channel();
        let sent = self.commands.unbounded_send(command(reply)).is_ok();
        Box::pin(async move {
            if !sent {
                return Err(gone());
            }
            answer.await.map_err(|_| gone())?
        })
    }

    fn close(self, command: impl FnOnce(futures::channel::oneshot::Sender<VfsResult<mc_vfs::Written>>) -> Command) -> BoxFut<mc_vfs::Written> {
        let answer = self.ask(command);
        let job = self.job;
        Box::pin(async move {
            let written = answer.await;
            let _ = job.await;
            written
        })
    }
}

impl mc_vfs::ops::RemoteTarget for HostTarget {
    fn offset(&self) -> u64 {
        self.offset
    }

    fn write(&mut self, chunk: Vec<u8>) -> BoxFut<()> {
        self.ask(|reply| Command::Write(chunk, reply))
    }

    fn finish(self: Box<Self>, attributes: mc_vfs::Attributes) -> BoxFut<mc_vfs::Written> {
        (*self).close(|reply| Command::Finish(attributes, reply))
    }

    fn abort(self: Box<Self>) -> BoxFut<mc_vfs::Written> {
        (*self).close(Command::Abort)
    }
}

fn host_probe(probe: mc_session::Probe) -> crate::view::Probe {
    crate::view::Probe { size: probe.size, head: probe.head, whole: probe.whole, mtime: probe.mtime, missing: probe.missing }
}

type Reply<T> = futures::channel::oneshot::Sender<VfsResult<T>>;

/// Виклик табору на `ViewFile` хоста — задачі файла в потоці з'єднання.
enum ViewCommand {
    Read(u64, u64, Reply<Vec<u8>>),
    LineOffset(u64, Reply<u64>),
    LineOf(u64, Reply<u64>),
    Search(String, mc_textfile::search::SearchOptions, u64, u64, String, Reply<Option<std::ops::Range<u64>>>),
    Probe(Reply<crate::view::Probe>),
    Lines(Reply<u64>),
    Window(u64, u32, Reply<mc_session::FileWindow>),
    Markdown(mc_markdown::At, u32, u32, u64, Reply<mc_markdown::Answer>),
}

/// Відповідь на виклик — коли вона є; табір кинув виклик — запит на хості
/// теж кидається (capnp-rpc шле `Finish`).
async fn answer<T>(mut reply: Reply<T>, work: impl std::future::Future<Output = VfsResult<T>>) {
    let work = work.fuse();
    futures::pin_mut!(work);
    futures::select! {
        result = work => {
            let _ = reply.send(result);
        }
        _ = reply.cancellation().fuse() => {}
    }
}

impl ViewCommand {
    fn serve(self, file: &mc_session::ViewFile) -> LocalBoxFuture<'static, ()> {
        match self {
            ViewCommand::Read(offset, count, reply) => answer(reply, file.read(offset, count)).boxed_local(),
            ViewCommand::LineOffset(line, reply) => answer(reply, file.line_offset(line)).boxed_local(),
            ViewCommand::LineOf(offset, reply) => answer(reply, file.line_of(offset)).boxed_local(),
            ViewCommand::Search(pattern, options, from, to, codepage, reply) => answer(reply, file.search(&pattern, &options, from, to, &codepage)).boxed_local(),
            ViewCommand::Lines(reply) => answer(reply, file.lines()).boxed_local(),
            ViewCommand::Window(pos, after, reply) => answer(reply, file.window(pos, after)).boxed_local(),
            ViewCommand::Markdown(at, before, after, known, reply) => answer(reply, file.markdown(&at, before, after, known, false)).boxed_local(),
            ViewCommand::Probe(reply) => {
                let probe = file.probe();
                answer(reply, async move { probe.await.map(host_probe) }).boxed_local()
            }
        }
    }
}

/// Файл переглядача на хості `ops://` (PT-6.24): `ViewFile` хоста, відкритий
/// один раз. Кинутий — задача файла кидається, і хост закриває файл. З'єднання
/// з хостом обірвалось — кожен виклик відповідає `Lost`, і переглядач
/// знаходить файл наново.
pub struct HostView {
    commands: futures::channel::mpsc::UnboundedSender<ViewCommand>,
    /// Виклик, що несе задачу файла: поки він живий, задача в потоці
    /// з'єднання не кидається.
    _job: BoxFut<()>,
}

impl HostView {
    fn ask<T: Send + 'static>(&self, command: impl FnOnce(Reply<T>) -> ViewCommand) -> BoxFut<T> {
        let (reply, answer) = futures::channel::oneshot::channel();
        let sent = self.commands.unbounded_send(command(reply)).is_ok();
        Box::pin(async move {
            if !sent {
                return Err(gone());
            }
            answer.await.map_err(|_| gone())?
        })
    }

    pub fn read(&self, offset: u64, count: u64) -> BoxFut<Vec<u8>> {
        self.ask(|reply| ViewCommand::Read(offset, count, reply))
    }

    pub fn line_offset(&self, line: u64) -> BoxFut<u64> {
        self.ask(|reply| ViewCommand::LineOffset(line, reply))
    }

    pub fn line_of(&self, offset: u64) -> BoxFut<u64> {
        self.ask(|reply| ViewCommand::LineOf(offset, reply))
    }

    pub fn search(&self, pattern: String, options: mc_textfile::search::SearchOptions, from: u64, to: u64, codepage: String) -> BoxFut<Option<std::ops::Range<u64>>> {
        self.ask(|reply| ViewCommand::Search(pattern, options, from, to, codepage, reply))
    }

    pub fn lines(&self) -> BoxFut<u64> {
        self.ask(ViewCommand::Lines)
    }

    pub fn window(&self, pos: u64, after: u32) -> BoxFut<mc_session::FileWindow> {
        self.ask(|reply| ViewCommand::Window(pos, after, reply))
    }

    pub fn markdown(&self, at: mc_markdown::At, before: u32, after: u32, known: u64) -> BoxFut<mc_markdown::Answer> {
        self.ask(|reply| ViewCommand::Markdown(at, before, after, known, reply))
    }

    pub fn probe(&self) -> BoxFut<crate::view::Probe> {
        self.ask(ViewCommand::Probe)
    }
}
