//! Сервер протоколу: сесії й обробка з'єднань Pult.
//!
//! Кожна сесія — у своєму потоці зі своїм виконавцем і своїми з'єднаннями
//! Pult: сесії одна з одною не перетинаються, і завислість однієї не
//! зупиняє інших. Головний потік лише приймає з'єднання й за першим рядком
//! вікна віддає їх потоку нової чи наявної сесії. Спільне — у
//! `hub.rs`, буфери файлів — у потоці документів (`docs.rs`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use capnp_rpc::{RpcSystem, rpc_twoparty_capnp, twoparty};
use futures::{AsyncRead, AsyncReadExt as _, AsyncWrite, FutureExt as _};
use mc_proto::convert;
use mc_proto::opsbox_capnp::{docs_hub, opsbox, session};

use crate::hub::{Bus, CloseOutcome, SessionEnd, hub};
use crate::vfs_calls::{path_bytes, put_data};
use crate::session::{ConnId, Holder, Phase, SessionState, WindowId};

/// Шлях VFS з параметра виклику.
macro_rules! path_arg {
    ($params:expr, $getter:ident) => {
        mc_proto::convert::read_path($params.$getter()?)?
    };
}
pub(crate) use path_arg;

thread_local! {
    /// Виконавець потоку: фонові задачі сесії (пересилання ходу операцій)
    /// живуть на ньому ж, бо об'єкти `capnp-rpc` не передаються між потоками.
    static EXECUTOR: RefCell<Option<Rc<smol::LocalExecutor<'static>>>> = const { RefCell::new(None) };
}

/// Задача на потоці, де вона створена.
pub(crate) fn spawn_local(future: impl std::future::Future<Output = ()> + 'static) {
    EXECUTOR.with(|executor| match executor.borrow().as_ref() {
        Some(executor) => executor.spawn(future).detach(),
        None => log::error!("opsbox: задача поза потоком з виконавцем"),
    });
}

/// Крутить `future` на цьому потоці з власним локальним виконавцем.
pub(crate) fn run_thread<T>(future: impl std::future::Future<Output = T>) -> T {
    let executor = Rc::new(smol::LocalExecutor::new());
    EXECUTOR.with(|slot| *slot.borrow_mut() = Some(executor.clone()));
    let result = smol::block_on(executor.run(future));
    EXECUTOR.with(|slot| slot.borrow_mut().take());
    result
}

/// RPC поверх потоку байтів до його кінця: `bootstrap` — наш об'єкт.
/// `kicked` — сесію взяло інше з'єднання (SC-5.2): це з'єднання
/// від'єднується так, що виклики, які вже пішли в його приймачі,
/// завершуються помилкою, а не висять.
pub(crate) async fn serve_rpc<S>(stream: S, bootstrap: capnp::capability::Client, kicked: Option<futures::channel::oneshot::Receiver<()>>)
where
    S: AsyncRead + AsyncWrite + Unpin + 'static,
{
    let (reader, writer) = stream.split();
    let network = twoparty::VatNetwork::new(
        futures::io::BufReader::new(reader),
        futures::io::BufWriter::new(writer),
        rpc_twoparty_capnp::Side::Server,
        Default::default(),
    );
    let rpc = RpcSystem::new(Box::new(network), Some(bootstrap));
    let disconnector = rpc.get_disconnector();
    let mut rpc = rpc.fuse();
    // Відправника кинуто без сигналу — це не відбирання.
    let kicked = async move {
        let signalled = match kicked {
            Some(kicked) => kicked.await.is_ok(),
            None => false,
        };
        if !signalled {
            futures::future::pending::<()>().await;
        }
    };
    let kicked = kicked.fuse();
    futures::pin_mut!(kicked);
    futures::select! {
        ended = rpc => {
            if let Err(err) = ended {
                log::warn!("opsbox: з'єднання: {err}");
            }
            return;
        }
        _ = kicked => {}
    }
    let disconnected = futures::future::join(rpc, disconnector);
    let timeout = smol::Timer::after(Duration::from_secs(2));
    futures::future::select(Box::pin(disconnected), Box::pin(timeout)).await;
}

/// Цикл `serve`: приймає з'єднання, поки Opsbox потрібен.
pub(crate) fn run(listener: std::os::unix::net::UnixListener, socket: mc_paths::instance::OwnedSocket) -> anyhow::Result<()> {
    // Сесії з диска (bigjob screen-cache EK-5.4): незайняті, кожна у своєму
    // потоці; чернетки без пункту — сесією своєї валізи (EK-5.5).
    let mut saved = crate::persist::load_all();
    hub().restored_up_to(crate::persist::max_id(&saved));
    let machine = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default().trim().to_string();
    crate::persist::adopt_orphan_drafts(&mut saved, || hub().next_session(), &machine);
    crate::docs::start_thread(crate::persist::lists(&saved));
    // З'єднання приймаються, лише коли всі підняті сесії вже в хабі: інакше
    // повернення свого вікна не знайшло б своєї сесії.
    let (ready, registered) = std::sync::mpsc::channel();
    let mut waiting = 0;
    for session in saved {
        hub().thread_started();
        let ready = ready.clone();
        let spawned = std::thread::Builder::new().name("opsbox-session".into()).spawn(move || session_thread(None, Some((session, ready))));
        match spawned {
            Ok(_) => waiting += 1,
            Err(_) => hub().thread_ended(),
        }
    }
    for _ in 0..waiting {
        if registered.recv_timeout(Duration::from_secs(5)).is_err() {
            break;
        }
    }
    let result = serve_until_done(listener, socket);
    // Тимчасові каталоги (архіви, копії) — геть разом з Opsbox, крім
    // лишених людині.
    mc_vfs::clean_temp_root();
    result
}

