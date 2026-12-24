//! Shells сесії очима Pult (shell-layer SL-15.1): запуск Shell, його події
//! в каналі, міст (команда, прихований `cd`, доповнення, повнота рядка),
//! полотно screen Shell.

use crate::asked::Ask as _;
use crate::Deliver as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use futures::channel::{mpsc, oneshot};
use mc_proto::convert;
use mc_proto::opsbox_capnp::{self as wire, shell, shell_sink, shells};
use mc_vfs::VfsResult;

use crate::frame::Frames;
use crate::rpc;
use crate::run::{Completion, Palette, Signal};

/// Стан Shell (SL-3.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellState {
    Starting,
    Free,
    Busy,
    Hidden,
}

impl From<wire::ShellState> for ShellState {
    fn from(state: wire::ShellState) -> Self {
        match state {
            wire::ShellState::Starting => ShellState::Starting,
            wire::ShellState::Free => ShellState::Free,
            wire::ShellState::Busy => ShellState::Busy,
            wire::ShellState::Hidden => ShellState::Hidden,
        }
    }
}

/// Місце запрошення на екрані (SL-3.5): рядок і стовпець мітки `B`, її
/// логічний рядок.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PromptPlace {
    pub row: u16,
    pub col: u16,
    pub line: u64,
}

/// Стан запрошення (PT-3.2): місце й каталог bash (логічний, PT-3.10).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptState {
    pub place: PromptPlace,
    pub cwd: PathBuf,
    /// Номер стану terminal, на якому Opsbox побачив запрошення (NF-2.4);
    /// 0 — не відомо.
    pub seq: u64,
}

/// Чому міст не виконав виклику (PT-2.9); `Lost` і `Failed` — помилка самого
/// виклику (обрив і відмова Opsbox, CE-1.3), не причина мосту.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Shell виконує команду людини (SL-8.1).
    Busy,
    /// Shell не стартував чи вийшов.
    Gone,
    /// Bash не відповів за межу часу мосту.
    NoAnswer,
    /// Невідомий вид запиту.
    Unknown,
    /// Каталог прихованого `cd` не відкрився чи він не локальний каталог
    /// хоста (PT-3.24): bash лишився, де був.
    NoDir,
    /// Зв'язку нема (`CallError::Lost`): команда, що була в дорозі, — запуск, що
    /// чекає (PT-2.20).
    Lost(String),
    /// Opsbox відмовив виклику на живому з'єднанні (`CallError::Refused`,
    /// `Defect`): текст відмови.
    Failed(String),
}

impl Refused {
    /// Не відповідає сама оболонка: вікно радить новий Prompt клавішею з
    /// keymap (R-295, CE-1.3, SPEC key-place KP-2.7); обрив — не вада оболонки.
    pub fn shell_silent(&self) -> bool {
        matches!(self, Refused::Gone | Refused::NoAnswer | Refused::Unknown | Refused::NoDir)
    }
}

/// Відмова для людини, без клавіш: пораду з клавішею дописує вікно.
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Busy => write!(f, "The shell is already running a command"),
            Refused::Lost(_) => write!(f, "No connection to the host process"),
            Refused::Failed(text) => write!(f, "The host process refused the request\n{text}"),
            Refused::Gone | Refused::NoAnswer | Refused::Unknown | Refused::NoDir => write!(f, "The shell does not answer"),
        }
    }
}

impl From<crate::CallError> for Refused {
    fn from(err: crate::CallError) -> Self {
        match err {
            crate::CallError::Lost(text) => Refused::Lost(text),
            err => Refused::Failed(err.to_string()),
        }
    }
}

impl From<wire::ShellRefusal> for Refused {
    fn from(refusal: wire::ShellRefusal) -> Self {
        match refusal {
            wire::ShellRefusal::Busy => Refused::Busy,
            wire::ShellRefusal::Gone => Refused::Gone,
            wire::ShellRefusal::NoAnswer => Refused::NoAnswer,
            wire::ShellRefusal::Unknown => Refused::Unknown,
            wire::ShellRefusal::NoDir => Refused::NoDir,
        }
    }
}

/// Відповідь `command` (PT-3.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    /// Команда пішла: її номер (PT-2.11).
    Started(u64),
    /// Bash нічого не виконав (PT-3.26): новий стан запрошення і межі рядків.
    NotRun { prompt: PromptState, from: u64, to: u64 },
    Refused(Refused),
}

/// Відповідь `hide` (PT-3.7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HideOutcome {
    /// `entered` — bash у каталозі, що просили; інакше `cd` не вдався.
    Done { entered: bool, prompt: PromptState },
    Refused(Refused),
}

/// Чому Shell не стартував (PT-3.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellFailure {
    /// Нема першого запрошення за 15 с.
    NoPrompt,
    /// Bash вийшов до першого запрошення: код.
    ExitedEarly(i32),
}

