//! Shells сесії (shell-layer SL-2…SL-4): інтерактивний bash у своєму
//! терміналі (`mc_term::Terminal`, TM-6.2). Стан Shell Opsbox веде за мітками
//! OSC 133 (SL-3.4); команди й запити йдуть мостом у живий bash — функції
//! `bind -x` на приватних послідовностях (SL-4). Виклики мосту стають у чергу
//! й відповідають у кінці свого ходу (PT-3.5); ввід, поки Shell не бере
//! вводу, стає набраним наперед (PT-3.13). Вивід живе лише в емуляторі
//! (SL-3.7).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use mc_proto::convert::{self, RequestKey};
use mc_proto::opsbox_capnp::{ShellRefusal, ShellState, shell, shell_sink, shells};
use mc_term::MarkKind;

use crate::records::{Kind, Pending, Record, Waiter};
use crate::runner::Seen;
use crate::screen::{Screens, Source};
use crate::server::spawn_local;
use crate::session::ConnId;
use crate::slot::Slot;

/// Скільки чекати першої мітки `B` (SL-3.4): `.bashrc`, що робить `exec fish`
/// чи питає щось, запрошення з мітками не дасть.
/// Скільки хід команди мосту чекає мітки `C` чи запрошення, поки ввід іде в
/// буфер (SL-3.8).
const TURN_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

const START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Скільки чекати першого запису відповіді мосту (SL-4.6): bash у readline
/// відповідає за мілісекунди; не відповів — він не там, де ми думали.
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Скільки чекати результату доповнення після номера фонового завдання:
/// функція доповнення, що чекає мережі, — справа людини (Esc її вбиває,
/// SH-7.4), а bash, що помер, FIFO не закриє. Це межа чекання виклику, а не
/// ходу: черги мосту доповнення після запису `pid` не тримає (PT-3.16).
const COMPLETE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Такт ознаки «чекає вводу» (TM-4.6).
const WAIT_TICK: std::time::Duration = std::time::Duration::from_millis(20);

/// Період повтору послідовності запиту, поки bash не відповів першим записом
/// (SL-4.6): втрачена послідовність (bash ще не в readline) шлеться знову.
/// Повтор безпечний: той самий номер bash удруге не обслуговує (PT-3.15).
const RESEND: std::time::Duration = std::time::Duration::from_millis(150);

pub const SHELL_BASH: &str = include_str!("../assets/zmc-shell.bash");

/// Відкрити FIFO на читання й запис (`O_RDWR`): власний записувач тримає
/// його, тож читання не бачить кінця файла між відповідями. Через `libc`,
/// бо `OpenOptions::write` під забороною (OP-1.4).
fn open_rdwr(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::fd::FromRawFd as _;
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| std::io::Error::other("bad path"))?;
    // SAFETY: шлях — коректний C-рядок свого приватного FIFO.
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd щойно відкрито й більше ніким не володіється.
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// Послідовності мосту (SL-4.2).
const SEQ_COMMAND: &[u8] = b"\x1b[9871~";
const SEQ_SERVE: &[u8] = b"\x1b[9874~";
const SEQ_HIDE: &[u8] = b"\x1b[9875~";

/// Shells сесії (SL-3.11): живуть поруч із Runner.
pub struct Shells {
    /// `runner/<сесія>/shells/`: скрипти й каталог кожного Shell.
    dir: PathBuf,
    /// Сесія: її валіза — на кожен старт Shell (`valise_files`).
    session: u64,
    /// Своя історія сесії без валізи (SL-3.6).
    own_history: PathBuf,
    list: RefCell<Vec<Rc<ShellCore>>>,
    next: Cell<u64>,
    /// Середовище всіх Shells (`ZMC_SOCKET`).
    env: RefCell<Vec<(String, String)>>,
    /// Про bash до 5.1 сказано (DR-295): попередження — одне на сесію.
    old_bash_told: Cell<bool>,
    me: RefCell<Weak<Shells>>,
}

/// Попередження про bash до 5.1 (DR-295, `doc/COMPATIBILITY.md`).
const OLD_BASH: &str = "bash on this machine is older than 5.1:\nyour PROMPT_COMMAND is ignored in Shell, so direnv, zoxide, starship\nand the like do not run there. See the bash section of\n/usr/share/doc/zmc/COMPATIBILITY.md";

/// Версія bash машини (`BASH_VERSINFO`), з'ясована раз на процес; не
/// з'ясовано (bash нема) — `None`.
fn bash_version() -> Option<(u32, u32)> {
    static VERSION: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *VERSION.get_or_init(|| {
        let out = std::process::Command::new("bash").args(["-c", "echo ${BASH_VERSINFO[0]} ${BASH_VERSINFO[1]}"]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut parts = text.split_whitespace().filter_map(|part| part.parse::<u32>().ok());
        Some((parts.next()?, parts.next()?))
    })
}

/// Найстаріший bash, з яким Shell і Parent shell працюють узагалі:
/// `${змінна@a}` і `PS0` з'явилися в 4.4 (DR-432).
const BASH_MIN: (u32, u32) = (4, 4);

/// Bash машини старший за `BASH_MIN` — чому Shell і Parent shell не
/// стартують (DR-432, `doc/COMPATIBILITY.md`).
pub(crate) fn bash_too_old() -> Option<String> {
    let (major, minor) = bash_version().filter(|version| *version < BASH_MIN)?;
    Some(format!("bash {major}.{minor} is too old, bash {}.{} or newer is required", BASH_MIN.0, BASH_MIN.1))
}

/// Bash машини старший за 5.1; не з'ясовано — ні.
fn bash_before_5_1() -> bool {
    bash_version().is_some_and(|version| version < (5, 1))
}

impl Shells {
    pub fn new(session: u64) -> std::io::Result<Rc<Self>> {
        let root = crate::paths::runner_dir(session)?;
        let dir = root.join("shells");
        mc_paths::ensure_private_dir(&dir)?;
        mc_paths::atomic::write_atomic(&dir.join("zmc-complete.bash"), crate::parent::COMPLETE_BASH.as_bytes())?;
        mc_paths::atomic::write_atomic(&dir.join("zmc-shell.bash"), SHELL_BASH.as_bytes())?;
        let shells = Rc::new(Self { dir, session, own_history: root.join("history"), list: RefCell::default(), next: Cell::new(0), env: RefCell::default(), old_bash_told: Cell::new(false), me: RefCell::default() });
        *shells.me.borrow_mut() = Rc::downgrade(&shells);
        Ok(shells)
    }

    /// Робоча історія валізи (чи своя файл сесії без валізи) і shellrc —
    /// на мить старту Shell: Shells бувають раніше за розпаковану валізу
    /// (Pult просить їх, щойно під'єднався), а Shell — уже після неї.
    fn valise_files(&self) -> (PathBuf, Option<PathBuf>) {
        match crate::hub::hub().session_valise(self.session).and_then(|id| crate::hub::hub().known_files(&id)) {
            Some(files) => (files.histfile, Some(files.shellrc).filter(|path| path.is_file())),
            None => (self.own_history.clone(), None),
        }
    }

    /// Сокет командного інтерфейсу сесії для `zmc-cmd` у Shell (P-6.7).
    pub fn set_socket(&self, socket: Option<&Path>) {
        let value = socket.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
        *self.env.borrow_mut() = vec![(mc_cmd::env::SOCKET.to_string(), value)];
    }

    /// З'єднання `owner` скінчилось (SC-5.3): його приймачі й полотна — геть.
    pub fn disconnected(&self, owner: ConnId) {
        for shell in self.list.borrow().iter() {
            shell.sink.clear(owner);
            shell.screen.disconnected(owner);
        }
    }

    pub fn list(&self) -> Vec<Rc<ShellCore>> {
        self.list.borrow().clone()
    }

    pub fn find(&self, id: u64) -> Option<Rc<ShellCore>> {
        self.list.borrow().iter().find(|shell| shell.id == id).cloned()
    }

    /// Shell, відкритий запитом із ключем `key` (PT-2.13).
    fn find_key(&self, key: RequestKey) -> Option<Rc<ShellCore>> {
        key.is_some().then(|| self.list.borrow().iter().find(|shell| shell.key == key).cloned()).flatten()
    }

    /// Зайняті Shells: тримають сесію від закриття за простоєм (SL-3.11) і
    /// рахуються в «N commands running» (SL-14.3).
    pub fn busy(&self) -> usize {
        self.list.borrow().iter().filter(|shell| shell.state.get() == State::Busy).count()
    }

    /// Новий Shell (SL-3.1): bash у псевдотерміналі розміром screen, у
    /// каталозі `dir` (на VFS чи неіснуючому — домашній), з файлами людини й
    /// частиною ZMC після них (SL-3.2). Вид відмови вирішує крок: `NotFound`
    /// — лише bash, якого нема (PT-3.1, CE-4.2), `NotStarted` — bash, що
    /// міток не дасть; решта кроків — `Io` з текстом.
    pub fn open(&self, request: OpenRequest) -> Result<Rc<ShellCore>, mc_vfs::VfsError> {
        self.open_steps(request).map_err(|failed| match failed {
            Failed::NoBash => mc_vfs::VfsError::NotFound,
            Failed::Unsupported(reason) => mc_vfs::VfsError::NotStarted(format!("The shell did not start: {reason}")),
            Failed::Io(err) => mc_vfs::VfsError::Io(format!("Cannot start the shell: {err}")),
        })
    }

    fn open_steps(&self, request: OpenRequest) -> Result<Rc<ShellCore>, Failed> {
        // Повтор ключа (PT-2.13): той самий Shell новому приймачу, зі знімком.
        if let Some(shell) = self.find_key(request.key) {
            if let (Some(sink), Some(owner)) = (request.sink, request.owner) {
                shell.set_sink(owner, sink);
            }
            return Ok(shell);
        }
        // Без міток Shell не стартує (SL-2.3).
        if !mc_term::emulator(2, 1).supports().marks {
            return Err(Failed::Io(std::io::Error::other("The terminal emulator does not support shell marks")));
        }
        // Bash до 4.4 міток не дасть: Shell не відкривається, і причина —
        // справжня, а не «нема запрошення» (DR-432).
        if let Some(reason) = bash_too_old() {
            return Err(Failed::Unsupported(reason));
        }
        let id = self.next.get() + 1;
        self.next.set(id);
        let files = ShellFiles::new(&self.dir, id)?;
        // Історія сесії (SL-3.6): копія робочої історії валізи — у файл Shell
        // (запис — дозволеним `write_atomic`, OP-1.4).
        let (histfile, shellrc) = self.valise_files();
        let seed = std::fs::read(&histfile).unwrap_or_default();
        mc_paths::atomic::write_atomic(&files.history, &seed)?;
        // Ключ своїх міток OSC 133 (R-10): bash кладе його в кожну мітку, а
        // мітки програм у цьому терміналі його не мають.
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_nanos());
        let mark_key = format!("{:x}", nanos ^ (u128::from(std::process::id()) << 64) ^ u128::from(id));
        let rc = mc_subshell::shell_rcfile(shellrc.as_deref(), &files.history, &files.dir, &self.dir.join("zmc-complete.bash"), &self.dir.join("zmc-shell.bash"), &mark_key, crate::cmd_dir().as_deref());
        mc_paths::atomic::write_atomic(&files.rc, rc.as_bytes())?;
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()));
        let dir = if request.dir.is_dir() { request.dir.clone() } else { home };
        let mut env = self.env.borrow().clone();
        env.push(("ZMC_SHELL".into(), id.to_string()));
        // Логічний шлях каталогу старту: без `PWD` bash бере фізичний з
        // `getcwd`, і каталог-симлінк панелі перескочив би на ціль (PT-3.10,
        // R-136).
        if let Some(pwd) = dir.to_str() {
            env.push(("PWD".into(), pwd.into()));
        }
        env.extend(crate::runner::terminal_env());
        let shell = ShellCore::spawn(id, files, dir, env, request, histfile, mark_key, self.me.borrow().clone())?;
        self.list.borrow_mut().push(shell.clone());
        // Старий bash — одне попередження на сесію (DR-295).
        if !self.old_bash_told.get() && bash_before_5_1() {
            self.old_bash_told.set(true);
            shell.warn(OLD_BASH);
        }
        Ok(shell)
    }

    /// Bash вийшов: Shell зникає зі списку сесії.
    fn remove(&self, id: u64) {
        self.list.borrow_mut().retain(|shell| shell.id != id);
    }
}

