//! Runner сесії (SPEC §37.3, §37.7, §37.8; shell-layer SL-11): кожна команда —
//! окремий Run, «форк» Parent shell у новій сесії, завжди в терміналі
//! (`mc_term::Terminal`). Opsbox знає факти — кінець, код, рядки виводу,
//! «чекає вводу»; що з цього показати, вирішує Pult (SH-2).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use mc_proto::convert::RequestKey;
use mc_proto::opsbox_capnp::{Origin, RunState, run, run_sink, runner, runner_sink};
use mc_term::LineNo;

use crate::parent::{Files, Parent};
use crate::runlog::{Log, Watcher};
use crate::screen::{Readable, Screens, Source};
use crate::server::spawn_local;
use crate::session::ConnId;
use crate::slot::Slot;

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Скільки Run чекає Parent перед стартом (SPEC §43.5).
const START_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Скільки скінчених Runs тримати (SPEC §40.2): кожен — лог і
/// підсумок, а не процес.
const ENDED_LIMIT: usize = 1000;

/// Такт ознаки «чекає вводу» (TM-4.6).
const WAIT_TICK: std::time::Duration = std::time::Duration::from_millis(20);

/// Runner сесії.
pub struct Runner {
    session: u64,
    files: Files,
    parent: Rc<Parent>,
    runs: RefCell<Vec<Rc<RunCore>>>,
    next: Cell<u64>,
    sink: Slot<runner_sink::Client>,
    history_seen: Cell<Option<std::time::SystemTime>>,
    /// Середовище всіх Runs сесії (`ZMC_SOCKET`).
    env: RefCell<Vec<(String, String)>>,
    /// Скільки байтів виводу тримати (SH-4.8).
    log_limit: Cell<u64>,
    me: RefCell<Weak<Runner>>,
    /// Реєстр копій сесії: копії вікна переходять із нього до Run у мить,
    /// коли Opsbox прийняв запит (TS-3.2).
    copies: Rc<crate::copies::Copies>,
    /// Запуски, що ще чекають Parent (ключі), і ті, хто чекає, поки їх не
    /// стане: список і повтор ключа бачать запуск, що дійшов, у списку, а не
    /// посередині (PT-2.17, крок 4).
    starting: RefCell<Vec<RequestKey>>,
    settled: RefCell<Vec<futures::channel::oneshot::Sender<()>>>,
}

/// Запуск, що йде: ключ — у `starting`, доки запуск не скінчився чи його
/// кинули.
struct Starting<'a> {
    runner: &'a Runner,
    key: RequestKey,
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        let mut starting = self.runner.starting.borrow_mut();
        if let Some(index) = starting.iter().position(|key| *key == self.key) {
            starting.remove(index);
        }
        if starting.is_empty() {
            drop(starting);
            for settled in self.runner.settled.borrow_mut().drain(..) {
                let _ = settled.send(());
            }
        }
    }
}

impl Runner {
    pub fn new(session: u64, valise: Option<&crate::valise::Files>, copies: Rc<crate::copies::Copies>) -> std::io::Result<Rc<Self>> {
        let files = Files::new(session, valise)?;
        let parent = Parent::new(files.clone());
        let runner = Rc::new(Self {
            session,
            files,
            parent,
            runs: RefCell::default(),
            // Номери — наскрізні за життя сесії, і через перезапуск Opsbox
            // теж (R-91).
            next: Cell::new(crate::persist::read_runs(session)),
            sink: Slot::default(),
            history_seen: Cell::new(None),
            env: RefCell::default(),
            log_limit: Cell::new(64 << 20),
            me: RefCell::default(),
            copies,
            starting: RefCell::default(),
            settled: RefCell::default(),
        });
        *runner.me.borrow_mut() = Rc::downgrade(&runner);
        // Parent стартує одразу: знімок стану й історія — до першої команди.
        let parent = runner.parent.clone();
        spawn_local(async move {
            let _ = parent.ready().await;
        });
        spawn_local(watch_history(Rc::downgrade(&runner)));
        Ok(runner)
    }

    /// Run, якому належить процес `pid` і який ще працює (`Get … local`,
    /// TS-3.3).
    pub fn run_of(&self, pid: i32) -> Option<Weak<RunCore>> {
        self.runs.borrow().iter().find(|run| run.owns_process(pid)).map(Rc::downgrade)
    }

    /// Новий приймач Runner: знімок — історія одразу, а не за тактом
    /// опитування (SPEC §40.1).
    pub fn set_sink(&self, owner: ConnId, sink: runner_sink::Client, log_limit: u64) {
        self.set_log_limit(log_limit);
        self.sink.attach(Some(owner), sink, self);
    }

    /// Бюджет виводу Runs (SH-4.8): новий діє одразу — понад нього
    /// найстаріші скінчені забуваються (R-87). Нуль — не задано.
    pub fn set_log_limit(&self, log_limit: u64) {
        if log_limit > 0 && log_limit != self.log_limit.get() {
            self.log_limit.set(log_limit);
            self.trim();
        }
    }

    /// З'єднання `owner` скінчилось (SC-5.3): його приймачі — Runner, Runs і
    /// полотна — геть.
    pub fn disconnected(&self, owner: ConnId) {
        self.sink.clear(owner);
        for run in self.runs.borrow().iter() {
            run.sink.clear(owner);
            run.screen.disconnected(owner);
        }
    }

    /// Сокет командного інтерфейсу сесії для `zmc-cmd` у Runs (P-6.7). Нема —
    /// порожній: успадкований від того, хто запустив Opsbox, — чужий.
    pub fn set_socket(&self, socket: Option<&std::path::Path>) {
        let value = socket.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
        *self.env.borrow_mut() = vec![(mc_cmd::env::SOCKET.to_string(), value)];
    }

    pub fn parent(&self) -> &Rc<Parent> {
        &self.parent
    }

    /// Runs, що працюють (закриття сесії, простій).
    pub fn working(&self) -> usize {
        self.runs.borrow().iter().filter(|run| run.running()).count()
    }

    /// Runs, які вікно ще має: відпущений, що працює далі, — лише в обліку
    /// (`working`, RH-1.5).
    pub fn runs(&self) -> Vec<Rc<RunCore>> {
        self.runs.borrow().iter().filter(|run| !run.released.get()).cloned().collect()
    }

    pub fn find(&self, id: u64) -> Option<Rc<RunCore>> {
        self.runs.borrow().iter().find(|run| run.id == id && !run.released.get()).cloned()
    }

    /// Run, запущений запитом із ключем `key` (PT-4.2).
    fn find_key(&self, key: RequestKey) -> Option<Rc<RunCore>> {
        key.is_some().then(|| self.runs.borrow().iter().find(|run| run.key == key && !run.released.get()).cloned()).flatten()
    }

    /// Дочекатися, поки запусків, що чекають Parent, не стане.
    async fn settled(&self) {
        while !self.starting.borrow().is_empty() {
            let (send, receive) = futures::channel::oneshot::channel();
            self.settled.borrow_mut().push(send);
            let _ = receive.await;
        }
    }

    /// Змінився `shellrc` чи валіза: новий Parent із новим знімком; невдалий
    /// старт попереднього забуто (PT-4.5).
    pub fn restart_parent(&self) {
        self.parent.reset();
        let parent = self.parent.clone();
        spawn_local(async move {
            let _ = parent.ready().await;
        });
    }