/// Подія Shell.
#[derive(Debug)]
pub enum ShellEvent {
    /// Нове запрошення після команди (PT-3.3): Shell вільний.
    Prompt { place: PromptPlace, cwd: PathBuf, seq: u64 },
    /// Місце Prompt змінилось без нового запрошення (PT-3.3).
    Place { place: PromptPlace, seq: u64 },
    /// Команда пішла: її номер і логічний рядок, з якого починається вивід.
    /// `text` — текст команди (SL-6.5): рядок мосту чи набраний на screen.
    Started { number: u64, line: u64, seq: u64, text: String },
    /// Команда скінчилась: номер, код і межі виводу (`to` — не включно).
    Finished { number: u64, code: i32, from: u64, to: u64, seq: u64 },
    /// Набране, поки Shell не приймав вводу (SL-3.8, PT-3.13): одна подія на
    /// запрошення, у порядку набору; `typed` — скільки останніх байтів
    /// набрано вже після кінця команди чи вільному Shell (SL-5.8a).
    Typeahead { bytes: Vec<u8>, typed: usize },
    Waiting { question: String, secret: bool },
    Answered,
    /// Програма взяла альтернативний екран чи відпустила.
    Screen { alt: bool, seq: u64 },
    Title(String),
    /// Попередження людині (bash до 5.1, DR-295).
    Warning(String),
    /// Bash вийшов після того, як стартував.
    Exited(i32),
    /// Shell не стартував (PT-3.9).
    Failed(ShellFailure),
    /// Shell скінчився без вікна (PT-2.17 крок 3, PT-2.21): причина — для
    /// людини. Вікно закриває вигляд, але не виходить (SL-13.3).
    Ended(String),
}

impl ShellEvent {
    /// Номер стану terminal, на якому сталась подія (NF-2.4): Pult застосовує
    /// її, коли полотно має кадр із номером, не меншим; 0 — одразу.
    pub fn seq(&self) -> u64 {
        match self {
            ShellEvent::Prompt { seq, .. } | ShellEvent::Place { seq, .. } | ShellEvent::Started { seq, .. } | ShellEvent::Finished { seq, .. } | ShellEvent::Screen { seq, .. } => *seq,
            _ => 0,
        }
    }
}

/// Shell'а, якого не знайшлося після обриву (PT-3.18).
pub const ENDED_DISCONNECTED: &str = "the shell ended while the window was disconnected";

/// Запит не дійшов до Opsbox (PT-2.17 крок 4).
pub const SHELL_NOT_REACHED: &str = "The shell did not start: it did not reach the host process";

/// Команда, що не дійшла до Shell (PT-3.19).
const COMMAND_NOT_REACHED: &str = "the command did not reach the shell";

/// Зв'язку з Opsbox нема.
const NOT_CONNECTED: &str = "the host process is not connected";

/// Остання команда Shell (PT-3.4).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LastCommand {
    /// 0 — команд не було.
    pub number: u64,
    /// Рядок з Prompt; порожній — набрано на screen Shell.
    pub line: String,
    /// Код і межі виводу, коли скінчилась.
    pub finished: Option<(i32, u64, u64)>,
    /// Рядок початку виводу.
    pub from: u64,
    /// Ключ запиту `command` (PT-3.4); порожній — набрано на screen Shell.
    pub key: crate::RequestKey,
}

/// Shell у списку сесії.
#[derive(Clone, Debug)]
pub struct ShellInfo {
    pub id: u64,
    /// Ключ запиту `open` (PT-2.13).
    pub key: crate::RequestKey,
    pub dir: PathBuf,
    pub state: ShellState,
    pub last: LastCommand,
    pub title: String,
    pub place: PromptPlace,
    /// Програма чекає вводу: питання і чи секрет.
    pub waiting: Option<(String, bool)>,
    pub alt: bool,
}

/// Що відкрити.
pub struct ShellSpec {
    pub dir: PathBuf,
    pub cols: u16,
    pub rows: u16,
    pub palette: Option<Palette>,
}

#[derive(Clone)]
pub struct Shells {
    pub(crate) client: shells::Client,
}

#[derive(Clone)]
pub struct ShellHandle {
    client: shell::Client,
    /// Ввід Shell — об'єкт-потік (PT-2.38), узятий конвеєром.
    input: wire::input::Client,
}

impl ShellHandle {
    fn new(client: shell::Client) -> Self {
        let input = client.input_request().pipe().get_input();
        Self { client, input }
    }
}

impl Shells {
    /// Новий Shell: об'єкт, номер, події.
    pub fn open(&self, spec: &ShellSpec) -> crate::Reply<VfsResult<(ShellHandle, u64, mpsc::UnboundedReceiver<ShellEvent>)>> {
        let (events, received) = mpsc::unbounded();
        self.open_keyed(crate::next_key(), spec, events).map(move |opened| {
            let (handle, id) = opened?;
            Ok((handle, id, received))
        })
    }