/// Крок відкриття Shell, що не вдався (CE-4.2).
enum Failed {
    /// `exec` bash не знайшов програми: каталог старту перевірено раніше.
    NoBash,
    /// Bash не дасть міток (DR-432).
    Unsupported(String),
    /// Решта кроків: файли Shell, FIFO, псевдотермінал.
    Io(std::io::Error),
}

impl From<std::io::Error> for Failed {
    fn from(err: std::io::Error) -> Self {
        Failed::Io(err)
    }
}

impl Drop for Shells {
    fn drop(&mut self) {
        // Закриття сесії з Close (SL-3.11): групі кожного Shell — `SIGHUP`.
        for shell in self.list.borrow().iter() {
            shell.signal(libc::SIGHUP);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Що просить Pult (`Shells.open`).
pub struct OpenRequest {
    pub dir: PathBuf,
    pub cols: u16,
    pub rows: u16,
    pub palette: Option<mc_term::Palette>,
    pub sink: Option<shell_sink::Client>,
    pub owner: Option<ConnId>,
    /// Ключ запиту (PT-2.13).
    pub key: RequestKey,
}

/// Файли одного Shell: `shells/<номер>/`.
struct ShellFiles {
    dir: PathBuf,
    rc: PathBuf,
    history: PathBuf,
    request: PathBuf,
    reply: PathBuf,
    taken: PathBuf,
    typeahead: PathBuf,
}

impl ShellFiles {
    fn new(root: &Path, id: u64) -> std::io::Result<Self> {
        let dir = root.join(id.to_string());
        let _ = std::fs::remove_dir_all(&dir);
        mc_paths::ensure_private_dir(&dir)?;
        let files = Self {
            rc: dir.join("shell.bashrc"),
            history: dir.join("history"),
            request: dir.join("request"),
            reply: dir.join("reply"),
            taken: dir.join("taken"),
            typeahead: dir.join("typeahead"),
            dir,
        };
        mc_paths::atomic::write_atomic(&files.request, b"")?;
        mc_paths::atomic::write_atomic(&files.taken, b"")?;
        mc_paths::atomic::write_atomic(&files.typeahead, b"")?;
        let path = std::ffi::CString::new(files.reply.as_os_str().as_encoded_bytes()).map_err(|_| std::io::Error::other("bad path"))?;
        // SAFETY: шлях — коректний C-рядок у своєму приватному каталозі.
        if unsafe { libc::mkfifo(path.as_ptr(), 0o600) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(files)
    }
}

/// Стан Shell (SL-3.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Від запуску до першої мітки `B`.
    Starting,
    /// Від `B` до `C`: bash у readline, чекає команди.
    Free,
    /// Від команди з Prompt (чи `C`) до `B`: команда йде.
    Busy,
    /// Від прихованої команди до `B`.
    Hidden,
}

impl From<State> for ShellState {
    fn from(state: State) -> Self {
        match state {
            State::Starting => ShellState::Starting,
            State::Free => ShellState::Free,
            State::Busy => ShellState::Busy,
            State::Hidden => ShellState::Hidden,
        }
    }
}

/// Місце запрошення (SL-3.5): рядок і стовпець мітки `B`, її логічний рядок.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PromptPlace {
    pub row: u16,
    pub col: u16,
    pub line: u64,
}

/// Стан запрошення (PT-3.2): місце й каталог bash.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptState {
    pub place: PromptPlace,
    pub cwd: PathBuf,
    /// Номер стану terminal, на якому побачено запрошення (NF-2.4); 0 —
    /// знімок, не відомо.
    pub seq: u64,
}

/// Чому міст не виконав виклику (PT-2.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Shell виконує команду людини (SL-8.1).
    Busy,
    /// Shell не стартував чи вийшов.
    Gone,
    /// Bash не відповів за межу часу мосту.
    NoAnswer,
    /// Невідомий вид запиту.
    Unknown,
    /// Каталог `hide` не відкрився чи він не локальний каталог хоста
    /// (PT-3.24): bash лишається, де був.
    NoDir,
}

impl From<Refusal> for ShellRefusal {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Busy => ShellRefusal::Busy,
            Refusal::Gone => ShellRefusal::Gone,
            Refusal::NoAnswer => ShellRefusal::NoAnswer,
            Refusal::Unknown => ShellRefusal::Unknown,
            Refusal::NoDir => ShellRefusal::NoDir,
        }
    }
}

/// Відповідь `command` (PT-3.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    /// Команда пішла: її номер.
    Started(u64),
    /// Bash нічого не виконав (PT-3.26): новий стан запрошення і межі рядків.
    NotRun { prompt: PromptState, from: u64, to: u64 },
    Refused(Refusal),
}

/// Відповідь `hide` (PT-3.7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HideOutcome {
    Done { entered: bool, prompt: PromptState },
    Refused(Refusal),
}

/// Відповідь запиту мосту (PT-3.8).
#[derive(Debug)]
pub enum Bridge {
    Reply(Vec<u8>),
    Refused(Refusal),
}

impl Default for Bridge {
    fn default() -> Self {
        Bridge::Refused(Refusal::Gone)
    }
}

/// Чим кінчився хід `command` чи `hide`, що чекає мітки (PT-3.5).
enum TurnEnd {
    /// Мітка `C`: команда пішла з цим номером.
    Started(u64),
    /// Справжня мітка `B`: нове запрошення.
    Prompt(PromptState),
}

/// Остання команда Shell (PT-3.14): лишається до початку наступної.
#[derive(Clone, Debug, Default)]
pub struct LastCommand {
    /// 0 — команд не було.
    pub number: u64,
    pub line: String,
    /// Код і межі виводу, коли скінчилась.
    pub finished: Option<(i32, u64, u64)>,
    /// Рядок початку виводу.
    pub start: u64,
    /// Ключ запиту `command` (PT-3.4); порожній — набрано на screen Shell.
    pub key: RequestKey,
}

/// Один Shell.
pub struct ShellCore {
    pub id: u64,
    /// Ключ своїх міток OSC 133 (`zmc=<ключ>`, R-10).
    mark_key: String,
    /// Ключ запиту `Shells.open` (PT-2.13).
    pub key: RequestKey,
    files: ShellFiles,
    pid: u32,
    /// Робоча історія валізи: рядки з Prompt — сюди (SL-3.6).
    valise_history: PathBuf,
    term: RefCell<Option<Rc<mc_term::Terminal>>>,
    sink: Slot<shell_sink::Client>,
    pub screen: Rc<Screens>,
    state: Cell<State>,
    /// Ввід іде в pty: від старту до першої `D`, далі від `C` до `D` (SL-3.8).
    accepting: Cell<bool>,
    /// Рядок, що пішов мостом (порожньо — жодного), і ключ його запиту.
    cmd: RefCell<String>,
    cmd_key: Cell<RequestKey>,
    /// Виклики `command` з ключем, чий хід ще не скінчився: повтор того
    /// самого ключа чекає відповіді першого (PT-2.13).
    keyed: RefCell<Vec<(RequestKey, Vec<futures::channel::oneshot::Sender<CommandOutcome>>)>>,
    /// Команда, що йде, після мітки `C`: номер і рядок початку виводу.
    running: Cell<Option<(u64, u64)>>,
    /// Номер останньої команди Shell (PT-2.11).
    numbered: Cell<u64>,
    last: RefCell<LastCommand>,
    prompt: Cell<PromptPlace>,
    /// Рядків screen: чи стоїть запрошення в нижньому рядку (PT-3.12).
    rows: Cell<u16>,
    /// Каталог з останньої OSC 7 — логічний `$PWD` bash (PT-3.10).
    osc_cwd: RefCell<Option<PathBuf>>,
    /// Каталог, який просить прихований `cd` у своєму ході: кандидат імені на
    /// мітці `B` (PC-7.1).
    asked_dir: RefCell<Option<PathBuf>>,
    /// Хід `command` чи `hide`, що чекає мітки (PT-3.5).
    turn: RefCell<Option<futures::channel::oneshot::Sender<TurnEnd>>>,
    /// Ті, хто чекає першого запрошення (хід, що настав під час старту).
    ready: RefCell<Vec<futures::channel::oneshot::Sender<()>>>,
    /// Старт не дав мітки за 15 с: група bash отримала `SIGKILL` (PT-3.9).
    start_killed: Cell<bool>,
    /// Shell закрила людина (`close`): вихід — `exited`, навіть до першого
    /// запрошення, бо це кінець, якого просили (PT-3.21, R-33).
    closed_by_owner: Cell<bool>,
    /// Набране, поки мітка `B` попереду (PT-3.13): піде на ній.
    typed: RefCell<Vec<u8>>,
    /// Скільки останніх байтів `typed` набрано вже після мітки `D`
    /// (SL-5.8a): до неї — набране, поки команда стартувала.
    typed_after: Cell<usize>,
    /// Команда скінчилась (мітка `D`), нового запрошення ще нема.
    ended: Cell<bool>,
    /// Набране наперед, якого приймач ще не взяв (PT-2.19).
    unsent: RefCell<Vec<u8>>,
    /// Скільки останніх байтів `unsent` набрано після кінця команди чи
    /// вільному Shell (SL-5.8a): клавіші наступної команди, а не
    /// непрочитане програмою.
    unsent_typed: Cell<usize>,
    /// Подія `typeahead` у дорозі.
    sending: Cell<bool>,
    /// Верхній і нижній рядки сітки поточного вільного запрошення (перша
    /// мітка `A` і мітка `B`, `Mark::grid_row`): для стирання старого
    /// прихованою командою (SL-4.5). Рядки сітки, а не екрана: перевід рядка
    /// всередині запрошення в нижньому рядку прокручує екран, і рядки екрана
    /// обох міток збігаються (PT-3.11).
    prompt_top: Cell<u64>,
    prompt_bottom: Cell<u64>,
    /// Рядок сітки першої мітки `A` від останньої `B`: верх запрошення.
    a_top: Cell<Option<u64>>,
    /// Номер запрошення з останньої мітки `B` (SL-3.3): інший номер — заново
    /// надруковане запрошення, той самий — перемальовування рядка readline.
    prompt_number: Cell<Option<u64>>,
    /// Логічний рядок першої мітки `A` поточного запрошення: кінець меж
    /// рядка, якого bash не виконав (PT-3.26, R-145).
    prompt_top_line: Cell<u64>,
    /// Знаків у логічному рядку мітки `B` у мить мітки — запрошення: після
    /// нього readline пише рядок команди (SL-6.5, R-59).
    prompt_chars: Cell<usize>,
    a_top_line: Cell<Option<u64>>,
    /// Команда цього циклу вже мала мітку `C` (пішла виконуватись).
    seen_c: Cell<bool>,
    /// Кінець команди вже надіслано (мітка `D`): без неї `became_free`
    /// надсилає кінець із кодом 0 — команда без коду виходу (SL-3.3).
    finished_sent: Cell<bool>,
    cwd: RefCell<PathBuf>,
    title: RefCell<String>,
    alt: Cell<bool>,
    /// Що повідомлено про ввід (SL-3.10).
    seen: RefCell<Seen>,
    exited: Cell<Option<i32>>,
    /// Міст: черга ходів (SL-4.6), номер запиту, хто чекає записів FIFO
    /// (PT-2.26).
    queue: Arc<smol::lock::Mutex<()>>,
    nonce: Cell<u64>,
    replies: Rc<crate::records::Table>,
    /// Читач FIFO живе, поки живе Shell: кинутий — читач скінчився.
    _reader: futures::channel::oneshot::Sender<()>,
    shells: Weak<Shells>,
    me: RefCell<Weak<ShellCore>>,
}