fn serve_until_done(listener: std::os::unix::net::UnixListener, mut socket: mc_paths::instance::OwnedSocket) -> anyhow::Result<()> {
    run_thread(async {
        let mut listener = Rc::new(smol::Async::new(listener)?);
        loop {
            let tick = smol::Timer::after(Duration::from_millis(500)).fuse();
            // Прийом володіє своїм слухачем: після виходу з черги слухач може
            // замінитись новим.
            let accepting = listener.clone();
            let accept = async move { accepting.accept().await }.fuse();
            futures::pin_mut!(tick, accept);
            futures::select! {
                accepted = accept => {
                    let Ok((stream, _)) = accepted else { continue };
                    accept_connection(stream);
                }
                _ = tick => {
                    if !hub().finished() {
                        continue;
                    }
                    // Нових з'єднань більше не буде: сокета нема. Сокет — до
                    // закриття з'єднань: інакше вікно, запущене в ці секунди,
                    // бачить «Cannot start the host process» (codeReview261006
                    // WGF #71). За шляхом лежить лише наш: наступник займає
                    // місце, лише коли вбив нас (P-4.6). Ті, що встигли стати в
                    // чергу ядра, — ще обслужити, і тоді сокет повертається.
                    socket.withdraw();
                    let mut queued = false;
                    while let Ok((stream, _)) = listener.get_ref().accept() {
                        if let Ok(stream) = smol::Async::new(stream) {
                            accept_connection(stream);
                            queued = true;
                        }
                    }
                    if !queued {
                        break;
                    }
                    let rebound = socket.rebind()?;
                    listener = Rc::new(smol::Async::new(rebound)?);
                }
            }
        }
        anyhow::Ok(())
    })
}

/// Прийняте з'єднання — на маршрутизацію; лише свій користувач (P-4.4).
fn accept_connection(stream: smol::Async<std::os::unix::net::UnixStream>) {
    if mc_paths::peer_uid(stream.get_ref()) != Some(mc_paths::uid()) {
        return;
    }
    // Поки з'єднання маршрутизується, Opsbox не виходить.
    hub().thread_started();
    spawn_local(route(stream));
}

/// Перший рядок вікна: нова сесія (`Some(None)`) чи повторне підключення до
/// наявної (P-5.8). Рядка нема — `None`: так закривається з'єднання того,
/// хто лише спитав збірку (P-5.5).
async fn preamble(stream: &smol::Async<std::os::unix::net::UnixStream>) -> Option<Option<u64>> {
    let read = async {
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        let mut reader = stream;
        while line.len() < 64 {
            match reader.read(&mut byte).await {
                Ok(1) if byte[0] == b'\n' => break,
                Ok(1) => line.push(byte[0]),
                _ => break,
            }
        }
        line
    };
    let timeout = smol::Timer::after(Duration::from_secs(5));
    let line = futures::select! {
        line = read.fuse() => line,
        _ = futures::FutureExt::fuse(timeout) => Vec::new(),
    };
    let text = String::from_utf8_lossy(&line);
    if let Some(id) = text.strip_prefix(mc_paths::SESSION_RESUME) {
        return id.trim().parse().ok().map(Some);
    }
    (text == mc_paths::SESSION_NEW).then_some(None)
}

/// З'єднання — потоку сесії: наявної (повторне підключення) чи новому.
/// Спершу — своя збірка: по ній вікно вирішує, чи входити (P-5.5).
async fn route(stream: smol::Async<std::os::unix::net::UnixStream>) {
    let greeting = format!("{}{}\n", mc_paths::OPSBOX_GREETING, mc_proto::BUILD);
    let greeted = futures::AsyncWriteExt::write_all(&mut &stream, greeting.as_bytes()).await.is_ok();
    let resume = if greeted { preamble(&stream).await } else { None };
    let (Some(resume), Ok(stream)) = (resume, stream.into_inner()) else {
        hub().thread_ended();
        return;
    };
    match resume {
        Some(id) => log::info!("connection: resume session {id}"),
        None => log::info!("connection: new session"),
    }
    let stream = match resume {
        Some(id) => match hub().route(id, stream) {
            // Потік сесії взяв з'єднання: окремого потоку не треба.
            Ok(()) => {
                hub().thread_ended();
                return;
            }
            // Сесії нема — нехай новий потік скаже про це `resumeSession`.
            Err(stream) => stream,
        },
        None => stream,
    };
    let spawned = std::thread::Builder::new().name("opsbox-session".into()).spawn(move || session_thread(Some(stream), None));
    if spawned.is_err() {
        hub().thread_ended();
    }
}

