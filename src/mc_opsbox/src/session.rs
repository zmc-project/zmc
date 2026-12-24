//! Сесія в Opsbox (SPEC §38.4): один об'єкт з одним
//! переліком станів. Особу й стан сесії, які бачать інші потоки (список
//! сесій, рішення «пора виходити»), об'єкт пише в спільну частину сам, на
//! кожному переході; хаб читає її, а не копію.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mc_proto::opsbox_capnp::docs_hub;

use crate::hub::hub;
use crate::server::spawn_local;

/// Номер з'єднання в потоці сесії.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConnId(pub u64);

/// Номер вікна Pult (S-5.3); 0 — невідоме.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WindowId(pub u64);

/// Хто тримає сесію: з'єднання й вікно, що ним прийшло (SC-4.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holder {
    pub connection: ConnId,
    pub window: WindowId,
}

/// Стан сесії (SC-4.1).
#[derive(Clone, Debug)]
pub enum Phase {
    /// Сесію тримає вікно.
    Held { holder: Holder },
    /// Вікна нема: відколи йде простій (з останньої роботи), скільки його
    /// набралось раніше — до перезапуску Opsbox (bigjob screen-cache EK-5.8),
    /// коли вікно пішло (секунди Unix) і яке вікно тримало останнім.
    Abandoned { since: Instant, carried: Duration, at: i64, window: WindowId },
    /// Сесія закривається: узяти її вже не можна.
    Closing,
}

/// Що працює в сесії — знімок такту (SC-4.4): міняється безперервно.
#[derive(Clone, Debug, Default)]
pub struct Activity {
    /// Лічильники — для списку сесій у Pult (S-2.1).
    pub runs: u32,
    pub busy_runs: u32,
    pub operations: u32,
    pub unsaved: u32,
    /// Пункти списку й змінені буфери, що пропадуть із закриттям сесії
    /// (bigjob screen-cache EK-7.4, EK-7.5).
    pub files: u32,
    pub lost: u32,
    /// Скільки секунд до закриття за простоєм; -1 — не закриється.
    pub idle_left: i64,
}

/// Сесія очима інших потоків.
#[derive(Clone, Debug)]
pub struct Shared {
    /// Валіза сесії (UUID); `None` — сесія без валізи.
    pub valise: Option<String>,
    /// Назва валізи й машина Pult — для списку сесій (S-2.2).
    pub name: String,
    pub machine: String,
    pub phase: Phase,
    pub activity: Activity,
}

/// Скільки живе сесія без Pult, у якій нічого не працює (P-4.7).
pub(crate) const IDLE_SESSION: Duration = Duration::from_secs(24 * 60 * 60);

/// Простій незайнятої сесії: накопичений до перезапуску й поточний.
fn idle_of(phase: &Phase) -> Duration {
    match phase {
        Phase::Abandoned { since, carried, .. } => *carried + since.elapsed(),
        _ => Duration::ZERO,
    }
}

/// Секунди Unix зараз.
fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Сесія (P-5.1…P-5.8).
pub struct SessionState {
    pub(crate) id: u64,
    shared: Arc<Mutex<Shared>>,
    /// Runner сесії (SPEC §37): з першого виклику `runner`.
    pub(crate) runner: RefCell<Option<Rc<crate::runner::Runner>>>,
    /// Shells сесії (shell-layer SL-3.11): з першого виклику `shells`.
    pub(crate) shells: RefCell<Option<Rc<crate::shell::Shells>>>,
    /// Сокет командного інтерфейсу сесії (P-6.7).
    pub(crate) commands: RefCell<Option<crate::commands::Commands>>,
    /// Документи сесії в потоці документів (P-6.3, P-5.8).
    pub(crate) docs: docs_hub::Client,
    /// Файлові операції сесії, що йдуть (P-4.7, S-3.2).
    pub(crate) operations: RefCell<Vec<Rc<crate::ops::Running>>>,
    next_operation: Cell<u64>,
    /// Точка повернення вікна (S-2.3), як її прислав Pult.
    pub(crate) return_point: RefCell<Vec<u8>>,
    /// Пункти зі зміненим буфером (S-2.1), усі пункти й змінені буфери, що
    /// пропадуть із закриттям сесії (EK-7.4, EK-7.5).
    unsaved: Cell<u32>,
    files: Cell<u32>,
    lost: Cell<u32>,
    /// Приймач змін валізи.
    pub(crate) outbox: Rc<crate::valise::Outbox>,
    /// Копії місць для програм (bigjob entities EN-4).
    pub(crate) copies: Rc<crate::copies::Copies>,
    /// Команди фільтрованого перегляду (EN-5).
    pub(crate) filters: crate::filter::Filters,
    /// Сесію піднято з диска (EK-5.4), і своє вікно її ще не брало: його
    /// повернення — `restored`, процесів сесії вже нема.
    restored: Cell<bool>,
}

