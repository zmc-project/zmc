//! Runner сесії очима Pult (SPEC §37 SH-12): запуск Runs, події
//! Run у каналі, вивід на вимогу, доповнення, полотно Run screen.

use crate::asked::{Ask as _, AskStream as _};
use crate::Deliver as _;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use futures::channel::{mpsc, oneshot};
use mc_proto::convert;
use mc_proto::opsbox_capnp::{run, run_sink, runner, runner_sink};
use mc_vfs::{VfsError, VfsResult};

use mc_proto::opsbox_capnp as wire;

/// Звідки запуск (SH-4.1); `Clone` — клон проєкту (SL-10.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Prompt,
    EnterOnFile,
    FileAction,
    UserMenu,
    Chat,
    Clone,
}

/// Стан Run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    Waiting,
    Reading,
    Finished,
}

impl From<Origin> for wire::Origin {
    fn from(origin: Origin) -> Self {
        match origin {
            Origin::Prompt => wire::Origin::Prompt,
            Origin::EnterOnFile => wire::Origin::EnterOnFile,
            Origin::FileAction => wire::Origin::FileAction,
            Origin::UserMenu => wire::Origin::UserMenu,
            Origin::Chat => wire::Origin::Chat,
            Origin::Clone => wire::Origin::Clone,
        }
    }
}

impl From<wire::Origin> for Origin {
    fn from(origin: wire::Origin) -> Self {
        match origin {
            wire::Origin::Prompt => Origin::Prompt,
            wire::Origin::EnterOnFile => Origin::EnterOnFile,
            wire::Origin::FileAction => Origin::FileAction,
            wire::Origin::UserMenu => Origin::UserMenu,
            wire::Origin::Chat => Origin::Chat,
            wire::Origin::Clone => Origin::Clone,
        }
    }
}

impl From<wire::RunState> for RunState {
    fn from(state: wire::RunState) -> Self {
        match state {
            wire::RunState::Running => RunState::Running,
            wire::RunState::Waiting => RunState::Waiting,
            wire::RunState::Reading => RunState::Reading,
            wire::RunState::Finished => RunState::Finished,
        }
    }
}

use crate::frame::Frames;
use crate::{Host, rpc};

pub(crate) fn os_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
}

/// Подія сесії, не прив'язана до Run.
pub enum RunnerEvent {
    /// Історія bash валізи: рядки від старих до нових.
    History(Vec<String>),
    /// Бюджет Runs забув ці скінчені Runs (SH-4.8).
    Forgotten(Vec<u64>),
}

/// Подія Run.
#[derive(Debug)]
pub enum RunEvent {
    Started { pid: u32, started_at: i64, log: PathBuf },
    /// Програма забрала весь екран (`true`) чи відпустила.
    Screen { full: bool, seq: u64 },
    Waiting { question: String, has_question: bool, secret: bool },
    Answered,
    Finished(Finished),
    /// Run зник за обрив: Opsbox його вже не має (забутий за бюджетом,
    /// EN-8.3). Дзеркало закрито — як після кінця.
    Gone,
    /// Копії Run не вдалося повернути на місце (bigjob entities EN-4.4):
    /// їх лишено людині.
    CopiesReturned(Vec<CopyFailure>),
    /// На Ctl-z програма віддала термінал; Opsbox її вже розбудив, і вона
    /// працює далі (SH-4.10).
    Suspended,
}

impl RunEvent {
    /// Номер стану terminal Run (NF-2.4), як `ShellEvent::seq`.
    pub fn seq(&self) -> u64 {
        match self {
            RunEvent::Screen { seq, .. } => *seq,
            RunEvent::Finished(finished) => finished.seq,
            _ => 0,
        }
    }
}

/// Розбір рядка з Prompt (`Runner::parse`, SPEC prompt-commitment PC-4.2):
/// рядок після розширення історії й що з ним робити.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    /// Повний — віддати Run.
    Complete(String),
    /// Неповний — лишити в Prompt, чекати продовження.
    Incomplete(String),
    /// `:p` — лише показати розширений рядок.
    Print(String),
    /// Розширення не вдалось — текст bash.
    Failed(String),
}

/// Невдале повернення копії: місце, помилка, де лишено копію.
#[derive(Clone, Debug)]
pub struct CopyFailure {
    pub place: mc_vfs::VfsPath,
    pub error: mc_vfs::VfsError,
    pub kept: PathBuf,
}

/// Чим скінчився Run (CE-4.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exit {
    /// Код, який дав Opsbox (сигнал — `128 + n`, TM-2.2).
    Code(i32),
    /// Run скінчився не сам: загинув разом із процесом Opsbox (PT-2.21);
    /// причина — словами. Живе лише в Pult, протоколом не їздить.
    Lost(String),
}

impl Default for Exit {
    fn default() -> Self {
        Exit::Code(0)
    }
}

impl Exit {
    /// Не успіх: код не 0 чи Run загинув.
    pub fn failed(&self) -> bool {
        !matches!(self, Exit::Code(0))
    }