    /// Новий Shell з ключем запиту `key` (PT-2.13), чиї події йдуть у наявний
    /// канал: повтор ключа віддає той самий Shell.
    pub fn open_keyed(&self, key: crate::RequestKey, spec: &ShellSpec, events: mpsc::UnboundedSender<ShellEvent>) -> crate::Reply<VfsResult<(ShellHandle, u64)>> {
        let mut request = self.client.open_request();
        {
            let mut params = request.get();
            params.set_dir(spec.dir.as_os_str().as_bytes());
            params.set_cols(spec.cols);
            params.set_rows(spec.rows);
            if let Some(palette) = &spec.palette {
                crate::run::write_palette(params.reborrow().init_palette(), palette);
            }
            params.set_sink(capnp_rpc::new_client(ShellSinkImpl(events)));
            convert::write_key(params.init_key(), key);
        }
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            let (client, id) = crate::host::take(reply.get().and_then(|r| r.get_result()), |started| Ok((started.get_shell()?, started.get_id())))?;
            Ok((ShellHandle::new(client), id))
        })
    }

    /// Shells сесії.
    pub fn list(&self) -> crate::Reply<VfsResult<Vec<ShellInfo>>> {
        let request = self.client.list_request();
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            let mut out = Vec::new();
            for info in reply.get().and_then(|r| r.get_shells()).map_err(rpc)?.iter() {
                let question = convert::text(info.get_question().map_err(rpc)?).unwrap_or_default();
                out.push(ShellInfo {
                    id: info.get_id(),
                    key: convert::read_key(info.get_key()),
                    dir: crate::run::os_path(info.get_dir().map_err(rpc)?),
                    state: info.get_state().map_or(ShellState::Busy, ShellState::from),
                    last: {
                        let last = info.get_last().map_err(rpc)?;
                        LastCommand {
                            number: last.get_number(),
                            line: convert::text(last.get_line().map_err(rpc)?).unwrap_or_default(),
                            finished: last.get_finished().then(|| (last.get_code(), last.get_from(), last.get_to())),
                            from: last.get_from(),
                            key: convert::read_key(last.get_key()),
                        }
                    },
                    title: convert::text(info.get_title().map_err(rpc)?).unwrap_or_default(),
                    place: PromptPlace { row: info.get_row(), col: info.get_col(), line: info.get_line() },
                    waiting: info.get_waiting().then_some((question, info.get_secret())),
                    alt: info.get_alt(),
                });
            }
            Ok(out)
        })
    }

    /// Shell `id` з новим приймачем подій (повернення після обриву, SL-14.1).
    pub fn get(&self, id: u64) -> crate::Reply<VfsResult<(ShellHandle, mpsc::UnboundedReceiver<ShellEvent>)>> {
        let (events, received) = mpsc::unbounded();
        self.get_into(id, events).map(move |found| Ok((found?, received)))
    }

    /// Shell `id` з приймачем, що пише в наявний канал (дзеркало, PT-3.18).
    pub(crate) fn get_into(&self, id: u64, events: mpsc::UnboundedSender<ShellEvent>) -> crate::Reply<VfsResult<ShellHandle>> {
        let mut request = self.client.get_request();
        request.get().set_id(id);
        request.get().set_sink(capnp_rpc::new_client(ShellSinkImpl(events)));
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            let client = crate::host::take(reply.get().and_then(|r| r.get_result()), |found| found.get_shell())?;
            Ok(ShellHandle::new(client))
        })
    }
}

/// Читач відповіді виклику Shell без відповіді для людини (SC-8.3).
fn fire<A: 'static>() -> impl FnOnce(capnp::Result<A>) + 'static {
    crate::host::fire("shell")
}

fn read_prompt(state: wire::prompt_state::Reader<'_>) -> capnp::Result<PromptState> {
    Ok(PromptState { place: PromptPlace { row: state.get_row(), col: state.get_col(), line: state.get_line() }, cwd: crate::run::os_path(state.get_cwd()?), seq: state.get_seq() })
}

/// Відмова мосту з помилки виклику — за видом (CE-1.1).
fn refused(err: capnp::Error) -> Refused {
    crate::CallError::from(err).into()
}

impl ShellHandle {
    /// Команда з Prompt (SL-4.2); `service` — службова (SL-4.3). Стає в чергу
    /// мосту; відповідь — у кінці ходу (PT-3.2).
    pub fn command(&self, line: &str, service: bool) -> crate::Reply<CommandOutcome> {
        self.command_keyed(crate::next_key(), line, service)
    }

    /// Команда з ключем запиту `key` (PT-2.13): повтор ключа рядка вдруге не
    /// виконує.
    pub fn command_keyed(&self, key: crate::RequestKey, line: &str, service: bool) -> crate::Reply<CommandOutcome> {
        let mut request = self.client.command_request();
        request.get().set_line(line);
        request.get().set_service(service);
        convert::write_key(request.get().init_key(), key);
        request.long(|reply| {
            let read = || {
                let reply = reply?;
                let reply = reply.get()?.get_reply()?;
                Ok::<_, capnp::Error>(match reply.which()? {
                    wire::shell_command_reply::Started(number) => CommandOutcome::Started(number),
                    wire::shell_command_reply::NotRun(not_run) => {
                        let not_run = not_run?;
                        CommandOutcome::NotRun { prompt: read_prompt(not_run.get_prompt()?)?, from: not_run.get_from(), to: not_run.get_to() }
                    }
                    wire::shell_command_reply::Refused(refusal) => CommandOutcome::Refused(refusal?.into()),
                })
            };
            read().unwrap_or_else(|err| CommandOutcome::Refused(refused(err)))
        })
    }

    /// Прихований `cd` (SL-4.5) у каталог панелі `dir` (PT-3.24): може йти
    /// конвеєром за `Panel.open`, ще до його відповіді; відповідь — на
    /// справжньому запрошенні після `cd` (PT-3.7).
    pub fn hide(&self, dir: &crate::Dir) -> crate::Reply<HideOutcome> {
        let mut request = self.client.hide_request();
        request.get().set_dir(dir.client());
        request.long(|reply| {
            let read = || {
                let reply = reply?;
                let reply = reply.get()?.get_reply()?;
                Ok::<_, capnp::Error>(match reply.which()? {
                    wire::hide_reply::Done(done) => {
                        let done = done?;
                        HideOutcome::Done { entered: done.get_entered(), prompt: read_prompt(done.get_prompt()?)? }
                    }
                    wire::hide_reply::Refused(refusal) => HideOutcome::Refused(refusal?.into()),
                })
            };
            read().unwrap_or_else(|err| HideOutcome::Refused(refused(err)))
        })
    }