impl SessionState {
    /// Нова сесія, яку тримає `holder`.
    pub fn new(id: u64, docs: docs_hub::Client, holder: Holder, machine: String) -> Self {
        let shared = Shared { valise: None, name: String::new(), machine, phase: Phase::Held { holder }, activity: Activity::default() };
        Self {
            id,
            shared: Arc::new(Mutex::new(shared)),
            runner: RefCell::new(None),
            shells: RefCell::new(None),
            commands: RefCell::new(None),
            docs,
            operations: RefCell::new(Vec::new()),
            next_operation: Cell::new(0),
            return_point: RefCell::new(Vec::new()),
            unsaved: Cell::new(0),
            files: Cell::new(0),
            lost: Cell::new(0),
            outbox: Default::default(),
            copies: Default::default(),
            filters: Default::default(),
            restored: Cell::new(false),
        }
    }

    /// Сесія з диска (EK-5.4): незайнята, з номером, валізою, точкою
    /// повернення й накопиченим простоєм; список — у потоці документів.
    pub fn restore(id: u64, docs: docs_hub::Client, saved: &crate::persist::Saved) -> Self {
        let file = &saved.session;
        let phase = Phase::Abandoned {
            since: Instant::now(),
            carried: Duration::from_secs(file.idle),
            at: if file.abandoned == 0 { unix_now() } else { file.abandoned },
            window: WindowId(file.window),
        };
        let state = Self::new(id, docs, Holder { connection: ConnId(0), window: WindowId(file.window) }, file.machine.clone());
        state.with(|shared| {
            shared.valise = (!file.valise.is_empty()).then(|| file.valise.clone());
            shared.name = file.name.clone();
            shared.phase = phase;
        });
        *state.return_point.borrow_mut() = saved.point.clone();
        state.restored.set(true);
        state
    }

    /// Повернення свого вікна до сесії з диска: процесів уже нема (EK-5.6).
    /// Лише раз.
    pub fn take_restored(&self) -> bool {
        self.restored.replace(false)
    }

    /// Сесія — на диск (EK-5.3): службова (без машини, `ops://`) і та, що
    /// закривається, — ні.
    pub fn persist(&self) {
        let (file, write) = self.with(|shared| {
            let (window, abandoned) = match &shared.phase {
                Phase::Held { holder } => (holder.window.0, 0),
                Phase::Abandoned { window, at, .. } => (window.0, *at),
                Phase::Closing => (0, 0),
            };
            let file = crate::persist::SessionFile {
                valise: shared.valise.clone().unwrap_or_default(),
                name: shared.name.clone(),
                machine: shared.machine.clone(),
                window,
                abandoned,
                idle: idle_of(&shared.phase).as_secs(),
            };
            (file, !shared.machine.is_empty() && !matches!(shared.phase, Phase::Closing))
        });
        if write {
            crate::persist::write_session(self.id, file, self.return_point.borrow().clone());
        }
    }

    /// Спільна частина — для хаба.
    pub fn shared(&self) -> Arc<Mutex<Shared>> {
        self.shared.clone()
    }