    /// Запустити Run (SH-4.1). Parent не стартував — `NotStarted` з
    /// причиною (PT-4.1), інша помилка — «Cannot run the command».
    pub async fn start(&self, mut request: Request) -> Result<Rc<RunCore>, mc_vfs::VfsError> {
        self.starting.borrow_mut().push(request.key);
        let _starting = Starting { runner: self, key: request.key };
        // Спершу Parent готовий — до READY_TIMEOUT (OP-8.14, RE-5.2): Run бере
        // його знімок середовища, а розбір програм стоїть у тій самій черзі
        // Parent. Історія пишеться своєю чергою, а розбір програм — не довше
        // за START_WAIT. Невдалий старт Parent запам'ятовано: відмова — одразу
        // (PT-4.5).
        self.parent.ready().await?;
        if request.origin == Origin::Prompt {
            let parent = self.parent.clone();
            let line = request.cmd.clone();
            spawn_local(async move { parent.add_history(&line).await });
        }
        // Програми рядка — для винятку Runs (SH-9.4): програма, а не будь-яке
        // слово рядка (codeReview261009 #9).
        if !request.log_exceptions.is_empty()
            && let Some(found) = crate::parent::within(START_WAIT, crate::progs::programs(&self.parent, &request.cmd)).await.flatten()
            && crate::progs::listed(&found, &request.log_exceptions)
        {
            request.keep_output = false;
        }
        let id = self.next.get() + 1;
        self.next.set(id);
        crate::persist::write_runs(self.session, id);
        let env = self.run_env(id, &request);
        let cannot = |err: std::io::Error| mc_vfs::VfsError::Io(format!("Cannot run the command: {err}"));
        let log = Log::create(self.files.log(id), self.log_limit.get()).map_err(cannot)?;
        log::info!("run {id} started in {}: {}", request.dir.display(), request.cmd);
        let run = RunCore::spawn(id, request, env, &self.files.run_script, log).map_err(cannot)?;
        // Кінець Run — Runner'у: відпущений забувається, бюджет — одразу
        // (RH-1.5, SH-4.8).
        let runner = self.me.borrow().clone();
        *run.on_end.borrow_mut() = Some(Box::new(move |id| {
            if let Some(runner) = runner.upgrade() {
                runner.run_ended(id);
            }
        }));
        self.runs.borrow_mut().push(run.clone());
        Ok(run)
    }

    /// Середовище процесу Run (SPEC §43.1): усе, що ставить Rust, — тут.
    /// `ZMC_KEEP` — імена всього поставленого: `zmc-run.bash` повертає їх
    /// після знімка Parent, тож знімок не перекриє жодної, і перелік не
    /// розійдеться з кодом (codeReview261008 #6).
    fn run_env(&self, id: u64, request: &Request) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = self.env.borrow().clone();
        let path = |p: &std::path::Path| p.to_string_lossy().into_owned();
        env.extend([
            ("ZMC_STATE".into(), path(&self.files.state)),
            ("ZMC_RUN_DIR".into(), path(&request.dir)),
            ("ZMC_CMD".into(), request.cmd.clone()),
            ("ZMC_NESTED_RC".into(), path(&self.files.nested_rc)),
            ("ZMC_RUN".into(), id.to_string()),
        ]);
        // Каталог `zmc-cmd` версії — попереду й після знімка Parent, який
        // `PATH` перекриває (RE-1.2, R-102), тим самим тілом правила `PATH`
        // (`SH_PREPEND`), що Shell і lscode, — і без каталогу (HR-1.1, R-56).
        env.push(("ZMC_PATH_RULE".into(), mc_paths::searchpath::SH_PREPEND.into()));
        if let Some(dir) = crate::cmd_dir() {
            env.push(("ZMC_CMD_DIR".into(), path(&dir)));
        }
        env.extend(terminal_env());
        let keep = env.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(" ");
        env.push(("ZMC_KEEP".into(), keep));
        env
    }

    /// Бюджет Runs (SH-4.8, SPEC §40.2): понад межу байтів логів
    /// чи кількості скінчених Runs найстаріший скінчений забувається цілком.
    /// Run, що працює, логу не пише: файл — на кінці, а запис, більший за
    /// бюджет, лишає хвіст на половину (`Log::push`, R-162).
    fn trim(&self) {
        let limit = self.log_limit.get();
        let mut runs = self.runs.borrow_mut();
        let mut total: u64 = runs.iter().map(|run| run.log.borrow().size()).sum();
        let mut ended = runs.iter().filter(|run| run.ended()).count();
        let mut forgotten = Vec::new();
        while total > limit || ended > ENDED_LIMIT {
            let Some(index) = runs.iter().position(|run| run.ended()) else { break };
            if runs[index].id == runs.last().map_or(0, |run| run.id) {
                break;
            }
            let removed = runs.remove(index);
            total -= removed.log.borrow().size();
            ended -= 1;
            forgotten.push(removed.id);
            removed.forget();
        }
        // Вікно прибирає забуті зі свого списку; вікно в обриві звірить
        // список, коли повернеться (`adopt_runs`).
        if !forgotten.is_empty() {
            self.sink.call(|sink| {
                let mut request = sink.forgotten_request();
                let mut list = request.get().init_ids(forgotten.len() as u32);
                for (index, id) in forgotten.iter().enumerate() {
                    list.set(index as u32, *id);
                }
                request.send().promise
            });
        }
    }

    /// Runs закрито (SL-10.2): Run'ам не з `keep`, що працюють, —
    /// `SIGHUP`; усі не з `keep` вікно відпустило (`release`). Run не з
    /// Prompt (chat, тихе user menu, клон) і скінчений, якого вікно ще
    /// тримає, приходять у `keep` (SL-10.3, R-313, RH-1.4).
    pub fn close_runs(&self, keep: &[u64]) {
        let gone: Vec<Rc<RunCore>> = self.runs.borrow().iter().filter(|run| !keep.contains(&run.id)).cloned().collect();
        for run in &gone {
            if run.running() {
                run.signal(libc::SIGHUP);
            }
        }
        self.release(&gone.iter().map(|run| run.id).collect::<Vec<_>>());
    }

    /// Скінчені Run'и `ids` вікно відпустило (SL-10.3): забути разом із
    /// файлами виводу — інакше вони поверталися б після обриву (R-178).
    pub fn forget_runs(&self, ids: &[u64]) {
        self.release(ids);
    }

    /// Вікно відпустило Run'и `ids` — одне місце забування (RH-1.5):
    /// скінчений забувається одразу, разом із файлом виводу; той, що працює,
    /// — на своєму кінці (`run_ended`), а доти лишається в обліку сесії
    /// (`working`: простій, «Still running»), але вікну його вже не видно.
    fn release(&self, ids: &[u64]) {
        self.runs.borrow_mut().retain(|run| {
            if !ids.contains(&run.id) {
                return true;
            }
            run.released.set(true);
            if run.running() {
                return true;
            }
            run.forget();
            false
        });
    }

    /// Run `id` скінчився (RH-1.5): відпущений вікном — забути; далі —
    /// бюджет (SH-4.8, R-396): Run, що скінчився, пише свій лог, і понад межу
    /// найстаріші забуваються одразу, а не на старті наступного.
    fn run_ended(&self, id: u64) {
        let released = self.runs.borrow().iter().any(|run| run.id == id && run.released.get());
        if released {
            self.release(&[id]);
        }
        self.trim();
    }

    /// Пошук у виводі Runs (SH-9.7) від рядка `from_line` Run `from_run` — у
    /// пулі потоків: логи бувають на десятки мегабайтів, а потік сесії диска
    /// не читає (codeReview261008 WGF #59).
    pub async fn search(&self, text: String, from_run: u64, from_line: usize) -> Option<(u64, usize)> {
        let readers: Vec<(u64, usize, crate::runlog::Reader)> = self
            .runs
            .borrow()
            .iter()
            .filter(|run| run.id >= from_run)
            .map(|run| (run.id, if run.id == from_run { from_line } else { 0 }, run.log.borrow().reader()))
            .collect();
        smol::unblock(move || readers.into_iter().find_map(|(id, start, reader)| reader.search(&text, start).map(|line| (id, line)))).await
    }
}

