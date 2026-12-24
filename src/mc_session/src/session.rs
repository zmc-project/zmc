//! Сесія для Pult (bigjob entities EN-8): живе довше за з'єднання. Pult
//! бачить лише її: кожен метод бере поточне з'єднання в мить виклику, тож
//! замикання, що пережило обрив, не говорить із мертвим з'єднанням, а без
//! з'єднання виклик одразу дає помилку. Клієнт з'єднання (`Host`) лишається
//! для Opsbox (`ops://`) і тестів.

use crate::asked::Ask as _;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

use futures::channel::mpsc;
use futures::future::LocalBoxFuture;
use mc_vfs::VfsResult;

use crate::Deliver as _;
use crate::Host;

use crate::document::Opening;

/// Відкритий документ пункту: дзеркало репліки, стан відкриття й канал подій.
pub type OpenedDocument = (crate::document::DocMirror, crate::document::Opened, mpsc::UnboundedReceiver<crate::document::Event>);

/// Файл пункту, відкритий для перегляду: файл і відповідь `Entry.view`.
pub type ViewedFile = (crate::ViewFile, crate::document::Viewed);
use crate::run::{RunEvent, RunHandle, RunInfo, RunMirror, RunnerEvent, RunnerHandle};
use crate::shell::{ShellEvent, ShellHandle, ShellInfo, ShellMirror};

/// Запуск, що не дійшов до Opsbox (PT-4.6).
pub const RUN_NOT_REACHED: &str = "The command did not start: it did not reach the host process";

/// Операція, що не дійшла до Opsbox (PT-6.2).
pub const OPERATION_NOT_REACHED: &str = "the operation did not reach the host process";

/// Opsbox перезапускався: процесів сесії нема (PT-2.21).
pub const RESTARTED: &str = "the host process restarted";

/// Подія рівня сесії для Pult: дзеркала, яких вікно ще не знає, і
/// роботи, які треба крутити.
pub enum SessionEvent {
    /// Run, якого вікно не знає (підхоплення, Run, що з'явився за обрив):
    /// дзеркало, опис і його канал подій.
    RunAdopted(RunMirror, RunInfo, mpsc::UnboundedReceiver<RunEvent>),
    /// Shell, якого вікно не знає (підхоплення, PT-3.18): дзеркало, опис і
    /// канал подій; знімок стану вже йде в канал.
    ShellAdopted(ShellMirror, ShellInfo, mpsc::UnboundedReceiver<ShellEvent>),
    /// Операція, якої вікно не знає (підхоплення, обрив до відповіді на
    /// запуск): дзеркало, стан у сесії й канали для вікна (EN-8.3).
    OperationAdopted(crate::OpMirror, crate::OperationInfo, mpsc::UnboundedReceiver<mc_fileops::Progress>, mpsc::UnboundedReceiver<crate::OpAsk>),
    /// Майбутнє, яке крутить Pult (переказ кнопок операції на новому
    /// з'єднанні): `mc_session` виконавця не має (EN-8.2).
    Spawn(LocalBoxFuture<'static, ()>),
    /// Своя сесія переприв'язалась на новому з'єднанні (SPEC transitions
    /// TS-12.2, крок 6): вікно перечитує панелі.
    Rebound,
    /// Run, який вікно знає, змінився без вікна, поки з'єднання не було
    /// (S-2.4, shown SH-5.1, R-112): позначка `•`.
    RunChanged(u64),
}

/// Фаза сесії відносно з'єднання (SPEC transitions TS-12.1).
enum Phase {
    /// З'єднання нема.
    Unbound,
    /// Своя сесія на новому з'єднанні, переприв'язка йде: для вікна — ще без
    /// з'єднання, нутрощі переприв'язки беруть `Host` фази.
    Rebinding { host: Host, id: u64 },
    Bound { host: Host, id: u64 },
}

/// Хто крутить майбутні дзеркал: виконавець вікна, подією `Spawn`.
#[derive(Clone)]
pub(crate) struct Spawner(mpsc::UnboundedSender<SessionEvent>);

impl Spawner {
    pub(crate) fn spawn(&self, work: LocalBoxFuture<'static, ()>) {
        self.0.deliver(SessionEvent::Spawn(work));
    }
}

/// Прив'язка до з'єднання, яку дає Pult (розпакування валізи): кличеться на
/// кожному новому з'єднанні своєї сесії.
pub type Binder = Rc<dyn Fn(&Session) -> LocalBoxFuture<'static, ()>>;

/// Runner сесії: межа логу, канал подій, поточний об'єкт.
struct RunnerMirror {
    log_limit: u64,
    events: mpsc::UnboundedSender<RunnerEvent>,
    handle: RunnerHandle,
}

/// Запущений Run: дзеркало, номер, чи зберігається вивід, канал подій.
pub type RunStarted = (RunMirror, u64, bool, mpsc::UnboundedReceiver<RunEvent>);

/// Відкритий Shell: дзеркало, номер, канал подій.
pub type ShellStarted = (ShellMirror, u64, mpsc::UnboundedReceiver<ShellEvent>);

/// Запуск, що чекає (PT-2.13, PT-2.20): його виклик обірвався разом зі
/// з'єднанням; звірка списком на поверненні знаходить об'єкт за ключем
/// (PT-2.17, крок 4).
/// Запуск Run тримає свої копії, доки не знайде Run (PT-4.11): знайшовши,
/// вважає їх переданими; не знайшовши, відпускає їх чергою звільнень.
/// Запуски, що чекали й скінчились на перезапуску Opsbox (`restored`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Restarted {
    pub runs: usize,
    pub shells: usize,
}

enum Pending {
    Run { key: crate::RequestKey, events: mpsc::UnboundedSender<RunEvent>, copies: Vec<crate::CopyGuard>, reply: futures::channel::oneshot::Sender<VfsResult<(RunHandle, u64, bool)>> },
    Shell { key: crate::RequestKey, events: mpsc::UnboundedSender<ShellEvent>, reply: futures::channel::oneshot::Sender<VfsResult<(ShellHandle, u64)>> },
}

impl Pending {
    fn key(&self) -> crate::RequestKey {
        match self {
            Pending::Run { key, .. } | Pending::Shell { key, .. } => *key,
        }
    }

    /// Не дійшов (чи процесів сесії вже нема): помилка з причиною.
    fn fail(self, reason: &str) {
        let err = || mc_vfs::VfsError::Lost(reason.to_string());
        match self {
            Pending::Run { reply, .. } => {
                let _ = reply.send(Err(err()));
            }
            Pending::Shell { reply, .. } => {
                let _ = reply.send(Err(err()));
            }
        }
    }
}

/// Сесія Opsbox очима Pult.
#[derive(Clone)]
pub struct Session(Rc<Inner>);

pub(crate) struct Inner {
    /// Фаза й поточне з'єднання (TS-12.1).
    phase: RefCell<Phase>,
    /// Номер спроби з'єднання: `unbind` і кожна переприв'язка його
    /// збільшують, і продовження старої спроби нічого не роблять.
    attempt: Cell<u64>,
    /// Події рівня сесії; приймач забирає Pult один раз.
    events: mpsc::UnboundedSender<SessionEvent>,
    received: RefCell<Option<mpsc::UnboundedReceiver<SessionEvent>>>,
    runner: RefCell<Option<RunnerMirror>>,
    /// Дзеркала Runs за номером: живе, доки живе `RunView` Pult.
    runs: RefCell<BTreeMap<u64, Weak<crate::run::RunMirrorInner>>>,
    /// Дзеркала Shells за номером: живе, доки живе `ShellView` Pult (PT-3.18).
    shells: RefCell<BTreeMap<u64, Weak<crate::shell::ShellMirrorInner>>>,
    /// Запуски, що чекають переприв'язки (PT-2.20).
    pending: RefCell<Vec<Pending>>,
    /// Приймач команд сесії: канал викликів.
    commands: RefCell<Option<crate::commands::Calls>>,
    binders: RefCell<Vec<Binder>>,
    /// Підхоплена сесія: дзеркала — зі списків Opsbox, щойно Runner є.
    adopting: Cell<bool>,
    /// Дзеркала реплік документів: живе, доки живе екран Pult.
    docs: RefCell<Vec<Weak<crate::document::DocInner>>>,
    /// Дзеркала операцій: живе, доки живе операція вікна.
    ops: RefCell<Vec<Weak<crate::ops::OpInner>>>,
    /// Дзеркала, чий підсумок вікно забуло, а Opsbox `forget` ще не прийняв
    /// (PT-6.27): сесія тримає їх, доки `forget` не дійде на підключенні.
    forgetting: RefCell<Vec<crate::OpMirror>>,
    /// Факти хоста (EN-8.1): з рукостискання, середовище — від Runner.
    /// Нова сесія (переїзд) починає без них: «невідомо».
    facts: RefCell<Option<crate::HostInfo>>,
    facts_rev: Cell<u64>,
    /// Середовище Parent shell у фактах (PT-4.7): кеш лише на успіх.
    env: Cell<HostEnv>,
    /// Черга звільнень — єдиний шлях усіх звільнень (PT-5.1): звільнення
    /// лишається в ній, доки Opsbox не відповів; помилка транспорту лишає
    /// його до кроку 1 наступної переприв'язки у свою сесію (§0.4, п. 6).
    /// Нова сесія їх не бачить — це інший об'єкт.
    releases: RefCell<Vec<Queued>>,
    /// Номер останнього звільнення в черзі.
    release_seq: Cell<u64>,
    /// Копії вікна (EN-4.4): номер і ознака, що запобіжник живий.
    copies: RefCell<Vec<(u64, Weak<()>)>>,
    /// Дзеркала команд фільтрованого перегляду (EN-5).
    filters: RefCell<Vec<Weak<crate::launch::FilterInner>>>,
    /// Пункти списку, чиї ключі живі (bigjob state-owners SO-4.5): на пункт
    /// — щонайбільше один ключ.
    keys: RefCell<std::collections::HashSet<u64>>,
}