    /// Запит мосту виду `kind` (SL-4.4): вміст відповіді чи причина відмови
    /// (PT-3.8).
    pub fn request(&self, kind: &str, args: &[&str]) -> crate::Reply<Result<Vec<u8>, Refused>> {
        let mut request = self.client.request_request();
        request.get().set_kind(kind);
        let mut list = request.get().init_args(args.len() as u32);
        for (index, arg) in args.iter().enumerate() {
            list.set(index as u32, arg);
        }
        request.long(move |reply| {
            let reply = reply.map_err(refused)?;
            let reply = reply.get().and_then(|r| r.get_reply()).map_err(refused)?;
            match reply.which().map_err(|err| refused(err.into()))? {
                wire::bridge_reply::Reply(data) => data.map(<[u8]>::to_vec).map_err(refused),
                wire::bridge_reply::Refused(refusal) => Err(refusal.map_err(|err| refused(err.into()))?.into()),
            }
        })
    }

    /// Доповнення рядка мостом (SL-4.4); кинуте майбутнє скасовує запит, і
    /// Opsbox убиває підоболонку.
    pub fn complete(&self, line: &str, cursor: usize, dir: &Path) -> crate::Reply<Result<Completion, Refused>> {
        let asked = self.request("complete", &[line, &cursor.to_string(), &dir.to_string_lossy()]);
        asked.map(|asked| asked.map(|answer| Completion::parse(&answer)))
    }

    /// Значення змінної Shell; `Ok(None)` — нема такої.
    pub fn var(&self, name: &str) -> crate::Reply<Result<Option<String>, Refused>> {
        let asked = self.request("var", &[name]);
        asked.map(|asked| asked.map(|answer| answer.strip_prefix(b"+").map(|value| String::from_utf8_lossy(value).into_owned())))
    }

    /// Розкриття аргументу `cd` (`~`, `$VAR`).
    pub fn expand(&self, word: &str) -> crate::Reply<Result<String, Refused>> {
        let asked = self.request("expand", &[word]);
        asked.map(|asked| asked.map(|answer| String::from_utf8_lossy(&answer).into_owned()))
    }

    /// Чи рядок повний (SL-5.6).
    pub fn parse(&self, line: &str) -> crate::Reply<Result<bool, Refused>> {
        let asked = self.request("parse", &[line]);
        asked.map(|asked| asked.map(|answer| answer.first() != Some(&b'-')))
    }

    /// Ctl-d на порожньому Prompt (SL-5.9).
    pub fn eof(&self) -> crate::Reply<()> {
        self.input.eof_request().ask(fire())
    }

    pub fn input(&self, data: &[u8]) -> crate::Reply<()> {
        crate::run::write_input(&self.input, data, "shell")
    }

    /// Сигнал поза потоком вводу (PT-2.39).
    pub fn signal(&self, signal: Signal) -> crate::Reply<()> {
        let mut request = self.client.signal_request();
        request.get().set_sig(signal.wire());
        request.ask(fire())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> crate::Reply<()> {
        let mut request = self.client.resize_request();
        request.get().set_cols(cols);
        request.get().set_rows(rows);
        request.ask(fire())
    }

    /// Полотно screen Shell (SC-2.2): кадри — у повернутий канал.
    pub fn attach(&self, palette: Option<&Palette>) -> (Frames, crate::Reply<()>) {
        let (sender, frames) = mpsc::unbounded();
        (frames, self.attach_into(sender, palette))
    }

    pub(crate) fn attach_into(&self, sender: mpsc::UnboundedSender<(crate::frame::Frame, oneshot::Sender<()>)>, palette: Option<&Palette>) -> crate::Reply<()> {
        let mut request = self.client.attach_request();
        request.get().set_sink(capnp_rpc::new_client(crate::frame::ScreenSinkImpl(sender)));
        if let Some(palette) = palette {
            crate::run::write_palette(request.get().init_palette(), palette);
        }
        request.ask(fire())
    }

    /// Логічні рядки емулятора з SGR, як `Run.lines` (`DocLines`).
    pub fn lines(&self, from: u64, count: u32) -> crate::Reply<VfsResult<crate::run::DocLines>> {
        let mut request = self.client.lines_request();
        request.get().set_from(from);
        request.get().set_count(count);
        request.ask(move |reply| {
            let reply = reply.map_err(rpc)?;
            let reply = reply.get().map_err(rpc)?;
            let lines = reply.get_lines().map_err(rpc)?.iter().map(|l| l.map(<[u8]>::to_vec)).collect::<capnp::Result<Vec<_>>>().map_err(rpc)?;
            Ok(crate::run::DocLines::new(from, lines, reply.get_first(), reply.get_end()))
        })
    }

    /// Закрити (SL-12.5): `true` — зайнятий, без `force` не закрито.
    pub fn close(&self, force: bool) -> crate::Reply<Result<bool, Refused>> {
        let mut request = self.client.close_request();
        request.get().set_force(force);
        request.ask(move |reply| {
            let reply = reply.map_err(refused)?;
            reply.get().map(|r| r.get_busy()).map_err(refused)
        })
    }
}

struct ShellSinkImpl(mpsc::UnboundedSender<ShellEvent>);

impl shell_sink::Server for ShellSinkImpl {
    async fn prompt(self: capnp::capability::Rc<Self>, params: shell_sink::PromptParams, _: shell_sink::PromptResults) -> Result<(), capnp::Error> {
        let state = read_prompt(params.get()?.get_state()?)?;
        self.0.deliver(ShellEvent::Prompt { place: state.place, cwd: state.cwd, seq: state.seq });
        Ok(())
    }