/// Потік сесії: її з'єднання, задачі, простій (P-4.7). Сесія з диска
/// (`restored`) приходить без з'єднання: вона незайнята, а потік рахує її
/// простій (EK-5.4).
fn session_thread(first: Option<std::os::unix::net::UnixStream>, restored: Option<(crate::persist::Saved, std::sync::mpsc::Sender<()>)>) {
    run_thread(async move {
        use futures::StreamExt as _;
        let (streams, mut incoming) = futures::channel::mpsc::unbounded();
        let (bus, mut messages) = futures::channel::mpsc::unbounded();
        let local = Rc::new(Local {
            session: RefCell::new(None),
            connections: Cell::new(0),
            next_connection: Cell::new(0),
            kicks: RefCell::new(HashMap::new()),
            streams,
            bus,
            docs: RefCell::new(None),
            releasing: Rc::default(),
        });
        if let Some(first) = first {
            spawn_local(serve_stream(first, local.clone()));
        }
        if let Some((saved, ready)) = restored {
            if let Some(session) = local.restore(saved) {
                session.counted_unsaved().await;
            }
            let _ = ready.send(());
        }
        let mut ticks: u64 = 0;
        loop {
            let tick = futures::FutureExt::fuse(smol::Timer::after(Duration::from_millis(500)));
            futures::pin_mut!(tick);
            futures::select! {
                stream = incoming.next() => if let Some(stream) = stream {
                    spawn_local(serve_stream(stream, local.clone()));
                },
                message = messages.next() => if let Some(message) = message {
                    local.bus(message);
                },
                _ = tick => {
                    ticks += 1;
                    if let Some(session) = local.session() {
                        session.tick();
                        if ticks.is_multiple_of(4) {
                            session.count_unsaved();
                        }
                        // Простій незайнятої сесії — на диск раз на хвилину
                        // (EK-5.3).
                        if ticks.is_multiple_of(120) && matches!(session.phase(), Phase::Abandoned { .. }) {
                            session.persist();
                        }
                    }
                    // Без Pult і без роботи понад добу — закрити (P-4.7).
                    if local.session().is_some_and(|session| session.expired()) {
                        local.close_session(SessionEnd::Idle, None);
                    }
                    if local.connections.get() == 0 && local.session.borrow().is_none() && local.releasing.get() == 0 {
                        break;
                    }
                }
            }
        }
    });
    hub().thread_ended();
}

/// Потік сесії: сама сесія (після `openSession`), з'єднання Pult, вхід
/// повторних підключень і зв'язок із потоком документів.
pub struct Local {
    session: RefCell<Option<Rc<SessionState>>>,
    connections: Cell<usize>,
    /// Номер останнього з'єднання: чиї приймачі знімати при відключенні.
    next_connection: Cell<u64>,
    /// Обірвати з'єднання за номером (вікно, в якого сесію відібрали, S-5.3).
    kicks: RefCell<HashMap<ConnId, futures::channel::oneshot::Sender<()>>>,
    streams: futures::channel::mpsc::UnboundedSender<std::os::unix::net::UnixStream>,
    bus: futures::channel::mpsc::UnboundedSender<Bus>,
    docs: RefCell<Option<docs_hub::Client>>,
    /// Закриття списку сесії, що ще йдуть у потоці документів (EK-4.4).
    releasing: Rc<Cell<usize>>,
}

impl Local {
    fn session(&self) -> Option<Rc<SessionState>> {
        self.session.borrow().clone()
    }

    /// Сесія з диска стає сесією потоку (EK-5.4).
    fn restore(&self, saved: crate::persist::Saved) -> Option<Rc<SessionState>> {
        let id = saved.id;
        let docs = match self.docs(id) {
            Ok(docs) => docs,
            Err(err) => {
                log::warn!("session {id}: {err}");
                return None;
            }
        };
        let session = Rc::new(SessionState::restore(id, docs, &saved));
        *self.session.borrow_mut() = Some(session.clone());
        hub().register(id, session.shared(), self.streams.clone(), self.bus.clone());
        session.tick();
        Some(session)
    }

    /// Документи сесії `session`: з'єднання з потоком документів — при
    /// першій потребі.
    fn docs(&self, session: u64) -> Result<docs_hub::Client, mc_vfs::VfsError> {
        if let Some(docs) = self.docs.borrow().clone() {
            return Ok(docs);
        }
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        if !hub().connect_docs(theirs, session) {
            return Err(mc_vfs::VfsError::Protocol("the documents thread is not running".into()));
        }
        let ours = smol::Async::new(ours)?;
        let (reader, writer) = ours.split();
        let network = twoparty::VatNetwork::new(
            futures::io::BufReader::new(reader),
            futures::io::BufWriter::new(writer),
            rpc_twoparty_capnp::Side::Client,
            Default::default(),
        );
        let mut rpc = RpcSystem::new(Box::new(network), None);
        let docs: docs_hub::Client = rpc.bootstrap(rpc_twoparty_capnp::Side::Server);
        spawn_local(async move {
            let _ = rpc.await;
        });
        *self.docs.borrow_mut() = Some(docs.clone());
        Ok(docs)
    }

    /// Обірвати з'єднання `connection`: сесію взяло інше (S-5.3, SC-4.2).
    fn kick(&self, connection: ConnId) {
        if let Some(kick) = self.kicks.borrow_mut().remove(&connection) {
            let _ = kick.send(());
        }
    }