/// Змінні термінала Run і Shell (SPEC §43.1, SL-3.1).
pub fn terminal_env() -> [(String, String); 3] {
    [("TERM".into(), "xterm-256color".into()), ("COLORTERM".into(), "truecolor".into()), ("TERM_PROGRAM".into(), "zmc".into())]
}

impl Drop for Runner {
    fn drop(&mut self) {
        for run in self.runs.borrow().iter() {
            if run.running() {
                run.signal(libc::SIGHUP);
            }
        }
        self.parent.kill();
        let _ = std::fs::remove_dir_all(&self.files.dir);
    }
}

/// Історія валізи змінилась — рядки в Pult (подія `history`, SH-3.5).
async fn watch_history(runner: Weak<Runner>) {
    loop {
        smol::Timer::after(std::time::Duration::from_millis(250)).await;
        let Some(runner) = runner.upgrade() else { return };
        let modified = std::fs::metadata(&runner.files.histfile).and_then(|m| m.modified()).ok();
        if modified.is_none() || modified == runner.history_seen.get() {
            continue;
        }
        runner.history_seen.set(modified);
        send_history(&runner.sink, &runner.files.histfile);
    }
}

/// Історія валізи — приймачеві Runner.
fn send_history(sink: &Slot<runner_sink::Client>, histfile: &std::path::Path) {
    let lines = mc_subshell::read_history(histfile);
    sink.call(|sink| {
        let mut request = sink.history_request();
        let mut list = request.get().init_lines(lines.len() as u32);
        for (index, line) in lines.iter().enumerate() {
            list.set(index as u32, line.as_str());
        }
        request.send().promise
    });
}

/// Знімок Runner для нового приймача: історія одразу.
impl crate::slot::Current<runner_sink::Client> for Runner {
    fn current(&self, slot: &Slot<runner_sink::Client>) {
        let modified = std::fs::metadata(&self.files.histfile).and_then(|m| m.modified()).ok();
        self.history_seen.set(modified);
        if modified.is_some() {
            send_history(slot, &self.files.histfile);
        }
    }
}

/// Що просить Pult (`Runner.run`).
pub struct Request {
    pub cmd: String,
    pub dir: PathBuf,
    pub origin: Origin,
    pub keep_output: bool,
    pub cols: u16,
    pub rows: u16,
    pub palette: Option<mc_term::Palette>,
    /// Програми, вивід яких не зберігається (SH-9.4).
    pub log_exceptions: Vec<String>,
    pub prompt: String,
    /// Мітка chat від Pult (`RunInfo.chat`).
    pub chat: String,
    pub sink: Option<run_sink::Client>,
    /// З'єднання, що запустило Run: його приймач.
    pub owner: Option<ConnId>,
    /// Ключ запиту (PT-2.13).
    pub key: RequestKey,
}

/// Життя Run в Opsbox (SPEC §40.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Life {
    /// Процес працює; є Terminal.
    Working,
    /// Процес вийшов. Важке (Terminal) звільнено; лишаються підсумок і лог.
    Ended,
}

/// Ознака «чекає вводу» (TM-4.6): що вже повідомлено. Останнє — у Run: з
/// нього знімок для нового приймача (SPEC §40.1).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Seen {
    #[default]
    Running,
    Waiting { question: String, has_question: bool, secret: bool },
}

/// Що робити на кінці Run: Runner забуває відпущений і стежить за бюджетом.
type OnEnd = Box<dyn FnOnce(u64)>;

/// Один Run.
pub struct RunCore {
    pub id: u64,
    /// Ключ запиту `run` (PT-4.2): забувається разом із Run.
    pub key: RequestKey,
    pub cmd: String,
    pub dir: PathBuf,
    pub origin: Origin,
    pub prompt: String,
    /// Мітка chat від Pult: зберігається й віддається в `RunInfo`; міняє
    /// її перейменування проєкту (`relabel`, PJ-1.4).
    pub chat: RefCell<String>,
    pub keep_output: bool,
    pub started_at: i64,
    pub ended_at: Cell<i64>,
    pub exit: Cell<i32>,
    life: Cell<Life>,
    /// Що повідомлено про ввід (SH-8.8), поки Run працює.
    input: RefCell<Seen>,
    pid: u32,
    sink: Slot<run_sink::Client>,
    /// Термінал Run (TM-6.2); відпускається в кінці Run.
    term: RefCell<Option<Rc<mc_term::Terminal>>>,
    /// Фільтр байтів перед емулятором: той самий у Terminal.
    watcher: Rc<Watcher>,
    pub log: RefCell<Log>,
    pub dropped: Cell<bool>,
    alt_screen: Cell<bool>,
    me: RefCell<Weak<RunCore>>,
    pub screen: Rc<Screens>,
    /// Копії Run (TS-3.1): повертаються на кінці процесу (EN-4.4).
    copies: RefCell<Vec<crate::copies::OwnedCopy>>,
    /// Невдалі повернення копій: повторюються новому приймачеві, доки Run
    /// не забуто.
    copy_failures: RefCell<Vec<crate::copies::Failure>>,
    /// Chat працював на минулому такті (знак `◐`/`◑` заголовка, CS-3.9) і
    /// хід скінчився без вікна (S-2.4).
    working: Cell<bool>,
    changed: Cell<bool>,
    /// Процеси сесії Run, що лишились після кінця: рахуються раз.
    leftovers: RefCell<Option<Vec<u32>>>,
    /// Рядок документа terminal з рядком команди (B-167): у файл виводу він
    /// не йде — у записі Runs заголовок свій (SH-9.2).
    command_line: Option<LineNo>,
    /// Вікно Run відпустило, поки він працював (RH-1.5): забувається на
    /// кінці.
    released: Cell<bool>,
    /// Після Ctl-z уже дивимось, чи віддала програма термінал (SH-4.10).
    suspending: Cell<bool>,
    /// Кінець — Runner'у (`Runner::run_ended`).
    on_end: RefCell<Option<OnEnd>>,
}