    async fn place(self: capnp::capability::Rc<Self>, params: shell_sink::PlaceParams, _: shell_sink::PlaceResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.0.deliver(ShellEvent::Place { place: PromptPlace { row: params.get_row(), col: params.get_col(), line: params.get_line() }, seq: params.get_seq() });
        Ok(())
    }

    async fn started(self: capnp::capability::Rc<Self>, params: shell_sink::StartedParams, _: shell_sink::StartedResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let text = params.get_text()?.to_string().unwrap_or_default();
        self.0.deliver(ShellEvent::Started { number: params.get_command(), line: params.get_line(), seq: params.get_seq(), text });
        Ok(())
    }

    async fn finished(self: capnp::capability::Rc<Self>, params: shell_sink::FinishedParams, _: shell_sink::FinishedResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.0.deliver(ShellEvent::Finished { number: params.get_command(), code: params.get_code(), from: params.get_from(), to: params.get_to(), seq: params.get_seq() });
        Ok(())
    }

    async fn failed(self: capnp::capability::Rc<Self>, params: shell_sink::FailedParams, _: shell_sink::FailedResults) -> Result<(), capnp::Error> {
        let failure = match params.get()?.get_reason()?.which()? {
            wire::shell_failure::NoPrompt(_) => ShellFailure::NoPrompt,
            wire::shell_failure::ExitedEarly(code) => ShellFailure::ExitedEarly(code),
        };
        self.0.deliver(ShellEvent::Failed(failure));
        Ok(())
    }

    async fn typeahead(self: capnp::capability::Rc<Self>, params: shell_sink::TypeaheadParams, _: shell_sink::TypeaheadResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let bytes = params.get_bytes()?.to_vec();
        let typed = (params.get_typed() as usize).min(bytes.len());
        self.0.deliver(ShellEvent::Typeahead { bytes, typed });
        Ok(())
    }

    async fn waiting(self: capnp::capability::Rc<Self>, params: shell_sink::WaitingParams, _: shell_sink::WaitingResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.0.deliver(ShellEvent::Waiting { question: convert::text(params.get_question()?)?, secret: params.get_secret() });
        Ok(())
    }

    async fn answered(self: capnp::capability::Rc<Self>, _: shell_sink::AnsweredParams, _: shell_sink::AnsweredResults) -> Result<(), capnp::Error> {
        self.0.deliver(ShellEvent::Answered);
        Ok(())
    }

    async fn screen(self: capnp::capability::Rc<Self>, params: shell_sink::ScreenParams, _: shell_sink::ScreenResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        self.0.deliver(ShellEvent::Screen { alt: params.get_alt(), seq: params.get_seq() });
        Ok(())
    }

    async fn title(self: capnp::capability::Rc<Self>, params: shell_sink::TitleParams, _: shell_sink::TitleResults) -> Result<(), capnp::Error> {
        self.0.deliver(ShellEvent::Title(convert::text(params.get()?.get_text()?)?));
        Ok(())
    }

    async fn warning(self: capnp::capability::Rc<Self>, params: shell_sink::WarningParams, _: shell_sink::WarningResults) -> Result<(), capnp::Error> {
        self.0.deliver(ShellEvent::Warning(convert::text(params.get()?.get_text()?)?));
        Ok(())
    }

    async fn exited(self: capnp::capability::Rc<Self>, params: shell_sink::ExitedParams, _: shell_sink::ExitedResults) -> Result<(), capnp::Error> {
        self.0.deliver(ShellEvent::Exited(params.get()?.get_code()));
        Ok(())
    }
}

/// Дія вікна над Shell, що чекає підключення (TS-13.2).
enum Queued {
    Input(Vec<u8>),
    Eof,
    Signal(Signal),
}

/// Дзеркало Shell у сесії (PT-3.18) за моделлю `RunMirror` (EN-8): номер,
/// поточний об'єкт протоколу й канал подій, що переживає з'єднання. Сесія
/// тримає його в реєстрі й на новому з'єднанні підключає саме (`Shells.get` з
/// тим самим каналом і полотно); `Drop` лише від'єднує. Ввід, сигнали й
/// розмір у стані «підключаюсь» стоять у черзі, без з'єднання — губляться.
#[derive(Clone)]
pub struct ShellMirror(std::rc::Rc<ShellMirrorInner>);

pub(crate) struct ShellMirrorInner {
    id: u64,
    handle: std::cell::RefCell<ShellHandle>,
    events: mpsc::UnboundedSender<ShellEvent>,
    link: std::cell::Cell<crate::run::Link>,
    queue: std::cell::RefCell<Vec<Queued>>,
    /// У `Gone` цього проміжку щось загубилось: черга `Connecting` того ж
    /// проміжку теж скидається (як у Run).
    lost_in_gap: std::cell::Cell<bool>,
    size: std::cell::Cell<Option<(u16, u16)>>,
    /// Запит розміру в дорозі (SH-10.5, R-177), як у Run.
    resizing: std::cell::Cell<bool>,
    canvas: std::cell::RefCell<Option<crate::run::Canvas>>,
    /// Ті, хто чекає підключення (`lines`).
    waiters: std::cell::RefCell<Vec<oneshot::Sender<()>>>,
    /// Команди з ключем, чий виклик обірвався (PT-3.19): ключ і той, хто
    /// чекає відповіді; звірка списком на поверненні їх розв'язує.
    pending: std::cell::RefCell<Vec<(crate::RequestKey, oneshot::Sender<CommandOutcome>)>>,
    spawner: crate::session::Spawner,
}

impl ShellMirror {
    pub(crate) fn new(id: u64, handle: ShellHandle, events: mpsc::UnboundedSender<ShellEvent>, spawner: crate::session::Spawner) -> Self {
        Self(std::rc::Rc::new(ShellMirrorInner {
            id,
            handle: std::cell::RefCell::new(handle),
            events,
            link: std::cell::Cell::new(crate::run::Link::Live),
            queue: Default::default(),
            lost_in_gap: std::cell::Cell::new(false),
            size: std::cell::Cell::new(None),
            resizing: std::cell::Cell::new(false),
            canvas: Default::default(),
            waiters: Default::default(),
            pending: Default::default(),
            spawner,
        }))
    }