    /// Закрити сесію потоку з причиною `why`: вихід, простій, F8 — одна дія
    /// (bigjob screen-cache EK-4.4). `reply` дізнається, коли закриття
    /// скінчилось разом зі списком сесії в потоці документів (PT-5.5);
    /// сесії вже нема — `Gone`.
    fn close_session(&self, why: SessionEnd, reply: Option<futures::channel::oneshot::Sender<CloseOutcome>>) {
        let session = self.session.borrow_mut().take();
        let Some(session) = session else {
            if let Some(reply) = reply {
                let _ = reply.send(CloseOutcome::Gone);
            }
            return;
        };
        let release = session.close(why);
        let releasing = self.releasing.clone();
        releasing.set(releasing.get() + 1);
        spawn_local(async move {
            release.await;
            if let Some(reply) = reply {
                let _ = reply.send(CloseOutcome::Closed);
            }
            releasing.set(releasing.get() - 1);
        });
    }

    /// Повідомлення від інших потоків.
    fn bus(&self, message: Bus) {
        match message {
            Bus::Valise { file, content } => {
                let Some(session) = self.session() else { return };
                session.outbox.listener.call(|listener| {
                    let mut request = listener.changed_request();
                    request.get().set_file(file.as_str());
                    request.get().set_content(&content);
                    request.send().promise
                });
            }
            Bus::Close(reply) => {
                // Покинуту сесію закрили зі списку сесій; сесію з вікном — ні
                // (TS-10.2): відповідь каже, чия вона.
                match self.session().map(|session| (session.phase(), session.machine())) {
                    Some((Phase::Abandoned { .. }, _)) => self.close_session(SessionEnd::ClosedFromList, Some(reply)),
                    Some((Phase::Held { .. }, machine)) => {
                        let _ = reply.send(CloseOutcome::Held(machine));
                    }
                    Some((Phase::Closing, _)) | None => {
                        let _ = reply.send(CloseOutcome::Gone);
                    }
                }
            }
        }
    }
}

/// Обслуговує одне з'єднання Pult до його кінця.
async fn serve_stream(stream: std::os::unix::net::UnixStream, local: Rc<Local>) {
    let Ok(stream) = smol::Async::new(stream) else {
        return;
    };
    local.connections.set(local.connections.get() + 1);
    let connection = ConnId(local.next_connection.get() + 1);
    local.next_connection.set(connection.0);
    let held = Rc::new(RefCell::new(None));
    let opsbox: opsbox::Client = capnp_rpc::new_client(OpsboxImpl {
        local: local.clone(),
        held: held.clone(),
        connection,
        machine: RefCell::new(String::new()),
        same_build: Cell::new(false),
    });
    let (kick, kicked) = futures::channel::oneshot::channel();
    local.kicks.borrow_mut().insert(connection, kick);
    // Сесію відібрало інше вікно: з'єднання — геть (S-5.3, SC-5.2).
    serve_rpc(stream, opsbox.client, Some(kicked)).await;
    local.kicks.borrow_mut().remove(&connection);
    // Pult відключився: сесія лишається покинутою (PRD §5), якщо її не
    // взяло вже інше з'єднання.
    let session: Option<Rc<SessionState>> = held.borrow_mut().take();
    if let Some(session) = session {
        session.disconnected(connection);
    }
    local.connections.set(local.connections.get().saturating_sub(1));
}

struct OpsboxImpl {
    local: Rc<Local>,
    /// Номер з'єднання в потоці сесії.
    connection: ConnId,
    /// Сесія, яку взяло це з'єднання.
    held: Rc<RefCell<Option<Rc<SessionState>>>>,
    /// Машина Pult з рукостискання (S-2.2).
    machine: RefCell<String>,
    /// Рукостискання було, і збірка Pult та сама (DR-201).
    same_build: Cell<bool>,
}

/// Чому сесію не взято (SC-3.2).
enum Refusal {
    Busy(String),
    Taken,
    /// Сесію закрив цей процес (PT-5.4).
    Ended(SessionEnd),
    /// Номера процес не знає: Opsbox перезапускався.
    NoSession,
    Version,
    /// Сесію не відкрито: помилка з видом (OP-8.10).
    Failed(mc_vfs::VfsError),
}

/// Сесії `id` у потоці нема: закрита цим процесом — з причиною, інакше
/// процес її не знає (PT-5.4).
fn no_session(id: u64) -> Refusal {
    hub().ended(id).map_or(Refusal::NoSession, Refusal::Ended)
}