/// Чи в фактах хоста середовище Parent shell (SPEC §43.4, PT-4.7).
#[derive(Clone, Copy, PartialEq, Eq)]
enum HostEnv {
    /// Ні: у фактах середовище Opsbox з рукостискання.
    Unknown,
    /// Запит пішов.
    Asking,
    /// Так: відповідь була успішна.
    Known,
}

/// Звільнення в черзі сесії (PT-5.1).
#[derive(Clone)]
enum Release {
    /// Закрити пункт списку (`discard` — людина відмовилась від змін) і
    /// записати позицію у файлі: об'єкт пункту і спроба з'єднання, з якої
    /// він (PT-5.13); `None` — пункт узято номером.
    Entry { entry: u64, discard: bool, pos: Option<mc_textfile::FilePos>, object: Option<(crate::document::Entry, u64)> },
    /// Копію вікна відпущено (`keep` — лишити людині): об'єкт копії і
    /// спроба з'єднання, з якої він (PT-5.13).
    Copy { id: u64, keep: bool, copy: mc_proto::opsbox_capnp::copy::Client, link: u64 },
    /// Переглядач команди фільтрованого перегляду закрито: об'єкт команди
    /// і спроба з'єднання, з якої він (PT-5.13).
    Filter { id: u64, filter: crate::launch::Filter, link: u64 },
    /// Інший показ пункту (bigjob state-owners SO-1.6): дійде після
    /// переприв'язки, останнє значення — замість попереднього.
    How { entry: u64, how: crate::document::EntryHow, object: Option<(crate::document::Entry, u64)> },
}

impl Release {
    fn what(&self) -> &'static str {
        match self {
            Release::Entry { .. } => "Entry.close",
            Release::Copy { .. } => "Copy.release",
            Release::Filter { .. } => "Filter.forget",
            Release::How { .. } => "Entry.setHow",
        }
    }
}

/// Звільнення в черзі: номер — щоб відповідь прибрала саме його.
struct Queued {
    seq: u64,
    release: Release,
}

