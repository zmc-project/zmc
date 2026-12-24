//! Parent shell сесії (SPEC §37.2): прихований інтерактивний
//! bash зі станом валізи. Сам нічого з набраного не виконує — відповідає на
//! запити (доповнення, розбір рядка, змінна, історія) і пише знімок стану, з
//! якого стартують Runs.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use crate::records::{Kind, Pending, Reader};
use crate::server::spawn_local;

/// Службові скрипти Parent shell і Run — у сирцях, на диск їх кладе Opsbox.
pub const COMPLETE_BASH: &str = include_str!("../assets/zmc-complete.bash");
pub const PARENT_BASH: &str = include_str!("../assets/zmc-parent.bash");
pub const RUN_BASH: &str = include_str!("../assets/zmc-run.bash");

/// Аргументи bash Run: `zmc-run.bash` лише готує середовище, а рядок
/// команди виконується в `-c`. Так помилки команди мають ім'я `bash`, а не
/// шлях службового скрипта (`bash: line 1: vim: command not found`), і `$0`
/// команди — `bash`. `shift` прибирає шлях скрипта з `$1`.
pub fn run_args(script: &std::path::Path) -> Vec<String> {
    ["--norc", "--noprofile", "-c", "source \"$1\"; shift; eval -- \"$__zmc_cmd\"", "bash"]
        .into_iter()
        .map(String::from)
        .chain([script.to_string_lossy().into_owned()])
        .collect()
}

/// Файли Runner сесії: `runner/<сесія>/`.
#[derive(Clone, Debug)]
pub struct Files {
    pub dir: PathBuf,
    /// Знімок стану Parent (SH-3.3).
    pub state: PathBuf,
    pub run_script: PathBuf,
    pub nested_rc: PathBuf,
    /// Історія: робоча копія валізи чи своя файл сесії без валізи.
    pub histfile: PathBuf,
    pub shellrc: Option<PathBuf>,
    pub own: PathBuf,
}

impl Files {
    /// Каталог і скрипти; `valise` — робочі копії валізи сесії.
    pub fn new(session: u64, valise: Option<&crate::valise::Files>) -> std::io::Result<Self> {
        let dir = crate::paths::runner_dir(session)?;
        std::fs::create_dir_all(dir.join("runs"))?;
        let histfile = valise.map_or_else(|| dir.join("history"), |files| files.histfile.clone());
        let shellrc = valise.map(|files| files.shellrc.clone());
        let files = Self {
            state: dir.join("state.bash"),
            run_script: dir.join("zmc-run.bash"),
            nested_rc: dir.join("nested.bashrc"),
            own: dir.join("own"),
            histfile,
            shellrc,
            dir,
        };
        mc_paths::atomic::write_atomic(&dir_file(&files.dir, "zmc-complete.bash"), COMPLETE_BASH.as_bytes())?;
        mc_paths::atomic::write_atomic(&dir_file(&files.dir, "zmc-parent.bash"), PARENT_BASH.as_bytes())?;
        mc_paths::atomic::write_atomic(&files.run_script, RUN_BASH.as_bytes())?;
        if !files.own.exists() {
            mc_paths::atomic::write_atomic(&files.own, b"")?;
        }
        Ok(files)
    }

    fn valise_shell(&self) -> mc_subshell::ValiseShell<'_> {
        mc_subshell::ValiseShell { histfile: &self.histfile, own: &self.own, shellrc: self.shellrc.as_deref().filter(|path| path.is_file()) }
    }

    /// Файл виводу Run.
    pub fn log(&self, run: u64) -> PathBuf {
        self.dir.join("runs").join(format!("{run}.log"))
    }

}

fn dir_file(dir: &std::path::Path, name: &str) -> PathBuf {
    dir.join(name)
}

/// Живий процес Parent: `Child` і stdin завжди лежать у комірці власника
/// (AO-2.3) — убити й прибрати процес може лише він, за `Child`, а не за
/// номером.
struct Process {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
}