impl OpsboxImpl {
    /// Узяти сесію `how` вікном `window` (SC-4.2): вид узяття або відмова.
    fn take(&self, how: mc_proto::opsbox_capnp::take::WhichReader<'_>, window: WindowId) -> Result<Result<(Rc<SessionState>, mc_proto::opsbox_capnp::TakeKind), Refusal>, capnp::Error> {
        use mc_proto::opsbox_capnp::{TakeKind, take};
        if !self.same_build.get() {
            return Ok(Err(Refusal::Version));
        }
        let holder = Holder { connection: self.connection, window };
        match how {
            take::New(_) => {
                // Одна сесія на потік: друга в тому самому потоці нікому не потрібна.
                if self.local.session.borrow().is_some() {
                    return Ok(Err(Refusal::Failed(mc_vfs::VfsError::Protocol("a session is already open on this connection".into()))));
                }
                let id = hub().next_session();
                let docs = match self.local.docs(id) {
                    Ok(docs) => docs,
                    Err(err) => return Ok(Err(Refusal::Failed(err))),
                };
                let session = Rc::new(SessionState::new(id, docs, holder, self.machine.borrow().clone()));
                *self.local.session.borrow_mut() = Some(session.clone());
                hub().register(id, session.shared(), self.local.streams.clone(), self.local.bus.clone());
                session.tick();
                session.persist();
                Ok(Ok((session, TakeKind::Opened)))
            }
            take::Resume(id) => {
                // Головний потік віддав з'єднання потоку цієї сесії (P-5.8).
                let Some(session) = self.local.session().filter(|session| session.id == id) else {
                    return Ok(Err(no_session(id)));
                };
                let owner = match session.phase() {
                    Phase::Held { holder } => holder.window,
                    Phase::Abandoned { window, .. } => window,
                    Phase::Closing => return Ok(Err(no_session(id))),
                };
                // Сесію підхопило інше вікно (S-5.3).
                if window.0 != 0 && owner.0 != 0 && owner != window {
                    return Ok(Err(Refusal::Taken));
                }
                // Те саме вікно, а старого обриву Opsbox ще не помітив: одне
                // з'єднання на сесію — старе геть.
                if let Some(old) = session.holder() {
                    self.local.kick(old.connection);
                }
                session.hold(holder);
                // Opsbox перезапускався: процесів сесії вже нема (EK-5.7).
                let kind = if session.take_restored() { TakeKind::Restored } else { TakeKind::Resumed };
                Ok(Ok((session, kind)))
            }
            take::Pickup(pickup) => {
                let pickup = pickup?;
                // З'єднання прийшло в потік сесії (рядок вікна з її номером, S-5.1).
                let Some(session) = self.local.session().filter(|session| session.id == pickup.get_id()) else {
                    return Ok(Err(no_session(pickup.get_id())));
                };
                match session.phase() {
                    Phase::Closing => return Ok(Err(no_session(pickup.get_id()))),
                    Phase::Held { .. } if !pickup.get_take() => return Ok(Err(Refusal::Busy(session.machine()))),
                    // Сесію забирають в іншого вікна: його з'єднання — геть.
                    Phase::Held { holder: old } => self.local.kick(old.connection),
                    Phase::Abandoned { .. } => {}
                }
                session.take_restored();
                session.set_machine(self.machine.borrow().clone());
                session.hold(holder);
                Ok(Ok((session, TakeKind::PickedUp)))
            }
        }
    }
}

impl opsbox::Server for OpsboxImpl {
    async fn unpacked(
        self: capnp::capability::Rc<Self>,
        _params: opsbox::UnpackedParams,
        mut results: opsbox::UnpackedResults,
    ) -> Result<(), capnp::Error> {
        let valises = hub().unpacked_valises();
        let mut list = results.get().init_valises(valises.len() as u32);
        for (index, valise) in valises.iter().enumerate() {
            list.set(index as u32, valise.as_str());
        }
        Ok(())
    }

    async fn hello(
        self: capnp::capability::Rc<Self>,
        params: opsbox::HelloParams,
        mut results: opsbox::HelloResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        *self.machine.borrow_mut() = params.get_machine().ok().and_then(|m| m.to_str().ok()).unwrap_or_default().to_string();
        self.same_build.set(params.get_build().ok().and_then(|b| b.to_str().ok()) == Some(mc_proto::BUILD));
        let mut results = results.get();
        results.set_build(mc_proto::BUILD);
        let mut host = results.init_host();
        let info = host_info();
        host.set_user(&info.user);
        host.set_hostname(&info.hostname);
        host.set_machine_id(mc_vfs::local_machine_id().unwrap_or_default().as_str());
        host.set_home(&info.home);
        {
            use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
            let home = std::path::PathBuf::from(std::ffi::OsString::from_vec(info.home.clone()));
            if let Ok(real) = home.canonicalize() {
                host.set_home_real(real.as_os_str().as_bytes());
            }
        }
        host.set_uid(info.uid);
        let (euid, groups) = mc_vfs::host::identity();
        host.set_euid(euid);
        {
            let mut list = host.reborrow().init_groups(groups.len() as u32);
            for (i, gid) in groups.iter().enumerate() {
                list.set(i as u32, *gid);
            }
        }
        let users = mc_vfs::host::users();
        write_id_names(host.reborrow().init_users(users.len() as u32), &users);
        let group_names = mc_vfs::host::groups();
        write_id_names(host.reborrow().init_group_names(group_names.len() as u32), &group_names);
        let env: Vec<(String, String)> = std::env::vars().collect();
        let mut list = host.init_env(env.len() as u32);
        for (i, (name, value)) in env.iter().enumerate() {
            let mut item = list.reborrow().get(i as u32);
            item.set_name(name);
            item.set_value(value);
        }
        Ok(())
    }