/// Майбутнє — виконавцю вікна.
fn this_spawn(session: &Session, work: LocalBoxFuture<'static, ()>) {
    session.0.events.deliver(SessionEvent::Spawn(work));
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

/// Клієнт без з'єднання: кожен виклик — помилка «not connected».
fn unbound() -> Host {
    let broken = capnp_rpc::new_broken_cap(capnp::Error::disconnected("the host process is not connected".into()));
    Host::new(capnp::capability::FromClientHook::new(broken.hook))
}

impl Session {
    pub fn new() -> Self {
        let (events, received) = mpsc::unbounded();
        Self(Rc::new(Inner {
            phase: RefCell::new(Phase::Unbound),
            attempt: Cell::new(0),
            events,
            received: RefCell::new(Some(received)),
            runner: RefCell::new(None),
            runs: RefCell::new(BTreeMap::new()),
            shells: RefCell::new(BTreeMap::new()),
            pending: RefCell::new(Vec::new()),
            commands: RefCell::new(None),
            binders: RefCell::new(Vec::new()),
            adopting: Cell::new(false),
            docs: RefCell::new(Vec::new()),
            ops: RefCell::new(Vec::new()),
            forgetting: RefCell::new(Vec::new()),
            facts: RefCell::new(None),
            facts_rev: Cell::new(0),
            env: Cell::new(HostEnv::Unknown),
            releases: RefCell::new(Vec::new()),
            release_seq: Cell::new(0),
            copies: RefCell::new(Vec::new()),
            filters: RefCell::new(Vec::new()),
            keys: RefCell::new(Default::default()),
        }))
    }

    /// Факти хоста з рукостискання з'єднання: середовище в них — Opsbox,
    /// змінні Parent shell питаються наново (`want_host_env`).
    pub fn set_host_info(&self, info: crate::HostInfo) {
        *self.0.facts.borrow_mut() = Some(info);
        self.0.facts_rev.set(self.0.facts_rev.get() + 1);
        if self.0.env.get() == HostEnv::Known {
            self.0.env.set(HostEnv::Unknown);
        }
    }

    /// Факти нового з'єднання тієї самої сесії (Resumed): Opsbox той самий
    /// процес, тож змінні Parent shell, уже відомі, лишаються, доки не
    /// прийде свіже середовище (`refresh_host_env` після `Rebound`,
    /// host-rule HR-4.1, R-34).
    pub fn set_host_info_resumed(&self, mut info: crate::HostInfo) {
        if self.0.env.get() == HostEnv::Known
            && let Some(old) = self.0.facts.borrow().as_ref()
        {
            info.env = old.env.clone();
        }
        *self.0.facts.borrow_mut() = Some(info);
        self.0.facts_rev.set(self.0.facts_rev.get() + 1);
    }

    /// Середовище Parent shell — спитати наново одразу (після повернення):
    /// до відповіді діє попереднє.
    pub fn refresh_host_env(&self) {
        if self.runner().is_none() || self.0.env.get() == HostEnv::Asking {
            return;
        }
        let asked = self.host_env();
        self.spawner().spawn(Box::pin(async move {
            let _ = asked.await;
        }));
    }

    /// Середовище хоста — змінні Parent shell (SPEC §43.4): у факти лише на
    /// успіх (PT-4.7). Помилка — як є: `NotStarted` з причиною Pult показує;
    /// до успіху в фактах середовище Opsbox, і наступна потреба `$X` питає
    /// знову (`want_host_env`).
    pub fn host_env(&self) -> crate::Reply<VfsResult<()>> {
        let Some(runner) = self.runner() else {
            return crate::Reply::ready(Err(mc_vfs::VfsError::Protocol("the session is not ready yet".into())));
        };
        let before = self.0.env.get();
        self.0.env.set(HostEnv::Asking);
        let asked = runner.environment();
        let weak = self.downgrade();
        asked.map(move |result| {
            let Some(this) = Session::upgrade(&weak) else { return result.map(drop) };
            match result {
                Ok(vars) => {
                    if let Some(info) = this.0.facts.borrow_mut().as_mut() {
                        info.env = vars;
                    }
                    this.0.facts_rev.set(this.0.facts_rev.get() + 1);
                    this.0.env.set(HostEnv::Known);
                    Ok(())
                }
                // Попереднє відоме середовище лишається відомим (R-34).
                Err(err) => {
                    this.0.env.set(if before == HostEnv::Known { HostEnv::Known } else { HostEnv::Unknown });
                    Err(err)
                }
            }
        })
    }

    /// `$X` знадобився (PT-4.7): середовища Parent shell у фактах ще нема
    /// і запит не йде — спитати знову, мовчки. Відповідь — для наступного
    /// розкриття: поточне бере те, що є.
    pub fn want_host_env(&self) {
        if self.0.env.get() != HostEnv::Unknown || self.runner().is_none() {
            return;
        }
        let asked = self.host_env();
        self.spawner().spawn(Box::pin(async move {
            let _ = asked.await;
        }));
    }

    /// Факти хоста; `None` — ще невідомо.
    pub fn host_info(&self) -> Option<crate::HostInfo> {
        self.0.facts.borrow().clone()
    }

    /// Лічильник змін фактів: Pult перебудовує з них своє подання лише
    /// після зміни.
    pub fn facts_rev(&self) -> u64 {
        self.0.facts_rev.get()
    }

    pub(crate) fn downgrade(&self) -> Weak<Inner> {
        Rc::downgrade(&self.0)
    }

    pub(crate) fn spawner(&self) -> Spawner {
        Spawner(self.0.events.clone())
    }

    pub(crate) fn upgrade(weak: &Weak<Inner>) -> Option<Self> {
        weak.upgrade().map(Self)
    }

    /// Та сама сесія (а не така сама).
    pub fn same(&self, other: &Session) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Сесія підхоплена: дзеркала її живих об'єктів будуються зі списків
    /// Opsbox (`adopt`), щойно Pult запустить Runner.
    pub fn adopt_later(&self) {
        self.0.adopting.set(true);
    }

    /// Чи треба ще будувати дзеркала зі списків; питання діє раз.
    pub fn take_adopting(&self) -> bool {
        self.0.adopting.replace(false)
    }

    /// Події рівня сесії — раз на сесію.
    pub fn events(&self) -> Option<mpsc::UnboundedReceiver<SessionEvent>> {
        self.0.received.borrow_mut().take()
    }

    /// Своя сесія на новому з'єднанні (Resumed, EN-8.3; SPEC transitions
    /// TS-12): фаза `Rebinding`, далі по порядку — черга звільнень, `held` з
    /// відповіддю, дзеркала підключаються самі, нові дзеркала, `Bound`,
    /// біндери й подія `Rebound`. Обрив чи нове повернення посеред (номер
    /// спроби змінився) — решта кроків не робиться. Синхронне тіло вікна не
    /// кличе: воно виконується всередині `update` вікна.
    pub fn rebind(&self, host: Host, id: u64) -> LocalBoxFuture<'static, ()> {
        let attempt = self.next_attempt();
        *self.0.phase.borrow_mut() = Phase::Rebinding { host, id };
        for run in self.live_runs() {
            run.connecting();
        }
        for shell in self.live_shells() {
            shell.connecting();
        }
        for doc in self.live_docs() {
            doc.connecting();
        }
        let this = self.clone();
        Box::pin(async move {
            // Крок 1 PT-2.17: черга звільнень — доки порожня. Звільнення
            // прибирає з черги лише відповідь; помилка транспорту — з'єднання
            // вже мертве, решта кроків не робиться, черга чекає наступної
            // спроби.
            loop {
                let queued = this.queued_releases();
                if queued.is_empty() {
                    break;
                }
                let sent: Vec<LocalBoxFuture<'static, bool>> = queued.into_iter().map(|(seq, release)| this.send_release(seq, release)).collect();
                let reached = futures::future::join_all(sent).await;
                if !this.still(attempt) || reached.contains(&false) {
                    return;
                }
            }
            // Крок 3: `held` — синхронно одразу після останньої перевірки
            // черги; підключення — лише після відповіді.
            let held = this.held(&this.live_docs(), &this.live_filters());
            held.await;
            if !this.still(attempt) {
                return;
            }
            // Крок 4: дзеркала підключаються самі.
            let mut work: Vec<LocalBoxFuture<'static, ()>> = Vec::new();
            let runner = this.0.runner.borrow_mut().as_mut().map(|mirror| {
                mirror.handle = this.link_host().runner_into(mirror.log_limit, mirror.events.clone());
                mirror.handle.clone()
            });
            if let Some(runner) = runner {
                work.extend(this.live_runs().iter().map(|run| Box::pin(run.rebind(&runner, &this, attempt)) as LocalBoxFuture<'static, ()>));
            }
            work.extend(this.live_shells().iter().map(|shell| Box::pin(shell.rebind(&this, attempt)) as LocalBoxFuture<'static, ()>));
            work.extend(this.live_docs().iter().map(|doc| doc.reconnect(attempt)));
            let ops = this.live_ops();
            for op in &ops {
                if op.id().is_some() {
                    this.0.events.deliver(SessionEvent::Spawn(op.attach()));
                }
            }
            work.extend(this.live_filters().iter().map(|filter| Box::pin(filter.attach(attempt)) as LocalBoxFuture<'static, ()>));
            futures::future::join_all(work).await;
            if !this.still(attempt) {
                return;
            }
            // Крок 4 PT-2.17: списки з Opsbox — запуски, що чекають, стають
            // дзеркалами своїх об'єктів, невідомі — новими дзеркалами.
            this.reconcile(ops).await;
            if !this.still(attempt) {
                return;
            }
            // Крок 6: `Bound`; черга, що набралась за переприв'язку, біндери
            // (не чекаються) і подія вікну.
            this.bound();
            for (seq, release) in this.queued_releases() {
                this.0.events.deliver(SessionEvent::Spawn(this.send_release_quiet(seq, release)));
            }
            // Приймач команд — лише тепер: Opsbox, отримавши його, одразу
            // переказує виклики, що чекали за обрив (PT-7.2), а виконати їх
            // вікно може лише з прив'язаною сесією.
            if let Some(calls) = this.0.commands.borrow().clone() {
                let registered = this.link_host().set_command_sink_into(calls);
                this.0.events.deliver(SessionEvent::Spawn(Box::pin(async move {
                    if let Err(err) = registered.await {
                        log::warn!("command socket: {err}");
                    }
                })));
            }
            let binders: Vec<Binder> = this.0.binders.borrow().clone();
            for binder in &binders {
                this.0.events.deliver(SessionEvent::Spawn(binder(&this)));
            }
            this.0.events.deliver(SessionEvent::Rebound);
        })
    }

    fn next_attempt(&self) -> u64 {
        let attempt = self.0.attempt.get() + 1;
        self.0.attempt.set(attempt);
        attempt
    }

    /// Спроба `attempt` досі поточна.
    pub(crate) fn still(&self, attempt: u64) -> bool {
        self.0.attempt.get() == attempt
    }

    /// `Rebinding` → `Bound`.
    fn bound(&self) {
        let mut phase = self.0.phase.borrow_mut();
        if let Phase::Rebinding { host, id } = &*phase {
            *phase = Phase::Bound { host: host.clone(), id: *id };
        }
    }

    fn live_runs(&self) -> Vec<RunMirror> {
        self.0.runs.borrow().values().filter_map(RunMirror::upgrade).collect()
    }

    fn live_shells(&self) -> Vec<ShellMirror> {
        let mut shells = self.0.shells.borrow_mut();
        shells.retain(|_, weak| weak.strong_count() > 0);
        shells.values().filter_map(ShellMirror::upgrade).collect()
    }

    /// Звірка списками (PT-2.17, крок 4): `Runner.list`, `Shells.list`,
    /// `Session.state` разом. Запуск, що чекає, знаходить свій об'єкт за
    /// ключем; не знайшовши — помилка «не дійшло». Невідоме — нові дзеркала
    /// подіями вікну. Список, що не прийшов (обрив), — звірка наступного
    /// повернення. `true` — список Shells прийшов, і він порожній.
    fn reconcile(&self, known_ops: Vec<crate::OpMirror>) -> LocalBoxFuture<'static, bool> {
        let runner = self.runner();
        let runs = runner.as_ref().map(RunnerHandle::list);
        let shells = self.link_host().shells().clone();
        let shell_list = shells.list();
        let state = self.link_host().session_state();
        let this = self.clone();
        Box::pin(async move {
            let runs = async move {
                match runs {
                    Some(runs) => Some(runs.await),
                    None => None,
                }
            };
            let (runs, shell_list, state) = futures::join!(runs, shell_list, state);
            if let Ok(state) = state {
                this.adopt_operations(state, known_ops);
            }
            let mut work: Vec<LocalBoxFuture<'static, ()>> = Vec::new();
            if let (Some(runner), Some(Ok(infos))) = (runner, runs) {
                work.push(this.adopt_runs(runner, infos));
            }
            let no_shells = matches!(&shell_list, Ok(infos) if infos.is_empty());
            if let Ok(infos) = shell_list {
                work.push(this.adopt_shells(shells, infos));
            }
            futures::future::join_all(work).await;
            no_shells
        })
    }

    /// Запуски, що чекають, із ключем, що задовольняє `want`.
    fn take_pending(&self, want: impl Fn(&Pending) -> bool) -> Vec<Pending> {
        let mut pending = self.0.pending.borrow_mut();
        let (taken, kept) = std::mem::take(&mut *pending).into_iter().partition(want);
        *pending = kept;
        taken
    }

    /// Runs зі списку Opsbox (PT-4.6): свій ключ — дзеркало запуску, що
    /// чекає; невідомі — `RunAdopted`; запуски без свого Run — не дійшли.
    fn adopt_runs(&self, runner: RunnerHandle, infos: Vec<RunInfo>) -> LocalBoxFuture<'static, ()> {
        let waiting = self.take_pending(|pending| matches!(pending, Pending::Run { .. }));
        let mut waiting: Vec<Pending> = waiting;
        let mut work: Vec<LocalBoxFuture<'static, ()>> = Vec::new();
        for info in infos {
            if self.0.runs.borrow().get(&info.id).and_then(Weak::upgrade).is_some() {
                // Позначку Opsbox знято, коли він віддав список: відомому Run
                // вона доходить подією, а не губиться (R-112).
                if info.changed {
                    self.0.events.deliver(SessionEvent::RunChanged(info.id));
                }
                continue;
            }
            let mine = info.key.is_some().then(|| waiting.iter().position(|pending| pending.key() == info.key)).flatten();
            if let Some(index) = mine {
                let Pending::Run { key, events, copies, reply } = waiting.remove(index) else { continue };
                let found = runner.get_into(info.id, events.clone());
                let this = self.clone();
                let (id, keep) = (info.id, info.keep_output);
                work.push(Box::pin(async move {
                    match found.await {
                        Ok(handle) => {
                            // Run знайдено: копії перейшли до нього (PT-4.11).
                            copies.into_iter().for_each(crate::CopyGuard::handed);
                            let _ = reply.send(Ok((handle, id, keep)));
                        }
                        Err(mc_vfs::VfsError::NotFound) => {
                            let _ = reply.send(Err(mc_vfs::VfsError::Lost(RUN_NOT_REACHED.into())));
                        }
                        // Обрив — наступне повернення звірить знову; відмова
                        // Opsbox — кінець запуску з причиною (CE-1.2).
                        Err(mc_vfs::VfsError::Lost(_)) => this.0.pending.borrow_mut().push(Pending::Run { key, events, copies, reply }),
                        Err(err) => {
                            let _ = reply.send(Err(err));
                        }
                    }
                }));
                continue;
            }
            let (events, received) = mpsc::unbounded();
            let found = runner.get_into(info.id, events.clone());
            let this = self.clone();
            work.push(Box::pin(async move {
                let Ok(handle) = found.await else { return };
                let mirror = RunMirror::new(info.id, handle, events, this.spawner());
                this.0.runs.borrow_mut().insert(info.id, mirror.downgrade());
                this.0.events.deliver(SessionEvent::RunAdopted(mirror, info, received));
            }));
        }
        for pending in waiting {
            pending.fail(RUN_NOT_REACHED);
        }
        Box::pin(async move {
            futures::future::join_all(work).await;
        })
    }

    /// Shells зі списку Opsbox (PT-3.18): свій ключ — дзеркало відкриття, що
    /// чекає; невідомі — `ShellAdopted`; відкриття без свого Shell'а — не
    /// дійшли; команди, що чекають, звіряються з останньою командою.
    fn adopt_shells(&self, shells: crate::shell::Shells, infos: Vec<ShellInfo>) -> LocalBoxFuture<'static, ()> {
        let mut waiting = self.take_pending(|pending| matches!(pending, Pending::Shell { .. }));
        let mut work: Vec<LocalBoxFuture<'static, ()>> = Vec::new();
        for info in &infos {
            if self.0.shells.borrow().get(&info.id).and_then(Weak::upgrade).is_some() {
                continue;
            }
            let mine = info.key.is_some().then(|| waiting.iter().position(|pending| pending.key() == info.key)).flatten();
            if let Some(index) = mine {
                let Pending::Shell { key, events, reply } = waiting.remove(index) else { continue };
                let found = shells.get_into(info.id, events.clone());
                let this = self.clone();
                let id = info.id;
                work.push(Box::pin(async move {
                    match found.await {
                        Ok(handle) => {
                            let _ = reply.send(Ok((handle, id)));
                        }
                        Err(mc_vfs::VfsError::NotFound) => {
                            let _ = reply.send(Err(mc_vfs::VfsError::Lost(crate::shell::SHELL_NOT_REACHED.into())));
                        }
                        Err(mc_vfs::VfsError::Lost(_)) => this.0.pending.borrow_mut().push(Pending::Shell { key, events, reply }),
                        Err(err) => {
                            let _ = reply.send(Err(err));
                        }
                    }
                }));
                continue;
            }
            let (events, received) = mpsc::unbounded();
            let found = shells.get_into(info.id, events.clone());
            let this = self.clone();
            let info = info.clone();
            work.push(Box::pin(async move {
                let Ok(handle) = found.await else { return };
                let mirror = ShellMirror::new(info.id, handle, events, this.spawner());
                this.0.shells.borrow_mut().insert(info.id, mirror.downgrade());
                this.0.events.deliver(SessionEvent::ShellAdopted(mirror, info, received));
            }));
        }
        for pending in waiting {
            pending.fail(crate::shell::SHELL_NOT_REACHED);
        }
        for shell in self.live_shells() {
            shell.settle(infos.iter().find(|info| info.id == shell.id()));
        }
        Box::pin(async move {
            futures::future::join_all(work).await;
        })
    }

    /// Opsbox перезапускався (`Restored`, PT-2.21): процесів сесії нема.
    /// Запуски, що чекають, закінчуються з причиною, дзеркала Shells
    /// отримують `Ended` з тією самою причиною.
    /// Скільки запусків, що чекали, скінчено — Run і Shell окремо (CE-4.5):
    /// їхні відповіді вікно, що вже взяло нову сесію, не побачить, тож
    /// причину показує воно саме.
    pub fn restored(&self) -> Restarted {
        let pending = std::mem::take(&mut *self.0.pending.borrow_mut());
        let mut failed = Restarted::default();
        for pending in pending {
            match pending {
                Pending::Run { .. } => failed.runs += 1,
                Pending::Shell { .. } => failed.shells += 1,
            }
            pending.fail(RESTARTED);
        }
        for shell in self.live_shells() {
            shell.ended(RESTARTED);
        }
        // Операцій сесії в Opsbox уже нема: забувати нічого.
        self.0.forgetting.borrow_mut().clear();
        failed
    }

    fn live_ops(&self) -> Vec<crate::OpMirror> {
        let mut ops = self.0.ops.borrow_mut();
        ops.retain(|weak| weak.strong_count() > 0);
        ops.iter().filter_map(crate::OpMirror::upgrade).collect()
    }

    /// Операції Opsbox, яких реєстр не знає (PT-6.2): дзеркало без номера
    /// (обрив між запуском і відповіддю) знаходить свою за ключем запиту, а
    /// не знайшовши — кінчається помилкою «не дійшло»; решта — нові дзеркала
    /// подією (EN-8.3; Compare і Find сюди не входять).
    fn adopt_operations(&self, state: crate::SessionState, known: Vec<crate::OpMirror>) {
        let ids: Vec<u64> = known.iter().filter_map(crate::OpMirror::id).collect();
        for info in &state.operations {
            if ids.contains(&info.id) {
                continue;
            }
            let waiting = known.iter().find(|op| op.id().is_none() && info.key.is_some() && op.key() == info.key);
            if let Some(op) = waiting {
                op.set_id(info.id);
                this_spawn(self, op.attach());
                continue;
            }
            let (mirror, progress, requests) = crate::OpMirror::new(Some(info.id), info.key, self.clone());
            // Стан призупинення — Opsbox: переказ кнопок на підключенні
            // шле саме його (PT-6.3).
            mirror.cancel().set_suspended(info.suspended);
            self.0.ops.borrow_mut().push(mirror.downgrade());
            this_spawn(self, mirror.attach());
            self.0.events.deliver(SessionEvent::OperationAdopted(mirror, info.clone(), progress, requests));
        }
        for op in known.iter().filter(|op| op.id().is_none()) {
            if state.operations.iter().any(|info| info.key == op.key()) {
                continue;
            }
            // Не дійшло: підсумку в Opsbox нема, забувати нічого.
            op.settled();
            if let Some(failed) = op.not_reached() {
                this_spawn(self, failed);
            }
        }
    }

    /// Вікно забуло підсумок дзеркала `mirror` (PT-6.27): сесія тримає його,
    /// доки Opsbox не прийняв `forget`.
    pub(crate) fn keep_forgetting(&self, mirror: &crate::OpMirror) {
        let mut forgetting = self.0.forgetting.borrow_mut();
        if !forgetting.iter().any(|kept| kept.same(mirror)) {
            forgetting.push(mirror.clone());
        }
    }

    /// `forget` дзеркала `mirror` прийнято (чи забувати нічого).
    pub(crate) fn forgot(&self, mirror: &crate::OpMirror) {
        self.0.forgetting.borrow_mut().retain(|kept| !kept.same(mirror));
    }

    /// Запустити операцію з підписом і планом (EN-10.1): дзеркало в реєстрі
    /// сесії, канали для вікна, переказ кнопок.
    pub fn start_operation(&self, start: crate::OpStart, label: &str, background: bool) -> crate::Started {
        let started = self.operations().start(start, label, background, self.clone());
        self.0.ops.borrow_mut().push(started.mirror.downgrade());
        started
    }

    fn live_docs(&self) -> Vec<crate::document::DocMirror> {
        let mut docs = self.0.docs.borrow_mut();
        docs.retain(|weak| weak.strong_count() > 0);
        docs.iter().filter_map(crate::document::DocMirror::upgrade).collect()
    }

    fn live_filters(&self) -> Vec<crate::launch::FilterMirror> {
        let mut filters = self.0.filters.borrow_mut();
        filters.retain(|weak| weak.strong_count() > 0);
        filters.iter().filter_map(crate::launch::FilterMirror::upgrade).collect()
    }

    fn live_copies(&self) -> Vec<u64> {
        let mut copies = self.0.copies.borrow_mut();
        copies.retain(|(_, alive)| alive.strong_count() > 0);
        copies.iter().map(|(id, _)| *id).collect()
    }

    /// `Session.held`: пункти з екраном, команди фільтрованого перегляду й
    /// копії, які тримає вікно (§0.4, п. 6).
    fn held(&self, docs: &[crate::document::DocMirror], filters: &[crate::launch::FilterMirror]) -> crate::Reply<()> {
        let copies = self.live_copies();
        let mut request = self.link_host().session().held_request();
        {
            let mut list = request.get().init_entries(docs.len() as u32);
            for (index, doc) in docs.iter().enumerate() {
                list.set(index as u32, doc.entry());
            }
            let mut list = request.get().init_filters(filters.len() as u32);
            for (index, filter) in filters.iter().enumerate() {
                list.set(index as u32, filter.id());
            }
            let mut list = request.get().init_copies(copies.len() as u32);
            for (index, id) in copies.iter().enumerate() {
                list.set(index as u32, *id);
            }
        }
        // Відповідь — після звірки реплік потоком документів: підключати
        // дзеркала можна лише після неї (TS-12.2, крок 3).
        request.ask(crate::host::fire("held"))
    }

    /// Звільнення в черзі зараз: номер і саме звільнення.
    fn queued_releases(&self) -> Vec<(u64, Release)> {
        self.0.releases.borrow().iter().map(|queued| (queued.seq, queued.release.clone())).collect()
    }

    /// Звільнення — у чергу (PT-5.1); у фазі `Bound` — і одразу в дорогу:
    /// майбутнє надсилання. Закриття пункту й новий показ прибирають з черги
    /// показ того самого пункту, що ще чекає: звільнення йдуть паралельно, і
    /// перемикання не має дійти до вже закритого пункту.
    fn enqueue(&self, release: Release) -> Option<LocalBoxFuture<'static, ()>> {
        let seq = self.0.release_seq.get() + 1;
        self.0.release_seq.set(seq);
        {
            let mut releases = self.0.releases.borrow_mut();
            if let Release::Entry { entry, .. } | Release::How { entry, .. } = &release {
                let entry = *entry;
                releases.retain(|queued| !matches!(queued.release, Release::How { entry: other, .. } if other == entry));
            }
            releases.push(Queued { seq, release: release.clone() });
        }
        self.id().is_some().then(|| self.send_release_quiet(seq, release))
    }

    fn send_release_quiet(&self, seq: u64, release: Release) -> LocalBoxFuture<'static, ()> {
        let sent = self.send_release(seq, release);
        Box::pin(async move {
            sent.await;
        })
    }

    /// Надіслати звільнення `seq` поточним з'єднанням. Відповідь чи помилка
    /// з видом прибирають його з черги (помилку — у журнал, SC-8.3);
    /// помилка транспорту лишає (PT-5.1). Повтор безпечний (PT-2.15).
    /// Ознака — чи дійшло до Opsbox.
    fn send_release(&self, seq: u64, release: Release) -> LocalBoxFuture<'static, bool> {
        let what = release.what();
        let sent: LocalBoxFuture<'static, capnp::Result<()>> = match release {
            Release::Copy { id, keep, copy, link } => Box::pin(crate::host::release_copy(&self.copy_object(id, &copy, link), keep)),
            Release::Filter { id, filter, link } => Box::pin(self.filter_object(id, &filter, link).forget()),
            Release::Entry { entry, discard, pos, object } => Box::pin(self.entry_object(entry, object.as_ref()).close(discard, pos.as_ref())),
            Release::How { entry, how, object } => Box::pin(self.entry_object(entry, object.as_ref()).set_how(how)),
        };
        let inner = self.downgrade();
        Box::pin(async move {
            let result = sent.await;
            if let Err(err) = &result
                && crate::is_lost(err)
            {
                return false;
            }
            if let Err(err) = result {
                log::warn!("{what}: {err}");
            }
            if let Some(inner) = inner.upgrade() {
                inner.releases.borrow_mut().retain(|queued| queued.seq != seq);
            }
            true
        })
    }

    /// Пункт списку сесії для файла `place` (bigjob screen-cache EK-2.2):
    /// об'єкт пункту — одразу, тож `open` чи `view` на ньому йдуть
    /// конвеєром одним очікуванням із самим додаванням (PT-5.9, PT-5.10);
    /// відповідь — новий пункт із ключем чи номер наявного.
    pub fn add_entry(&self, place: &mc_vfs::DocPlace, how: crate::document::EntryHow) -> crate::Found<crate::document::Entry, crate::document::Added> {
        let link = self.0.attempt.get();
        let crate::Found { object, reply } = self.documents().add(place, how);
        let this = self.clone();
        let entry = object.clone();
        crate::Found {
            object,
            reply: reply.map(move |reply| {
                let (number, existed) = reply?;
                Ok(match (!existed).then(|| this.claim_with(number, Some((entry, link)))).flatten() {
                    Some(key) => crate::document::Added::Fresh(key),
                    None => crate::document::Added::Existing(number),
                })
            }),
        }
    }

    /// F4 одним очікуванням (PT-5.9): `Documents.add` і конвеєром `open` на
    /// його пункті. Відповідь — пункт і, окремо, відкриття: відмову
    /// `TooLarge` Pult показує питанням, а пункт лишається.
    pub fn add_and_open(&self, place: &mc_vfs::DocPlace, fallback: &str, size_limit: u64) -> crate::Reply<VfsResult<(crate::document::Added, VfsResult<OpenedDocument>)>> {
        let crate::Found { object, reply } = self.add_entry(place, crate::document::EntryHow::Edit);
        let opened = object.open(fallback, size_limit);
        let this = self.clone();
        reply.join(opened).map(move |(added, opened)| {
            let added = added?;
            let number = match &added {
                crate::document::Added::Fresh(key) => key.number(),
                crate::document::Added::Existing(number) => *number,
            };
            Ok((added, opened.map(|opened| this.mirror_of(number, opened))))
        })
    }

    /// F4 у два етапи (SPEC instant-open FO-7.1): `Documents.add`, конвеєром
    /// `view` для першого етапу й `open` для репліки. Перша відповідь — пункт і
    /// файл для вікна; друга — документ, коли текст дійде. `line` — рядок
    /// позиції запиту (з одиниці): його зміщення — третя відповідь, теж
    /// конвеєром на файлі перегляду, до першого вікна (FO-7.1, SPEC
    /// file-screen-query FQ-5.1).
    #[allow(clippy::type_complexity)]
    pub fn add_view_and_open(
        &self,
        place: &mc_vfs::DocPlace,
        fallback: &str,
        size_limit: u64,
        line: Option<u64>,
    ) -> (
        crate::Reply<VfsResult<(crate::document::Added, VfsResult<ViewedFile>)>>,
        crate::Reply<VfsResult<OpenedDocument>>,
        Option<crate::Reply<VfsResult<u64>>>,
    ) {
        let crate::Found { object, reply } = self.add_entry(place, crate::document::EntryHow::Edit);
        let crate::Found { object: file, reply: viewed } = object.view();
        let line_offset = line.map(|line| file.line_offset(line));
        let opened = object.open(fallback, size_limit);
        let (number_tx, number_rx) = futures::channel::oneshot::channel::<u64>();
        let first = reply.join(viewed).map(move |(added, viewed)| {
            let added = added?;
            let number = match &added {
                crate::document::Added::Fresh(key) => key.number(),
                crate::document::Added::Existing(number) => *number,
            };
            let _ = number_tx.send(number);
            Ok((added, viewed.map(|viewed| (file, viewed))))
        });
        let this = self.clone();
        let second = opened.then(move |opened| async move {
            let opened = opened?;
            let number = number_rx.await.map_err(|_| mc_vfs::VfsError::Lost("the entry is gone".into()))?;
            Ok(this.mirror_of(number, opened))
        });
        (first, second, line_offset)
    }

    /// F3 одним очікуванням (PT-5.10): `Documents.add` і конвеєром `view` на
    /// його пункті.
    pub fn add_and_view(&self, place: &mc_vfs::DocPlace, how: crate::document::EntryHow) -> crate::Reply<VfsResult<(crate::document::Added, VfsResult<ViewedFile>)>> {
        let crate::Found { object, reply } = self.add_entry(place, how);
        let crate::Found { object: file, reply: viewed } = object.view();
        reply.join(viewed).map(move |(added, viewed)| Ok((added?, viewed.map(|viewed| (file, viewed)))))
    }

    /// Ключ наявного пункту `entry` (SO-4.5): `None` — живий ключ уже є,
    /// тобто пункт має екран. Об'єкт пункту знаходиться за номером, коли
    /// потрібен.
    pub fn claim(&self, entry: u64) -> Option<crate::document::EntryKey> {
        self.claim_with(entry, None)
    }

    fn claim_with(&self, entry: u64, object: Option<(crate::document::Entry, u64)>) -> Option<crate::document::EntryKey> {
        self.0.keys.borrow_mut().insert(entry).then(|| crate::document::EntryKey::new(entry, object, Rc::downgrade(&self.0)))
    }

    /// Ключ `entry` зник: пункт знову можна взяти.
    pub(crate) fn key_dropped(&self, entry: u64) {
        self.0.keys.borrow_mut().remove(&entry);
    }

    pub(crate) fn from_inner(inner: Rc<Inner>) -> Self {
        Self(inner)
    }

    /// Об'єкт пункту `entry` на поточному з'єднанні (PT-5.13): свій, поки
    /// спроба з'єднання, з якої він прийшов, поточна, інакше — знайдений за
    /// номером (`Documents.entry`) конвеєром.
    pub(crate) fn entry_object(&self, entry: u64, object: Option<&(crate::document::Entry, u64)>) -> crate::document::Entry {
        match object {
            Some((object, link)) if self.still(*link) => object.clone(),
            _ => self.link_host().documents().entry(entry),
        }
    }

    /// Дзеркало репліки пункту `entry` з відкриття: у реєстрі сесії.
    pub(crate) fn mirror_of(&self, entry: u64, opened: Opening) -> OpenedDocument {
        let (opened, document, events, received) = opened;
        let mirror = crate::document::DocMirror::new(entry, opened.replica, opened.state.path.clone(), document, events, self.clone());
        self.0.docs.borrow_mut().push(mirror.downgrade());
        (mirror, opened, received)
    }

    /// Відкрити буфер пункту ключа `key` (PT-5.9): дзеркало репліки, стан
    /// відкриття й канал подій. Файл, більший за `size_limit` (0 — без
    /// межі), — `TooLarge`.
    pub fn open_document(&self, key: &crate::document::EntryKey, fallback: &str, size_limit: u64) -> crate::Reply<VfsResult<OpenedDocument>> {
        let entry = key.number();
        let opened = self.entry_object(entry, key.object_ref()).open(fallback, size_limit);
        let this = self.clone();
        opened.map(move |opened| Ok(this.mirror_of(entry, opened?)))
    }

    /// Список відкритих файлів сесії (EK-3.5).
    pub fn list_entries(&self) -> crate::Reply<VfsResult<Vec<crate::document::EntryInfo>>> {
        self.documents().list()
    }

    /// Пункти, незбережене яких пропаде, якщо закрити сесію (EK-4.3).
    pub fn closing_entries(&self) -> crate::Reply<VfsResult<Vec<crate::document::EntryInfo>>> {
        self.documents().closing()
    }

    /// Інший показ пункту `entry` — чергою звільнень (PT-5.1), де останнє
    /// значення для пункту замінює попереднє (SO-1.6). Майбутнє — надсилання,
    /// коли з'єднання є.
    pub(crate) fn set_entry_how(&self, entry: u64, object: Option<(crate::document::Entry, u64)>, how: crate::document::EntryHow) -> LocalBoxFuture<'static, ()> {
        self.enqueue(Release::How { entry, how, object }).unwrap_or_else(|| Box::pin(async {}))
    }

    /// Закрити пункт без очікування (власник пункту зникає, `Drop`): робота —
    /// у сесії.
    pub(crate) fn forget_entry(&self, entry: u64, object: Option<(crate::document::Entry, u64)>) {
        self.spawner().spawn(self.close_entry(entry, object, false, None));
    }

    /// Закрити пункт і записати позицію — чергою звільнень (PT-5.1,
    /// PT-5.11). Майбутнє — надсилання, коли з'єднання є.
    pub(crate) fn close_entry(&self, entry: u64, object: Option<(crate::document::Entry, u64)>, discard: bool, pos: Option<mc_textfile::FilePos>) -> LocalBoxFuture<'static, ()> {
        self.enqueue(Release::Entry { entry, discard, pos, object }).unwrap_or_else(|| Box::pin(async {}))
    }

    /// Підхоплена сесія (PickedUp, EN-8.3): дзеркала Runs, Shells і операцій
    /// — зі списків Opsbox, подіями (тим самим шляхом, що крок 4
    /// переприв'язки, PT-3.18).
    /// `true` — Shells у сесії нема жодного (піднята з диска, SL-14.1).
    pub fn adopt(&self) -> LocalBoxFuture<'static, bool> {
        self.reconcile(Vec::new())
    }

    /// Runner сесії: події — у каналі, що переживає з'єднання. Раз на сесію.
    pub fn start_runner(&self, log_limit: u64) -> mpsc::UnboundedReceiver<RunnerEvent> {
        let (events, received) = mpsc::unbounded();
        let handle = self.host().runner_into(log_limit, events.clone());
        *self.0.runner.borrow_mut() = Some(RunnerMirror { log_limit, events, handle });
        received
    }

    /// Новий бюджет виводу Runs (SH-4.8, R-87): Opsbox — одразу, а
    /// перепідключення бере його ж.
    pub fn set_log_limit(&self, log_limit: u64) -> Option<crate::Reply<()>> {
        let mut runner = self.0.runner.borrow_mut();
        let mirror = runner.as_mut()?;
        mirror.log_limit = log_limit;
        Some(mirror.handle.set_log_limit(log_limit))
    }

    /// Поточний Runner; `None` — Runner ще не запущено.
    pub fn runner(&self) -> Option<RunnerHandle> {
        self.0.runner.borrow().as_ref().map(|mirror| mirror.handle.clone())
    }

    /// Запустити Run: дзеркало, номер, чи зберігається вивід, канал подій.
    /// Копії вікна `copies` переходять до Run (EN-4.3, PT-4.11): їхні
    /// capability — у запиті, а запобіжники живуть до відповіді. Run
    /// стартував — копії його; відмова (копія не цієї сесії — `notFound` від
    /// Opsbox, PT-2.35) чи невдалий старт — запобіжники відпускають копії
    /// кожен у свою сесію; обрив — копії тримає запуск, що чекає.
    pub fn run(&self, spec: &crate::run::RunSpec, copies: Vec<crate::CopyGuard>) -> crate::Reply<VfsResult<RunStarted>> {
        let Some(runner) = self.runner() else {
            return crate::Reply::ready(Err(mc_vfs::VfsError::Protocol("the session is not ready yet".into())));
        };
        if self.id().is_none() {
            return crate::Reply::ready(Err(mc_vfs::VfsError::Lost(RUN_NOT_REACHED.into())));
        }
        let key = crate::next_key();
        let (events, received) = mpsc::unbounded();
        let objects: Vec<_> = copies.iter().map(crate::CopyGuard::hand_over).collect();
        let started = runner.run_into(key, spec, &objects, events.clone());
        // Сесію запуск тримає слабко (RH-1.7, R-60): покинута вікном сесія
        // падає разом зі своїми запусками, що чекають, і запуск кінчається
        // «did not reach», хоч би яким шляхом вікно її покинуло.
        let weak = self.downgrade();
        let lost = || mc_vfs::VfsError::Lost(RUN_NOT_REACHED.into());
        started.then(move |started| async move {
            let (handle, id, keep) = match started {
                Ok(started) => {
                    copies.into_iter().for_each(crate::CopyGuard::handed);
                    started
                }
                // Обрив посеред виклику — запуск, що чекає (PT-4.6): звірка
                // `Runner.list` на поверненні знайде Run за ключем.
                Err(mc_vfs::VfsError::Lost(_)) => {
                    let (reply, answer) = futures::channel::oneshot::channel();
                    Session::upgrade(&weak).ok_or_else(lost)?.0.pending.borrow_mut().push(Pending::Run { key, events: events.clone(), copies, reply });
                    answer.await.unwrap_or_else(|_| Err(lost()))?
                }
                Err(err) => return Err(err),
            };
            let this = Session::upgrade(&weak).ok_or_else(lost)?;
            let mirror = RunMirror::new(id, handle, events, this.spawner());
            this.0.runs.borrow_mut().insert(id, mirror.downgrade());
            Ok((mirror, id, keep, received))
        })
    }

    /// Відкрити Shell (shell-layer SL-12.2): дзеркало в реєстрі сесії
    /// (PT-3.18), номер, канал подій. Обрив посеред виклику — відкриття, що
    /// чекає, як запуск Run (PT-2.17, крок 4).
    pub fn open_shell(&self, spec: &crate::shell::ShellSpec) -> crate::Reply<VfsResult<ShellStarted>> {
        if self.id().is_none() {
            return crate::Reply::ready(Err(mc_vfs::VfsError::Lost(crate::shell::SHELL_NOT_REACHED.into())));
        }
        let key = crate::next_key();
        let (events, received) = mpsc::unbounded();
        let opened = self.host().shells().open_keyed(key, spec, events.clone());
        // Сесію відкриття тримає слабко, як запуск Run (RH-1.7, R-60).
        let weak = self.downgrade();
        let lost = || mc_vfs::VfsError::Lost(crate::shell::SHELL_NOT_REACHED.into());
        opened.then(move |opened| async move {
            let (handle, id) = match opened {
                Ok(opened) => opened,
                Err(mc_vfs::VfsError::Lost(_)) => {
                    let (reply, answer) = futures::channel::oneshot::channel();
                    Session::upgrade(&weak).ok_or_else(lost)?.0.pending.borrow_mut().push(Pending::Shell { key, events: events.clone(), reply });
                    answer.await.unwrap_or_else(|_| Err(lost()))?
                }
                Err(err) => return Err(err),
            };
            let this = Session::upgrade(&weak).ok_or_else(lost)?;
            let mirror = ShellMirror::new(id, handle, events, this.spawner());
            this.0.shells.borrow_mut().insert(id, mirror.downgrade());
            Ok((mirror, id, received))
        })
    }

    /// Shells сесії в Opsbox (SL-14.1).
    pub fn shells_list(&self) -> crate::Reply<VfsResult<Vec<ShellInfo>>> {
        self.host().shells().list()
    }

    /// Тимчасовий файл на хості — копія вікна (EN-4.4).
    pub fn temp_copy(&self, name: &std::ffi::OsStr, data: &[u8], executable: bool) -> crate::Reply<VfsResult<crate::CopyGuard>> {
        let link = self.0.attempt.get();
        let made = self.files().temp_file(name, data, executable);
        let this = self.clone();
        made.map(move |made| {
            let (info, copy) = made?;
            Ok(crate::CopyGuard::new(info, copy, link, &this))
        })
    }

    /// Місце — у локальну копію на хості, копія вікна з політикою `policy`.
    pub fn local_copy(&self, path: &mc_vfs::VfsPath, policy: crate::host::CopyPolicy) -> crate::Reply<VfsResult<crate::CopyGuard>> {
        let link = self.0.attempt.get();
        let made = self.files().local_copy(path, policy);
        let this = self.clone();
        made.map(move |made| {
            let (info, copy) = made?;
            Ok(crate::CopyGuard::new(info, copy, link, &this))
        })
    }

    /// Об'єкт копії вікна `id` для дії зараз (PT-5.13): `copy` прийшов
    /// спробою з'єднання `link`; поки вона поточна — він сам, інакше —
    /// знайдений за номером на поточному з'єднанні конвеєром (`getCopy`).
    pub(crate) fn copy_object(&self, id: u64, copy: &mc_proto::opsbox_capnp::copy::Client, link: u64) -> mc_proto::opsbox_capnp::copy::Client {
        match self.still(link) {
            true => copy.clone(),
            false => self.link_host().files().get_copy(id),
        }
    }

    /// Змінена програмою робочого столу копія — на місце тим самим
    /// записом, що й Save (OP-1.8); копію іншої сесії ця сесія не пише
    /// (EN-4.4). Без `force` — `rewrite` з `unchanged` на вузлі копії
    /// (PT-12.19): місце, змінене чи підмінене відколи його прочитано чи
    /// востаннє записано, Opsbox не переписує — `Changed`, а вузол, мертвий
    /// після переприв'язки, — `Lost`. З `force` — запис за шляхом, як Save.
    /// Записаний вузол стає вузлом копії.
    pub fn put_back(&self, copy: &Rc<crate::PultCopy>, bytes: Vec<u8>, force: bool) -> crate::Reply<VfsResult<()>> {
        if !copy.belongs_to(self) {
            return crate::Reply::ready(Err(mc_vfs::VfsError::Protocol("the copy belongs to another session".into())));
        }
        let crate::Found { object: writer, reply } = match force {
            false => copy.node().rewrite(mc_vfs::WriteMode::Replace, true, false, true),
            true => self.files().write(copy.place(), mc_vfs::WriteMode::Replace, true, false, None),
        };
        let copy = copy.clone();
        let node = writer.node().clone();
        writer.send_all(bytes, reply).map(move |sent| {
            sent?;
            copy.set_node(node);
            Ok(())
        })
    }

    pub(crate) fn track_copy(&self, id: u64, alive: &Rc<()>) {
        self.0.copies.borrow_mut().push((id, Rc::downgrade(alive)));
    }

    /// Копію вікна відпущено — чергою звільнень (PT-5.1, PT-5.13).
    pub(crate) fn release_copy(&self, id: u64, copy: mc_proto::opsbox_capnp::copy::Client, link: u64, keep: bool) {
        if let Some(sent) = self.enqueue(Release::Copy { id, keep, copy, link }) {
            self.0.events.deliver(SessionEvent::Spawn(sent));
        }
    }

    /// Команда фільтрованого перегляду (EN-5, PT-6.25): `runFiltered` і
    /// одразу конвеєром `output` на його об'єкті — одне очікування; дзеркало
    /// в реєстрі сесії, файл виводу з першою сторінкою, канал подій. Копії
    /// вікна `copies` переходять до команди, як у `run` (PT-6.26):
    /// запобіжники живуть до відповіді, і відмова чи помилка відпускає копії
    /// кожну в її сесію. Вивід не відкрився — команду забуто, помилка.
    pub fn run_filtered(&self, command: &str, cwd: &std::path::Path, copies: Vec<crate::CopyGuard>) -> crate::Reply<VfsResult<crate::launch::Filtered>> {
        let link = self.0.attempt.get();
        let (events, received) = mpsc::unbounded();
        let events = crate::launch::FilterEvents::from(events);
        let objects: Vec<_> = copies.iter().map(crate::CopyGuard::hand_over).collect();
        let crate::Found { object: filter, reply: started } = self.viewer().run_filtered(command, cwd, &objects, events.clone());
        let crate::Found { object: output, reply: probe } = filter.output();
        let this = self.clone();
        started.then(move |started| async move {
            let id = started?;
            copies.into_iter().for_each(crate::CopyGuard::handed);
            let mirror = crate::launch::FilterMirror::new(id, filter, link, events, this.clone());
            this.0.filters.borrow_mut().push(mirror.downgrade());
            // Кинуте майбутнє (Esc на заглушці, R-176) кидає й дзеркало до
            // передачі вікну: команду в Opsbox тоді забуто, а не лишено до
            // кінця сесії.
            let guard = ForgetUnclaimed(Some(mirror.clone()));
            let probe = probe.await;
            std::mem::forget(guard);
            match probe {
                Ok(probe) => Ok(crate::launch::Filtered { mirror, output, probe, events: received }),
                Err(err) => {
                    mirror.forget();
                    Err(err)
                }
            }
        })
    }

    /// Об'єкт команди `id` для дії зараз (PT-5.13): `filter` прийшов спробою
    /// з'єднання `link`; поки вона поточна — він сам, інакше — знайдений за
    /// номером на поточному з'єднанні конвеєром (`getFilter`).
    pub(crate) fn filter_object(&self, id: u64, filter: &crate::launch::Filter, link: u64) -> crate::launch::Filter {
        match self.still(link) {
            true => filter.clone(),
            false => self.link_host().viewer().get_filter(id),
        }
    }

    /// Keep (EN-4.5): Opsbox не відрізняє Keep від обриву, а команда
    /// фільтрованого перегляду поза `busy` писала б у tmpfs до кінця сесії —
    /// тож вікно забуває свої команди, поки з'єднання ще живе.
    pub fn forget_filters(&self) -> crate::Reply<()> {
        let forgets: Vec<_> = self
            .live_filters()
            .iter()
            .map(|filter| {
                filter.mark_forgotten();
                filter.object().forget()
            })
            .collect();
        crate::Reply::all(forgets).map(drop)
    }

    /// Переглядач команди закрито — чергою звільнень (PT-5.1, PT-5.13).
    pub(crate) fn forget_filter(&self, id: u64, filter: crate::launch::Filter, link: u64) {
        if let Some(sent) = self.enqueue(Release::Filter { id, filter, link }) {
            self.0.events.deliver(SessionEvent::Spawn(sent));
        }
    }

    /// Приймач команд сесії: виклики — у каналі, що переживає з'єднання;
    /// шлях сокета — першим майбутнім. Раз на сесію.
    pub fn command_calls(&self) -> (crate::Reply<VfsResult<std::path::PathBuf>>, mpsc::UnboundedReceiver<crate::commands::Call>) {
        let (calls, received) = crate::commands::Calls::new();
        *self.0.commands.borrow_mut() = Some(calls.clone());
        (self.host().set_command_sink_into(calls), received)
    }

    /// Вікно відпускає сесію (Keep, Close): прийняті й ще не скінчені виклики
    /// `zmc-cmd` — статус 1 (PT-7.4). Кличеться, поки з'єднання ще живе.
    pub fn leave_commands(&self) {
        if let Some(calls) = self.0.commands.borrow().as_ref() {
            calls.accepted.leave();
        }
    }

    /// Прив'язка Pult, що кличеться зараз і на кожному новому з'єднанні.
    pub fn keep(&self, binder: Binder) -> LocalBoxFuture<'static, ()> {
        self.0.binders.borrow_mut().push(binder.clone());
        binder(self)
    }

    /// Сесію `id` узято на з'єднанні `host`.
    pub fn bind(&self, host: Host, id: u64) {
        self.next_attempt();
        *self.0.phase.borrow_mut() = Phase::Bound { host, id };
    }

    /// З'єднання скінчилось (чи вікно сесію відпустило): виклики відмовляють
    /// до наступного `bind`, номер спроби — новий, тож продовження
    /// переприв'язки, що йде, нічого не роблять (TS-12.1, TS-12.4).
    pub fn unbind(&self) {
        self.next_attempt();
        *self.0.phase.borrow_mut() = Phase::Unbound;
        for run in self.live_runs() {
            run.lost();
        }
        for shell in self.live_shells() {
            shell.lost();
        }
        for doc in self.live_docs() {
            doc.connecting();
        }
    }

    /// Номер сесії, поки вона прив'язана; під час переприв'язки — `None`.
    pub fn id(&self) -> Option<u64> {
        match &*self.0.phase.borrow() {
            Phase::Bound { id, .. } => Some(*id),
            _ => None,
        }
    }

    /// З'єднання для вікна: лише прив'язаної сесії.
    fn host(&self) -> Host {
        match &*self.0.phase.borrow() {
            Phase::Bound { host, .. } => host.clone(),
            _ => unbound(),
        }
    }

    /// З'єднання фази для нутрощів переприв'язки (TS-12.1): і в `Rebinding`.
    pub(crate) fn link_host(&self) -> Host {
        match &*self.0.phase.borrow() {
            Phase::Bound { host, .. } | Phase::Rebinding { host, .. } => host.clone(),
            Phase::Unbound => unbound(),
        }
    }

    pub fn files(&self) -> crate::Files {
        self.host().files().clone()
    }

    pub fn panel(&self) -> crate::host::Panel {
        self.host().panel().clone()
    }

    pub fn viewer(&self) -> crate::host::Viewer {
        self.host().viewer().clone()
    }

    pub fn documents(&self) -> crate::document::Documents {
        self.host().documents().clone()
    }

    pub fn operations(&self) -> crate::ops::Operations {
        self.host().operations().clone()
    }

    pub fn launch(&self) -> crate::host::Launch {
        self.host().launch().clone()
    }

    pub fn vfs(&self) -> crate::host::Vfs {
        self.host().vfs().clone()
    }

    pub fn history(&self) -> crate::host::History {
        self.host().history().clone()
    }

    pub fn claude(&self) -> crate::agent::Claude {
        self.host().claude().clone()
    }

    pub fn valise(&self) -> crate::valise::Valise {
        self.host().valise().clone()
    }

    pub fn session_state(&self) -> crate::Reply<VfsResult<crate::SessionState>> {
        self.host().session_state()
    }

    /// Точка повернення — і під час переприв'язки (Keep, TS-12.4).
    pub fn set_return_point(&self, text: &str) -> crate::Reply<()> {
        self.link_host().set_return_point(text)
    }

    /// Закрити свою сесію на `Session` (PT-5.14) — і під час переприв'язки:
    /// відповідь — коли Opsbox її справді закрив.
    pub fn close(&self) -> crate::Reply<VfsResult<crate::SessionClose>> {
        self.link_host().close()
    }

}