/// Слухач екрана Shell: кадри — у Frames, заголовок — ще й подією Pult (SL-15.1).
struct Listener {
    screens: Rc<Screens>,
    shell: RefCell<Weak<ShellCore>>,
}

impl mc_term::ScreenListener for Listener {
    fn changed(&self) {
        self.screens.changed();
    }
    fn title(&self, title: String) {
        if let Some(shell) = self.shell.borrow().upgrade() {
            shell.set_title(title.clone());
        }
        self.screens.title(title);
    }
    fn bell(&self) {
        self.screens.bell();
    }
    fn clipboard(&self, text: String) {
        self.screens.clipboard(text);
    }
    fn exited(&self, code: i32) {
        self.screens.exited(code);
    }
}

impl ShellCore {
    #[allow(clippy::too_many_arguments)]
    fn spawn(id: u64, files: ShellFiles, dir: PathBuf, env: Vec<(String, String)>, request: OpenRequest, valise_history: PathBuf, mark_key: String, shells: Weak<Shells>) -> Result<Rc<Self>, Failed> {
        use mc_term::ScreenListener as _;
        let screen = Screens::new();
        let listener = Rc::new(Listener { screens: screen.clone(), shell: RefCell::default() });
        let args = vec!["--rcfile".to_string(), files.rc.to_string_lossy().into_owned(), "-i".to_string()];
        let command = mc_term::Command { program: "bash".into(), args, dir: dir.clone(), env, cols: request.cols.max(2), rows: request.rows.max(1) };
        let options = mc_term::Options { listener: listener.clone(), filter: None, palette: request.palette.clone() };
        // Програми нема — це про сам bash: каталог старту вже перевірено.
        let (terminal, events, drive) = mc_term::Terminal::spawn(command, options).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => Failed::NoBash,
            _ => Failed::Io(err),
        })?;
        screen.set_source(Source::Terminal(Rc::downgrade(&terminal)));
        let pid = terminal.pid();
        // FIFO відкрито на читання й запис (`O_RDWR`), щоб читання не бачило
        // кінця файла між відповідями: власний відкритий записувач тримає його.
        // Читач — один на Shell (PT-2.26): роздає записи за номером запиту.
        let reply = open_rdwr(&files.reply)?;
        let parser = crate::records::Parser::new(Some(files.dir.clone()), crate::records::PIPE_BUF);
        let reader = crate::records::Reader::new(smol::Async::new(reply)?, parser);
        let replies = Rc::new(crate::records::Table::default());
        let (reader_alive, reader_stop) = futures::channel::oneshot::channel();
        let shell = Rc::new(Self {
            id,
            mark_key,
            key: request.key,
            files,
            pid,
            valise_history,
            term: RefCell::new(Some(terminal)),
            sink: Slot::default(),
            screen,
            state: Cell::new(State::Starting),
            accepting: Cell::new(true),
            cmd: RefCell::default(),
            cmd_key: Cell::default(),
            keyed: RefCell::default(),
            running: Cell::new(None),
            numbered: Cell::new(0),
            last: RefCell::default(),
            rows: Cell::new(request.rows.max(1)),
            osc_cwd: RefCell::default(),
            asked_dir: RefCell::default(),
            turn: RefCell::default(),
            ready: RefCell::default(),
            start_killed: Cell::new(false),
            closed_by_owner: Cell::new(false),
            typed: RefCell::default(),
            typed_after: Cell::new(0),
            ended: Cell::new(false),
            unsent: RefCell::default(),
            unsent_typed: Cell::new(0),
            sending: Cell::new(false),
            prompt_top: Cell::new(0),
            prompt_bottom: Cell::new(0),
            a_top: Cell::new(None),
            prompt_number: Cell::new(None),
            prompt_top_line: Cell::new(0),
            prompt_chars: Cell::new(0),
            a_top_line: Cell::new(None),
            seen_c: Cell::new(false),
            finished_sent: Cell::new(false),
            prompt: Cell::new(PromptPlace::default()),
            cwd: RefCell::new(dir),
            title: RefCell::default(),
            alt: Cell::new(false),
            seen: RefCell::default(),
            exited: Cell::new(None),
            queue: Arc::default(),
            nonce: Cell::new(0),
            replies: replies.clone(),
            _reader: reader_alive,
            shells,
            me: RefCell::default(),
        });
        *shell.me.borrow_mut() = Rc::downgrade(&shell);
        *listener.shell.borrow_mut() = Rc::downgrade(&shell);
        listener.changed();
        if let Some(sink) = request.sink {
            shell.sink.attach(request.owner, sink, &*shell);
        }
        spawn_local(drive);
        spawn_local(crate::records::pump(reader, Rc::downgrade(&replies), reader_stop));
        spawn_local(watch_terminal(Rc::downgrade(&shell), events));
        spawn_local(watch_waiting(Rc::downgrade(&shell)));
        spawn_local(watch_start(Rc::downgrade(&shell)));
        Ok(shell)
    }

    pub fn state(&self) -> ShellState {
        self.state.get().into()
    }

    pub fn busy(&self) -> bool {
        self.state.get() == State::Busy
    }

    /// Сесія Shell: її `Dir` бере `hide` (PT-2.35); Shells уже нема — `None`.
    pub fn session(&self) -> Option<u64> {
        self.shells.upgrade().map(|shells| shells.session)
    }

    pub fn alive(&self) -> bool {
        self.exited.get().is_none()
    }

    /// Остання команда; номери рядків — наскрізні, як усюди в протоколі
    /// (TM-3.6, DR-431).
    pub fn last(&self) -> LastCommand {
        self.last.borrow().clone()
    }

    pub fn title(&self) -> String {
        self.title.borrow().clone()
    }

    pub fn cwd(&self) -> PathBuf {
        self.cwd.borrow().clone()
    }

    /// Місце Prompt у номерах протоколу (TM-6.1).
    pub fn prompt(&self) -> PromptPlace {
        self.prompt.get()
    }

    pub fn alt(&self) -> bool {
        self.alt.get()
    }

    pub fn seen(&self) -> Seen {
        self.seen.borrow().clone()
    }

    /// Новий приймач подій і знімок стану (SPEC §40.1).
    pub fn set_sink(&self, owner: ConnId, sink: shell_sink::Client) {
        self.sink.attach(Some(owner), sink, self);
    }

    /// Попередження людині (DR-295): Pult показує його раз.
    fn warn(&self, text: &'static str) {
        self.sink.call(move |sink| {
            let mut request = sink.warning_request();
            request.get().set_text(text);
            request.send().promise
        });
    }

    fn set_title(&self, title: String) {
        if *self.title.borrow() == title {
            return;
        }
        *self.title.borrow_mut() = title.clone();
        self.sink.call(move |sink| {
            let mut request = sink.title_request();
            request.get().set_text(title.as_str());
            request.send().promise
        });
    }

    /// Ввід — програмі, поки Shell його приймає (SL-3.8). Інакше — набране
    /// наперед (PT-3.13): вільному Shell — одразу, бо мітки `B` попереду
    /// нема; решта — у буфер, що піде одною подією на мітці `B`.
    pub fn input(&self, bytes: &[u8]) {
        if self.accepting.get() {
            if let Some(term) = self.term.borrow().as_ref() {
                term.write(bytes);
            }
        } else if self.state.get() == State::Free {
            self.unsent.borrow_mut().extend_from_slice(bytes);
            self.unsent_typed.set(self.unsent_typed.get() + bytes.len());
            self.flush_typeahead();
        } else {
            self.typed.borrow_mut().extend_from_slice(bytes);
            if self.ended.get() {
                self.typed_after.set(self.typed_after.get() + bytes.len());
            }
        }
    }

    /// Ctl-d на порожньому Prompt (SL-5.9): у pty повз правило SL-3.8.
    pub fn eof(&self) {
        if let Some(term) = self.term.borrow().as_ref() {
            term.write(b"\x04");
        }
    }

    /// Сигнальна клавіша (PT-2.39): команді, що йде, — за правилом драйвера
    /// термінала; вільному Shell — байт клавіші набраним наперед, як решта
    /// вводу (SL-3.8). На ході мосту до мітки `C` — у pty: скасування самої
    /// команди, як у терміналі, і bash не лишається в PS2 без виходу (SL-3.8,
    /// R-135).
    pub fn control(&self, key: mc_term::Control) {
        if !self.accepting.get() && self.state.get() == State::Busy && !self.seen_c.get() && !self.ended.get() {
            self.release_input();
        }
        if !self.accepting.get() {
            self.input(&[key.byte()]);
            return;
        }
        if let Some(term) = self.term.borrow().as_ref() {
            term.control(key);
        }
    }

    pub fn signal(&self, signal: i32) {
        if let Some(term) = self.term.borrow().as_ref() {
            term.signal(signal);
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Some(term) = self.term.borrow().as_ref() {
            self.rows.set(rows.max(1));
            term.resize(cols, rows);
        }
    }

    pub fn set_palette(&self, palette: mc_term::Palette) {
        if let Some(term) = self.term.borrow().as_ref() {
            term.set_palette(palette);
        }
    }

    /// Логічні рядки емулятора (SL-3.7), як `Run.lines`.
    pub fn lines(&self, from: u64, count: usize) -> crate::runner::DocLines {
        self.term.borrow().as_ref().map_or(crate::runner::DocLines { lines: Vec::new(), first: 0, end: 0 }, |term| crate::runner::doc_lines(&**term, from, count))
    }

    /// Закрити (SL-12.5): вільний — одразу; зайнятий — лише з `force`.
    /// `true` — зайнятий, і нічого не зроблено.
    pub fn close(&self, force: bool) -> bool {
        if self.busy() && !force {
            return true;
        }
        self.closed_by_owner.set(true);
        self.signal(libc::SIGHUP);
        false
    }

    // --- Мітки (SL-3.4) ----------------------------------------------------

    fn on_mark(&self, mark: mc_term::Mark) {
        // Мітки без свого ключа ставить програма в цьому терміналі (fish,
        // starship, оболонка на хості за `ssh`): для Shell це вивід команди,
        // а не стан bash (SL-3.4, R-10).
        if mark.key.as_deref() != Some(self.mark_key.as_str()) {
            return;
        }
        let line = mark.line.map_or(0, |line| line.0);
        match mark.kind {
            // Перша мітка `A` від останньої `B` — верх запрошення (SL-4.5).
            MarkKind::A => {
                if self.a_top.get().is_none() {
                    self.a_top.set(Some(mark.grid_row));
                    self.a_top_line.set(Some(line));
                }
            }
            MarkKind::C => {
                // Прихований `cd` команди не виконує: мітка `C` у його ході —
                // не команда.
                if self.state.get() != State::Hidden {
                    self.seen_c.set(true);
                }
                match self.state.get() {
                    State::Free => {
                        self.state.set(State::Busy);
                        self.command_started(line);
                    }
                    State::Busy if self.running.get().is_none() => self.command_started(line),
                    _ => {}
                }
            }
            MarkKind::D => {
                self.accepting.set(false);
                self.ended.set(true);
                // Від кінця команди до нового запрошення bash виконує
                // `PROMPT_COMMAND`: кадри притримано до мітки `B`, тож вивід і
                // запрошення з'являються одним кадром (NF-4.4) — і для рядка,
                // якого bash не виконав (мітки `C` не було).
                if self.state.get() == State::Busy {
                    self.screen.hold();
                }
                if self.state.get() == State::Busy
                    && let Some((number, from)) = self.running.get()
                {
                    let to = if mark.col > 0 { line + 1 } else { line };
                    self.finished_sent.set(true);
                    self.command_finished(number, mark.exit.unwrap_or(0), from, to.max(from));
                }
            }
            MarkKind::B => {
                // Справжнє нове запрошення (SL-3.3) — з номером, якого ще не
                // було: bash розкрив `PS1` заново. Той самий номер —
                // перемальовування рядка readline. Без номера (людина
                // вимкнула `promptvars`) справжнє лише після команди.
                let real = match mark.prompt {
                    Some(number) => self.prompt_number.replace(Some(number)) != Some(number),
                    None => self.seen_c.get(),
                };
                let top_line = self.a_top_line.take();
                // Рядок запрошення знову намальовано — притримані на ході
                // мосту кадри йдуть (NF-4.1). Прихований `cd` стирає старе
                // запрошення вже після перемальовування, тож його хід — до
                // справжньої мітки `B`.
                if self.state.get() != State::Hidden || real {
                    self.screen.unhold();
                }
                let top = self.a_top.take();
                let row = mark.row as u16;
                let place = PromptPlace { row, col: mark.col as u16, line };
                if let Some(term) = self.term.borrow().as_ref() {
                    let at = mc_term::LineNo(line);
                    self.prompt_chars.set(term.text(mc_term::DocPoint { line: at, ch: 0 }, mc_term::DocPoint { line: at, ch: usize::MAX }).chars().count());
                }
                match self.state.get() {
                    // Вільний і далі: перемальовування (зміна розміру, функція мосту)
                    // лише оновлює місце Prompt і верхній рядок запрошення
                    // (R-02); те саме місце (після кожної функції мосту) —
                    // нічого (PT-3.3). Багаторядкове запрошення readline
                    // перемальовує лише останнім рядком, без мітки `A`: тоді
                    // верхній рядок зсувається разом із `B`, а не падає на
                    // нього (PT-3.11).
                    State::Free => {
                        let old = self.prompt_bottom.replace(mark.grid_row);
                        let top = top.unwrap_or_else(|| {
                            let height = old.saturating_sub(self.prompt_top.get());
                            mark.grid_row.saturating_sub(height)
                        });
                        self.prompt_top.set(top.min(mark.grid_row));
                        if self.prompt.replace(place) != place {
                            self.send_place(place);
                        }
                    }
                    // Справжнє нове запрошення (SL-3.4).
                    _ if real => self.became_free(place, mark.grid_row, top, top_line),
                    // Перемальовування перед командою (readline після
                    // `bind -x`): ще не нове запрошення.
                    _ => {}
                }
            }
        }
    }

    /// Ввід — у pty, а набране за хід — першим (SL-3.8).
    fn release_input(&self) {
        self.accepting.set(true);
        let typed = std::mem::take(&mut *self.typed.borrow_mut());
        self.typed_after.set(0);
        if !typed.is_empty()
            && let Some(term) = self.term.borrow().as_ref()
        {
            term.write(&typed);
        }
    }

    /// Мітка `C`: команда отримує номер (PT-2.11, PT-3.6) і стає останньою.
    fn command_started(&self, line: u64) {
        self.accepting.set(true);
        self.ended.set(false);
        // Набране між командою мосту й міткою `C` — уже ввід команди
        // (SL-3.8): у pty першим, перед тим, що прийде далі, тож непрочитане
        // програмою стане в набране наперед по порядку (R-273).
        let typed = std::mem::take(&mut *self.typed.borrow_mut());
        self.typed_after.set(0);
        if !typed.is_empty()
            && let Some(term) = self.term.borrow().as_ref()
        {
            term.write(&typed);
        }
        let number = self.numbered.get() + 1;
        self.numbered.set(number);
        self.running.set(Some((number, line)));
        // Текст команди — рядок мосту, а набраної на screen Shell — рядок
        // readline від запрошення до мітки `C` (SL-6.5, SL-13.2, R-59).
        let mut text = self.cmd.borrow().clone();
        if text.is_empty()
            && let Some(term) = self.term.borrow().as_ref()
        {
            let from = mc_term::DocPoint { line: mc_term::LineNo(self.prompt.get().line), ch: self.prompt_chars.get() };
            text = term.text(from, mc_term::DocPoint { line: mc_term::LineNo(line), ch: 0 }).trim().replace('\n', " ");
        }
        *self.last.borrow_mut() = LastCommand { number, line: text, finished: None, start: line, key: self.cmd_key.get() };
        self.send_started(number, line);
        // Хід `command` кінчається на мітці `C` (PT-3.5).
        if let Some(turn) = self.turn.borrow_mut().take() {
            let _ = turn.send(TurnEnd::Started(number));
        }
    }

    fn command_finished(&self, number: u64, code: i32, from: u64, to: u64) {
        let mut last = self.last.borrow_mut();
        if last.number == number {
            last.finished = Some((code, from, to));
        }
        drop(last);
        self.send_finished(number, code, from, to);
    }

    /// Справжня мітка `B`: bash надрукував запрошення і чекає команди
    /// (SL-3.4). `bottom` — рядок сітки мітки `B`, `top` — першої мітки `A`
    /// цього запрошення (SL-4.5, PT-3.11), `top_line` — її логічний рядок.
    fn became_free(&self, place: PromptPlace, bottom: u64, top: Option<u64>, top_line: Option<u64>) {
        // Команда виконалась (була `C`), а кінець не надіслано (мітки `D`
        // цей цикл не було — присвоєння `PROMPT_COMMAND`, SL-3.3): кінець із
        // кодом 0, щоб модель Run завжди мала кінець.
        if let Some((number, from)) = self.running.get()
            && !self.finished_sent.get()
        {
            self.command_finished(number, 0, from, place.line.max(from));
        }
        self.seen_c.set(false);
        self.finished_sent.set(false);
        self.state.set(State::Free);
        self.accepting.set(false);
        self.ended.set(false);
        self.running.set(None);
        self.cmd.borrow_mut().clear();
        self.cmd_key.set(RequestKey::default());
        self.prompt_top.set(top.unwrap_or(bottom).min(bottom));
        self.prompt_bottom.set(bottom);
        self.prompt_top_line.set(top_line.unwrap_or(place.line).min(place.line));
        self.prompt.set(place);
        if let Some(cwd) = self.logical_cwd() {
            *self.cwd.borrow_mut() = cwd;
        }
        let state = PromptState { place, cwd: self.cwd(), seq: self.screen.seq() };
        // Хід, що чекав цієї мітки (`hide`, `command` без `C`), отримує стан
        // відповіддю, а подія `prompt` не шлеться (PT-2.2).
        match self.turn.borrow_mut().take() {
            Some(turn) => {
                let _ = turn.send(TurnEnd::Prompt(state));
            }
            None => send_prompt(&self.sink, &state),
        }
        self.take_files();
        for ready in self.ready.borrow_mut().drain(..) {
            let _ = ready.send(());
        }
    }

    /// Каталог bash (PT-3.10, SPEC prompt-commitment PC-7): ім'я міняється,
    /// лише коли змінився сам каталог. Кандидати — узгоджене ім'я (на ході
    /// прихованого `cd` — каталог, який просили, інакше те, що Shell уже має)
    /// і OSC 7; перший, що називає `/proc/<pid>/cwd`, — каталог, жоден —
    /// шлях із `/proc`. Каталог видалено — OSC 7.
    fn logical_cwd(&self) -> Option<PathBuf> {
        let proc_cwd = PathBuf::from(format!("/proc/{}/cwd", self.pid));
        let real = std::fs::read_link(&proc_cwd).ok();
        let osc = self.osc_cwd.borrow().clone();
        if let Some(osc) = &osc
            && real.as_ref().is_some_and(|path| path.as_os_str().as_encoded_bytes().ends_with(b" (deleted)"))
        {
            return Some(osc.clone());
        }
        let agreed = self.asked_dir.borrow().clone().unwrap_or_else(|| self.cwd.borrow().clone());
        let candidates: Vec<PathBuf> = [Some(agreed), osc].into_iter().flatten().filter(|path| !path.as_os_str().is_empty()).collect();
        confirm_dir(candidates, proc_cwd, real.as_deref()).or(real)
    }

    /// Рядки запрошення — від першої `A` до `B` за рядками сітки (SL-4.5,
    /// PT-3.11), з насиченням і не менше одного (R-02).
    fn prompt_rows(&self) -> usize {
        self.prompt_bottom.get().saturating_sub(self.prompt_top.get()) as usize + 1
    }

    /// Файли, які `__zmc_pre` лишив на мітці `D` (SL-3.6, PT-3.13): рядки
    /// історії — у валізу; набране наперед — спершу набране до `D` (файл),
    /// потім набране після (буфер), однією подією.
    fn take_files(&self) {
        if let Ok(taken) = std::fs::read(&self.files.taken)
            && !taken.is_empty()
        {
            let _ = mc_paths::atomic::write_atomic(&self.files.taken, b"");
            self.add_history(&taken);
        }
        let unread = std::fs::read(&self.files.typeahead).unwrap_or_default();
        if !unread.is_empty() {
            let _ = mc_paths::atomic::write_atomic(&self.files.typeahead, b"");
            // Непрочитане програмою стає після набраного раніше: «набране
            // після кінця» — лише хвіст (SL-5.8a).
            self.unsent.borrow_mut().extend_from_slice(&unread);
            self.unsent_typed.set(0);
        }
        let typed = std::mem::take(&mut *self.typed.borrow_mut());
        let after = self.typed_after.replace(0).min(typed.len());
        if after < typed.len() {
            // Набране, поки команда стартувала, — теж не клавіші наступної.
            self.unsent_typed.set(0);
        }
        self.unsent.borrow_mut().extend_from_slice(&typed);
        self.unsent_typed.set(self.unsent_typed.get() + after);
        if !self.unsent.borrow().is_empty() {
            self.flush_typeahead();
        }
    }

    /// Рядки, виконані з Prompt, — в історію валізи (SL-3.6): той самий файл,
    /// у який пише Parent (`history -a`), і Pult бачить їх подією `history`.
    fn add_history(&self, lines: &[u8]) {
        use std::io::Write as _;
        let Ok(mut file) = mc_paths::append::open(&self.valise_history) else { return };
        let mut text = lines.to_vec();
        if text.last() != Some(&b'\n') {
            text.push(b'\n');
        }
        let _ = file.write_all(&text);
    }

    // --- Міст (SL-4, PT-3.5) -------------------------------------------------

    /// Хід настав: вільний Shell — можна; стартує (чи прихований `cd`, чий
    /// виклик кинуто) — чекати запрошення; виконує команду людини — `busy`;
    /// вийшов — `gone` (PT-3.5).
    async fn begin(&self) -> Result<(), Refusal> {
        loop {
            if !self.alive() {
                return Err(Refusal::Gone);
            }
            match self.state.get() {
                State::Free => return Ok(()),
                State::Busy => return Err(Refusal::Busy),
                State::Starting | State::Hidden => {
                    let (send, receive) = futures::channel::oneshot::channel();
                    self.ready.borrow_mut().push(send);
                    if receive.await.is_err() {
                        return Err(Refusal::Gone);
                    }
                }
            }
        }
    }

    /// Чекати кінця ходу `command` чи `hide` (мітки `C` чи справжньої `B`).
    fn await_turn(&self) -> futures::channel::oneshot::Receiver<TurnEnd> {
        let (send, receive) = futures::channel::oneshot::channel();
        *self.turn.borrow_mut() = Some(send);
        receive
    }

    /// Команда з Prompt (SL-4.2): стає в чергу мосту; хід — від запису запиту
    /// до мітки `C` (команда пішла, номер) чи до мітки `B` без `C` (bash
    /// нічого не виконав, PT-3.26). Хід веде окрема задача: кинутий виклик
    /// не рве ходу, а кинутий до свого ходу — у bash не пишеться (PT-2.7).
    ///
    /// Ключ `key` (PT-2.13): повтор ключа, з яким команда вже пішла (остання
    /// команда), відповідає її номером і рядка вдруге не пише; повтор, поки
    /// хід першого ще йде, чекає його відповіді.
    pub fn command(self: &Rc<Self>, line: &str, service: bool, key: RequestKey) -> impl Future<Output = CommandOutcome> + 'static + use<> {
        let (send, receive) = futures::channel::oneshot::channel();
        let wait = async move { receive.await.unwrap_or(CommandOutcome::Refused(Refusal::Gone)) };
        // Відповідь — усім, хто чекає цього ключа (без ключа — одному).
        let mut alone = Some(send);
        if key.is_some() {
            let send = alone.take().expect("щойно покладено");
            let last = self.last.borrow().clone();
            if last.key == key && last.number > 0 {
                let _ = send.send(CommandOutcome::Started(last.number));
                return wait;
            }
            let mut keyed = self.keyed.borrow_mut();
            if let Some((_, waiters)) = keyed.iter_mut().find(|(known, _)| *known == key) {
                waiters.push(send);
                return wait;
            }
            keyed.push((key, vec![send]));
        }
        let (this, line) = (self.clone(), line.to_string());
        let reply = {
            let this = this.clone();
            move |alone: &mut Option<futures::channel::oneshot::Sender<CommandOutcome>>, outcome: CommandOutcome| {
                if let Some(send) = alone.take() {
                    let _ = send.send(outcome.clone());
                }
                let waiters = {
                    let mut keyed = this.keyed.borrow_mut();
                    keyed.iter().position(|(known, _)| *known == key).map(|index| keyed.remove(index).1).unwrap_or_default()
                };
                for send in waiters {
                    let _ = send.send(outcome.clone());
                }
            }
        };
        spawn_local(async move {
            let _turn = this.queue.lock().await;
            // Кинутий до свого ходу виклик у bash не пишеться (PT-2.7): ні
            // його, ні повтору того самого ключа ніхто вже не чекає. Хід
            // настає записом, тож перевірка — ще й після `begin`, що чекає
            // старту Shell (AO-2.4, R-290).
            let canceled = |this: &Self, alone: &Option<futures::channel::oneshot::Sender<CommandOutcome>>| match alone {
                Some(send) => send.is_canceled(),
                None => this.keyed.borrow().iter().find(|(known, _)| *known == key).is_none_or(|(_, waiters)| waiters.iter().all(|send| send.is_canceled())),
            };
            if canceled(&this, &alone) {
                reply(&mut alone, CommandOutcome::Refused(Refusal::Gone));
                return;
            }
            if let Err(refusal) = this.begin().await {
                reply(&mut alone, CommandOutcome::Refused(refusal));
                return;
            }
            if canceled(&this, &alone) {
                reply(&mut alone, CommandOutcome::Refused(Refusal::Gone));
                return;
            }
            let kind: &[u8] = if service { b"service" } else { b"command" };
            if this.write_request(&[kind, line.as_bytes()]).is_none() {
                reply(&mut alone, CommandOutcome::Refused(Refusal::Gone));
                return;
            }
            let from = this.prompt.get().line;
            let end = this.await_turn();
            this.state.set(State::Busy);
            this.accepting.set(false);
            this.ended.set(false);
            *this.cmd.borrow_mut() = line;
            this.cmd_key.set(key);
            this.send_sequence(SEQ_COMMAND);
            // Межа ходу без `C` (SL-3.8, R-135): bash чекає продовження (PS2)
            // чи повернув рядок без мітки — ввід іде в pty, і людина відповідає
            // чи перериває, а не дивиться на мертвий Shell.
            let weak = Rc::downgrade(&this);
            spawn_local(async move {
                smol::Timer::after(TURN_LIMIT).await;
                if let Some(this) = weak.upgrade()
                    && this.state.get() == State::Busy
                    && !this.seen_c.get()
                    && !this.accepting.get()
                    && this.cmd_key.get() == key
                {
                    this.release_input();
                }
            });
            let outcome = match end.await {
                Ok(TurnEnd::Started(number)) => CommandOutcome::Started(number),
                // Межі — до першого рядка нового запрошення, а не до рядка
                // мітки `B`: інакше верхні рядки багаторядкового запрошення
                // Pult вважав би повідомленням bash (PT-3.26, R-145).
                Ok(TurnEnd::Prompt(prompt)) => {
                    log::info!("shell {}: bash did not run the line", this.id);
                    let to = this.prompt_top_line.get().max(from);
                    CommandOutcome::NotRun { prompt, from, to }
                }
                Err(_) => CommandOutcome::Refused(Refusal::Gone),
            };
            reply(&mut alone, outcome);
        });
        wait
    }

    /// Прихований `cd` (SL-4.5, PT-3.7): стає в чергу в мить виклику, а
    /// каталог `dir` розв'язує вже у свій хід (PT-3.24, PT-12.22): `command`,
    /// посланий слідом, виконується після `cd`, хоч би скільки читався
    /// каталог. Каталогу нема (`None`) — відмова `noDir`. Хід — від запису
    /// запиту до справжньої мітки `B`. Відповідь — чи bash у тому каталозі і
    /// новий стан запрошення; подій `prompt` і `place` за хід нема.
    pub fn hide<F>(self: &Rc<Self>, dir: F) -> impl Future<Output = HideOutcome> + 'static + use<F>
    where
        F: Future<Output = Option<PathBuf>> + 'static,
    {
        let (mut send, receive) = futures::channel::oneshot::channel();
        let this = self.clone();
        // Номер останньої команди в мить приходу: людина, що встигла виконати
        // свою команду на screen Shell, поки `hide` чекав черги, — bash уже не
        // там, куди панель звіряла, і `hide` відмовляє «зайнятий» (PC-6.4,
        // R-524).
        let numbered = self.numbered.get();
        spawn_local(async move {
            let _turn = this.queue.lock().await;
            if send.is_canceled() {
                return;
            }
            // Каталог читається разом зі скасуванням виклику: на завислій ФС
            // читання не кінчається, і кинутий `hide` (Esc у Pult кидає
            // перехід разом із ним) інакше тримав би чергу мосту назавжди
            // (R-31). До запису в bash кидок — «скасований до ходу» (PT-2.7).
            let dir = {
                let cancelled = send.cancellation();
                futures::pin_mut!(cancelled);
                let dir = futures::FutureExt::fuse(dir);
                futures::pin_mut!(dir);
                futures::select! {
                    dir = dir => dir,
                    _ = futures::FutureExt::fuse(cancelled) => return,
                }
            };
            let Some(dir) = dir else {
                let _ = send.send(HideOutcome::Refused(Refusal::NoDir));
                return;
            };
            if send.is_canceled() {
                return;
            }
            if let Err(refusal) = this.begin().await {
                let _ = send.send(HideOutcome::Refused(refusal));
                return;
            }
            // Кинутий за час старту Shell — теж до ходу (AO-2.4, R-290).
            if send.is_canceled() {
                return;
            }
            if this.numbered.get() != numbered {
                let _ = send.send(HideOutcome::Refused(Refusal::Busy));
                return;
            }
            let rows = this.prompt_rows().to_string();
            // Запрошення в нижньому рядку screen (PT-3.12): перевід рядка
            // порожнього `accept-line` не прокручує екрана.
            let screen = this.rows.get();
            let bottom = if screen > 1 && this.prompt.get().row + 1 >= screen { screen } else { 0 };
            if this.write_request(&[b"hide", crate::vfs_calls::path_bytes(&dir).as_slice(), rows.as_bytes(), bottom.to_string().as_bytes()]).is_none() {
                let _ = send.send(HideOutcome::Refused(Refusal::Gone));
                return;
            }
            let end = this.await_turn();
            log::info!("shell {} cd {}", this.id, dir.display());
            this.state.set(State::Hidden);
            *this.asked_dir.borrow_mut() = Some(dir.clone());
            this.send_sequence(SEQ_HIDE);
            let end = end.await;
            this.asked_dir.borrow_mut().take();
            // Ім'я каталогу Shell — каталог, який просили, коли він його
            // називає (PC-7.1), тож «увійшов» — текстова рівність (R-129).
            let outcome = match end {
                Ok(TurnEnd::Prompt(prompt)) => HideOutcome::Done { entered: prompt.cwd == dir, prompt },
                Ok(TurnEnd::Started(_)) | Err(_) => HideOutcome::Refused(Refusal::Gone),
            };
            let _ = send.send(outcome);
        });
        async move { receive.await.unwrap_or(HideOutcome::Refused(Refusal::Gone)) }
    }

    /// Запит мосту (SL-4.4): поля запиту → вміст відповіді чи причина
    /// відмови (PT-3.8).
    ///
    /// Хід (PT-3.5) — від запису запиту до першого запису відповіді: тоді bash
    /// уже повернувся з функції мосту в readline. Хід веде окрема задача, тож
    /// і кинутий виклик тримає чергу до першого запису, і наступна
    /// послідовність не йде в bash, поки він ще в `__zmc_serve`. Для
    /// доповнення перший запис — `pid`; результат фонового завдання (`file`
    /// чи `killed`) приходить уже поза ходом і черги не тримає (PT-3.16).
    /// Кинутий виклик — скасування: номер завдання отримує `SIGTERM` тієї ж
    /// миті, коли він відомий, а пізній запис `killed` читач відкидає як нічий.
    pub fn request(self: &Rc<Self>, fields: Vec<Vec<u8>>) -> Pending<Bridge> {
        let (cancel, mut send, pending) = crate::records::pending(libc::SIGTERM);
        let this = self.clone();
        spawn_local(async move {
            let (first, mut waiter) = match this.turn(&fields, &cancel).await {
                Ok(turn) => turn,
                Err(refusal) => {
                    let _ = send.send(Bridge::Refused(refusal));
                    return;
                }
            };
            let answer = match first.kind {
                Kind::Reply | Kind::File => Bridge::Reply(first.body),
                Kind::Killed => Bridge::Refused(Refusal::NoAnswer),
                Kind::Pid => {
                    // Поза ходом: чекати результату, поки виклик його чекає.
                    use futures::FutureExt as _;
                    let rest = crate::parent::within(COMPLETE_TIMEOUT, waiter.next()).fuse();
                    let dropped = send.cancellation().fuse();
                    futures::pin_mut!(rest, dropped);
                    futures::select! {
                        record = rest => match record.flatten() {
                            Some(record) if matches!(record.kind, Kind::Reply | Kind::File) => Bridge::Reply(record.body),
                            // `killed` — наше ж скасування (SIGTERM), не вада.
                            Some(record) if record.kind == Kind::Killed => Bridge::Refused(Refusal::NoAnswer),
                            Some(record) => {
                                log::warn!("opsbox: Shell {}: доповнення скінчилось записом {:?} замість відповіді", this.id, record.kind);
                                Bridge::Refused(Refusal::NoAnswer)
                            }
                            None => {
                                log::warn!("opsbox: Shell {}: доповнення не скінчилось за {COMPLETE_TIMEOUT:?} — скасовано", this.id);
                                cancel.kill();
                                Bridge::Refused(Refusal::NoAnswer)
                            }
                        },
                        () = dropped => Bridge::Refused(Refusal::NoAnswer),
                    }
                }
            };
            let _ = send.send(answer);
        });
        pending
    }

    /// Хід запиту (PT-3.5): перший запис відповіді і той, хто чекає решти.
    async fn turn(&self, fields: &[Vec<u8>], cancel: &crate::records::Cancel) -> Result<(Record, Waiter), Refusal> {
        let _turn = self.queue.lock().await;
        // Скасований до свого ходу запит у bash не пишеться (PT-2.7).
        if cancel.cancelled() {
            return Err(Refusal::Gone);
        }
        // Відмова мосту — у журнал з видом і причиною (B-193): з неї одної
        // людина не бачить, чому Shell перестав відповідати. «Зайнятий» —
        // звичайний стан, не вада.
        let what = fields.first().map(|kind| String::from_utf8_lossy(kind).into_owned()).unwrap_or_default();
        if let Err(refusal) = self.begin().await {
            if refusal != Refusal::Busy {
                log::warn!("opsbox: Shell {}: запит «{what}» — {refusal:?} до ходу (bash живий: {})", self.id, self.alive());
            }
            return Err(refusal);
        }
        // Хід настає записом: скасований за час старту Shell не пишеться
        // (AO-2.4).
        if cancel.cancelled() {
            return Err(Refusal::Gone);
        }
        let fields: Vec<&[u8]> = fields.iter().map(Vec::as_slice).collect();
        let Some(nonce) = self.write_request(&fields) else {
            log::warn!("opsbox: Shell {}: запит «{what}» не записався у файл запиту", self.id);
            return Err(Refusal::Gone);
        };
        let mut waiter = self.replies.wait(nonce);
        self.send_sequence(SEQ_SERVE);
        let Some(first) = self.first_record(&mut waiter).await else {
            log::warn!("opsbox: Shell {}: запит «{what}» — bash не відповів на послідовність мосту за {CALL_TIMEOUT:?} (живий: {})", self.id, self.alive());
            return Err(Refusal::NoAnswer);
        };
        if first.kind == Kind::Pid {
            cancel.started(first.pid());
        }
        Ok((first, waiter))
    }

    /// Перший запис відповіді, з повтором послідовності (SL-4.6): bash міг не
    /// бути в readline, коли вона прийшла. `None` — не відповів за всі спроби.
    async fn first_record(&self, waiter: &mut Waiter) -> Option<Record> {
        for _ in 0..CALL_TIMEOUT.as_millis() / RESEND.as_millis() {
            if let Some(record) = crate::parent::within(RESEND, waiter.next()).await.flatten() {
                return Some(record);
            }
            if !self.alive() {
                return None;
            }
            self.send_sequence(SEQ_SERVE);
        }
        None
    }

    /// Запит — у файл (PT-2.27): номер, поля. Номер запиту — `Some`.
    fn write_request(&self, fields: &[&[u8]]) -> Option<u64> {
        let nonce = self.nonce.get() + 1;
        self.nonce.set(nonce);
        mc_paths::atomic::write_atomic(&self.files.request, &crate::records::request_file(nonce, fields)).ok().map(|()| nonce)
    }

    /// Послідовність мосту (SL-4.4): bash стирає рядок readline перед
    /// функцією `bind -x` і малює знову після неї — до мітки `B` кадри
    /// притримано, щоб стертий рядок не став кадром (NF-4.1).
    fn send_sequence(&self, sequence: &[u8]) {
        if let Some(term) = self.term.borrow().as_ref() {
            self.screen.hold();
            term.write(sequence);
        }
    }

    // --- Події Pult ---------------------------------------------------------

    fn send_place(&self, place: PromptPlace) {
        let seq = self.screen.seq();
        let line = place.line;
        self.sink.call(move |sink| {
            let mut request = sink.place_request();
            let mut params = request.get();
            params.set_row(place.row);
            params.set_col(place.col);
            params.set_line(line);
            params.set_seq(seq);
            request.send().promise
        });
    }

    fn send_started(&self, number: u64, line: u64) {
        log::info!("shell {} #{number} started: {}", self.id, self.last.borrow().line);
        send_started(&self.sink, number, line, self.screen.seq(), &self.last.borrow().line);
    }

    fn send_finished(&self, number: u64, code: i32, from: u64, to: u64) {
        log::info!("shell {} #{number} finished: code {code}", self.id);
        send_finished(&self.sink, number, code, from, to, self.screen.seq());
    }

    /// Набране наперед — приймачу через `ask` (PT-2.19): текст лишається в
    /// Shell, доки приймач не відповів; без приймача чекає наступного.
    fn flush_typeahead(&self) {
        if self.sending.get() {
            return;
        }
        let bytes = self.unsent.borrow().clone();
        if bytes.is_empty() {
            return;
        }
        let len = bytes.len();
        let typed = self.unsent_typed.get().min(len) as u32;
        let Some((epoch, sent)) = self.sink.ask(move |sink| {
            let mut request = sink.typeahead_request();
            request.get().set_bytes(&bytes);
            request.get().set_typed(typed);
            request.send().promise
        }) else {
            return;
        };
        self.sending.set(true);
        let weak = self.me.borrow().clone();
        spawn_local(async move {
            let delivered = sent.await.is_ok();
            let Some(this) = weak.upgrade() else { return };
            this.sending.set(false);
            if delivered {
                let mut unsent = this.unsent.borrow_mut();
                let n = len.min(unsent.len());
                unsent.drain(..n);
                this.unsent_typed.set(this.unsent_typed.get().min(unsent.len()));
            }
            // Невдалу доставку — лише новому приймачу: той, що не відповів,
            // уже знятий, а повтор йому крутився б без паузи (SPEC
            // prompt-commitment PC-3.4, R-523). Новий приймач отримав би
            // набране й сам — знімком, — але знімок не шле, поки ця доставка
            // в дорозі.
            if delivered || this.sink.epoch().is_some_and(|now| now != epoch) {
                this.flush_typeahead();
            }
        });
    }

    fn alt_changed(&self, alt: bool) {
        if alt != self.alt.replace(alt) {
            send_screen(&self.sink, alt, self.screen.seq());
        }
    }

    /// Bash вийшов (SL-3.4): Shell зникає зі списку сесії. До першого
    /// запрошення — Shell не стартував: `failed` з причиною замість `exited`
    /// (PT-3.9).
    fn finish(&self, code: i32) {
        if self.exited.get().is_some() {
            return;
        }
        self.exited.set(Some(code));
        log::info!("shell {} exited: code {code}, state {:?}", self.id, self.state.get());
        self.term.borrow_mut().take();
        // Хід, що чекав мітки, і ті, хто чекав запрошення, — `gone`.
        self.turn.borrow_mut().take();
        self.ready.borrow_mut().clear();
        if self.state.get() == State::Starting && !self.closed_by_owner.get() {
            let killed = self.start_killed.get();
            self.sink.call(move |sink| {
                let mut request = sink.failed_request();
                let mut reason = request.get().init_reason();
                if killed {
                    reason.init_no_prompt();
                } else {
                    reason.set_exited_early(code);
                }
                request.send().promise
            });
        } else {
            self.sink.call(move |sink| {
                let mut request = sink.exited_request();
                request.get().set_code(code);
                request.send().promise
            });
        }
        if let Some(shells) = self.shells.upgrade() {
            shells.remove(self.id);
        }
    }

    fn terminal_waiting(&self) -> Option<mc_term::Waiting> {
        self.term.borrow().as_ref()?.waiting()
    }
}