    /// Код виходу; загиблий Run коду не має.
    pub fn code(&self) -> Option<i32> {
        match self {
            Exit::Code(code) => Some(*code),
            Exit::Lost(_) => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Finished {
    pub exit: Exit,
    pub ended_at: i64,
    /// Рядків виводу (SH-4.7).
    pub lines: u32,
    pub leftovers: Vec<u32>,
    /// Номер стану terminal Run (NF-2.4).
    pub seq: u64,
}

/// Run у списку Runner.
#[derive(Clone, Debug)]
pub struct RunInfo {
    pub id: u64,
    pub cmd: String,
    pub dir: PathBuf,
    pub origin: Origin,
    pub prompt: String,
    pub started_at: i64,
    pub ended_at: i64,
    pub exit: i32,
    pub state: RunState,
    pub lines: u32,
    pub keep_output: bool,
    pub dropped: bool,
    /// Файл виводу на хості.
    pub log: PathBuf,
    /// Мітка chat, з якою Run запущено (`RunSpec::chat`).
    pub chat: String,
    /// Ключ запиту `run` (PT-4.1).
    pub key: crate::RequestKey,
    /// Змінене без вікна (S-2.4): у chat без вікна закінчився хід.
    pub changed: bool,
}

/// Що запустити.
pub struct RunSpec {
    pub cmd: String,
    pub dir: PathBuf,
    pub origin: Origin,
    pub keep_output: bool,
    pub cols: u16,
    pub rows: u16,
    pub palette: Option<Palette>,
    pub prompt: String,
    /// Програми, вивід яких Runs не зберігає (SH-9.4); розпізнає Opsbox.
    pub log_exceptions: Vec<String>,
    /// Мітка chat Claude Code від вікна; Opsbox її лише зберігає й віддає в
    /// `RunInfo` (порожньо — не chat).
    pub chat: String,
}

/// Палітра теми Pult (SH-10.4): 16 кольорів, передній план, тло.
#[derive(Clone, Debug, Default)]
pub struct Palette {
    pub colors: Vec<[u8; 3]>,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
}

pub(crate) fn write_palette(mut out: mc_proto::opsbox_capnp::palette::Builder, palette: &Palette) {
    let mut colors = out.reborrow().init_colors(palette.colors.len() as u32);
    for (index, [r, g, b]) in palette.colors.iter().enumerate() {
        let mut color = colors.reborrow().get(index as u32);
        color.set_r(*r);
        color.set_g(*g);
        color.set_b(*b);
    }
    let mut fg = out.reborrow().init_fg();
    fg.set_r(palette.fg[0]);
    fg.set_g(palette.fg[1]);
    fg.set_b(palette.fg[2]);
    let mut bg = out.init_bg();
    bg.set_r(palette.bg[0]);
    bg.set_g(palette.bg[1]);
    bg.set_b(palette.bg[2]);
}

/// Відповідь доповнення (SH-7.2).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Completion {
    /// Параметри: `nospace`, `filenames`, `dirnames`, `default`, `plusdirs`, `noquote`.
    pub options: Vec<String>,
    /// З якого знака рядка заміняти слово.
    pub word_start: usize,
    /// Відкрита лапка слова.
    pub quote: String,
    pub candidates: Vec<String>,
}

impl Completion {
    pub fn has(&self, option: &str) -> bool {
        self.options.iter().any(|o| o == option)
    }

    /// Варіанти — імена файлів: екранувати, каталогу — `/` (B-158). Як
    /// `rl_filename_completion_desired` readline: лише `filenames`, разом із
    /// тим, що драйвер ставить сам, коли спрацювало запасне `-o default` чи
    /// `-o dirnames`, і `plusdirs`. Саме `-o default` у специфікації ще не
    /// каже, що варіанти — файли: `git stat` → `status`, не `status\ `.
    pub fn filenames(&self) -> bool {
        self.has("filenames") || self.has("plusdirs")
    }

    pub(crate) fn parse(answer: &[u8]) -> Self {
        let mut fields = answer.split(|b| *b == 0);
        let text = |f: Option<&[u8]>| String::from_utf8_lossy(f.unwrap_or_default()).into_owned();
        let options = text(fields.next()).split(',').filter(|o| !o.is_empty()).map(str::to_string).collect();
        let word_start = text(fields.next()).parse().unwrap_or(0);
        let quote = text(fields.next());
        let candidates = fields.filter(|f| !f.is_empty()).map(|f| String::from_utf8_lossy(f).into_owned()).collect();
        Self { options, word_start, quote, candidates }
    }
}

#[derive(Clone)]
pub struct RunnerHandle {
    client: runner::Client,
}

#[derive(Clone)]
pub struct RunHandle {
    client: run::Client,
    /// Ввід Run — об'єкт-потік (PT-2.38), узятий конвеєром.
    input: mc_proto::opsbox_capnp::input::Client,
}

impl RunHandle {
    pub(crate) fn new(client: run::Client) -> Self {
        let input = client.input_request().pipe().get_input();
        Self { client, input }
    }
}

impl Host {
    /// Runner сесії; події сесії — у каналі.
    pub fn runner(&self, log_limit: u64) -> (RunnerHandle, mpsc::UnboundedReceiver<RunnerEvent>) {
        let (events, received) = mpsc::unbounded();
        (self.runner_into(log_limit, events), received)
    }

    /// Runner сесії, чиї події йдуть у наявний канал (дзеркало сесії
    /// переживає з'єднання, EN-8).
    pub(crate) fn runner_into(&self, log_limit: u64, events: mpsc::UnboundedSender<RunnerEvent>) -> RunnerHandle {
        let mut request = self.session().runner_request();
        request.get().set_sink(capnp_rpc::new_client(RunnerSink(events)));
        request.get().set_log_limit(log_limit);
        RunnerHandle { client: request.pipe().get_runner() }
    }
}

/// Дзеркало Run у сесії (EN-8, правило дзеркал §0.4): номер, поточний
/// об'єкт протоколу й канал подій, що переживає з'єднання. Pult слухає
/// канал один раз; на новому з'єднанні дзеркало підключається саме (SPEC
/// transitions TS-13.2).
#[derive(Clone)]
pub struct RunMirror(std::rc::Rc<RunMirrorInner>);

/// Чи є з'єднання в Run (TS-13.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Link {
    /// Обрив: ввід губиться, як у ssh.
    Gone,
    /// Повернення йде: ввід, сигнал, розмір — у черзі дзеркала.
    Connecting,
    Live,
}

/// Дія вікна, що чекає підключення.
enum Queued {
    Input(Vec<u8>),
    Signal(Signal),
}

/// Полотно Run screen: постійний канал кадрів і остання палітра —
/// переживають з'єднання.
pub(crate) struct Canvas {
    pub(crate) frames: mpsc::UnboundedSender<(crate::frame::Frame, oneshot::Sender<()>)>,
    pub(crate) palette: Option<Palette>,
}

pub(crate) struct RunMirrorInner {
    id: u64,
    handle: std::cell::RefCell<RunHandle>,
    events: mpsc::UnboundedSender<RunEvent>,
    link: std::cell::Cell<Link>,
    queue: std::cell::RefCell<Vec<Queued>>,
    /// У `Gone` цього проміжку щось загубилось: черга `Connecting` того ж
    /// проміжку теж скидається — інакше рядок без початку, але з Enter,
    /// виконався б обрізаною командою.
    lost_in_gap: std::cell::Cell<bool>,
    /// Останній розмір: шлеться після підключення.
    size: std::cell::Cell<Option<(u16, u16)>>,
    /// Запит розміру в дорозі: новий розмір лише запам'ятовується, і по
    /// відповіді йде останній (SH-10.5, R-177).
    resizing: std::cell::Cell<bool>,
    canvas: std::cell::RefCell<Option<Canvas>>,
    /// Ті, хто чекає підключення (`lines`).
    waiters: std::cell::RefCell<Vec<oneshot::Sender<()>>>,
    spawner: crate::session::Spawner,
}

impl RunMirror {
    pub(crate) fn new(id: u64, handle: RunHandle, events: mpsc::UnboundedSender<RunEvent>, spawner: crate::session::Spawner) -> Self {
        Self(std::rc::Rc::new(RunMirrorInner {
            id,
            handle: std::cell::RefCell::new(handle),
            events,
            link: std::cell::Cell::new(Link::Live),
            queue: Default::default(),
            lost_in_gap: std::cell::Cell::new(false),
            size: std::cell::Cell::new(None),
            resizing: std::cell::Cell::new(false),
            canvas: Default::default(),
            waiters: Default::default(),
            spawner,
        }))
    }