/// stdout Parent — записи (PT-2.24), один читач: читання бере його з
/// комірки на час очікування.
type Stdout = Reader<smol::Async<std::process::ChildStdout>>;

/// Найдовший вміст запису Parent: Parent пише сам, по одному, тож межа лише
/// від сміття.
const RECORD_MAX: usize = 256 << 20;

/// Чому Parent не стартував (PT-4.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartFailure {
    /// bash не запустився: текст помилки ОС.
    NoBash(String),
    /// Нема мітки готовності за `READY_TIMEOUT`: `.bashrc` висить, читає
    /// stdin чи міняє оболонку (`exec zsh`).
    NoReady,
    /// bash вийшов до мітки готовності.
    ExitedEarly(std::process::ExitStatus),
    /// bash машини старший за 4.4 (DR-432): причина текстом.
    OldBash(String),
}

impl std::fmt::Display for StartFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use std::os::unix::process::ExitStatusExt as _;
        write!(f, "The parent shell did not start: ")?;
        match self {
            StartFailure::NoBash(err) => write!(f, "cannot run bash: {err}"),
            StartFailure::OldBash(reason) => write!(f, "{reason}"),
            StartFailure::NoReady => write!(
                f,
                "bash was not ready in {} s (~/.bashrc waits for input or replaces the shell)",
                READY_TIMEOUT.as_secs()
            ),
            StartFailure::ExitedEarly(status) => match (status.code(), status.signal()) {
                (Some(code), _) => write!(f, "bash exited with code {code} before it was ready"),
                (None, Some(signal)) => write!(f, "bash was killed by signal {signal} before it was ready"),
                (None, None) => write!(f, "bash exited before it was ready"),
            },
        }
    }
}

impl From<StartFailure> for mc_vfs::VfsError {
    fn from(failure: StartFailure) -> Self {
        mc_vfs::VfsError::NotStarted(failure.to_string())
    }
}

/// Відповідь Parent на запит.
#[derive(Debug, Default, PartialEq, Eq)]
pub enum Answer {
    /// Вміст запису відповіді.
    Reply(Vec<u8>),
    /// Parent не відповів (межа часу, зламаний канал), форк доповнення
    /// скасовано чи кинуто виклик.
    #[default]
    None,
    /// Parent не стартував (PT-4.5).
    NotStarted(StartFailure),
}

impl Answer {
    /// Вміст відповіді; невдалий старт — як «не відповів».
    pub fn reply(self) -> Option<Vec<u8>> {
        match self {
            Answer::Reply(body) => Some(body),
            Answer::None | Answer::NotStarted(_) => None,
        }
    }

    /// Вміст відповіді чи `None`, а невдалий старт — помилкою.
    pub fn started(self) -> Result<Option<Vec<u8>>, StartFailure> {
        match self {
            Answer::Reply(body) => Ok(Some(body)),
            Answer::None => Ok(None),
            Answer::NotStarted(failure) => Err(failure),
        }
    }
}

/// Parent shell. Запити йдуть по одному (черга, RE-5.1); кожен — у фоновій
/// задачі, тож скасований виклик Pult не розсинхронізує канал: задача дочитує
/// відповідь (PT-4.4).
pub struct Parent {
    files: Files,
    process: RefCell<Option<Process>>,
    /// stdout процесу; поки читання чекає, його вийнято.
    stdout: RefCell<Option<Stdout>>,
    /// Номер життя процесу: читання повертає stdout лише тому процесові, у
    /// якого його взяло (`kill` номер міняє).
    life: Cell<u64>,
    queue: Rc<smol::lock::Mutex<()>>,
    /// Номер останнього запиту (PT-2.27).
    nonce: Cell<u64>,
    /// Знімок стану готовий (Parent дійшов до циклу запитів).
    ready: Cell<bool>,
    /// Невдалий старт (PT-4.5): до `reset` Parent наново не піднімається, і
    /// кожен запит одразу відмовляє цією причиною.
    failed: RefCell<Option<StartFailure>>,
    /// Лічильник `reset`: старт, що почався до зміни, своєї невдачі не
    /// запам'ятовує — наступний запит стартує з нового.
    epoch: Cell<u64>,
}