    pub(crate) fn downgrade(&self) -> std::rc::Weak<ShellMirrorInner> {
        std::rc::Rc::downgrade(&self.0)
    }

    pub(crate) fn upgrade(weak: &std::rc::Weak<ShellMirrorInner>) -> Option<Self> {
        weak.upgrade().map(Self)
    }

    pub fn id(&self) -> u64 {
        self.0.id
    }

    fn handle(&self) -> ShellHandle {
        self.0.handle.borrow().clone()
    }

    fn live_now(&self) -> bool {
        self.0.link.get() == crate::run::Link::Live
    }

    /// Обрив: дії вікна губляться до повернення.
    pub(crate) fn lost(&self) {
        self.0.link.set(crate::run::Link::Gone);
    }

    /// Повернення почалось: ввід, сигнали й розмір — у черзі.
    pub(crate) fn connecting(&self) {
        self.0.link.set(crate::run::Link::Connecting);
    }

    /// Той самий Shell на новому з'єднанні спроби `attempt` (PT-2.17, крок
    /// 3): `Shells.get` з тим самим каналом; знімок Opsbox — у той самий
    /// канал. Shell'а вже нема — `Ended` з причиною.
    pub(crate) fn rebind(&self, session: &crate::Session, attempt: u64) -> crate::Reply<()> {
        let this = self.clone();
        let session = session.clone();
        let found = session.link_host().shells().get_into(self.0.id, self.0.events.clone());
        found.map(move |found| match found {
            Ok(handle) if session.still(attempt) => this.live(handle),
            Ok(_) => {}
            Err(mc_vfs::VfsError::NotFound) => this.ended(ENDED_DISCONNECTED),
            // Збій зв'язку — наступне з'єднання спробує знову (CE-1.2).
            Err(mc_vfs::VfsError::Lost(_)) => {}
            Err(err) => log::warn!("shell {}: {err}", this.0.id),
        })
    }

    /// Shell скінчився без вікна (PT-2.17, PT-2.21): подія з причиною, а
    /// команди, що чекали звірки, — не дійшли.
    pub(crate) fn ended(&self, reason: &str) {
        self.settle(None);
        self.0.events.deliver(ShellEvent::Ended(reason.to_string()));
    }

    /// Звірка команд, що чекають (PT-3.19): свій ключ в останній команді
    /// Shell — команда пішла з тим номером; ні — не дійшла.
    pub(crate) fn settle(&self, info: Option<&ShellInfo>) {
        for (key, reply) in self.0.pending.borrow_mut().drain(..) {
            let outcome = match info {
                Some(info) if info.last.key == key && info.last.number > 0 => CommandOutcome::Started(info.last.number),
                _ => CommandOutcome::Refused(Refused::Lost(COMMAND_NOT_REACHED.into())),
            };
            let _ = reply.send(outcome);
        }
    }

    /// Новий handle: з цієї миті — напряму; розмір, полотно й черга того
    /// самого проміжку — слідом, якщо в ньому нічого не загубилось.
    fn live(&self, handle: ShellHandle) {
        *self.0.handle.borrow_mut() = handle;
        let queue = std::mem::take(&mut *self.0.queue.borrow_mut());
        let lost = self.0.lost_in_gap.replace(false);
        self.0.link.set(crate::run::Link::Live);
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
        self.0.spawner.spawn(Box::pin(async move {
            futures::future::join_all(sent).await;
        }));
    }

    fn direct(handle: &ShellHandle, queued: Queued) -> crate::Reply<()> {
        match queued {
            Queued::Input(data) => handle.input(&data),
            Queued::Eof => handle.eof(),
            Queued::Signal(signal) => handle.signal(signal),
        }
    }

    /// Дія вікна: напряму, у черзі чи загублена — за станом з'єднання. Запит
    /// іде у виклику, відповідь тримає сесія (bigjob call-order CO-2.1).
    fn send(&self, queued: Queued) {
        match self.0.link.get() {
            crate::run::Link::Live => self.0.spawner.spawn(Box::pin(Self::direct(&self.handle(), queued))),
            crate::run::Link::Connecting => self.0.queue.borrow_mut().push(queued),
            crate::run::Link::Gone => self.0.lost_in_gap.set(true),
        }
    }