    async fn take_session(
        self: capnp::capability::Rc<Self>,
        params: opsbox::TakeSessionParams,
        mut results: opsbox::TakeSessionResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let window = WindowId(params.get_window());
        let taken = self.take(params.get_how()?.which()?, window)?;
        let mut results = results.get();
        match taken {
            Ok((session, kind)) => {
                *self.held.borrow_mut() = Some(session.clone());
                results.set_id(session.id);
                results.set_kind(kind);
                if matches!(kind, mc_proto::opsbox_capnp::TakeKind::PickedUp | mc_proto::opsbox_capnp::TakeKind::Restored) {
                    results.set_return_point(&session.return_point.borrow());
                    session.picked_up();
                }
                results.reborrow().init_refusal().init_none();
                results.set_session(capnp_rpc::new_client(SessionImpl(Rc::new(SessionCtx { session, connection: self.connection, local: self.local.clone() }))));
            }
            Err(refusal) => {
                let mut out = results.init_refusal();
                match refusal {
                    Refusal::Busy(machine) => out.set_busy(machine.as_str()),
                    Refusal::Taken => { out.init_taken(); }
                    Refusal::Ended(why) => out.set_ended(match why {
                        SessionEnd::Idle => mc_proto::opsbox_capnp::SessionEnd::Idle,
                        SessionEnd::ClosedFromList => mc_proto::opsbox_capnp::SessionEnd::ClosedFromList,
                        SessionEnd::ClosedByWindow => mc_proto::opsbox_capnp::SessionEnd::ClosedByWindow,
                    }),
                    Refusal::NoSession => { out.init_no_session(); }
                    Refusal::Version => { out.init_version(); }
                    Refusal::Failed(err) => convert::write_error(out.init_failed(), &err),
                }
            }
        }
        Ok(())
    }

    async fn sessions(
        self: capnp::capability::Rc<Self>,
        _: opsbox::SessionsParams,
        mut results: opsbox::SessionsResults,
    ) -> Result<(), capnp::Error> {
        let current = self.local.session().map(|session| session.id);
        // Службові сесії `ops://` іншого Opsbox (без машини в рукостисканні)
        // людині не показуються й не підхоплюються (codeReview261002 #17).
        let sessions: Vec<_> = hub().sessions().into_iter().filter(|(id, shared)| !shared.machine.is_empty() || current == Some(*id)).collect();
        let mut list = results.get().init_sessions(sessions.len() as u32);
        for (index, (id, shared)) in sessions.iter().enumerate() {
            let mut out = list.reborrow().get(index as u32);
            out.set_id(*id);
            out.set_valise(shared.valise.as_deref().unwrap_or_default());
            out.set_name(&shared.name);
            out.set_machine(&shared.machine);
            let (held, detached_at) = match shared.phase {
                Phase::Held { .. } => (true, 0),
                Phase::Abandoned { at, .. } => (false, at),
                Phase::Closing => (false, 0),
            };
            out.set_held(held);
            out.set_current(current == Some(*id));
            out.set_detached_at(detached_at);
            let activity = &shared.activity;
            out.set_idle_left(activity.idle_left);
            out.set_runs(activity.runs);
            out.set_busy_runs(activity.busy_runs);
            out.set_operations(activity.operations);
            out.set_unsaved(activity.unsaved);
            out.set_files(activity.files);
            out.set_lost(activity.lost);
        }
        Ok(())
    }

    async fn close_session(
        self: capnp::capability::Rc<Self>,
        params: opsbox::CloseSessionParams,
        mut results: opsbox::CloseSessionResults,
    ) -> Result<(), capnp::Error> {
        let id = params.get()?.get_id();
        // Лише покинуту, вирішує її потік (SC-4.5); свою сесію вікно
        // закриває на `Session` (PT-5.14). Відповідь — коли сесію справді
        // закрито чи вирішено не закривати (PT-5.5).
        let closed = hub().close(id).await;
        let mut out = results.get().init_result();
        match closed {
            CloseOutcome::Closed => {
                out.init_closed();
            }
            CloseOutcome::Gone => {
                out.init_gone();
            }
            CloseOutcome::Held(machine) => out.set_held(machine.as_str()),
        }
        Ok(())
    }
}

/// Сесія очима з'єднання: те, чим живуть `Session` і всі її capability
/// (SPEC §38 SC-9.1).
pub(crate) struct SessionCtx {
    pub(crate) session: Rc<SessionState>,
    /// З'єднання, яким Pult узяв сесію.
    pub(crate) connection: ConnId,
    /// Потік сесії: закриття своєї сесії (`Session.close`, PT-5.14).
    pub(crate) local: Rc<Local>,
}

/// Об'єкти схеми над `SessionCtx`: поля — через `Deref`.
macro_rules! capabilities {
    ($($name:ident),*) => {$(
        pub(crate) struct $name(pub(crate) Rc<SessionCtx>);

        impl std::ops::Deref for $name {
            type Target = SessionCtx;
            fn deref(&self) -> &SessionCtx {
                &self.0
            }
        }
    )*};
}

capabilities!(SessionImpl, FilesImpl, PanelImpl, ViewerImpl, DocumentsImpl, OperationsImpl, LaunchImpl, VfsImpl, HistoryImpl, ClaudeImpl, ValiseImpl);

impl session::Server for SessionImpl {
    async fn state(
        self: capnp::capability::Rc<Self>,
        _: session::StateParams,
        mut results: session::StateResults,
    ) -> Result<(), capnp::Error> {
        {
            let operations = self.session.operations.borrow();
            let mut list = results.get().init_operations(operations.len() as u32);
            for (index, op) in operations.iter().enumerate() {
                let mut out = list.reborrow().get(index as u32);
                out.set_id(op.id);
                out.set_kind(op.kind);
                out.set_label(op.label.as_str());
                out.set_background(op.background);
                out.set_suspended(op.suspended());
                out.set_started_at(op.started_at);
                mc_proto::convert::write_key(out.reborrow().init_key(), op.key);
                if let Some((errors, aborted)) = op.summary() {
                    out.set_finished(true);
                    out.set_errors(errors);
                    out.set_aborted(aborted);
                }
            }
        }
        let reply = self.session.docs.list_request().send().promise.await?;
        results.get().set_entries(reply.get()?.get_entries()?)?;
        Ok(())
    }