    fn with<R>(&self, f: impl FnOnce(&mut Shared) -> R) -> R {
        let mut shared = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut shared)
    }

    pub fn phase(&self) -> Phase {
        self.with(|shared| shared.phase.clone())
    }

    /// Хто тримає сесію; `None` — ніхто.
    pub fn holder(&self) -> Option<Holder> {
        match self.phase() {
            Phase::Held { holder } => Some(holder),
            _ => None,
        }
    }

    /// Сесію тримає `holder` (SC-4.2).
    pub fn hold(&self, holder: Holder) {
        self.with(|shared| shared.phase = Phase::Held { holder });
        self.tick();
        self.persist();
    }

    /// З'єднання скінчилось: якщо сесію тримало воно — сесія покинута.
    /// Кого вже змінило інше з'єднання (повернення, підхоплення), — не
    /// чіпає.
    pub fn release(&self, connection: ConnId) {
        let released = self.with(|shared| match shared.phase {
            Phase::Held { holder } if holder.connection == connection => {
                shared.phase = Phase::Abandoned { since: Instant::now(), carried: Duration::ZERO, at: unix_now(), window: holder.window };
                true
            }
            _ => false,
        });
        if released {
            self.tick();
            self.persist();
        }
    }

    /// З'єднання `connection` скінчилось (SC-5.3): його приймачі — геть
    /// усюди, а сесія покинута, якщо тримало її воно.
    pub fn disconnected(&self, connection: ConnId) {
        if let Some(commands) = self.commands.borrow().as_ref() {
            commands.clear_sink(connection);
        }
        for op in self.operations.borrow().iter() {
            op.disconnected(connection);
        }
        if let Some(runner) = self.runner.borrow().as_ref() {
            runner.disconnected(connection);
        }
        if let Some(shells) = self.shells.borrow().as_ref() {
            shells.disconnected(connection);
        }
        self.filters.disconnected(connection);
        self.release(connection);
    }

    pub fn machine(&self) -> String {
        self.with(|shared| shared.machine.clone())
    }

    pub fn set_machine(&self, machine: String) {
        self.with(|shared| shared.machine = machine);
        self.persist();
    }

    pub fn set_name(&self, name: String) {
        self.with(|shared| shared.name = name);
        self.persist();
    }

    pub fn valise(&self) -> Option<String> {
        self.with(|shared| shared.valise.clone())
    }

    pub fn set_valise(&self, valise: String) {
        self.with(|shared| shared.valise = Some(valise));
        self.persist();
    }

    /// Ключ чернеток сесії (P-6.3): UUID валізи чи `none`.
    pub fn drafts_key(&self) -> String {
        self.valise().unwrap_or_else(|| "none".to_string())
    }

    /// Такт потоку (S-2.1, S-2.4): що працює й скільки до закриття за
    /// простоєм — у спільну частину.
    pub fn tick(&self) {
        // Кінець ходу chat без вікна — позначка S-2.4.
        let abandoned = self.with(|shared| matches!(shared.phase, Phase::Abandoned { .. }));
        if let Some(runner) = self.runner.borrow().as_ref() {
            for run in runner.runs() {
                run.watch_turn(abandoned);
            }
        }
        let busy = self.busy();
        let runs = self.runner.borrow().as_ref().map_or(0, |runner| runner.runs().len()) as u32;
        // «N commands running» — Run'и і зайняті Shells разом (SL-14.3).
        let busy_runs = self.busy_run_count() as u32;
        // Скінчена операція не рахується (§0.4, п. 5).
        let operations = self.operations.borrow().iter().filter(|op| op.summary().is_none()).count() as u32;
        let (unsaved, files, lost) = (self.unsaved.get(), self.files.get(), self.lost.get());
        self.with(|shared| {
            let idle_left = match shared.phase {
                Phase::Abandoned { .. } if !busy => IDLE_SESSION.saturating_sub(idle_of(&shared.phase)).as_secs() as i64,
                _ => -1,
            };
            shared.activity = Activity { runs, busy_runs, operations, unsaved, files, lost, idle_left };
        });
    }

    /// Скільки пунктів списку сесії зі зміненим буфером — з потоку
    /// документів.
    pub fn count_unsaved(self: &Rc<Self>) {
        spawn_local(self.clone().counted_unsaved());
    }

    /// Те саме, що й `count_unsaved`, з очікуванням: сесія з диска має
    /// лічбу ще до першого списку сесій (EK-5.4).
    pub async fn counted_unsaved(self: Rc<Self>) {
        let list = self.docs.list_request().send().promise;
        let closing = self.docs.closing_request().send().promise;
        let counted = list.await.ok().and_then(|reply| {
            let entries = reply.get().ok()?.get_entries().ok()?;
            Some((entries.iter().filter(|entry| entry.get_dirty()).count() as u32, entries.len()))
        });
        let lost = closing.await.ok().and_then(|reply| Some(reply.get().ok()?.get_entries().ok()?.len()));
        if let Some((unsaved, files)) = counted {
            self.unsaved.set(unsaved);
            self.files.set(files);
        }
        if let Some(lost) = lost {
            self.lost.set(lost);
        }
        self.tick();
    }

    /// Нова файлова операція сесії (S-3.2).
    /// Скінчена операція лишає підсумок, доки вікно не забере його
    /// `Operation.forget` (§0.4, п. 5; PT-6.27); з кінцем сесії він зникає
    /// разом з нею.
    ///
    /// Повтор ключа `key` (PT-6.1): та сама операція новому приймачу, як
    /// `attach`, — другої не запускається.
    pub fn start_operation(self: &Rc<Self>, key: mc_proto::convert::RequestKey, job: crate::ops::Job, label: String, background: bool, owner: ConnId, sink: mc_proto::opsbox_capnp::operation_sink::Client) -> (mc_proto::opsbox_capnp::operation::Client, u64) {
        let known = key.is_some().then(|| self.operations.borrow().iter().find(|op| op.key == key).cloned()).flatten();
        if let Some(running) = known {
            return (running.attach(owner, sink), running.id);
        }
        let id = self.next_operation.get() + 1;
        self.next_operation.set(id);
        let running = crate::ops::start(id, key, job, label, background, owner, sink, Rc::downgrade(self));
        let operation = running.operation();
        self.operations.borrow_mut().push(running);
        (operation, id)
    }

    /// Команда фільтрованого перегляду (EN-5.2): копії вікна `copies`
    /// переходять до неї в мить, коли Opsbox прийняв запит, перевірені, як у
    /// `Runner.run` (PT-2.35); не запустилась — квитки падають (TS-3.2). Свій
    /// кінець повертає копії, а файл виводу лишається до `Filter.forget`.
    pub async fn start_filter(&self, command: &str, cwd: &std::path::Path, conn: ConnId, sink: mc_proto::opsbox_capnp::filter_sink::Client, copies: &[mc_proto::opsbox_capnp::copy::Client]) -> mc_vfs::VfsResult<Rc<crate::filter::FilterCore>> {
        let copies = self.copies.take(copies, "Viewer.runFiltered").await?;
        self.filters.start(command, cwd, conn, sink, copies)
    }

    /// Закрита сесія нічого не створює знову (WB-5.3, R-513): запит, що
    /// розминувся з `close`, дістає відмову, а не новий Runner, Shells чи
    /// сокет команд, що жили б до кінця з'єднання.
    fn open(&self) -> std::io::Result<()> {
        if self.with(|shared| matches!(shared.phase, Phase::Closing)) {
            return Err(std::io::Error::other("the session is closed"));
        }
        Ok(())
    }

    /// Runner сесії: з першого запиту (SPEC §37), зшитий із сокетом команд.
    pub fn runner(&self) -> std::io::Result<Rc<crate::runner::Runner>> {
        self.open()?;
        let existing = self.runner.borrow().clone();
        let runner = match existing {
            Some(runner) => runner,
            None => {
                let files = self.valise().and_then(|id| hub().known_files(&id));
                let runner = crate::runner::Runner::new(self.id, files.as_ref(), self.copies.clone())?;
                *self.runner.borrow_mut() = Some(runner.clone());
                runner
            }
        };
        self.stitch();
        Ok(runner)
    }

    /// Сокет команд сесії (P-6.7): з першого запиту; Pult з'єднання `conn`
    /// приймає її команди. Шлях сокета.
    pub fn command_sink(self: &Rc<Self>, conn: ConnId, sink: mc_proto::opsbox_capnp::command_sink::Client) -> std::io::Result<std::path::PathBuf> {
        self.open()?;
        if self.commands.borrow().is_none() {
            let bound = crate::commands::Commands::bind(self)?;
            *self.commands.borrow_mut() = Some(bound);
        }
        let path = {
            let commands = self.commands.borrow();
            let commands = commands.as_ref().expect("щойно прив'язано");
            // Вікно, що тримає сесію: повтор викликів — лише йому (PT-7.4).
            let window = self.holder().map(|holder| holder.window).unwrap_or_default();
            commands.set_sink(conn, window, sink);
            commands.path.clone()
        };
        self.stitch();
        Ok(path)
    }

    /// Shells сесії (shell-layer SL-3.11): з першого запиту, зшиті з сокетом
    /// команд.
    pub fn shells(&self) -> std::io::Result<Rc<crate::shell::Shells>> {
        self.open()?;
        let existing = self.shells.borrow().clone();
        let shells = match existing {
            Some(shells) => shells,
            None => {
                let shells = crate::shell::Shells::new(self.id)?;
                *self.shells.borrow_mut() = Some(shells.clone());
                shells
            }
        };
        self.stitch();
        Ok(shells)
    }

    /// Runner, Shells і сокет команд — одне місце зшиття (TS-4.1): `zmc-cmd`
    /// у Runs і Shells говорить із сокетом цієї сесії.
    fn stitch(&self) {
        let commands = self.commands.borrow();
        let socket = commands.as_ref().map(|commands| commands.path.as_path());
        if let Some(runner) = self.runner.borrow().as_ref() {
            runner.set_socket(socket);
        }
        if let Some(shells) = self.shells.borrow().as_ref() {
            shells.set_socket(socket);
        }
    }

    /// Сесію підхопило інше вікно (S-5.2, TS-4.1): копії старого вікна —
    /// геть, його переглядачі не відновлюються (EN-4.5, EN-5.2). Документи
    /// старого вікна закриває Pult (`adopt_documents`).
    pub fn picked_up(&self) {
        self.copies.picked_up();
        self.filters.forget_all();
        // Виклики `zmc-cmd`, що чекали старого вікна, — статус 1 (PT-7.4).
        if let (Some(commands), Some(holder)) = (self.commands.borrow().as_ref(), self.holder()) {
            commands.taken_by(holder.window);
        }
    }

    /// Звірка після повернення у свою сесію (§0.4, п. 6; TS-4.1): копії й
    /// команди фільтрованого перегляду, яких вікно не тримає, — геть. Пункти
    /// звіряє потік документів: репліки пунктів без екрана йдуть.
    pub fn held(&self, copies: &[u64], filters: &[u64], entries: impl FnOnce(docs_hub::held_params::Builder<'_>) -> capnp::Result<()>) -> capnp::Result<futures::future::LocalBoxFuture<'static, capnp::Result<()>>> {
        self.copies.held(copies);
        self.filters.held(filters);
        let mut request = self.docs.held_request();
        entries(request.get())?;
        let sent = request.send().promise;
        Ok(Box::pin(async move { sent.await.map(drop) }))
    }

    /// Підсумок скінченої операції застосовано (`Operation.forget`): геть.
    pub fn forget_operation(&self, id: u64) {
        self.operations.borrow_mut().retain(|op| op.id != id || op.summary().is_none());
    }

    /// У сесії щось працює — Run, зайнятий Shell чи операція; операція, що
    /// чекає відповіді людини, роботою не вважається. Одне визначення
    /// (OP-8.8): за ним рахується простій сесії.
    fn busy(&self) -> bool {
        self.operations.borrow().iter().any(|op| op.working()) || self.busy_run_count() > 0
    }

    /// Runs, що працюють (SH-14.5), і зайняті Shells (SL-3.11).
    fn busy_run_count(&self) -> usize {
        self.runner.borrow().as_ref().map_or(0, |runner| runner.working()) + self.shells.borrow().as_ref().map_or(0, |shells| shells.busy())
    }

    /// Пора закрити: без вікна й без роботи довше за `IDLE_SESSION`. Робота
    /// скидає простій на нуль — і накопичений до перезапуску теж (EK-5.8).
    /// Службова сесія `ops://` (без машини) з операцією, що не скінчилась, —
    /// зайнята й тоді, коли операція чекає відповіді: людина, що відповість,
    /// — у таборі, який підключиться знову (PT-6.5).
    pub fn expired(&self) -> bool {
        let service = self.with(|shared| shared.machine.is_empty());
        let busy = self.busy() || (service && self.operations.borrow().iter().any(|op| op.summary().is_none()));
        self.with(|shared| match &mut shared.phase {
            Phase::Abandoned { since, carried, .. } if busy => {
                *since = Instant::now();
                *carried = Duration::ZERO;
                false
            }
            phase @ Phase::Abandoned { .. } => idle_of(phase) >= IDLE_SESSION,
            _ => false,
        })
    }

    /// Закрити сесію з причиною `why` (закриття вікна, PRD §9; простій, P-4.7;
    /// F8), і процес її пам'ятає (PT-5.4): операції скасовуються, Runs, що
    /// працюють, закінчуються, сокет команд зникає, список відкритих файлів
    /// закривається (bigjob screen-cache EK-4.4).
    /// Один прохід по членах (TS-4.1). Результат — закриття списку в потоці
    /// документів: потік сесії не завершується, доки воно не скінчилось,
    /// інакше запит пропаде разом із потоком, а список, чернетки й каталог
    /// сесії лишаться.
    pub fn close(&self, why: crate::hub::SessionEnd) -> impl std::future::Future<Output = ()> + 'static {
        self.with(|shared| shared.phase = Phase::Closing);
        hub().unregister(self.id, why);
        for op in self.operations.borrow_mut().drain(..) {
            op.close();
        }
        self.runner.borrow_mut().take();
        // Close — `SIGHUP` групі кожного Shell (SL-3.11, SL-14.2).
        self.shells.borrow_mut().take();
        self.commands.borrow_mut().take();
        self.filters.forget_all();
        self.copies.close();
        let release = self.docs.release_request().send().promise;
        async move {
            let _ = release.await;
        }
    }
}