    pub(crate) fn downgrade(&self) -> std::rc::Weak<RunMirrorInner> {
        std::rc::Rc::downgrade(&self.0)
    }

    pub(crate) fn upgrade(weak: &std::rc::Weak<RunMirrorInner>) -> Option<Self> {
        weak.upgrade().map(Self)
    }

    pub fn id(&self) -> u64 {
        self.0.id
    }

    fn handle(&self) -> RunHandle {
        self.0.handle.borrow().clone()
    }

    /// Обрив: дії вікна губляться до повернення.
    pub(crate) fn lost(&self) {
        self.0.link.set(Link::Gone);
    }

    /// Повернення почалось: дії вікна — у черзі.
    pub(crate) fn connecting(&self) {
        self.0.link.set(Link::Connecting);
    }

    /// Те саме Run на новому з'єднанні спроби `attempt`: події — у той самий
    /// канал; підміна handle, черга, розмір і полотно — одним кроком.
    pub(crate) fn rebind(&self, runner: &RunnerHandle, session: &crate::Session, attempt: u64) -> crate::Reply<()> {
        let this = self.clone();
        let session = session.clone();
        let found = runner.get_into(self.0.id, self.0.events.clone());
        found.map(move |found| match found {
            Ok(handle) if session.still(attempt) => this.live(handle),
            Ok(_) => {}
            Err(VfsError::NotFound) => this.0.events.deliver(RunEvent::Gone),
            // Збій зв'язку — наступне з'єднання спробує знову (CE-1.2).
            Err(VfsError::Lost(_)) => {}
            Err(err) => log::warn!("run {}: {err}", this.0.id),
        })
    }