/// Скільки чекати мітки готовності: `.bashrc`, що робить `exec fish`, висить
/// чи читає stdin, мітки не дасть ніколи.
const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Скільки чекати відповіді на запит (SPEC §43.5): `_comp_load`, що завис,
/// чи функція доповнення, що чекає мережі, тримали б чергу — і Runs, що
/// стоять у ній, — без кінця. Не дочекались — Parent убивається, наступний
/// запит підніме новий.
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// `future`, але не довше за `limit`; `None` — час вийшов.
pub async fn within<T>(limit: std::time::Duration, future: impl std::future::Future<Output = T>) -> Option<T> {
    use futures::FutureExt as _;
    let future = future.fuse();
    let timer = smol::Timer::after(limit).fuse();
    futures::pin_mut!(future, timer);
    futures::select! {
        value = future => Some(value),
        _ = timer => None,
    }
}

impl Parent {
    pub fn new(files: Files) -> Rc<Self> {
        Rc::new(Self {
            files,
            process: RefCell::default(),
            stdout: RefCell::default(),
            life: Cell::new(0),
            queue: Rc::default(),
            nonce: Cell::new(0),
            ready: Cell::new(false),
            failed: RefCell::new(None),
            epoch: Cell::new(0),
        })
    }

    /// Запускає bash, якщо його нема чи він помер після вдалого старту
    /// (SH-3.5). Невдалий старт запам'ятовується (PT-4.5): 15 с чекає лише
    /// перший запит, решта відмовляє одразу, доки `reset` не змінить того, з
    /// чого Parent стартує.
    ///
    /// Старт, який перебив `reset` (розпакування валізи), — не невдача
    /// запиту, що його чекав: Parent стартує наново з новим (R-298).
    async fn ensure(&self) -> Result<(), StartFailure> {
        loop {
            if let Some(failure) = self.failed.borrow().clone() {
                return Err(failure);
            }
            // Ensure іде в черзі, тож живого читання зараз нема: stdout, якого
            // нема в комірці, загубило покинуте читання — такий процес
            // відповідати вже не може.
            let alive = self.process.borrow_mut().as_mut().is_some_and(|process| matches!(process.child.try_wait(), Ok(None)));
            if alive && self.stdout.borrow().is_some() {
                return Ok(());
            }
            self.kill();
            let epoch = self.epoch.get();
            if let Some(reason) = crate::shell::bash_too_old() {
                return Err(self.fail(epoch, StartFailure::OldBash(reason)));
            }
            let (process, stdout) = match self.spawn() {
                Ok(spawned) => spawned,
                Err(err) => return Err(self.fail(epoch, StartFailure::NoBash(mc_vfs::unix_error_string(&err)))),
            };
            *self.process.borrow_mut() = Some(process);
            *self.stdout.borrow_mut() = Some(stdout);
            // Усе, що надрукував `.bashrc`, — до мітки готовності.
            let started = {
                use futures::FutureExt as _;
                let marker = self.skip_ready().fuse();
                let timeout = smol::Timer::after(READY_TIMEOUT).fuse();
                futures::pin_mut!(marker, timeout);
                futures::select! {
                    started = marker => started,
                    _ = timeout => Err(StartFailure::NoReady),
                }
            };
            match started {
                Ok(()) => {
                    self.ready.set(true);
                    return Ok(());
                }
                Err(_) if self.epoch.get() != epoch => continue,
                Err(failure) => {
                    self.kill();
                    return Err(self.fail(epoch, failure));
                }
            }
        }
    }

    /// Запам'ятати невдалий старт, якщо з його початку не було `reset`.
    fn fail(&self, epoch: u64, failure: StartFailure) -> StartFailure {
        log::error!("opsbox: {failure}");
        if self.epoch.get() == epoch {
            *self.failed.borrow_mut() = Some(failure.clone());
        }
        failure
    }