    pub fn input(&self, data: &[u8]) {
        self.send(Queued::Input(data.to_vec()));
    }

    /// Ctl-d на порожньому Prompt (SL-5.9).
    pub fn eof(&self) {
        self.send(Queued::Eof);
    }

    /// Сигнал поза потоком вводу (PT-2.39).
    pub fn signal(&self, signal: Signal) {
        self.send(Queued::Signal(signal));
    }

    /// Розмір: дзеркало пам'ятає останній і шле його й після підключення.
    /// Шторм змін згортається до останньої, як у Run (SH-10.5, R-177): перший
    /// запит іде у виклику, наступний — після відповіді на попередній.
    pub fn resize(&self, cols: u16, rows: u16) {
        self.0.size.set(Some((cols, rows)));
        if !self.live_now() || self.0.resizing.replace(true) {
            return;
        }
        let first = self.handle().resize(cols, rows);
        let mirror = self.clone();
        self.0.spawner.spawn(Box::pin(async move {
            first.await;
            let mut sent = (cols, rows);
            loop {
                match mirror.0.size.get() {
                    Some(size) if size != sent && mirror.live_now() => sent = size,
                    _ => break,
                }
                mirror.handle().resize(sent.0, sent.1).await;
            }
            mirror.0.resizing.set(false);
        }));
    }

    /// Полотно screen Shell (SC-2.2): постійний канал кадрів — він переживає
    /// з'єднання, і на новому дзеркало підключає полотно в нього само.
    pub fn canvas(&self, palette: Option<&crate::run::Palette>) -> Frames {
        let (frames, received) = mpsc::unbounded();
        if self.live_now() {
            self.0.spawner.spawn(Box::pin(self.handle().attach_into(frames.clone(), palette)));
        }
        *self.0.canvas.borrow_mut() = Some(crate::run::Canvas { frames, palette: palette.cloned() });
        received
    }

    /// Рядки емулятора: під час повернення чекають підключення.
    /// Живе — запит іде у виклику; підключається — після підключення.
    pub fn lines(&self, from: u64, count: u32) -> futures::future::LocalBoxFuture<'static, VfsResult<crate::run::DocLines>> {
        match self.0.link.get() {
            crate::run::Link::Live => Box::pin(self.handle().lines(from, count)),
            crate::run::Link::Connecting => {
                let (tx, rx) = oneshot::channel();
                self.0.waiters.borrow_mut().push(tx);
                let this = self.clone();
                Box::pin(async move {
                    rx.await.map_err(|_| mc_vfs::VfsError::Lost(NOT_CONNECTED.into()))?;
                    this.handle().lines(from, count).await
                })
            }
            crate::run::Link::Gone => Box::pin(std::future::ready(Err(mc_vfs::VfsError::Lost(NOT_CONNECTED.into())))),
        }
    }

    /// Команда з Prompt з новим ключем запиту (PT-2.13, PT-3.19). Обрив
    /// посеред виклику — команда, що чекає: на поверненні звірка списком
    /// каже, чи вона пішла; без з'єднання — не дійшла одразу.
    pub fn command(&self, line: &str, service: bool) -> crate::Reply<CommandOutcome> {
        if !self.live_now() {
            return crate::Reply::ready(CommandOutcome::Refused(Refused::Lost(COMMAND_NOT_REACHED.into())));
        }
        let key = crate::next_key();
        let sent = self.handle().command_keyed(key, line, service);
        let this = self.clone();
        sent.then(move |sent| async move {
            match sent {
                CommandOutcome::Refused(Refused::Lost(_)) => {
                    let (reply, outcome) = oneshot::channel();
                    this.0.pending.borrow_mut().push((key, reply));
                    outcome.await.unwrap_or(CommandOutcome::Refused(Refused::Lost(COMMAND_NOT_REACHED.into())))
                }
                outcome => outcome,
            }
        })
    }

    /// Прихований `cd` (SL-4.5, PT-3.7, PT-3.24).
    pub fn hide(&self, dir: &crate::Dir) -> crate::Reply<HideOutcome> {
        if !self.live_now() {
            return crate::Reply::ready(HideOutcome::Refused(Refused::Lost(NOT_CONNECTED.into())));
        }
        self.handle().hide(dir)
    }