    /// Новий handle: з цієї миті — напряму; черга того самого проміжку —
    /// слідом, якщо в ньому нічого не загубилось.
    fn live(&self, handle: RunHandle) {
        *self.0.handle.borrow_mut() = handle;
        let queue = std::mem::take(&mut *self.0.queue.borrow_mut());
        let lost = self.0.lost_in_gap.replace(false);
        self.0.link.set(Link::Live);
        let handle = self.handle();
        let mut sent: Vec<crate::Reply<()>> = Vec::new();
        if let Some((cols, rows)) = self.0.size.get() {
            sent.push(handle.resize(cols, rows));
        }
        if let Some(canvas) = self.0.canvas.borrow().as_ref() {
            sent.push(handle.attach_into(canvas.frames.clone(), canvas.palette.as_ref()));
        }
        if !lost {
            for queued in queue {
                sent.push(Self::direct(&handle, queued));
            }
        }
        for waiter in self.0.waiters.borrow_mut().drain(..) {
            let _ = waiter.send(());
        }
        // Запити пішли в порядку виклику; їхні відповіді нікому не потрібні.
        self.0.spawner.spawn(Box::pin(async move {
            futures::future::join_all(sent).await;
        }));
    }

    fn direct(handle: &RunHandle, queued: Queued) -> crate::Reply<()> {
        match queued {
            Queued::Input(data) => handle.input(&data),
            Queued::Signal(signal) => handle.signal(signal),
        }
    }

    /// Дія вікна: напряму, у черзі чи загублена — за станом з'єднання. Запит
    /// іде у виклику, відповідь тримає сесія (bigjob call-order CO-2.1).
    fn send(&self, queued: Queued) {
        match self.0.link.get() {
            Link::Live => self.0.spawner.spawn(Box::pin(Self::direct(&self.handle(), queued))),
            Link::Connecting => self.0.queue.borrow_mut().push(queued),
            Link::Gone => self.0.lost_in_gap.set(true),
        }
    }

    pub fn input(&self, data: &[u8]) {
        self.send(Queued::Input(data.to_vec()));
    }

    pub fn signal(&self, signal: Signal) {
        self.send(Queued::Signal(signal));
    }

    /// Розмір: дзеркало пам'ятає останній і шле його й після підключення.
    /// Шторм змін згортається до останньої (SH-10.5, R-177): перший запит іде
    /// у виклику, а поки він у дорозі, нові розміри лише запам'ятовуються.
    pub fn resize(&self, cols: u16, rows: u16) {
        self.0.size.set(Some((cols, rows)));
        if self.0.link.get() != Link::Live || self.0.resizing.replace(true) {
            return;
        }
        let first = self.handle().resize(cols, rows);
        let mirror = self.clone();
        self.0.spawner.spawn(Box::pin(async move {
            first.await;
            let mut sent = (cols, rows);
            loop {
                match mirror.0.size.get() {
                    Some(size) if size != sent && mirror.0.link.get() == Link::Live => sent = size,
                    _ => break,
                }
                mirror.handle().resize(sent.0, sent.1).await;
            }
            mirror.0.resizing.set(false);
        }));
    }

    /// Полотно Run screen: постійний канал кадрів — він переживає з'єднання,
    /// і на новому дзеркало підключає полотно в нього само.
    pub fn canvas(&self, palette: Option<&Palette>) -> Frames {
        let (frames, received) = mpsc::unbounded();
        if self.0.link.get() == Link::Live {
            self.0.spawner.spawn(Box::pin(self.handle().attach_into(frames.clone(), palette)));
        }
        *self.0.canvas.borrow_mut() = Some(Canvas { frames, palette: palette.cloned() });
        received
    }

    /// Run скінчився: полотно більше не підключається.
    /// Нова мітка chat у Opsbox (PJ-1.4): вікно, що підхопить сесію, знатиме
    /// chat під новою назвою проєкту. Без зв'язку — нічого.
    pub fn relabel(&self, chat: &str) {
        if self.0.link.get() == Link::Live {
            self.0.spawner.spawn(Box::pin(self.handle().relabel(chat)));
        }
    }

    pub fn canvas_done(&self) {
        self.0.canvas.borrow_mut().take();
    }