impl RunCore {
    fn spawn(id: u64, request: Request, env: Vec<(String, String)>, script: &std::path::Path, log: Log) -> std::io::Result<Rc<Self>> {
        let cols = request.cols.max(2);
        let rows = request.rows.max(1);
        let screen = Screens::new();
        // Знімок кінця — полотну після запису файла виводу, у його номерах.
        screen.owner_delivers();
        let watcher = Rc::new(Watcher::default());
        let args = crate::parent::run_args(script);
        let command = mc_term::Command { program: "bash".into(), args, dir: request.dir.clone(), env, cols, rows };
        let filter: Rc<dyn mc_term::FeedFilter> = watcher.clone();
        let options = mc_term::Options { listener: screen.clone(), filter: Some(filter), palette: request.palette.clone() };
        let (terminal, events, drive) = mc_term::Terminal::spawn(command, options)?;
        screen.set_source(Source::Terminal(Rc::downgrade(&terminal)));
        // Рядок команди — першим рядком terminal, як запрошення з командою,
        // яке друкує bash (B-167, ST-3.4): Run screen до першого виводу не
        // порожній, а strip бере рядок з полотна. Chat — не команда людини:
        // без рядка.
        let command_line = (request.origin != Origin::Chat).then(|| {
            let line = terminal.first_line();
            let text = mc_textfile::column::command_line(&request.prompt, &request.cmd.replace('\n', " ↵ "), usize::from(cols));
            terminal.preface(format!("\x1b[1m{text}\x1b[m\r\n").as_bytes());
            line
        });
        let pid = terminal.pid();
        let run = Rc::new(Self {
            id,
            key: request.key,
            cmd: request.cmd,
            dir: request.dir,
            origin: request.origin,
            prompt: request.prompt,
            chat: RefCell::new(request.chat),
            keep_output: request.keep_output,
            started_at: unix_now(),
            ended_at: Cell::new(0),
            exit: Cell::new(0),
            life: Cell::new(Life::Working),
            input: RefCell::default(),
            pid,
            sink: Slot::default(),
            term: RefCell::new(Some(terminal)),
            watcher,
            log: RefCell::new(log),
            dropped: Cell::new(false),
            alt_screen: Cell::new(false),
            me: RefCell::default(),
            screen,
            copies: RefCell::default(),
            copy_failures: RefCell::default(),
            working: Cell::new(false),
            changed: Cell::new(false),
            leftovers: RefCell::default(),
            command_line,
            released: Cell::new(false),
            suspending: Cell::new(false),
            on_end: RefCell::default(),
        });
        *run.me.borrow_mut() = Rc::downgrade(&run);
        // Знімок для першого приймача — «Started».
        if let Some(sink) = request.sink {
            run.sink.attach(request.owner, sink, &*run);
        }
        spawn_local(drive);
        spawn_local(watch_terminal(Rc::downgrade(&run), events));
        spawn_local(watch_waiting(Rc::downgrade(&run)));
        Ok(run)
    }

    /// Стан протоколу — з фази й ознаки вводу, а не окреме поле.
    pub fn state(&self) -> RunState {
        match self.life.get() {
            Life::Working => match &*self.input.borrow() {
                Seen::Running => RunState::Running,
                Seen::Waiting { has_question: true, .. } => RunState::Waiting,
                Seen::Waiting { .. } => RunState::Reading,
            },
            Life::Ended => RunState::Finished,
        }
    }

    pub fn running(&self) -> bool {
        self.life.get() == Life::Working
    }

    /// Процес `pid` — у цьому Run, і Run працює: Run — лідер своєї сесії,
    /// тож його процеси мають сесію з номером Run. tmux, демони й `setsid`
    /// мають свою.
    pub fn owns_process(&self, pid: i32) -> bool {
        // SAFETY: getsid лише читає номер сесії процесу.
        pid > 0 && self.running() && unsafe { libc::getsid(pid) } == self.pid as i32
    }

    /// Копія `Get … local` — цьому Run (TS-3.3). Run уже скінчився — копію
    /// не бере й повертає.
    pub fn adopt(&self, copy: crate::copies::OwnedCopy) -> Option<crate::copies::OwnedCopy> {
        if self.ended() {
            return Some(copy);
        }
        self.copies.borrow_mut().push(copy);
        None
    }

    /// Процес вийшов.
    /// Такт сесії (S-2.4): хід chat скінчився, поки сесія без вікна, —
    /// позначка «змінене без вікна». Хід — знак стану в заголовку (CS-3.9).
    pub fn watch_turn(&self, abandoned: bool) {
        if self.chat.borrow().is_empty() {
            return;
        }
        let working = self.screen.current_title().is_some_and(|title| title.starts_with(['◐', '◑']));
        if self.working.replace(working) && !working && abandoned {
            self.changed.set(true);
        }
    }

    pub fn ended(&self) -> bool {
        self.life.get() == Life::Ended
    }

    /// Новий приймач Run і знімок його стану (SPEC §40.1).
    pub fn set_sink(&self, owner: ConnId, sink: run_sink::Client) {
        self.sink.attach(Some(owner), sink, self);
    }

    /// Альтернативний екран увімкнено чи вимкнено (SH-8.1).
    fn alt_changed(&self, alt: bool) {
        if alt != self.alt_screen.replace(alt) {
            send_screen(&self.sink, alt, self.screen.seq());
        }
    }

    /// Ввід — програмі.
    pub fn input(&self, bytes: &[u8]) {
        if let Some(term) = self.term.borrow().as_ref() {
            term.write(bytes);
        }
    }

    /// Сигнальна клавіша (PT-2.39). Ctl-z програмі, що тримає клавіатуру, —
    /// ще й нагляд, чи не віддала вона термінал (SH-4.10).
    pub fn control(&self, key: mc_term::Control) {
        let Some(term) = self.term.borrow().clone() else { return };
        let watch = key == mc_term::Control::Suspend && term.cooked() == Some(false) && !self.suspending.get();
        term.control(key);
        if watch {
            self.suspending.set(true);
            spawn_local(watch_suspend(self.me.borrow().clone()));
        }
    }

    /// Сигнал групі процесів Run (сесія Run — її лідер).
    pub fn signal(&self, signal: i32) {
        if let Some(term) = self.term.borrow().as_ref() {
            term.signal(signal);
            return;
        }
        // SAFETY: сигнал групі процесів Run.
        unsafe { libc::kill(-(self.pid as i32), signal) };
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        // Скінчений Run: екрана, що міняв би розмір, уже нема — є знімок
        // (OP-8.13).
        if let Some(term) = self.term.borrow().as_ref() {
            term.resize(cols, rows);
        }
    }

    /// Логічні рядки виводу (SH-4.7): Run, що працює, — з емулятора, за
    /// наскрізними номерами; скінчений — з файла виводу, від 0 (DR-431).
    pub async fn lines(&self, from: u64, count: usize) -> DocLines {
        // Поки Run працює, документ — рядки його емулятора: їх показує полотно, і
        // на них стоїть виділення (SH-10.7).
        if let Some(found) = self.with_doc(|doc| doc_lines(doc, from, count)) {
            return found;
        }
        // Закінчений — з файла виводу, у пулі потоків (WGF #59).
        let reader = self.log.borrow().reader();
        smol::unblock(move || {
            let end = reader.len() as u64;
            let upto = from.saturating_add(count as u64).min(end);
            let lines = if from < upto { reader.lines(from as usize, (upto - from) as usize) } else { Vec::new() };
            DocLines { lines, first: 0, end }
        })
        .await
    }

    pub fn total_lines(&self) -> usize {
        if let Some(total) = self.with_doc(|doc| (doc.end_line().0 - doc.first_line().0) as usize) {
            return total;
        }
        self.log.borrow().len()
    }

    /// Емулятор Run для читання; після кінця — нема.
    fn with_doc<R>(&self, f: impl FnOnce(&dyn Readable) -> R) -> Option<R> {
        self.term.borrow().as_ref().map(|term| f(&**term))
    }