/// Межа підтвердження імені каталогу через `stat` (PC-7.2, R-131).
const CONFIRM_LIMIT: std::time::Duration = std::time::Duration::from_millis(200);

/// Перший із `candidates`, що називає каталог `proc_cwd` (PC-7.2): текст, що
/// збігся з `real` (`read_link` `/proc`), відповідає сам, без `stat`; інакше
/// пристрій і inode порівнюються в окремому потоці з межею `CONFIRM_LIMIT` —
/// на завислій ФС кандидат не підтверджено, а сесія не висне.
fn confirm_dir(candidates: Vec<PathBuf>, proc_cwd: PathBuf, real: Option<&Path>) -> Option<PathBuf> {
    if let Some(found) = candidates.iter().find(|path| Some(path.as_path()) == real) {
        return Some(found.clone());
    }
    if candidates.is_empty() {
        return None;
    }
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::os::unix::fs::MetadataExt as _;
        let Ok(target) = std::fs::metadata(&proc_cwd) else {
            let _ = send.send(None);
            return;
        };
        let found = candidates.into_iter().find(|path| std::fs::metadata(path).is_ok_and(|meta| meta.dev() == target.dev() && meta.ino() == target.ino()));
        let _ = send.send(found);
    });
    receive.recv_timeout(CONFIRM_LIMIT).ok().flatten()
}