    /// Рядки виводу: під час повернення чекають підключення.
    /// Живе — запит іде у виклику; підключається — після підключення.
    pub fn lines(&self, from: u64, count: u32) -> futures::future::LocalBoxFuture<'static, VfsResult<DocLines>> {
        match self.0.link.get() {
            Link::Live => Box::pin(self.handle().lines(from, count)),
            Link::Connecting => {
                let (tx, rx) = oneshot::channel();
                self.0.waiters.borrow_mut().push(tx);
                let this = self.clone();
                Box::pin(async move {
                    rx.await.map_err(|_| VfsError::Lost("the host process is not connected".into()))?;
                    this.handle().lines(from, count).await
                })
            }
            Link::Gone => Box::pin(std::future::ready(Err(VfsError::Lost("the host process is not connected".into())))),
        }
    }
}

/// Запущений Run (`RunnerHandle::run`): об'єкт, номер, чи зберігається вивід
/// і події.
pub type RunStarted = (RunHandle, u64, bool, mpsc::UnboundedReceiver<RunEvent>);

impl RunnerHandle {
    /// Запустити Run: об'єкт, номер і події.
    /// Запустити Run: об'єкт, номер, чи зберігається вивід (вирішує Opsbox,
    /// SH-9.4) і події.
    pub fn run(&self, spec: &RunSpec) -> crate::Reply<VfsResult<RunStarted>> {
        let (events, received) = mpsc::unbounded();
        self.run_into(crate::next_key(), spec, &[], events).map(move |started| {
            let (handle, id, keep) = started?;
            Ok((handle, id, keep, received))
        })
    }