/// Дзеркало команди фільтрованого перегляду, яке ще не дійшло до вікна:
/// кинуте разом із майбутнім — команду забуто (R-176).
struct ForgetUnclaimed(Option<crate::launch::FilterMirror>);

impl Drop for ForgetUnclaimed {
    fn drop(&mut self) {
        if let Some(mirror) = self.0.take() {
            mirror.forget();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(id: u64, session: &Session) -> crate::CopyGuard {
        let copy = capnp::capability::FromClientHook::new(capnp_rpc::new_broken_cap(capnp::Error::disconnected("test".into())).hook);
        crate::CopyGuard::new(crate::host::CopyInfo { id, path: format!("/tmp/copy-{id}").into(), temporary: true }, copy, session.0.attempt.get(), session)
    }

    fn released(session: &Session) -> Vec<u64> {
        session.0.releases.borrow().iter().filter_map(|queued| if let Release::Copy { id, .. } = &queued.release { Some(*id) } else { None }).collect()
    }

    /// SPEC transitions TS-12.1, TS-12.4: обрив чи відпускання під час
    /// `Rebinding` — продовження старої спроби нічого не роблять: ні `Bound`,
    /// ні `Rebound`.
    #[test]
    fn стара_спроба_переприв_язки_мовчить() {
        let session = Session::new();
        let mut events = session.events().unwrap();
        let rebinding = session.rebind(unbound(), 7);
        assert_eq!(session.id(), None, "під час переприв'язки для вікна сесії нема");
        session.unbind();
        futures::executor::block_on(rebinding);
        assert_eq!(session.id(), None);
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(event, SessionEvent::Rebound), "стара спроба не шле Rebound");
        }
        // Своя спроба доходить до кінця: `Bound` і `Rebound`.
        futures::executor::block_on(session.rebind(unbound(), 7));
        assert_eq!(session.id(), Some(7));
        let mut rebound = false;
        while let Ok(event) = events.try_recv() {
            rebound |= matches!(event, SessionEvent::Rebound);
        }
        assert!(rebound);
    }