/// Шлях з OSC 7 (`file://host/path`): від першого `/` після хоста, з
/// розкодованими `%XX`.
fn osc7_path(url: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;
    let rest = url.strip_prefix("file://")?;
    let at = rest.find('/')?;
    let bytes = rest.as_bytes().get(at..)?;
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (bytes[i], bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                i += 3;
            }
            (byte, _, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

impl Drop for ShellCore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.files.dir);
    }
}

fn send_prompt(slot: &Slot<shell_sink::Client>, state: &PromptState) {
    let state = state.clone();
    slot.call(move |sink| {
        let mut request = sink.prompt_request();
        write_prompt(request.get().init_state(), &state);
        request.send().promise
    });
}

fn write_prompt(mut out: mc_proto::opsbox_capnp::prompt_state::Builder<'_>, state: &PromptState) {
    out.set_row(state.place.row);
    out.set_col(state.place.col);
    out.set_line(state.place.line);
    out.set_cwd(&crate::vfs_calls::path_bytes(&state.cwd));
    out.set_seq(state.seq);
}

/// `seq` у подіях — номер стану terminal, на якому Opsbox її обробив
/// (NF-2.4); 0 — знімок для нового приймача.
fn send_started(slot: &Slot<shell_sink::Client>, number: u64, line: u64, seq: u64, text: &str) {
    let text = text.to_string();
    slot.call(move |sink| {
        let mut request = sink.started_request();
        request.get().set_command(number);
        request.get().set_line(line);
        request.get().set_seq(seq);
        request.get().set_text(text.as_str());
        request.send().promise
    });
}