    /// Запустити Run, чиї події йдуть у наявний канал.
    /// Копії вікна `copies` переходять до Run (EN-4.3).
    /// `key` — ключ запиту (PT-4.1): повтор віддає той самий Run.
    pub fn run_into(&self, key: crate::RequestKey, spec: &RunSpec, copies: &[mc_proto::opsbox_capnp::copy::Client], events: mpsc::UnboundedSender<RunEvent>) -> crate::Reply<VfsResult<(RunHandle, u64, bool)>> {
        let mut request = self.client.run_request();
        {
            let mut params = request.get();
            params.set_cmd(spec.cmd.as_str());
            params.set_dir(spec.dir.as_os_str().as_bytes());
            params.set_origin(spec.origin.into());
            params.set_keep_output(spec.keep_output);
            params.set_cols(spec.cols);
            params.set_rows(spec.rows);
            params.set_prompt(spec.prompt.as_str());
            params.set_chat(spec.chat.as_str());
            if let Some(palette) = &spec.palette {
                write_palette(params.reborrow().init_palette(), palette);
            }
            let mut list = params.reborrow().init_log_exceptions(spec.log_exceptions.len() as u32);
            for (index, name) in spec.log_exceptions.iter().enumerate() {
                list.set(index as u32, name.as_str());
            }
            params.set_sink(capnp_rpc::new_client(RunSinkImpl(events)));
            let mut list = params.reborrow().init_copies(copies.len() as u32);
            for (index, copy) in copies.iter().enumerate() {
                list.set(index as u32, copy.client.hook.add_ref());
            }
            convert::write_key(params.init_key(), key);
        }
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            let (client, id, keep) = crate::host::take(reply.get().and_then(|r| r.get_result()), |started| Ok((started.get_run()?, started.get_id(), started.get_keep_output())))?;
            Ok((RunHandle::new(client), id, keep))
        })
    }

    /// Runs сесії.
    pub fn list(&self) -> crate::Reply<VfsResult<Vec<RunInfo>>> {
        let request = self.client.list_request();
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            let mut out = Vec::new();
            for info in reply.get().and_then(|r| r.get_runs()).map_err(rpc)?.iter() {
                out.push(RunInfo {
                    id: info.get_id(),
                    cmd: convert::text(info.get_cmd().map_err(rpc)?).unwrap_or_default(),
                    dir: os_path(info.get_dir().map_err(rpc)?),
                    origin: info.get_origin().map_or(Origin::Prompt, Origin::from),
                    prompt: convert::text(info.get_prompt().map_err(rpc)?).unwrap_or_default(),
                    started_at: info.get_started_at(),
                    ended_at: info.get_ended_at(),
                    exit: info.get_exit(),
                    state: info.get_state().map_or(RunState::Finished, RunState::from),
                    lines: info.get_lines(),
                    keep_output: info.get_keep_output(),
                    dropped: info.get_dropped(),
                    log: os_path(info.get_log().map_err(rpc)?),
                    chat: convert::text(info.get_chat().map_err(rpc)?).unwrap_or_default(),
                    key: convert::read_key(info.get_key()),
                    changed: info.get_changed(),
                });
            }
            Ok(out)
        })
    }

    /// Run `id` після обриву — новий приймач подій.
    pub fn get(&self, id: u64) -> crate::Reply<VfsResult<(RunHandle, mpsc::UnboundedReceiver<RunEvent>)>> {
        let (events, received) = mpsc::unbounded();
        self.get_into(id, events).map(move |found| Ok((found?, received)))
    }

    /// Run `id` з приймачем, що пише в наявний канал.
    pub(crate) fn get_into(&self, id: u64, events: mpsc::UnboundedSender<RunEvent>) -> crate::Reply<VfsResult<RunHandle>> {
        let mut request = self.client.get_request();
        request.get().set_id(id);
        request.get().set_sink(capnp_rpc::new_client(RunSinkImpl(events)));
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            let client = crate::host::take(reply.get().and_then(|r| r.get_result()), |found| found.get_run())?;
            Ok(RunHandle::new(client))
        })
    }

    /// Доповнення рядка; кинуте майбутнє скасовує запит (Opsbox убиває форк).
    /// Parent не стартував — `NotStarted` з причиною (PT-4.1).
    pub fn complete(&self, line: &str, cursor: usize, dir: &Path) -> crate::Reply<VfsResult<Completion>> {
        let mut request = self.client.complete_request();
        request.get().set_line(line);
        request.get().set_cursor(cursor as u32);
        request.get().set_dir(dir.as_os_str().as_bytes());
        // Доповнення меж часу не має — його тривалість робота, а не
        // очікування хоста: без обліку (O-1.4a), як доповнення Shell.
        request.long(move |reply| {
            let reply = reply.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |answer| Ok(Completion::parse(answer)))
        })
    }

    /// Пошук у виводі Runs: (Run, рядок); `None` — не знайдено.
    pub fn search(&self, text: &str, from_run: u64, from_line: u32) -> crate::Reply<VfsResult<Option<(u64, u32)>>> {
        let mut request = self.client.search_request();
        request.get().set_text(text);
        request.get().set_from_run(from_run);
        request.get().set_from_line(from_line);
        request.long(move |reply| {
            let reply = reply.map_err(rpc)?;
            let reply = reply.get().map_err(rpc)?;
            Ok(reply.get_found().then(|| (reply.get_run(), reply.get_line())))
        })
    }

    /// Розбір рядка з Prompt (SL-5.6, SPEC prompt-commitment PC-4.2):
    /// розширення історії й повнота — від bash Parent. Parent не стартував —
    /// `NotStarted` з причиною (PT-4.1).
    pub fn parse(&self, line: &str) -> crate::Reply<VfsResult<Parsed>> {
        let mut request = self.client.parse_request();
        request.get().set_line(line);
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |parsed| {
                let failure = parsed.get_failure()?.to_string().unwrap_or_default();
                if !failure.is_empty() {
                    return Ok(Parsed::Failed(failure));
                }
                let line = parsed.get_line()?.to_string().unwrap_or_default();
                Ok(match (parsed.get_print(), parsed.get_complete()) {
                    (true, _) => Parsed::Print(line),
                    (false, true) => Parsed::Complete(line),
                    (false, false) => Parsed::Incomplete(line),
                })
            })
        })
    }

    /// Runs закрито (SL-10.2): Run'ам, що працюють, — SIGHUP, скінчені — геть.
    /// Runs закрито (SL-10.2); `keep` — Run'и не з Prompt, що працюють
    /// (SL-10.3).
    pub fn close_runs(&self, keep: &[u64]) -> crate::Reply<()> {
        let mut request = self.client.close_runs_request();
        {
            let mut list = request.get().init_keep(keep.len() as u32);
            for (index, id) in keep.iter().enumerate() {
                list.set(index as u32, *id);
            }
        }
        request.ask(fire())
    }

    /// Новий бюджет виводу Runs (SH-4.8, R-87).
    pub fn set_log_limit(&self, log_limit: u64) -> crate::Reply<()> {
        let mut request = self.client.set_log_limit_request();
        request.get().set_log_limit(log_limit);
        request.ask(fire())
    }

    /// Скінчені Run'и `ids`, які вікно відпустило, — забути в Opsbox (R-178).
    pub fn forget(&self, ids: &[u64]) -> crate::Reply<()> {
        let mut request = self.client.forget_request();
        {
            let mut list = request.get().init_ids(ids.len() as u32);
            for (index, id) in ids.iter().enumerate() {
                list.set(index as u32, *id);
            }
        }
        request.ask(fire())
    }

    /// Змінні Parent shell (SPEC §43.4). Parent не стартував — `NotStarted`
    /// з причиною, не відповів — `Io` (PT-4.1).
    pub fn environment(&self) -> crate::Reply<VfsResult<Vec<(String, String)>>> {
        let request = self.client.environment_request();
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            crate::host::take(reply.get().and_then(|r| r.get_result()), |environment| {
                let mut vars = Vec::new();
                for var in environment.get_vars()? {
                    let name = var.get_name()?.to_str().unwrap_or_default().to_string();
                    let value = var.get_value()?.to_str().unwrap_or_default().to_string();
                    vars.push((name, value));
                }
                Ok(vars)
            })
        })
    }
}