    pub fn set_palette(&self, palette: mc_term::Palette) {
        if let Some(term) = self.term.borrow().as_ref() {
            term.set_palette(palette);
        }
    }

    /// Процес вийшов, pty дочитано (TM-4.3): Run скінчився.
    fn finish(&self, code: i32) {
        if self.life.get() == Life::Ended {
            return;
        }
        self.exit.set(code);
        self.ended_at.set(unix_now());
        self.write_terminal_log();
        self.screen.deliver();
        self.life.set(Life::Ended);
        self.log.borrow_mut().close();
        self.report_finished();
        // Знімок екрана Terminal уже зробив: `exited` слухачеві йде раніше за
        // вихід власнику (TM-4.3).
        self.release_heavy();
        self.return_copies();
        let on_end = self.on_end.borrow_mut().take();
        if let Some(on_end) = on_end {
            on_end(self.id);
        }
    }

    /// Процес скінчився: копії Run повертаються на місце й відпускаються;
    /// невдачі — приймачеві (EN-4.4). Повернення не робить сесію зайнятою.
    fn return_copies(&self) {
        let taken = std::mem::take(&mut *self.copies.borrow_mut());
        if taken.is_empty() {
            return;
        }
        let me = self.me.borrow().clone();
        // Повернення стартує тут, а не з першим опитуванням задачі: закриття
        // сесії кидає виконавець, але не повернення (QD-3.1, R-23).
        let returned = crate::copies::give_back(taken);
        spawn_local(async move {
            let failures = returned.await;
            let Some(run) = me.upgrade() else { return };
            if failures.is_empty() {
                return;
            }
            run.copy_failures.borrow_mut().extend(failures);
            send_copy_failures(&run.sink, &run.copy_failures.borrow());
        });
    }

    /// Run забуто (бюджет, SPEC §40.2; закриття Runs, SL-10.2): лог — геть.
    fn forget(&self) {
        self.log.borrow_mut().drop_output();
    }

    /// Скінчений Run живе до кінця сесії (його вивід — у Runs), а
    /// емулятор із прокруткою і PTY — важкі: за день сотень команд Opsbox
    /// ріс би на гігабайти й вичерпував дескриптори. Відпускаються одразу:
    /// останній кадр полотна — уже знімок (OP-8.13).
    fn release_heavy(&self) {
        self.term.borrow_mut().take();
    }

    /// Запис Run (SH-9.3): кінцевий текст емулятора, «кадр», рамки. Знімок
    /// полотна переходить у номери файла виводу — документа скінченого Run
    /// (DR-431): рядок, що в файлі є, — свій номер; пропущений (злитий
    /// порожній, рамка) — номер наступного записаного.
    fn write_terminal_log(&self) {
        // Основний екран — і тоді, коли програма вийшла на альтернативному
        // (TUI впав, `kill -9`): інакше запис губив би весь вивід до неї (R-08).
        // Заповненість — самого основного екрана: після `clear` прокрутка над
        // ним і довгі логічні рядки її не роздувають (DL-1.1, R-57).
        let Some((lines, rows, screen_filled, first)) = self.with_doc(|doc| {
            let lines: Vec<_> = doc.final_lines().iter().map(|cells| mc_term::lines::render(cells)).collect();
            (lines, doc.view().rows, doc.filled_rows(), doc.first_line().0)
        }) else {
            return;
        };
        let watcher = &self.watcher;
        if watcher.jumped.get() && screen_filled * 2 >= rows {
            self.dropped.set(true);
        }
        // Файл порожній (`dropped`, без запису): номери знімка — від першого
        // рядка емулятора, документа поза полотном нема.
        if self.dropped.get() || !self.keep_output {
            self.screen.renumber(|line| line.saturating_sub(first));
            return;
        }
        let mut log = self.log.borrow_mut();
        let mut numbers = Vec::with_capacity(lines.len());
        for (index, line) in lines.iter().enumerate() {
            numbers.push(log.pushed());
            if self.command_line == Some(LineNo(first + index as u64)) {
                continue;
            }
            if watcher.positioned.get() && crate::runlog::is_frame_line(line) {
                continue;
            }
            log.push(&line.sgr);
        }
        let (cut, end) = (log.cut(), log.len() as u64);
        self.screen.renumber(|line| {
            let index = line.saturating_sub(first) as usize;
            match numbers.get(index) {
                Some(number) => number.saturating_sub(cut),
                // Порожні рядки екрана під останнім — за кінцем файла.
                None => end + (index - numbers.len()) as u64,
            }
        });
    }

    fn report_finished(&self) {
        log::info!("run {} finished: exit {:?}", self.id, self.exit.get());
        self.send_finished(&self.sink);
    }

    /// Подія кінця приймачеві `slot`: код, час, рядки виводу й процеси, що
    /// лишились.
    fn send_finished(&self, slot: &Slot<run_sink::Client>) {
        // Процеси, що лишились, — один раз на кінці (RM-2.2): знімок
        // скінченого Run для кожного нового приймача бере збережене, а не
        // обходить `/proc` щоразу (R-235).
        let leftovers = self.leftovers.borrow_mut().get_or_insert_with(|| session_processes(self.pid)).clone();
        let (exit, ended, lines) = (self.exit.get(), self.ended_at.get(), self.log.borrow().len() as u32);
        // Номер стану останнього кадру Run (NF-2.4): знімок скінченого Run
        // несе його ж, тож і пізнє полотно застосує кінець за кадром.
        let seq = self.screen.seq();
        slot.call(move |sink| {
            let mut request = sink.finished_request();
            let mut params = request.get();
            params.set_exit(exit);
            params.set_ended_at(ended);
            params.set_lines(lines);
            params.set_seq(seq);
            let mut list = params.init_leftovers(leftovers.len() as u32);
            for (index, pid) in leftovers.iter().enumerate() {
                list.set(index as u32, *pid);
            }
            request.send().promise
        });
    }

    /// Ознака «чекає вводу» — від Terminal (TM-4.6).
    fn terminal_waiting(&self) -> Option<mc_term::Waiting> {
        self.term.borrow().as_ref()?.waiting()
    }
}

/// Відповідь запиту рядків документа (`Run.lines`, `Shell.lines`): рядки
/// з номерами `max(from, first)..min(from + count, end)` і межі номерів, що
/// є. Рядків, що випали, у відповіді нема — чужих на їхньому місці теж
/// (TM-3.6, DR-431).
pub(crate) struct DocLines {
    pub lines: Vec<Vec<u8>>,
    pub first: u64,
    pub end: u64,
}

/// Логічні рядки емулятора за наскрізними номерами (TM-3.6).
pub(crate) fn doc_lines(doc: &dyn Readable, from: u64, count: usize) -> DocLines {
    let (first, end) = (doc.first_line().0, doc.end_line().0);
    let at = from.max(first);
    let upto = from.saturating_add(count as u64).min(end);
    let lines = if at < upto { doc.lines(LineNo(at), (upto - at) as usize).unwrap_or_default() } else { Vec::new() };
    DocLines { lines: lines.iter().map(|cells| mc_term::lines::render(cells).sgr).collect(), first, end }
}

/// Подія «програма взяла екран» (SH-8.1).
fn send_screen(slot: &Slot<run_sink::Client>, full: bool, seq: u64) {
    slot.call(move |sink| {
        let mut request = sink.screen_request();
        request.get().set_full(full);
        request.get().set_seq(seq);
        request.send().promise
    });
}