    /// PT-10.3, PT-2.21: запуск, що чекає, на `Restored` закінчується
    /// причиною «the host process restarted».
    #[test]
    fn запуск_що_чекає_на_restored() {
        let session = Session::new();
        let (events, _) = mpsc::unbounded();
        let (reply, answer) = futures::channel::oneshot::channel();
        session.0.pending.borrow_mut().push(Pending::Run { key: crate::next_key(), events, copies: Vec::new(), reply });
        let (events, _) = mpsc::unbounded();
        let (reply, shell) = futures::channel::oneshot::channel();
        session.0.pending.borrow_mut().push(Pending::Shell { key: crate::next_key(), events, reply });
        assert_eq!(session.restored(), Restarted { runs: 1, shells: 1 });
        assert!(matches!(futures::executor::block_on(answer).unwrap(), Err(mc_vfs::VfsError::Lost(ref reason)) if reason == RESTARTED));
        assert!(matches!(futures::executor::block_on(shell).unwrap(), Err(mc_vfs::VfsError::Lost(ref reason)) if reason == RESTARTED));
        assert!(session.0.pending.borrow().is_empty());
    }

    /// bigjob state-owners SO-1.6: перемикання показу без з'єднання стає в
    /// чергу (останнє — замість попереднього), а закриття того самого пункту
    /// прибирає його з черги.
    #[test]
    fn показ_пункту_чекає_переприв_язки() {
        use crate::document::EntryHow;
        let session = Session::new();
        let hows = |session: &Session| -> Vec<(u64, EntryHow)> {
            session.0.releases.borrow().iter().filter_map(|queued| if let Release::How { entry, how, .. } = queued.release { Some((entry, how)) } else { None }).collect()
        };
        futures::executor::block_on(session.set_entry_how(1, None, EntryHow::View));
        futures::executor::block_on(session.set_entry_how(2, None, EntryHow::View));
        futures::executor::block_on(session.set_entry_how(1, None, EntryHow::Edit));
        assert_eq!(hows(&session), [(2, EntryHow::View), (1, EntryHow::Edit)]);
        futures::executor::block_on(session.close_entry(2, None, false, None));
        assert_eq!(hows(&session), [(1, EntryHow::Edit)]);
        assert!(session.0.releases.borrow().iter().any(|queued| matches!(queued.release, Release::Entry { entry: 2, .. })));
    }