fn send_finished(slot: &Slot<shell_sink::Client>, number: u64, code: i32, from: u64, to: u64, seq: u64) {
    slot.call(move |sink| {
        let mut request = sink.finished_request();
        let mut params = request.get();
        params.set_command(number);
        params.set_code(code);
        params.set_from(from);
        params.set_to(to);
        params.set_seq(seq);
        request.send().promise
    });
}

fn send_screen(slot: &Slot<shell_sink::Client>, alt: bool, seq: u64) {
    slot.call(move |sink| {
        let mut request = sink.screen_request();
        request.get().set_alt(alt);
        request.get().set_seq(seq);
        request.send().promise
    });
}

fn send_seen(slot: &Slot<shell_sink::Client>, seen: &Seen) {
    match seen {
        Seen::Running => {
            slot.call(|sink| sink.answered_request().send().promise);
        }
        Seen::Waiting { question, secret, .. } => {
            let (question, secret) = (question.clone(), *secret);
            slot.call(move |sink| {
                let mut request = sink.waiting_request();
                request.get().set_question(question.as_str());
                request.get().set_secret(secret);
                request.send().promise
            });
        }
    }
}

/// Знімок Shell для нового приймача (SPEC §40.1, PT-3.14): заголовок, і
/// порожній теж;
/// `started` і `finished` останньої команди, якщо вона скінчилась; за
/// станом — запрошення чи початок команди, що йде; повний екран, питання;
/// невидане набране наперед.
impl crate::slot::Current<shell_sink::Client> for ShellCore {
    fn current(&self, slot: &Slot<shell_sink::Client>) {
        // Заголовок — і порожній: знімок передає стан, а порожній —
        // «програма заголовок скинула» (R-203); Pult підписує тоді каталогом.
        let title = self.title.borrow().clone();
        slot.call(move |sink| {
            let mut request = sink.title_request();
            request.get().set_text(title.as_str());
            request.send().promise
        });
        let last = self.last();
        if let Some((code, from, to)) = last.finished {
            send_started(slot, last.number, last.start, 0, &last.line);
            send_finished(slot, last.number, code, from, to, 0);
        }
        match self.state.get() {
            State::Starting => {}
            State::Free | State::Hidden => send_prompt(slot, &PromptState { place: self.prompt(), cwd: self.cwd(), seq: 0 }),
            State::Busy => {
                if let Some((number, line)) = self.running.get()
                    && last.finished.is_none()
                {
                    send_started(slot, number, line, 0, &last.line);
                }
            }
        }
        if self.alt.get() {
            send_screen(slot, true, 0);
        }
        let seen = self.seen.borrow().clone();
        if seen != Seen::Running {
            send_seen(slot, &seen);
        }
        if let Some(code) = self.exited.get() {
            slot.call(move |sink| {
                let mut request = sink.exited_request();
                request.get().set_code(code);
                request.send().promise
            });
        }
        // Набране наперед — після стану, через `ask` (PT-2.19). Слот уже
        // тримає новий приймач.
        if !self.sending.get() {
            self.flush_typeahead();
        }
    }
}