/// Подія «чекає» чи «відповіли» приймачеві Run.
pub fn send_seen(sink: &Slot<run_sink::Client>, seen: &Seen) {
    match seen {
        Seen::Running => {
            sink.call(|sink| sink.answered_request().send().promise);
        }
        Seen::Waiting { question, has_question, secret } => {
            sink.call(|sink| {
                let mut request = sink.waiting_request();
                let mut params = request.get();
                params.set_question(question.as_str());
                params.set_has_question(*has_question);
                params.set_secret(*secret);
                request.send().promise
            });
        }
    }
}

/// Слідкує за ознакою «чекає вводу» Run, поки він працює (SL-11.4): рішення
/// в Terminal, тут — лише зміна, про яку треба сказати.
async fn watch_waiting(run: Weak<RunCore>) {
    let mut seen = Seen::Running;
    loop {
        smol::Timer::after(WAIT_TICK).await;
        let Some(run) = run.upgrade() else { return };
        if !run.running() {
            return;
        }
        let now = match run.terminal_waiting() {
            Some(waiting) => Seen::Waiting { has_question: !waiting.question.trim().is_empty(), question: waiting.question, secret: waiting.secret },
            None => Seen::Running,
        };
        if now != seen {
            *run.input.borrow_mut() = now.clone();
            send_seen(&run.sink, &now);
            seen = now;
        }
    }
}

/// Скільки після Ctl-z чекати, що програма віддасть термінал.
const SUSPEND_WATCH: std::time::Duration = std::time::Duration::from_secs(3);

/// Скільки термінал мусить простояти відданим. Програма, що сама вертається
/// (`vim`), віддає його на мілісекунди: її не чіпати.
const SUSPEND_HELD: std::time::Duration = std::time::Duration::from_millis(100);

/// Програма, що на Ctl-z віддала термінал і чекає на `fg` (SH-4.10). У Run
/// оболонки з job control нема, `fg` їй ніхто не дасть, тож вона стояла б
/// вічно: Opsbox будить її сам і каже вікну. За станом процесу (`T`) цього не
/// побачити: група Run осиротіла, і `SIGTSTP` ядро відкидає.
async fn watch_suspend(run: Weak<RunCore>) {
    let started = std::time::Instant::now();
    let mut since = None;
    loop {
        smol::Timer::after(SUSPEND_HELD / 4).await;
        let Some(run) = run.upgrade() else { return };
        let cooked = run.term.borrow().as_ref().and_then(|term| term.cooked());
        since = match cooked {
            Some(true) => since.or_else(|| Some(std::time::Instant::now())),
            _ => None,
        };
        let suspended = since.is_some_and(|at| at.elapsed() >= SUSPEND_HELD);
        if suspended {
            run.signal(libc::SIGCONT);
            run.sink.call(|sink| sink.suspended_request().send().promise);
        }
        if suspended || !run.running() || started.elapsed() > SUSPEND_WATCH {
            run.suspending.set(false);
            return;
        }
    }
}

/// Знімок Run для нового приймача (SPEC §40.1): «Started», далі за
/// фазою — екран і питання чи `answered`, або кінець. Приймач у Pult бере повтор відомого
/// стану ідемпотентно.
impl crate::slot::Current<run_sink::Client> for RunCore {
    fn current(&self, slot: &Slot<run_sink::Client>) {
        let log = crate::vfs_calls::path_bytes(&self.log.borrow().path);
        let (pid, started_at) = (self.pid, self.started_at);
        slot.call(move |sink| {
            let mut request = sink.started_request();
            request.get().set_pid(pid);
            request.get().set_started_at(started_at);
            request.get().set_log(&log);
            request.send().promise
        });
        match self.life.get() {
            Life::Working => {
                if self.alt_screen.get() {
                    send_screen(slot, true, 0);
                }
                // Не чекає вводу — `answered`: питання старого з'єднання
                // зникає (PT-2.18, PT-4.9).
                send_seen(slot, &self.input.borrow().clone());
            }
            Life::Ended => self.send_finished(slot),
        }
        let failures = self.copy_failures.borrow();
        if !failures.is_empty() {
            send_copy_failures(slot, &failures);
        }
    }
}

/// Невдалі повернення копій Run — приймачеві.
fn send_copy_failures(slot: &Slot<run_sink::Client>, failures: &[crate::copies::Failure]) {
    let failures = failures.to_vec();
    slot.call(move |sink| {
        let mut request = sink.copies_returned_request();
        let mut list = request.get().init_failures(failures.len() as u32);
        for (index, failure) in failures.iter().enumerate() {
            let mut out = list.reborrow().get(index as u32);
            mc_proto::convert::write_path(out.reborrow().init_place(), &failure.place);
            mc_proto::convert::write_error(out.reborrow().init_error(), &failure.error);
            out.set_kept(&crate::vfs_calls::path_bytes(&failure.kept));
        }
        request.send().promise
    });
}

impl Drop for RunCore {
    fn drop(&mut self) {
        // Run падає раніше за свій кінець (сесія, потік): копії — на місце
        // поза виконавцем сесії (TS-3.3).
        crate::copies::give_back_detached(std::mem::take(self.copies.get_mut()));
    }
}

/// Процеси тієї самої сесії, що й Run, — ті, що лишились після нього.
pub(crate) fn session_processes(sid: u32) -> Vec<u32> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else { return found };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else { continue };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        // Поле 6 — сесія; ім'я програми в дужках може мати пробіли.
        let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else { continue };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.get(3).and_then(|s| s.parse::<u32>().ok()) == Some(sid) && fields.first() != Some(&"Z") {
            found.push(pid);
        }
    }
    found
}

/// Події Terminal власнику: альтернативний екран і вихід процесу; мітки й
/// каталог Run нікуди не йдуть — Run їх не потребує.
async fn watch_terminal(weak: Weak<RunCore>, events: smol::channel::Receiver<mc_term::terminal::Event>) {
    while let Ok(event) = events.recv().await {
        let Some(run) = weak.upgrade() else { return };
        match event {
            mc_term::terminal::Event::AltScreen(alt) => run.alt_changed(alt),
            mc_term::terminal::Event::Exited(code) => {
                run.finish(code);
                return;
            }
            mc_term::terminal::Event::Mark(_) | mc_term::terminal::Event::Cwd(_) => {}
        }
    }
}

// --- RPC -------------------------------------------------------------------

/// `Runner` для Pult.
pub struct RunnerImpl {
    pub runner: Rc<Runner>,
    /// З'єднання, що взяло Runner.
    pub owner: ConnId,
}

/// Палітра теми Pult (SH-10.4).
pub(crate) fn read_palette(reader: mc_proto::opsbox_capnp::palette::Reader) -> mc_term::Palette {
    let rgb = |r: mc_proto::opsbox_capnp::rgb::Reader| mc_term::Rgb { r: r.get_r(), g: r.get_g(), b: r.get_b() };
    let colors = reader.get_colors().map(|list| list.iter().map(rgb).collect()).unwrap_or_default();
    mc_term::Palette { colors, fg: reader.get_fg().ok().map(rgb), bg: reader.get_bg().ok().map(rgb) }
}