    fn spawn(&self) -> std::io::Result<(Process, Stdout)> {
        let files = &self.files;
        let driver = [files.dir.join("zmc-complete.bash"), files.dir.join("zmc-parent.bash")];
        let driver: Vec<&std::path::Path> = driver.iter().map(PathBuf::as_path).collect();
        let rcfile = files.dir.join("parent.bashrc");
        let valise = files.valise_shell();
        mc_paths::atomic::write_atomic(&rcfile, mc_subshell::parent_rcfile(&valise, &files.state, &driver, &files.dir).as_bytes())?;
        // `shellrc` міг з'явитися чи зникнути — вкладений bash бере те саме.
        mc_paths::atomic::write_atomic(&files.nested_rc, mc_subshell::nested_rcfile(&valise).as_bytes())?;
        let mut child = std::process::Command::new("bash")
            .arg("--rcfile")
            .arg(&rcfile)
            .arg("-i")
            .current_dir(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(std::io::Error::other("no pipes"));
        };
        let stdout = Reader::new(smol::Async::new(stdout)?, crate::records::Parser::new(None, RECORD_MAX));
        Ok((Process { child, stdin }, stdout))
    }

    /// Читання повертає stdout у комірку — лише якщо процес той самий, що
    /// був, коли його брали.
    fn give_back(&self, life: u64, stdout: Stdout) {
        if self.life.get() == life {
            *self.stdout.borrow_mut() = Some(stdout);
        }
    }