    async fn set_return_point(
        self: capnp::capability::Rc<Self>,
        params: session::SetReturnPointParams,
        _: session::SetReturnPointResults,
    ) -> Result<(), capnp::Error> {
        *self.session.return_point.borrow_mut() = params.get()?.get_text()?.to_vec();
        self.session.persist();
        Ok(())
    }

    async fn held(
        self: capnp::capability::Rc<Self>,
        params: session::HeldParams,
        _: session::HeldResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let copies: Vec<u64> = params.get_copies()?.iter().collect();
        let filters: Vec<u64> = params.get_filters()?.iter().collect();
        let entries = params.get_entries()?;
        self.session.held(&copies, &filters, |mut request| request.set_entries(entries))?.await
    }

    async fn set_command_sink(
        self: capnp::capability::Rc<Self>,
        params: session::SetCommandSinkParams,
        mut results: session::SetCommandSinkResults,
    ) -> Result<(), capnp::Error> {
        let sink = params.get()?.get_sink()?;
        match self.session.command_sink(self.connection, sink) {
            Ok(path) => put_data(results.get().init_result(), Ok(path_bytes(&path))),
            Err(err) => convert::write_error(results.get().init_result().init_err(), &mc_vfs::VfsError::from(err)),
        }
        Ok(())
    }

    async fn runner(
        self: capnp::capability::Rc<Self>,
        params: session::RunnerParams,
        mut results: session::RunnerResults,
    ) -> Result<(), capnp::Error> {
        let params = params.get()?;
        // Runner не стартував — не виняток RPC (він лише для обриву, клієнт
        // читає його як `Lost`), а Runner, що на кожен запуск відповідає
        // причиною (B-145).
        match self.session.runner() {
            Ok(runner) => {
                runner.set_sink(self.connection, params.get_sink()?, params.get_log_limit());
                results.get().set_runner(capnp_rpc::new_client(crate::runner::RunnerImpl { runner, owner: self.connection }));
            }
            Err(err) => results.get().set_runner(capnp_rpc::new_client(crate::runner::FailedRunner { reason: format!("Cannot start the runner: {err}") })),
        }
        Ok(())
    }


    async fn shells(
        self: capnp::capability::Rc<Self>,
        _: session::ShellsParams,
        mut results: session::ShellsResults,
    ) -> Result<(), capnp::Error> {
        // Shells, що не створились (каталог), відповідають причиною на кожен
        // запуск, як Runner (B-145).
        let shells = self.session.shells().map_err(|err| format!("Cannot start the shell: {err}"));
        results.get().set_shells(capnp_rpc::new_client(crate::shell::ShellsImpl { shells, owner: self.connection }));
        Ok(())
    }

    async fn files(
        self: capnp::capability::Rc<Self>,
        _: session::FilesParams,
        mut results: session::FilesResults,
    ) -> Result<(), capnp::Error> {
        results.get().set_files(capnp_rpc::new_client(FilesImpl(self.0.clone())));
        Ok(())
    }

    async fn panel(
        self: capnp::capability::Rc<Self>,
        _: session::PanelParams,
        mut results: session::PanelResults,
    ) -> Result<(), capnp::Error> {
        results.get().set_panel(capnp_rpc::new_client(PanelImpl(self.0.clone())));
        Ok(())
    }

    async fn viewer(
        self: capnp::capability::Rc<Self>,
        _: session::ViewerParams,
        mut results: session::ViewerResults,
    ) -> Result<(), capnp::Error> {
        results.get().set_viewer(capnp_rpc::new_client(ViewerImpl(self.0.clone())));
        Ok(())
    }

    async fn documents(
        self: capnp::capability::Rc<Self>,
        _: session::DocumentsParams,
        mut results: session::DocumentsResults,
    ) -> Result<(), capnp::Error> {
        results.get().set_documents(capnp_rpc::new_client(DocumentsImpl(self.0.clone())));
        Ok(())
    }

    async fn operations(
        self: capnp::capability::Rc<Self>,
        _: session::OperationsParams,
        mut results: session::OperationsResults,
    ) -> Result<(), capnp::Error> {
        results.get().set_operations(capnp_rpc::new_client(OperationsImpl(self.0.clone())));
        Ok(())
    }

    async fn launch(
        self: capnp::capability::Rc<Self>,
        _: session::LaunchParams,
        mut results: session::LaunchResults,
    ) -> Result<(), capnp::Error> {
        results.get().set_launch(capnp_rpc::new_client(LaunchImpl(self.0.clone())));
        Ok(())
    }

    async fn vfs(
        self: capnp::capability::Rc<Self>,
        _: session::VfsParams,
        mut results: session::VfsResults,
    ) -> Result<(), capnp::Error> {
        results.get().set_vfs(capnp_rpc::new_client(VfsImpl(self.0.clone())));
        Ok(())
    }

    async fn history(
        self: capnp::capability::Rc<Self>,
        _: session::HistoryParams,
        mut results: session::HistoryResults,
    ) -> Result<(), capnp::Error> {
        results.get().set_history(capnp_rpc::new_client(HistoryImpl(self.0.clone())));
        Ok(())
    }

    async fn claude(
        self: capnp::capability::Rc<Self>,
        _: session::ClaudeParams,
        mut results: session::ClaudeResults,
    ) -> Result<(), capnp::Error> {
        results.get().set_claude(capnp_rpc::new_client(ClaudeImpl(self.0.clone())));
        Ok(())
    }