fn read_request(params: runner::RunParams) -> Result<Request, capnp::Error> {
    let params = params.get()?;
    let texts = |list: capnp::text_list::Reader| list.iter().filter_map(|p| p.ok().and_then(|p| p.to_string().ok())).collect::<Vec<_>>();
    let log_exceptions = texts(params.get_log_exceptions()?);
    Ok(Request {
        cmd: params.get_cmd()?.to_string()?,
        dir: crate::vfs_calls::os_path(params.get_dir()?),
        origin: params.get_origin()?,
        keep_output: params.get_keep_output(),
        cols: params.get_cols(),
        rows: params.get_rows(),
        palette: params.has_palette().then(|| params.get_palette().ok().map(read_palette)).flatten(),
        log_exceptions,
        prompt: params.get_prompt()?.to_string()?,
        chat: params.get_chat()?.to_string()?,
        sink: params.get_sink().ok(),
        owner: None,
        key: mc_proto::convert::read_key(params.get_key()),
    })
}

impl runner::Server for RunnerImpl {
    async fn run(self: capnp::capability::Rc<Self>, params: runner::RunParams, mut results: runner::RunResults) -> Result<(), capnp::Error> {
        let copies: Vec<mc_proto::opsbox_capnp::copy::Client> = params.get()?.get_copies()?.iter().collect::<Result<_, _>>()?;
        let mut request = read_request(params)?;
        request.owner = Some(self.owner);
        // Повтор ключа (PT-4.2): той самий Run новому приймачу зі знімком;
        // запуск того самого ключа, що ще йде, — спершу дочекатися.
        if request.key.is_some() {
            if self.runner.starting.borrow().contains(&request.key) {
                self.runner.settled().await;
            }
            if let Some(run) = self.runner.find_key(request.key) {
                if let Some(sink) = request.sink.take() {
                    run.set_sink(self.owner, sink);
                }
                let owner = self.owner;
                crate::vfs_calls::put(results.get().init_result(), Ok::<_, mc_vfs::VfsError>(run), |mut out, run| {
                    out.set_id(run.id);
                    out.set_keep_output(run.keep_output);
                    out.set_run(capnp_rpc::new_client(RunImpl { run, owner }));
                });
                return Ok(());
            }
        }
        // Копії вікна переходять до Run у мить, коли Opsbox прийняв запит
        // (TS-3.2, PT-4.11): спершу перевірка всіх — копія не цієї сесії чи
        // вже не вікна відмовляє запуск, і жодна не переходить (PT-2.35).
        let handed = match self.runner.copies.take(&copies, "Runner.run").await {
            Ok(handed) => handed,
            Err(err) => {
                mc_proto::convert::write_error(results.get().init_result().init_err(), &err);
                return Ok(());
            }
        };
        // Помилка запуску — з видом, полем `result` (OP-8.10); запуск не
        // вдався — квитки падають, копії прибираються (TS-3.2).
        let started = if request.dir.is_dir() {
            self.runner.start(request).await
        } else {
            Err(mc_vfs::VfsError::NotFound)
        };
        if let Ok(run) = &started {
            run.copies.borrow_mut().extend(handed);
            // Програма встигла скінчитись, поки запуск чекав Parent: копії —
            // одразу назад.
            if run.ended() {
                run.return_copies();
            }
            self.runner.trim();
        }
        let owner = self.owner;
        crate::vfs_calls::put(results.get().init_result(), started, |mut out, run| {
            out.set_id(run.id);
            out.set_keep_output(run.keep_output);
            out.set_run(capnp_rpc::new_client(RunImpl { run, owner }));
        });
        Ok(())
    }

    async fn list(self: capnp::capability::Rc<Self>, _: runner::ListParams, mut results: runner::ListResults) -> Result<(), capnp::Error> {
        // Запуск, що чекає Parent, ще не в списку: звірка після обриву не
        // має його пропустити (PT-2.17, крок 4).
        self.runner.settled().await;
        let runs = self.runner.runs();
        let mut list = results.get().init_runs(runs.len() as u32);
        for (index, run) in runs.iter().enumerate() {
            let mut info = list.reborrow().get(index as u32);
            info.set_id(run.id);
            info.set_cmd(run.cmd.as_str());
            info.set_dir(&crate::vfs_calls::path_bytes(&run.dir));
            info.set_origin(run.origin);
            info.set_prompt(run.prompt.as_str());
            info.set_started_at(run.started_at);
            info.set_ended_at(run.ended_at.get());
            info.set_exit(run.exit.get());
            info.set_state(run.state());
            info.set_lines(run.total_lines() as u32);
            info.set_keep_output(run.keep_output);
            info.set_dropped(run.dropped.get());
            info.set_log(&crate::vfs_calls::path_bytes(&run.log.borrow().path));
            info.set_chat(run.chat.borrow().as_str());
            // Позначку віддано — знято (S-2.4).
            info.set_changed(run.changed.take());
            mc_proto::convert::write_key(info.init_key(), run.key);
        }
        Ok(())
    }

    async fn get(self: capnp::capability::Rc<Self>, params: runner::GetParams, mut results: runner::GetResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let found = self.runner.find(params.get_id()).ok_or(mc_vfs::VfsError::NotFound);
        // Новий приймач одразу отримує знімок поточного стану (SPEC
        // §40.1; codeReview261008 #18).
        if let Ok(run) = &found {
            run.set_sink(self.owner, params.get_sink()?);
        }
        let owner = self.owner;
        crate::vfs_calls::put(results.get().init_result(), found, |mut out, run| out.set_run(capnp_rpc::new_client(RunImpl { run, owner })));
        Ok(())
    }

    async fn complete(self: capnp::capability::Rc<Self>, params: runner::CompleteParams, mut results: runner::CompleteResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let line = params.get_line()?.to_string()?;
        let cursor = params.get_cursor() as usize;
        let dir = crate::vfs_calls::os_path(params.get_dir()?);
        let answer = crate::bashcomplete::complete(self.runner.parent(), &line, cursor, &dir).await.map_err(mc_vfs::VfsError::from);
        crate::vfs_calls::put_data(results.get().init_result(), answer);
        Ok(())
    }

    async fn search(self: capnp::capability::Rc<Self>, params: runner::SearchParams, mut results: runner::SearchResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let text = params.get_text()?.to_string()?;
        if let Some((run, line)) = self.runner.search(text, params.get_from_run(), params.get_from_line() as usize).await {
            results.get().set_run(run);
            results.get().set_line(line as u32);
            results.get().set_found(true);
        }
        Ok(())
    }

    async fn environment(self: capnp::capability::Rc<Self>, _: runner::EnvironmentParams, mut results: runner::EnvironmentResults) -> Result<(), capnp::Error> {
        // Parent не стартував — причина, не відповів — `io`: Pult кешує
        // середовище лише на успіх (PT-4.7).
        let vars = match self.runner.parent().environment().await {
            Ok(Some(vars)) => Ok(vars),
            Ok(None) => Err(mc_vfs::VfsError::Io("The parent shell did not answer".into())),
            Err(failure) => Err(failure.into()),
        };
        crate::vfs_calls::put(results.get().init_result(), vars, |out, vars| {
            let mut list = out.init_vars(vars.len() as u32);
            for (index, (name, value)) in vars.iter().enumerate() {
                let mut var = list.reborrow().get(index as u32);
                var.set_name(name);
                var.set_value(value);
            }
        });
        Ok(())
    }