/// Події Terminal: мітки, каталог, альтернативний екран, вихід.
async fn watch_terminal(weak: Weak<ShellCore>, events: smol::channel::Receiver<mc_term::terminal::Event>) {
    while let Ok(event) = events.recv().await {
        let Some(shell) = weak.upgrade() else { return };
        match event {
            mc_term::terminal::Event::Mark(mark) => shell.on_mark(mark),
            // OSC 7 — логічний `$PWD` (PT-3.10); каталог Shell береться з
            // нього на мітці `B`.
            mc_term::terminal::Event::Cwd(cwd) => {
                if let Some(path) = osc7_path(&cwd) {
                    *shell.osc_cwd.borrow_mut() = Some(path);
                }
            }
            mc_term::terminal::Event::AltScreen(alt) => shell.alt_changed(alt),
            mc_term::terminal::Event::Exited(code) => {
                shell.finish(code);
                return;
            }
        }
    }
}

/// Ознака «чекає вводу» (SL-3.10): лише поки команда йде — у readline bash
/// читає сам, і це не питання.
async fn watch_waiting(weak: Weak<ShellCore>) {
    let mut seen = Seen::Running;
    loop {
        smol::Timer::after(WAIT_TICK).await;
        let Some(shell) = weak.upgrade() else { return };
        if !shell.alive() {
            return;
        }
        let now = match shell.terminal_waiting() {
            Some(waiting) if shell.busy() => Seen::Waiting { has_question: !waiting.question.trim().is_empty(), question: waiting.question, secret: waiting.secret },
            _ => Seen::Running,
        };
        if now != seen {
            *shell.seen.borrow_mut() = now.clone();
            send_seen(&shell.sink, &now);
            seen = now;
        }
    }
}

/// Перша мітка `B` не прийшла за `START_TIMEOUT` (PT-3.9): групі bash —
/// `SIGKILL`, а вихід стає подією `failed(noPrompt)`.
async fn watch_start(weak: Weak<ShellCore>) {
    smol::Timer::after(START_TIMEOUT).await;
    let Some(shell) = weak.upgrade() else { return };
    if shell.state.get() == State::Starting && shell.alive() {
        log::warn!("opsbox: Shell {} не дав мітки запрошення за {START_TIMEOUT:?} — ~/.bashrc висить чи міняє оболонку", shell.id);
        shell.start_killed.set(true);
        shell.signal(libc::SIGKILL);
    }
}

/// Ввід Shell — потік (PT-2.38).
impl crate::input::Target for ShellCore {
    fn write(&self, bytes: &[u8]) {
        self.input(bytes);
    }

    fn eof(&self) {
        ShellCore::eof(self);
    }

    fn terminal(&self) -> Option<Rc<mc_term::Terminal>> {
        // Вільний Shell вводу в pty не пише: чекати нема чого.
        if !self.accepting.get() {
            return None;
        }
        self.term.borrow().clone()
    }
}

// --- RPC -------------------------------------------------------------------

/// `Shells` для Pult.
pub struct ShellsImpl {
    pub shells: Result<Rc<Shells>, String>,
    pub owner: ConnId,
}

impl shells::Server for ShellsImpl {
    async fn open(self: capnp::capability::Rc<Self>, params: shells::OpenParams, mut results: shells::OpenResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let request = OpenRequest {
            dir: crate::vfs_calls::os_path(params.get_dir()?),
            cols: params.get_cols(),
            rows: params.get_rows(),
            palette: params.has_palette().then(|| params.get_palette().ok().map(crate::runner::read_palette)).flatten(),
            sink: params.get_sink().ok(),
            owner: Some(self.owner),
            key: convert::read_key(params.get_key()),
        };
        let opened = match &self.shells {
            // Вид відмови — за кроком відкриття (PT-3.1, CE-4.2).
            Ok(shells) => shells.open(request),
            Err(reason) => Err(mc_vfs::VfsError::Io(reason.clone())),
        };
        let owner = self.owner;
        crate::vfs_calls::put(results.get().init_result(), opened, |mut out, shell| {
            out.set_id(shell.id);
            out.set_shell(capnp_rpc::new_client(ShellImpl { shell, owner }));
        });
        Ok(())
    }