    /// Пропускає вивід Parent до мітки готовності включно. stdout
    /// скінчився без мітки — bash вийшов (чи закрив stdout і чекає):
    /// причина — його код виходу, щойно він є.
    async fn skip_ready(&self) -> Result<(), StartFailure> {
        let life = self.life.get();
        let Some(mut stdout) = self.stdout.borrow_mut().take() else { return Err(StartFailure::NoReady) };
        let ready = stdout.skip_past(b"ZMC-READY\0").await;
        self.give_back(life, stdout);
        if ready && self.life.get() == life {
            return Ok(());
        }
        loop {
            // Процес убили (`reset`) — чекати нема на що.
            if self.life.get() != life {
                return Err(StartFailure::NoReady);
            }
            if let Some(process) = self.process.borrow_mut().as_mut()
                && let Ok(Some(status)) = process.child.try_wait()
            {
                return Err(StartFailure::ExitedEarly(status));
            }
            smol::Timer::after(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Наступний запис відповіді (PT-2.26).
    async fn read_record(&self) -> Option<crate::records::Record> {
        let life = self.life.get();
        let mut stdout = self.stdout.borrow_mut().take()?;
        let record = stdout.next().await;
        self.give_back(life, stdout);
        record
    }

    fn write(&self, request: &[u8]) -> bool {
        use std::io::Write as _;
        let mut process = self.process.borrow_mut();
        let Some(process) = process.as_mut() else {
            return false;
        };
        process.stdin.write_all(request).and_then(|()| process.stdin.flush()).is_ok()
    }

    /// Запит виду `kind` з полями `args`; відповідь — вміст запису `reply`,
    /// `Answer::None` — Parent не відповів, форк доповнення скасовано чи
    /// кинуто виклик, `Answer::NotStarted` — Parent не стартував (PT-4.5).
    ///
    /// Ознака «скасовано» спільна для виклику й задачі (PT-4.4): запит,
    /// скасований до свого ходу, у Parent не пишеться; номер форку, що прийшов
    /// після скасування, отримує `SIGKILL` дерева тієї ж миті, а задача лише
    /// дочитує запис `killed`, щоб канал був готовий до наступного запиту.
    pub fn call(self: &Rc<Self>, kind: &[u8], args: Vec<Vec<u8>>) -> Pending<Answer> {
        let (cancel, send, pending) = crate::records::pending(libc::SIGKILL);
        let this = self.clone();
        let kind = kind.to_vec();
        spawn_local(async move {
            let _turn = this.queue.lock().await;
            // Скасований до свого ходу — Parent навіть не стартує заради нього;
            // скасування за час старту ловить `turn` перед записом.
            if cancel.cancelled() {
                return;
            }
            let answer = this.turn(&kind, &args, &cancel).await;
            let _ = send.send(answer);
        });
        pending
    }

    /// Хід запиту (PT-2.5): від запису запиту до останнього запису відповіді.
    /// Межа — `CALL_TIMEOUT` на кожен запис до номера форку; після нього
    /// форк рахує, скільки треба, а скасовує його виклик (SH-7.4, DR-200).
    async fn turn(&self, kind: &[u8], args: &[Vec<u8>], cancel: &crate::records::Cancel) -> Answer {
        if let Err(failure) = self.ensure().await {
            return Answer::NotStarted(failure);
        }
        // Хід настає записом: запит, скасований за час старту Parent, у
        // Parent не пишеться (PT-4.4, AO-2.4, R-299).
        if cancel.cancelled() {
            return Answer::None;
        }
        let nonce = self.nonce.get() + 1;
        self.nonce.set(nonce);
        let fields: Vec<&[u8]> = args.iter().map(Vec::as_slice).collect();
        let mut forked = false;
        if self.write(&crate::records::request_record(nonce, kind, &fields)) {
            loop {
                let record = if forked { self.read_record().await } else { within(CALL_TIMEOUT, self.read_record()).await.flatten() };
                let Some(record) = record else { break };
                // Чужий номер — запис, якого вже ніхто не чекає (PT-2.26).
                if record.nonce != nonce {
                    continue;
                }
                match record.kind {
                    Kind::Pid => {
                        cancel.started(record.pid());
                        forked = true;
                    }
                    Kind::Reply | Kind::File => return Answer::Reply(record.body),
                    Kind::Killed => return Answer::None,
                }
            }
        }
        // Канал розсинхронізувався чи bash помер: форк — геть, наступний
        // запит — з новим Parent.
        log::warn!("opsbox: Parent shell не відповів на запит — перезапуск");
        cancel.kill();
        self.kill();
        Answer::None
    }

    /// Чекає, поки Parent запише знімок стану (перший старт сесії).
    pub async fn ready(self: &Rc<Self>) -> Result<(), StartFailure> {
        if self.ready.get() {
            return Ok(());
        }
        let _turn = self.queue.lock().await;
        self.ensure().await
    }

    /// Змінилось те, з чого Parent стартує (валіза, `shellrc`): зупинити й
    /// забути невдалий старт — наступний запит підніме новий (PT-4.5).
    pub fn reset(&self) {
        self.epoch.set(self.epoch.get() + 1);
        self.kill();
        self.failed.borrow_mut().take();
    }

    /// Зупинити (закриття сесії, збій запиту): наступний запит підніме новий.
    /// Процес завжди в комірці (AO-2.3): `Child` убивається й прибирається
    /// тут, один раз; читання, що чекає, дістає кінець stdout, і свого stdout
    /// новому процесові не поверне (номер життя змінився).
    pub fn kill(&self) {
        if let Some(mut process) = self.process.borrow_mut().take() {
            let _ = process.child.kill();
            std::thread::spawn(move || {
                let _ = process.child.wait();
            });
        }
        self.stdout.borrow_mut().take();
        self.life.set(self.life.get() + 1);
        self.ready.set(false);
    }

    /// Значення змінної Parent (`v`).
    pub async fn variable(self: &Rc<Self>, name: &str) -> Option<Vec<u8>> {
        let value = self.call(b"v", vec![name.as_bytes().to_vec()]).await.reply()?;
        value.strip_prefix(b"+").map(<[u8]>::to_vec)
    }

    /// Скалярні змінні (`e`): середовище хоста для `$X` у Pult (SPEC §43.4).
    /// `None` — Parent не відповів.
    pub async fn environment(self: &Rc<Self>) -> Result<Option<Vec<(String, String)>>, StartFailure> {
        let Some(answer) = self.call(b"e", Vec::new()).await.started()? else { return Ok(None) };
        let text = String::from_utf8_lossy(&answer).into_owned();
        Ok(Some(
            text.split('\x1e')
                .filter_map(|pair| pair.split_once('='))
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
        ))
    }

    /// Дописати рядок в історію (`h`).
    pub async fn add_history(self: &Rc<Self>, line: &str) {
        let _ = self.call(b"h", vec![line.as_bytes().to_vec()]).await;
    }

    /// Розбір рядка з Prompt (`p`, SL-5.6, SPEC prompt-commitment PC-4.1):
    /// розширення історії й повнота — від самого bash. `None` — Parent не
    /// відповів.
    pub async fn parse(self: &Rc<Self>, line: &str) -> Result<Option<Parsed>, StartFailure> {
        let answer = self.call(b"p", vec![line.as_bytes().to_vec()]).await.started()?;
        Ok(answer.map(|answer| Parsed::from_reply(&answer)))
    }

    /// Тіло функції з рядком, аліаси розкриті (`n`).
    pub async fn normalize(self: &Rc<Self>, line: &str) -> Option<String> {
        let text = self.call(b"n", vec![line.as_bytes().to_vec()]).await.reply()?;
        text.strip_prefix(b"+").map(|text| String::from_utf8_lossy(text).into_owned())
    }

    /// Що таке кожне ім'я (`r`): тип, шлях, справжній шлях, тіло функції.
    pub async fn resolve(self: &Rc<Self>, names: &[String]) -> Vec<Resolved> {
        if names.is_empty() {
            return Vec::new();
        }
        let mut fields = vec![names.len().to_string().into_bytes()];
        fields.extend(names.iter().map(|name| name.as_bytes().to_vec()));
        let Some(answer) = self.call(b"r", fields).await.reply() else {
            return Vec::new();
        };
        parse_resolved(&String::from_utf8_lossy(&answer))
    }
}

/// Розбір рядка Parent (`p`): розширений рядок і що з ним робити.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    /// Повний рядок — виконати.
    Complete(String),
    /// Неповний — Prompt чекає продовження.
    Incomplete(String),
    /// `:p` — лише показати розширений рядок.
    Print(String),
    /// Розширення не вдалось — текст bash.
    Failed(String),
}

impl Parsed {
    /// Відповідь `p`: знак і рядок. Невідомий знак — рядок повний, як і
    /// Parent, що не відповів: краще віддати bash, ніж тримати в Prompt.
    fn from_reply(answer: &[u8]) -> Self {
        let text = String::from_utf8_lossy(answer.get(1..).unwrap_or_default()).into_owned();
        match answer.first() {
            Some(b'-') => Parsed::Incomplete(text),
            Some(b'p') => Parsed::Print(text),
            Some(b'!') => Parsed::Failed(text),
            _ => Parsed::Complete(text),
        }
    }
}

impl Drop for Parent {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Відповідь `r` для одного імені.
#[derive(Debug, Default, Clone)]
pub struct Resolved {
    pub name: String,
    /// `alias`, `keyword`, `function`, `builtin`, `file`, `none`.
    pub kind: String,
    pub path: String,
    pub real: String,
    pub body: String,
}

fn parse_resolved(text: &str) -> Vec<Resolved> {
    let mut out: Vec<Resolved> = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line == "---body" {
            let mut body = String::new();
            for line in lines.by_ref() {
                if line == "---end" {
                    break;
                }
                body.push_str(line);
                body.push('\n');
            }
            if let Some(last) = out.last_mut() {
                last.body = body;
            }
            continue;
        }
        let mut parts = line.split('\t');
        out.push(Resolved {
            name: parts.next().unwrap_or_default().to_string(),
            kind: parts.next().unwrap_or_default().to_string(),
            path: parts.next().unwrap_or_default().to_string(),
            real: parts.next().unwrap_or_default().to_string(),
            body: String::new(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    /// AO-2.3, R-298: `reset` посеред старту Parent — запит, що чекав
    /// старту, не дістає хибної невдачі, а Parent стартує наново; запит,
    /// скасований за час старту, у Parent не пишеться і відповіді не має.
    #[test]
    fn reset_посеред_старту() {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let session = 9_000_000 + std::process::id() as u64 * 100 + NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let files = Files::new(session, None).unwrap();
        let dir = files.dir.clone();
        let (answer, dropped) = crate::server::run_thread(async move {
            let parent = Parent::new(files);
            let pending = parent.call(b"v", vec![b"BASH_VERSION".to_vec()]);
            let cancelled = parent.call(b"v", vec![b"BASH_VERSION".to_vec()]);
            // Задача запиту стартує bash і чекає мітки готовності.
            smol::Timer::after(std::time::Duration::from_millis(5)).await;
            assert!(!parent.ready.get(), "bash ще стартує");
            drop(cancelled);
            parent.reset();
            let answer = pending.await;
            let nonce = parent.nonce.get();
            (answer, nonce)
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert!(matches!(&answer, Answer::Reply(body) if body.starts_with(b"+")), "{answer:?}");
        assert_eq!(dropped, 1, "скасований запит у Parent не писався");
    }

    #[test]
    fn відповідь_resolve() {
        let parsed = parse_resolved("v\talias\t\t\nf\tfunction\t\t\n---body\n    vim \"$@\"\n---end\nls\tfile\t/usr/bin/ls\t/usr/bin/ls\n");
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[1].body, "    vim \"$@\"\n");
        assert_eq!(parsed[2].real, "/usr/bin/ls");
    }

    /// `zmc-run.bash` з середовищем, як його ставить Opsbox, і знімком
    /// Parent, що перекриває все те саме; друкує, що побачила команда.
    fn run_script(cmd: &str, extra: &[(&str, &str)]) -> String {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zmc-run-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("zmc-run.bash");
        std::fs::write(&script, RUN_BASH).unwrap();
        let state = dir.join("state");
        std::fs::write(
            &state,
            "declare -x ZMC_SOCKET=\"/window\"\ndeclare -x ZMC_NESTED_RC=\"/window/rc\"\ndeclare -x TERM=\"dumb\"\ndeclare -x ZMC_RUN=\"99\"\n",
        )
        .unwrap();
        let mut env: Vec<(String, String)> = vec![
            ("ZMC_SOCKET".into(), "/session".into()),
            ("ZMC_STATE".into(), state.to_string_lossy().into_owned()),
            ("ZMC_RUN_DIR".into(), "/".into()),
            ("ZMC_CMD".into(), cmd.into()),
            ("ZMC_NESTED_RC".into(), "/session/rc".into()),
            ("ZMC_RUN".into(), "3".into()),
        ];
        env.extend(extra.iter().map(|(n, v)| (n.to_string(), v.to_string())));
        let keep = env.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(" ");
        env.push(("ZMC_KEEP".into(), keep));
        let out = std::process::Command::new("bash")
            .args(run_args(&script))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .envs(env)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn знімок_не_перекриває_поставлене_opsbox() {
        let out = run_script("printf '%s|%s|%s|%s' \"$ZMC_SOCKET\" \"$ZMC_NESTED_RC\" \"$ZMC_RUN\" \"$TERM\"", &[("TERM", "xterm-256color")]);
        assert_eq!(out, "/session|/session/rc|3|xterm-256color");
    }

    #[test]
    fn помилка_команди_від_імені_bash() {
        let out = run_script("printf '[%s|%s]' \"$0\" \"$1\"; zmc-no-such-command 2>&1", &[]);
        assert_eq!(out, "[bash|]bash: line 1: zmc-no-such-command: command not found\n");
    }

    /// Цикл Parent на запитах `input`: записи відповіді після мітки
    /// готовності.
    fn parent_loop(prelude: &str, input: &[u8]) -> Vec<crate::records::Record> {
        use std::io::Write as _;
        let script = format!("{COMPLETE_BASH}\n{PARENT_BASH}\n{prelude}\n__zmc_loop");
        let mut child = std::process::Command::new("bash")
            .args(["--norc", "--noprofile", "-c", &script])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        let stream = out.stdout.strip_prefix(b"ZMC-READY\0").expect("мітка готовності");
        let mut parser = crate::records::Parser::new(None, RECORD_MAX);
        parser.feed(stream);
        std::iter::from_fn(|| parser.next()).collect()
    }

    fn reply(nonce: u64, body: &[u8]) -> crate::records::Record {
        crate::records::Record { nonce, kind: Kind::Reply, body: body.to_vec() }
    }

    #[test]
    fn змінні_людини_не_затінені_циклом() {
        use crate::records::request_record;
        let mut input = request_record(1, b"v", &[b"a"]);
        input.extend(request_record(2, b"e", &[]));
        input.extend(request_record(3, b"q", &[]));
        let got = parent_loop("a=user; out=mine; arr=(1 2)", &input);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0], reply(1, b"+user"));
        let text = String::from_utf8_lossy(&got[1].body).into_owned();
        let vars: Vec<&str> = text.split('\x1e').collect();
        assert!(vars.contains(&"a=user") && vars.contains(&"out=mine"), "{vars:?}");
        assert!(!vars.iter().any(|v| v.starts_with("arr=") || v.starts_with("__zmc_")));
    }

    /// PT-2.27: запит невідомого виду цикл читає цілим і відповідає порожнім
    /// `reply`, тож наступний запит не зсунуто; довжина вмісту — у байтах.
    #[test]
    fn невідомий_вид_не_зсуває_наступного() {
        use crate::records::request_record;
        let mut input = request_record(1, b"zz", &[b"x", b"y", b"z"]);
        input.extend(request_record(2, b"v", &[b"a"]));
        input.extend(request_record(3, b"p", &[b"echo 'a"]));
        input.extend(request_record(4, b"q", &[]));
        let got = parent_loop("a='щось і так'", &input);
        assert_eq!(got, vec![reply(1, b""), reply(2, "+щось і так".as_bytes()), reply(3, b"-echo 'a")]);
    }

    /// Повнота рядка (SL-5.6, SL-17.1): апостроф у подвійних лапках, у
    /// коментарі й у `$'…'` — не відкрита одинарна лапка; неповним рядок
    /// робить лише `\` у кінці поза лапками й коментарем.
    #[test]
    fn повнота_рядка() {
        let cases: &[(&str, bool)] = &[
            (r#"git commit -m "fix user's bug""#, true),
            (r#"echo "don't""#, true),
            ("echo hi # it's fine", true),
            (r"echo $'it\'s'", true),
            (r#"echo $(echo "don't")"#, true),
            (r"echo hi \", false),
            (r"echo hi \\", true),
            (r"echo hi \\\", false),
            (r#"echo "a\\" \"#, false),
            (r"echo $'a\\' \", false),
            (r"echo # comment \", true),
            (r"echo a#b \", false),
            (r"echo ${#x} \", false),
            ("echo 'a", false),
            ("cat <<EOF", false),
            ("if true; then", false),
            ("echo )", true),
            ("ls !(x)", true),
            // Коментар — до переводу рядка (R-481).
            ("make # build\nmake install \\", false),
            ("make # it's \\\nls", true),
        ];
        let mut script = format!("{COMPLETE_BASH}\n");
        for (line, _) in cases {
            let quoted = line.replace('\'', r"'\''");
            script.push_str(&format!("if __zmc_line_complete '{quoted}'; then echo +; else echo -; fi\n"));
        }
        let out = std::process::Command::new("bash").args(["--norc", "--noprofile", "-c", &script]).output().unwrap();
        let got: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
        for ((line, complete), answer) in cases.iter().zip(&got) {
            assert_eq!(*answer == "+", *complete, "{line}");
        }
        assert_eq!(got.len(), cases.len());
    }
}