/// Сигнал Run чи Shell (SH-4.9). `Interrupt`, `Quit`, `Suspend` — Ctl-c,
/// Ctl-\, Ctl-z: Opsbox робить те, що драйвер термінала (PT-2.39).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Interrupt,
    Terminate,
    Kill,
    Quit,
    Suspend,
}

impl Signal {
    pub(crate) fn wire(self) -> mc_proto::opsbox_capnp::Signal {
        match self {
            Signal::Interrupt => mc_proto::opsbox_capnp::Signal::Interrupt,
            Signal::Terminate => mc_proto::opsbox_capnp::Signal::Terminate,
            Signal::Kill => mc_proto::opsbox_capnp::Signal::Kill,
            Signal::Quit => mc_proto::opsbox_capnp::Signal::Quit,
            Signal::Suspend => mc_proto::opsbox_capnp::Signal::Suspend,
        }
    }
}

/// Шматок потоку вводу (PT-2.38): запит іде одразу, тож порядок — порядок
/// викликів; майбутнє кінчається, коли ввід дописано в pty.
pub(crate) fn write_input(input: &mc_proto::opsbox_capnp::input::Client, data: &[u8], what: &'static str) -> crate::Reply<()> {
    let mut request = input.write_request();
    request.get().set_data(data);
    request.long(crate::host::fire(what))
}

/// Читач відповіді виклику Run без відповіді для людини (SC-8.3).
fn fire<A: 'static>() -> impl FnOnce(capnp::Result<A>) + 'static {
    crate::host::fire("run")
}

impl RunHandle {
    pub fn input(&self, data: &[u8]) -> crate::Reply<()> {
        write_input(&self.input, data, "run")
    }

    /// Сигнал поза потоком вводу (PT-2.39).
    pub fn signal(&self, signal: Signal) -> crate::Reply<()> {
        let mut request = self.client.signal_request();
        request.get().set_sig(signal.wire());
        request.ask(fire())
    }

    pub fn relabel(&self, chat: &str) -> crate::Reply<()> {
        let mut request = self.client.relabel_request();
        request.get().set_chat(chat);
        request.ask(fire())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> crate::Reply<()> {
        let mut request = self.client.resize_request();
        request.get().set_cols(cols);
        request.get().set_rows(rows);
        request.ask(fire())
    }

    /// Полотно Run screen: кадри — у `sink`.
    /// Полотно Run screen (SC-2.2): кадри — у повернутий канал, кожен з
    /// відповіддю «застосовано». Друге — сам запит.
    pub fn attach(&self, palette: Option<&Palette>) -> (Frames, crate::Reply<()>) {
        let (sender, frames) = mpsc::unbounded();
        (frames, self.attach_into(sender, palette))
    }

    /// Полотно в наявний канал кадрів (дзеркало, TS-13.2).
    pub(crate) fn attach_into(&self, sender: mpsc::UnboundedSender<(crate::frame::Frame, oneshot::Sender<()>)>, palette: Option<&Palette>) -> crate::Reply<()> {
        let mut request = self.client.attach_request();
        request.get().set_sink(capnp_rpc::new_client(crate::frame::ScreenSinkImpl(sender)));
        if let Some(palette) = palette {
            write_palette(request.get().init_palette(), palette);
        }
        request.ask(fire())
    }

    /// Рядки виводу з SGR з номерами `from..from + count`, що ще є
    /// (`DocLines`).
    pub fn lines(&self, from: u64, count: u32) -> crate::Reply<VfsResult<DocLines>> {
        let mut request = self.client.lines_request();
        request.get().set_from(from);
        request.get().set_count(count);
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            let reply = reply.get().map_err(rpc)?;
            let lines = reply.get_lines().map_err(rpc)?.iter().map(|l| l.map(<[u8]>::to_vec)).collect::<capnp::Result<Vec<_>>>().map_err(rpc)?;
            Ok(DocLines::new(from, lines, reply.get_first(), reply.get_end()))
        })
    }
}

/// Відповідь запиту рядків документа термінала (`Run.lines`, `Shell.lines`):
/// рядки з номера `at`, і номери, що є, — `first..end`. Номери наскрізні:
/// новий вивід їх не зсуває, а рядків, що випали, у відповіді нема (TM-3.6,
/// DR-431).
#[derive(Clone, Debug, Default)]
pub struct DocLines {
    pub lines: Vec<Vec<u8>>,
    /// Номер першого рядка `lines`.
    pub at: u64,
    pub first: u64,
    pub end: u64,
}

impl DocLines {
    pub(crate) fn new(from: u64, lines: Vec<Vec<u8>>, first: u64, end: u64) -> Self {
        Self { lines, at: from.max(first), first, end }
    }
}

struct RunnerSink(mpsc::UnboundedSender<RunnerEvent>);