    async fn parse(self: capnp::capability::Rc<Self>, params: runner::ParseParams, mut results: runner::ParseResults) -> Result<(), capnp::Error> {
        let line = params.get()?.get_line()?.to_string()?;
        // Parent не відповів — рядок як є і вважається повним: краще віддати
        // bash, ніж тримати в Prompt. Не стартував — причина (PT-4.1).
        use crate::parent::Parsed;
        let parsed = self.runner.parent().parse(&line).await.map(|parsed| parsed.unwrap_or(Parsed::Complete(line))).map_err(mc_vfs::VfsError::from);
        crate::vfs_calls::put(results.get().init_result(), parsed, |mut out, parsed| match parsed {
            Parsed::Complete(line) => {
                out.set_complete(true);
                out.set_line(line.as_str());
            }
            Parsed::Incomplete(line) => out.set_line(line.as_str()),
            Parsed::Print(line) => {
                out.set_print(true);
                out.set_line(line.as_str());
            }
            Parsed::Failed(failure) => out.set_failure(failure.as_str()),
        });
        Ok(())
    }

    async fn close_runs(self: capnp::capability::Rc<Self>, params: runner::CloseRunsParams, _: runner::CloseRunsResults) -> Result<(), capnp::Error> {
        let keep: Vec<u64> = params.get()?.get_keep()?.iter().collect();
        self.runner.close_runs(&keep);
        Ok(())
    }

    async fn forget(self: capnp::capability::Rc<Self>, params: runner::ForgetParams, _: runner::ForgetResults) -> Result<(), capnp::Error> {
        let ids: Vec<u64> = params.get()?.get_ids()?.iter().collect();
        self.runner.forget_runs(&ids);
        Ok(())
    }

    async fn set_log_limit(self: capnp::capability::Rc<Self>, params: runner::SetLogLimitParams, _: runner::SetLogLimitResults) -> Result<(), capnp::Error> {
        self.runner.set_log_limit(params.get()?.get_log_limit());
        Ok(())
    }
}

/// Runner, що не стартував (B-145): запуск, доповнення, середовище й повнота
/// відповідають причиною полем `result` з видом `notStarted` (PT-4.1), решта
/// — порожнім.
pub struct FailedRunner {
    pub reason: String,
}

impl FailedRunner {
    fn failed<T>(&self) -> Result<T, mc_vfs::VfsError> {
        Err(mc_vfs::VfsError::NotStarted(self.reason.clone()))
    }
}

impl runner::Server for FailedRunner {
    async fn run(self: capnp::capability::Rc<Self>, _: runner::RunParams, mut results: runner::RunResults) -> Result<(), capnp::Error> {
        crate::vfs_calls::put(results.get().init_result(), self.failed::<std::convert::Infallible>(), |_, never| match never {});
        Ok(())
    }

    async fn list(self: capnp::capability::Rc<Self>, _: runner::ListParams, _: runner::ListResults) -> Result<(), capnp::Error> {
        Ok(())
    }

    async fn get(self: capnp::capability::Rc<Self>, _: runner::GetParams, mut results: runner::GetResults) -> Result<(), capnp::Error> {
        let failed: Result<std::convert::Infallible, mc_vfs::VfsError> = Err(mc_vfs::VfsError::NotFound);
        crate::vfs_calls::put(results.get().init_result(), failed, |_, never| match never {});
        Ok(())
    }

    async fn complete(self: capnp::capability::Rc<Self>, _: runner::CompleteParams, mut results: runner::CompleteResults) -> Result<(), capnp::Error> {
        crate::vfs_calls::put_data(results.get().init_result(), self.failed());
        Ok(())
    }

    async fn search(self: capnp::capability::Rc<Self>, _: runner::SearchParams, _: runner::SearchResults) -> Result<(), capnp::Error> {
        Ok(())
    }

    async fn environment(self: capnp::capability::Rc<Self>, _: runner::EnvironmentParams, mut results: runner::EnvironmentResults) -> Result<(), capnp::Error> {
        crate::vfs_calls::put(results.get().init_result(), self.failed::<std::convert::Infallible>(), |_, never| match never {});
        Ok(())
    }

    async fn parse(self: capnp::capability::Rc<Self>, _: runner::ParseParams, mut results: runner::ParseResults) -> Result<(), capnp::Error> {
        crate::vfs_calls::put(results.get().init_result(), self.failed::<std::convert::Infallible>(), |_, never| match never {});
        Ok(())
    }

    async fn close_runs(self: capnp::capability::Rc<Self>, _: runner::CloseRunsParams, _: runner::CloseRunsResults) -> Result<(), capnp::Error> {
        Ok(())
    }
}

/// `Run` для Pult.
pub struct RunImpl {
    pub run: Rc<RunCore>,
    /// З'єднання, якому віддано Run.
    pub owner: ConnId,
}

/// Ввід Run — потік (PT-2.38).
impl crate::input::Target for RunCore {
    fn write(&self, bytes: &[u8]) {
        self.input(bytes);
    }

    fn eof(&self) {
        self.input(b"\x04");
    }

    fn terminal(&self) -> Option<Rc<mc_term::Terminal>> {
        self.term.borrow().clone()
    }
}

impl run::Server for RunImpl {
    async fn input(self: capnp::capability::Rc<Self>, _: run::InputParams, mut results: run::InputResults) -> Result<(), capnp::Error> {
        let target: Rc<dyn crate::input::Target> = self.run.clone();
        results.get().set_input(capnp_rpc::new_client(crate::input::InputImpl(target)));
        Ok(())
    }

    async fn signal(self: capnp::capability::Rc<Self>, params: run::SignalParams, _: run::SignalResults) -> Result<(), capnp::Error> {
        match crate::input::sent(params.get()?.get_sig()?) {
            crate::input::Sent::Key(key) => {
                self.run.control(key);
            }
            crate::input::Sent::Group(signal) => self.run.signal(signal),
        }
        Ok(())
    }

    async fn resize(self: capnp::capability::Rc<Self>, params: run::ResizeParams, _: run::ResizeResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.run.resize(params.get_cols(), params.get_rows());
        Ok(())
    }

    async fn attach(self: capnp::capability::Rc<Self>, params: run::AttachParams, _: run::AttachResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        if params.has_palette() {
            self.run.set_palette(read_palette(params.get_palette()?));
        }
        self.run.screen.attach(self.owner, params.get_sink()?);
        Ok(())
    }

    async fn relabel(self: capnp::capability::Rc<Self>, params: run::RelabelParams, _: run::RelabelResults) -> Result<(), capnp::Error> {
        *self.run.chat.borrow_mut() = mc_proto::convert::text(params.get()?.get_chat()?)?;
        Ok(())
    }

    async fn release(self: capnp::capability::Rc<Self>, _: run::ReleaseParams, _: run::ReleaseResults) -> Result<(), capnp::Error> {
        // Відпускає лише своє полотно: пізній `release` старого з'єднання
        // нового не чіпає (SC-5.4).
        self.run.screen.disconnected(self.owner);
        Ok(())
    }

    async fn lines(self: capnp::capability::Rc<Self>, params: run::LinesParams, mut results: run::LinesResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let found = self.run.lines(params.get_from(), params.get_count() as usize).await;
        let mut out = results.get();
        out.set_first(found.first);
        out.set_end(found.end);
        let mut list = out.init_lines(found.lines.len() as u32);
        for (index, line) in found.lines.iter().enumerate() {
            list.set(index as u32, line);
        }
        Ok(())
    }
}