    /// Запит мосту з відмовою без з'єднання.
    fn bridge<T: 'static>(&self, asked: impl FnOnce(&ShellHandle) -> crate::Reply<Result<T, Refused>>) -> crate::Reply<Result<T, Refused>> {
        if !self.live_now() {
            return crate::Reply::ready(Err(Refused::Lost(NOT_CONNECTED.into())));
        }
        asked(&self.handle())
    }

    /// Доповнення рядка мостом (SL-4.4); кинуте майбутнє скасовує запит.
    pub fn complete(&self, line: &str, cursor: usize, dir: &Path) -> crate::Reply<Result<Completion, Refused>> {
        self.bridge(|handle| handle.complete(line, cursor, dir))
    }

    pub fn var(&self, name: &str) -> crate::Reply<Result<Option<String>, Refused>> {
        self.bridge(|handle| handle.var(name))
    }

    pub fn expand(&self, word: &str) -> crate::Reply<Result<String, Refused>> {
        self.bridge(|handle| handle.expand(word))
    }

    /// Чи рядок повний (SL-5.6).
    pub fn parse(&self, line: &str) -> crate::Reply<Result<bool, Refused>> {
        self.bridge(|handle| handle.parse(line))
    }

    /// Закрити (SL-12.5): `true` — зайнятий, без `force` не закрито. Без
    /// з'єднання — відмова «не дійшло», а не «закрито» (CE-1.4).
    pub fn close(&self, force: bool) -> crate::Reply<Result<bool, Refused>> {
        if !self.live_now() {
            return crate::Reply::ready(Err(Refused::Lost(NOT_CONNECTED.into())));
        }
        self.handle().close(force)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broken_handle() -> ShellHandle {
        let cap = capnp_rpc::new_broken_cap(capnp::Error::disconnected("gone".into()));
        ShellHandle::new(capnp::capability::FromClientHook::new(cap.hook))
    }

    /// PT-10.3: дзеркало Shell поводиться, як дзеркало Run (TS-13.2): ввід у
    /// «нема з'єднання» губиться і скидає чергу того ж проміжку; у
    /// «підключаюсь» — у черзі й іде на підключенні; розмір пам'ятається;
    /// команда без з'єднання — одразу «не дійшла».
    #[test]
    fn дзеркало_shell_як_run() {
        let (events, _) = mpsc::unbounded();
        let mirror = ShellMirror::new(1, broken_handle(), events, crate::Session::new().spawner());
        mirror.lost();
        mirror.input(b"ec");
        mirror.connecting();
        mirror.input(b"ho\n");
        mirror.signal(Signal::Interrupt);
        assert_eq!(mirror.0.queue.borrow().len(), 2, "у черзі повернення");
        mirror.live(broken_handle());
        assert!(mirror.0.queue.borrow().is_empty() && !mirror.0.lost_in_gap.get(), "черга скинута разом із втратою");

        mirror.connecting();
        mirror.input(b"ls\n");
        mirror.eof();
        mirror.resize(80, 24);
        assert_eq!(mirror.0.size.get(), Some((80, 24)), "розмір пам'ятається");
        let outcome = futures::executor::block_on(mirror.command("ls", false));
        assert!(matches!(outcome, CommandOutcome::Refused(Refused::Lost(_))), "без з'єднання команда не дійшла: {outcome:?}");
        mirror.live(broken_handle());
        assert!(mirror.0.queue.borrow().is_empty(), "черга пішла");
        assert_eq!(mirror.0.link.get(), crate::run::Link::Live);
    }

    /// CE-1.2, CE-1.4: відмова Opsbox на живому з'єднанні — не обрив:
    /// команда не стає запуском, що чекає, а відмовляє з причиною; закриття без
    /// з'єднання — «не дійшло», а не «закрито».
    #[test]
    fn відмова_opsbox_не_обрив() {
        let cap = capnp_rpc::new_broken_cap(capnp::Error::from_kind(capnp::ErrorKind::Failed));
        let refusing = ShellHandle::new(capnp::capability::FromClientHook::new(cap.hook));
        let (events, _) = mpsc::unbounded();
        let mirror = ShellMirror::new(1, refusing, events, crate::Session::new().spawner());
        mirror.live(mirror.handle());
        let outcome = futures::executor::block_on(mirror.command("ls", false));
        assert!(matches!(outcome, CommandOutcome::Refused(Refused::Failed(_))), "{outcome:?}");
        assert!(mirror.0.pending.borrow().is_empty(), "відмова не чекає звірки");
        assert!(matches!(futures::executor::block_on(mirror.close(false)), Err(Refused::Failed(_))));
        mirror.lost();
        assert!(matches!(futures::executor::block_on(mirror.close(false)), Err(Refused::Lost(_))));
    }

    /// PT-3.19: команда, що чекає звірки, — свій ключ в останній команді
    /// Shell: пішла з тим номером; чужий ключ чи Shell'а нема — не дійшла.
    #[test]
    fn команда_що_чекає_звіряється_списком() {
        let (events, mut received) = mpsc::unbounded();
        let mirror = ShellMirror::new(1, broken_handle(), events, crate::Session::new().spawner());
        let key = crate::next_key();
        let (reply, first) = oneshot::channel();
        mirror.0.pending.borrow_mut().push((key, reply));
        let (reply, second) = oneshot::channel();
        mirror.0.pending.borrow_mut().push((crate::next_key(), reply));
        let info = ShellInfo {
            id: 1,
            key: crate::RequestKey::default(),
            dir: PathBuf::new(),
            state: ShellState::Busy,
            last: LastCommand { number: 7, line: "make".into(), finished: None, from: 0, key },
            title: String::new(),
            place: PromptPlace::default(),
            waiting: None,
            alt: false,
        };
        mirror.settle(Some(&info));
        assert_eq!(futures::executor::block_on(first).unwrap(), CommandOutcome::Started(7));
        assert!(matches!(futures::executor::block_on(second).unwrap(), CommandOutcome::Refused(Refused::Lost(_))));
        let (reply, third) = oneshot::channel();
        mirror.0.pending.borrow_mut().push((key, reply));
        mirror.ended(ENDED_DISCONNECTED);
        assert!(matches!(futures::executor::block_on(third).unwrap(), CommandOutcome::Refused(Refused::Lost(_))));
        assert!(matches!(received.try_recv(), Ok(ShellEvent::Ended(_))));
    }
}