impl runner_sink::Server for RunnerSink {
    async fn history(self: capnp::capability::Rc<Self>, params: runner_sink::HistoryParams, _: runner_sink::HistoryResults) -> Result<(), capnp::Error> {
        let mut lines = Vec::new();
        for line in params.get()?.get_lines()?.iter() {
            lines.push(convert::text(line?)?);
        }
        self.0.deliver(RunnerEvent::History(lines));
        Ok(())
    }

    async fn forgotten(self: capnp::capability::Rc<Self>, params: runner_sink::ForgottenParams, _: runner_sink::ForgottenResults) -> Result<(), capnp::Error> {
        let ids = params.get()?.get_ids()?.iter().collect();
        self.0.deliver(RunnerEvent::Forgotten(ids));
        Ok(())
    }
}

struct RunSinkImpl(mpsc::UnboundedSender<RunEvent>);

impl run_sink::Server for RunSinkImpl {
    async fn started(self: capnp::capability::Rc<Self>, params: run_sink::StartedParams, _: run_sink::StartedResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.0.deliver(RunEvent::Started { pid: params.get_pid(), started_at: params.get_started_at(), log: os_path(params.get_log()?) });
        Ok(())
    }

    async fn screen(self: capnp::capability::Rc<Self>, params: run_sink::ScreenParams, _: run_sink::ScreenResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.0.deliver(RunEvent::Screen { full: params.get_full(), seq: params.get_seq() });
        Ok(())
    }

    async fn waiting(self: capnp::capability::Rc<Self>, params: run_sink::WaitingParams, _: run_sink::WaitingResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.0.deliver(RunEvent::Waiting {
            question: convert::text(params.get_question()?)?,
            has_question: params.get_has_question(),
            secret: params.get_secret(),
        });
        Ok(())
    }

    async fn answered(self: capnp::capability::Rc<Self>, _: run_sink::AnsweredParams, _: run_sink::AnsweredResults) -> Result<(), capnp::Error> {
        self.0.deliver(RunEvent::Answered);
        Ok(())
    }

    async fn suspended(self: capnp::capability::Rc<Self>, _: run_sink::SuspendedParams, _: run_sink::SuspendedResults) -> Result<(), capnp::Error> {
        self.0.deliver(RunEvent::Suspended);
        Ok(())
    }

    async fn copies_returned(self: capnp::capability::Rc<Self>, params: run_sink::CopiesReturnedParams, _: run_sink::CopiesReturnedResults) -> Result<(), capnp::Error> {
        let mut failures = Vec::new();
        for failure in params.get()?.get_failures()? {
            failures.push(CopyFailure {
                place: convert::read_path(failure.get_place()?)?,
                error: convert::read_error(failure.get_error()?)?,
                kept: os_path(failure.get_kept()?),
            });
        }
        self.0.deliver(RunEvent::CopiesReturned(failures));
        Ok(())
    }

    async fn finished(self: capnp::capability::Rc<Self>, params: run_sink::FinishedParams, _: run_sink::FinishedResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.0.deliver(RunEvent::Finished(Finished {
            exit: Exit::Code(params.get_exit()),
            ended_at: params.get_ended_at(),
            lines: params.get_lines(),
            leftovers: params.get_leftovers()?.iter().collect(),
            seq: params.get_seq(),
        }));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    fn broken_handle() -> RunHandle {
        let cap = capnp_rpc::new_broken_cap(capnp::Error::disconnected("gone".into()));
        RunHandle::new(capnp::capability::FromClientHook::new(cap.hook))
    }

    /// SPEC transitions TS-13.2: ввід у `Gone` губиться; якщо в проміжку
    /// щось загубилось, черга `Connecting` того ж проміжку теж скидається;
    /// без втрат — черга йде на підключенні.
    #[test]
    fn черга_повернення_скидається_після_втрати() {
        let (events, _) = futures::channel::mpsc::unbounded();
        let mirror = RunMirror::new(1, broken_handle(), events, crate::Session::new().spawner());
        mirror.lost();
        mirror.input(b"ec");
        mirror.connecting();
        mirror.input(b"ho\n");
        assert_eq!(mirror.0.queue.borrow().len(), 1, "у черзі повернення");
        mirror.live(broken_handle());
        assert!(mirror.0.queue.borrow().is_empty() && !mirror.0.lost_in_gap.get(), "черга скинута разом із втратою");

        mirror.connecting();
        mirror.input(b"ls\n");
        mirror.resize(80, 24);
        assert_eq!(mirror.0.size.get(), Some((80, 24)), "розмір пам'ятається");
        mirror.live(broken_handle());
        assert!(mirror.0.queue.borrow().is_empty(), "черга пішла");
        assert_eq!(mirror.0.link.get(), Link::Live);
    }

    use super::*;

    #[test]
    fn доповнення_з_полів() {
        let completion = Completion::parse(b"filenames,nospace\x003\x00'\x00main\x00master\x00");
        assert!(completion.has("nospace"));
        assert_eq!(completion.word_start, 3);
        assert_eq!(completion.quote, "'");
        assert_eq!(completion.candidates, vec!["main", "master"]);
    }
}