    /// bigjob state-owners SO-4.5: на пункт — один живий ключ; закритий чи
    /// кинутий ключ звільняє номер; ключ сесії, якої вже нема, нічого не
    /// робить.
    #[test]
    fn ключ_пункту_один() {
        let session = Session::new();
        let key = session.claim(5).expect("перший ключ");
        assert!(session.claim(5).is_none(), "другого ключа на пункт нема");
        futures::executor::block_on(key.close(false, None));
        assert!(session.0.releases.borrow().iter().any(|queued| matches!(queued.release, Release::Entry { entry: 5, .. })));
        let again = session.claim(5).expect("закритий ключ звільнив номер");
        drop(again);
        assert!(session.claim(5).is_some(), "кинутий — теж");
        let old = Session::new();
        let stale = old.claim(7).unwrap();
        drop(old);
        futures::executor::block_on(stale.close(false, None));
        assert!(!session.0.releases.borrow().iter().any(|queued| matches!(queued.release, Release::Entry { entry: 7, .. })), "ключ старої сесії не шле новій");
    }

    /// SPEC §48 TS-3.2, PT-4.11: запобіжник, що гасне без запуску,
    /// відпускає копію у свою сесію, навіть якщо запуск ішов в іншій; копію,
    /// яку взяв власник, — ні. Після обриву `release` іде на копії, знайденій
    /// за номером, а не на capability старого з'єднання (PT-5.13).
    #[test]
    fn копія_відпускається_у_свою_сесію() {
        let (ours, other) = (Session::new(), Session::new());
        let (own, foreign, taken) = (guard(1, &ours), guard(2, &other), guard(3, &ours));
        let objects: Vec<_> = [&own, &foreign, &taken].iter().map(|copy| copy.hand_over()).collect();
        assert_eq!(objects.len(), 3);
        drop((own, foreign));
        taken.handed();
        assert_eq!(released(&ours), [1], "своя — своїй сесії, передана — нікому");
        assert_eq!(released(&other), [2], "чужа — своїй");
        let queued = ours.0.releases.borrow().iter().find_map(|queued| match &queued.release {
            Release::Copy { copy, link, .. } => Some((copy.clone(), *link)),
            _ => None,
        });
        let (copy, link) = queued.unwrap();
        let same = ours.copy_object(1, &copy, link);
        assert_eq!(same.client.hook.get_ptr(), copy.client.hook.get_ptr(), "те саме з'єднання — та сама capability");
        ours.unbind();
        let found = ours.copy_object(1, &copy, link);
        assert_ne!(found.client.hook.get_ptr(), copy.client.hook.get_ptr(), "після обриву — знайдена за номером");
    }
}