    async fn list(self: capnp::capability::Rc<Self>, _: shells::ListParams, mut results: shells::ListResults) -> Result<(), capnp::Error> {
        let shells = self.shells.as_ref().map(|shells| shells.list()).unwrap_or_default();
        let mut list = results.get().init_shells(shells.len() as u32);
        for (index, shell) in shells.iter().enumerate() {
            let mut info = list.reborrow().get(index as u32);
            info.set_id(shell.id);
            convert::write_key(info.reborrow().init_key(), shell.key);
            info.set_dir(&crate::vfs_calls::path_bytes(&shell.cwd()));
            info.set_state(shell.state());
            let last = shell.last();
            let mut out = info.reborrow().init_last();
            out.set_number(last.number);
            out.set_line(last.line.as_str());
            convert::write_key(out.reborrow().init_key(), last.key);
            if let Some((code, from, to)) = last.finished {
                out.set_finished(true);
                out.set_code(code);
                out.set_from(from);
                out.set_to(to);
            } else {
                out.set_from(last.start);
            }
            info.set_title(shell.title().as_str());
            let place = shell.prompt();
            info.set_row(place.row);
            info.set_col(place.col);
            info.set_line(place.line);
            if let Seen::Waiting { question, secret, .. } = shell.seen() {
                info.set_waiting(true);
                info.set_question(question.as_str());
                info.set_secret(secret);
            }
            info.set_alt(shell.alt());
        }
        Ok(())
    }

    async fn get(self: capnp::capability::Rc<Self>, params: shells::GetParams, mut results: shells::GetResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let found = self.shells.as_ref().ok().and_then(|shells| shells.find(params.get_id())).ok_or(mc_vfs::VfsError::NotFound);
        if let Ok(shell) = &found {
            shell.set_sink(self.owner, params.get_sink()?);
        }
        let owner = self.owner;
        crate::vfs_calls::put(results.get().init_result(), found, |mut out, shell| out.set_shell(capnp_rpc::new_client(ShellImpl { shell, owner })));
        Ok(())
    }
}

/// `Shell` для Pult.
pub struct ShellImpl {
    pub shell: Rc<ShellCore>,
    pub owner: ConnId,
}

impl shell::Server for ShellImpl {
    async fn command(self: capnp::capability::Rc<Self>, params: shell::CommandParams, mut results: shell::CommandResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let line = params.get_line()?.to_string()?;
        let outcome = self.shell.command(&line, params.get_service(), convert::read_key(params.get_key())).await;
        let mut reply = results.get().init_reply();
        match outcome {
            CommandOutcome::Started(number) => reply.set_started(number),
            CommandOutcome::NotRun { prompt, from, to } => {
                let mut out = reply.init_not_run();
                write_prompt(out.reborrow().init_prompt(), &prompt);
                out.set_from(from);
                out.set_to(to);
            }
            CommandOutcome::Refused(refusal) => reply.set_refused(refusal.into()),
        }
        Ok(())
    }

    async fn hide(self: capnp::capability::Rc<Self>, params: shell::HideParams, mut results: shell::HideResults) -> Result<(), capnp::Error> {
        // У чергу — одразу, до розв'язання каталогу (PT-12.22): `Dir` міг
        // прийти конвеєром за `Panel.open`, що ще читає.
        let dir = params.get()?.get_dir()?;
        let session = self.shell.session();
        let resolved = async move { crate::dir::local_path(&dir, session?).await };
        let outcome = self.shell.hide(resolved).await;
        let mut reply = results.get().init_reply();
        match outcome {
            HideOutcome::Done { entered, prompt } => {
                let mut out = reply.init_done();
                out.set_entered(entered);
                write_prompt(out.init_prompt(), &prompt);
            }
            HideOutcome::Refused(refusal) => reply.set_refused(refusal.into()),
        }
        Ok(())
    }

    async fn request(self: capnp::capability::Rc<Self>, params: shell::RequestParams, mut results: shell::RequestResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let kind = params.get_kind()?.to_string()?;
        let args: Vec<String> = params.get_args()?.iter().filter_map(|arg| arg.ok().and_then(|arg| arg.to_string().ok())).collect();
        let answer = match kind.as_str() {
            "complete" => {
                let line = args.first().cloned().unwrap_or_default();
                let cursor: usize = args.get(1).and_then(|c| c.parse().ok()).unwrap_or(line.chars().count());
                let point = line.char_indices().nth(cursor).map_or(line.len(), |(byte, _)| byte);
                let dir = args.get(2).cloned().unwrap_or_default();
                let fields = vec![b"complete".to_vec(), line.clone().into_bytes(), point.to_string().into_bytes(), dir.into_bytes()];
                // Кинутий виклик (набір після Tab) скасовує доповнення (PT-3.16).
                match self.shell.request(fields).await {
                    Bridge::Reply(json) => Bridge::Reply(crate::bashcomplete::encode(&line, &json)),
                    refused => refused,
                }
            }
            "var" | "expand" | "parse" => {
                let word = args.first().cloned().unwrap_or_default();
                self.shell.request(vec![kind.clone().into_bytes(), word.into_bytes()]).await
            }
            // Невідомий вид у bash не пишеться (PT-3.8).
            _ => Bridge::Refused(Refusal::Unknown),
        };
        let mut reply = results.get().init_reply();
        match answer {
            Bridge::Reply(data) => reply.set_reply(&data),
            Bridge::Refused(refusal) => reply.set_refused(refusal.into()),
        }
        Ok(())
    }

    async fn input(self: capnp::capability::Rc<Self>, _: shell::InputParams, mut results: shell::InputResults) -> Result<(), capnp::Error> {
        let target: Rc<dyn crate::input::Target> = self.shell.clone();
        results.get().set_input(capnp_rpc::new_client(crate::input::InputImpl(target)));
        Ok(())
    }

    async fn resize(self: capnp::capability::Rc<Self>, params: shell::ResizeParams, _: shell::ResizeResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.shell.resize(params.get_cols(), params.get_rows());
        Ok(())
    }

    async fn signal(self: capnp::capability::Rc<Self>, params: shell::SignalParams, _: shell::SignalResults) -> Result<(), capnp::Error> {
        match crate::input::sent(params.get()?.get_sig()?) {
            crate::input::Sent::Key(key) => self.shell.control(key),
            crate::input::Sent::Group(signal) => self.shell.signal(signal),
        }
        Ok(())
    }

    async fn attach(self: capnp::capability::Rc<Self>, params: shell::AttachParams, _: shell::AttachResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        if params.has_palette() {
            self.shell.set_palette(crate::runner::read_palette(params.get_palette()?));
        }
        self.shell.screen.attach(self.owner, params.get_sink()?);
        Ok(())
    }

    async fn release(self: capnp::capability::Rc<Self>, _: shell::ReleaseParams, _: shell::ReleaseResults) -> Result<(), capnp::Error> {
        self.shell.screen.disconnected(self.owner);
        Ok(())
    }

    async fn lines(self: capnp::capability::Rc<Self>, params: shell::LinesParams, mut results: shell::LinesResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let found = self.shell.lines(params.get_from(), params.get_count() as usize);
        let mut out = results.get();
        out.set_first(found.first);
        out.set_end(found.end);
        let mut list = out.init_lines(found.lines.len() as u32);
        for (index, line) in found.lines.iter().enumerate() {
            list.set(index as u32, line);
        }
        Ok(())
    }

    async fn close(self: capnp::capability::Rc<Self>, params: shell::CloseParams, mut results: shell::CloseResults) -> Result<(), capnp::Error> {
        let busy = self.shell.close(params.get()?.get_force());
        results.get().set_busy(busy);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;
    use crate::records::{Parser, PIPE_BUF};

    /// `zmc-shell.bash` пише записи PT-2.24: короткий — у FIFO, довший за
    /// `PIPE_BUF` — файлом `answer.N` і записом `file`; довжина — у байтах.
    /// Повтор послідовності з тим самим номером `__zmc_serve` не обслуговує
    /// (`__zmc_served`, PT-3.15).
    #[test]
    fn записи_мосту_з_bash() {
        let dir = std::env::temp_dir().join(format!("zmc-shell-records-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("request"), crate::records::request_file(9, &[b"var", b"V"])).unwrap();
        let script = format!(
            "__zmc_dir='{dir}'\n__zmc_complete_bash=/dev/null\n{SHELL_BASH}\n__zmc_reply=/dev/stdout\nV='значення'\n\
             __zmc_nonce=7; __zmc_answer 'щось'\n\
             __zmc_nonce=8; __zmc_answer \"$(printf 'ї%.0s' {{1..3000}})\"\n\
             __zmc_serve; __zmc_serve\n",
            dir = dir.display()
        );
        let out = std::process::Command::new("bash").args(["--norc", "--noprofile", "-c", &script]).stderr(std::process::Stdio::null()).output().unwrap();
        let mut parser = Parser::new(Some(dir.clone()), PIPE_BUF);
        parser.feed(&out.stdout);
        let got: Vec<Record> = std::iter::from_fn(|| parser.next()).collect();
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!((got[0].nonce, got[0].kind, got[0].body.as_slice()), (7, Kind::Reply, "щось".as_bytes()));
        assert_eq!((got[1].nonce, got[1].kind), (8, Kind::File));
        assert_eq!(got[1].body, "ї".repeat(3000).into_bytes());
        assert_eq!((got[2].nonce, got[2].kind, got[2].body.as_slice()), (9, Kind::Reply, "+значення".as_bytes()));
        assert!(!dir.join("answer.8").exists(), "файл відповіді прибрано");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SL-3.3: префікс перед обгорнутим `PS1` (`venv/bin/activate`) — після
    /// наступного запрошення в `PS1` знову рівно одна мітка `A` і одна `B`,
    /// `A` — на початку, `B` — у кінці.
    #[test]
    fn мітки_ps1_після_префікса() {
        let script = format!(
            "__zmc_dir=/nonexistent\n__zmc_complete_bash=/dev/null\n__zmc_mark=k1\n{SHELL_BASH}\n\
             PS1='\\u$ '; __zmc_post\n\
             PS1=\"(venv) $PS1\"; __zmc_post\n\
             printf '%s' \"$PS1\"\n"
        );
        let out = std::process::Command::new("bash").args(["--norc", "--noprofile", "-c", &script]).stderr(std::process::Stdio::null()).output().unwrap();
        let ps1 = String::from_utf8(out.stdout).unwrap();
        assert_eq!(ps1, "\\[\x1b]133;A;zmc=k1\x07\\](venv) \\u$ \\[\x1b]133;B;zmc=k1;n=$((__zmc_prompt_n+=1))\x07\\]");
    }
}