    async fn valise(
        self: capnp::capability::Rc<Self>,
        _: session::ValiseParams,
        mut results: session::ValiseResults,
    ) -> Result<(), capnp::Error> {
        results.get().set_valise(capnp_rpc::new_client(ValiseImpl(self.0.clone())));
        Ok(())
    }

    /// Вікно закриває свою сесію: людина вийшла (EK-4.4, PT-5.14). Сесію,
    /// якої це з'єднання вже не тримає (підхопило інше вікно, сесію вже
    /// закрито), — `gone`: для нього її нема (PT-12.29).
    async fn close(self: capnp::capability::Rc<Self>, _: session::CloseParams, mut results: session::CloseResults) -> Result<(), capnp::Error> {
        let own = self.local.session().filter(|session| Rc::ptr_eq(session, &self.session) && session.holder().is_some_and(|holder| holder.connection == self.connection));
        let closed = match own {
            Some(_) => {
                let (reply, answer) = futures::channel::oneshot::channel();
                self.local.close_session(SessionEnd::ClosedByWindow, Some(reply));
                answer.await.unwrap_or(CloseOutcome::Gone)
            }
            None => CloseOutcome::Gone,
        };
        let out = results.get().init_result();
        match closed {
            CloseOutcome::Closed => {
                out.init_closed();
            }
            CloseOutcome::Gone | CloseOutcome::Held(_) => {
                out.init_gone();
            }
        }
        Ok(())
    }
}

pub(crate) fn write_listing(mut out: mc_proto::opsbox_capnp::listing::Builder, listing: &crate::listing::Listing) {
    convert::write_path(out.reborrow().init_path(), &listing.path);
    {
        let mut entries = out.reborrow().init_entries(listing.entries.len() as u32);
        for (i, entry) in listing.entries.iter().enumerate() {
            convert::write_entry(entries.reborrow().get(i as u32), entry);
        }
    }
    if let Some(parent) = &listing.parent {
        convert::write_meta(out.reborrow().init_parent(), parent);
        out.set_has_parent(true);
    }
    if let Some((avail, total)) = listing.free {
        out.set_free_avail(avail);
        out.set_free_total(total);
        out.set_has_free(true);
    }
    if let Some(notice) = &listing.notice {
        out.set_notice(notice);
    }
}

pub(crate) fn write_id_names(mut list: capnp::struct_list::Builder<mc_proto::opsbox_capnp::id_name::Owned>, names: &[(u32, String)]) {
    for (i, (id, name)) in names.iter().enumerate() {
        let mut item = list.reborrow().get(i as u32);
        item.set_id(*id);
        item.set_name(name);
    }
}

struct Host {
    user: String,
    hostname: String,
    home: Vec<u8>,
    uid: u32,
}

fn host_info() -> Host {
    use std::os::unix::ffi::OsStrExt as _;
    let uid = mc_paths::uid();
    Host {
        user: user_name(uid)
            .or_else(|| std::env::var("USER").ok())
            .unwrap_or_else(|| uid.to_string()),
        hostname: std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|h| h.trim().to_string())
            .unwrap_or_default(),
        home: std::env::var_os("HOME").map(|h| h.as_bytes().to_vec()).unwrap_or_default(),
        uid,
    }
}

/// Ім'я користувача з бази системи (`getpwuid_r`).
fn user_name(uid: u32) -> Option<String> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: буфери живі на час виклику, `out` вказує в `pwd` або null.
    let rc = unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc != 0 || out.is_null() {
        return None;
    }
    // SAFETY: `pw_name` вказує в `buf`, рядок закінчується нулем.
    let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) };
    Some(name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use std::task::Poll;

    use super::*;

    /// Процесорний час цього потоку.
    fn thread_cpu() -> Duration {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: clock_gettime пише в нашу структуру.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }

    /// Задача, що чекає на порожній канал, стоїть, хоч її й розбудило щось
    /// інше (B-220): читання впізнає її будильник (`will_wake`) і не будить її
    /// саму. Інакше кожне опитування замовляє наступне — ціле ядро без кінця.
    #[test]
    fn зайве_пробудження_не_крутить_задачу() {
        let (spent, knows_itself) = run_thread(async {
            let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            let mut ours = smol::Async::new(ours).unwrap();
            let (done, answer) = futures::channel::oneshot::channel();
            spawn_local(async move {
                let knows_itself = std::future::poll_fn(|cx| Poll::Ready(cx.waker().clone().will_wake(cx.waker()))).await;
                let _ = done.send(knows_itself);
                let mut byte = [0u8; 1];
                let read = async { drop(futures::AsyncReadExt::read(&mut ours, &mut byte).await) };
                let other = async {
                    smol::Timer::after(Duration::from_millis(50)).await;
                };
                futures::join!(read, other);
            });
            let knows_itself = answer.await.unwrap();
            smol::Timer::after(Duration::from_millis(200)).await;
            let start = thread_cpu();
            smol::Timer::after(Duration::from_millis(500)).await;
            (thread_cpu() - start, knows_itself)
        });
        assert!(spent < Duration::from_millis(100), "за пів секунди чекання набігло {spent:?} процесорного часу");
        assert!(knows_itself, "копія будильника задачі не впізнає його самого");
    }
}
