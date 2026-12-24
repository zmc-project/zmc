//! Табір очима клієнта (SPEC §38.3): рукостискання, узяти
//! сесію, список сесій, закрити сесію, розпаковані валізи; питання `ssh`
//! табору — людині. Cap'n Proto назовні не видно.

use crate::asked::Ask as _;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::PathBuf;

use mc_proto::convert;
use mc_proto::opsbox_capnp::{asker, opsbox, refusal};
use mc_vfs::VfsError;
use mc_vfs::ssh::{Question, Questions};

use crate::socket::{self, Knock};
use crate::{Connection, Host, call_error};

/// Питання `ssh` табору (P-5.4) — людині через той самий канал, що й питання
/// `ssh` самого Pult.
struct AskerServer(Questions);

impl asker::Server for AskerServer {
    async fn ask(self: capnp::capability::Rc<Self>, params: asker::AskParams, mut results: asker::AskResults) -> Result<(), capnp::Error> {
        let params = params.get()?;
        let (reply, answer) = futures::channel::oneshot::channel();
        // Каналу нема — вікна нема: відмова, як і без відповіді.
        let _ = self.0.unbounded_send(Question { prompt: convert::text(params.get_prompt()?)?, confirm: params.get_confirm(), reply });
        match answer.await {
            Ok(Some(answer)) => results.get().set_answer(answer.as_str()),
            Ok(None) | Err(_) => results.get().set_refused(true),
        }
        Ok(())
    }
}

pub(crate) fn asker_client(questions: Questions) -> asker::Client {
    capnp_rpc::new_client(AskerServer(questions))
}

/// Відомості про хост табору з рукостискання.
#[derive(Clone, Debug, Default)]
pub struct HostInfo {
    pub user: String,
    pub hostname: String,
    pub home: PathBuf,
    /// Домівка з розкритими симлінками; порожній — не вдалося.
    pub home_real: PathBuf,
    pub uid: u32,
    pub euid: u32,
    pub groups: Vec<u32>,
    pub users: Vec<(u32, String)>,
    pub group_names: Vec<(u32, String)>,
    pub env: Vec<(String, String)>,
    /// Ключ машини (`/etc/machine-id`); порожній — нема (EN-7.1).
    pub machine_id: String,
}

/// Як узяти сесію (SC-3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Take {
    New,
    /// Своя сесія після обриву (P-5.8).
    Resume(u64),
    /// Підхоплення сесії (S-5); `take` — відібрати в іншого вікна.
    Pickup { id: u64, take: bool },
}

impl Take {
    /// Номер сесії, у потік якої має прийти з'єднання.
    pub fn route(self) -> Option<u64> {
        match self {
            Take::New => None,
            Take::Resume(id) | Take::Pickup { id, .. } => Some(id),
        }
    }
}

/// Як сесію взято.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeKind {
    Opened,
    Resumed,
    PickedUp,
    /// Своя сесія, яку Opsbox підняв з диска після перезапуску (bigjob
    /// screen-cache EK-5.6): процесів сесії вже нема.
    Restored,
}

/// Взята сесія.
pub struct Taken {
    pub host: Host,
    pub id: u64,
    pub kind: TakeKind,
    /// Точка повернення підхопленої сесії (S-2.3); порожня — нема.
    pub return_point: String,
}

/// Чому сесію не взято (SC-3.1).
#[derive(Clone, Debug)]
pub enum TakeError {
    /// Сесію тримає інше вікно на машині `machine`.
    Busy { machine: String },
    /// Сесію відібрало інше вікно (S-5.3).
    Taken,
    /// Сесії вже нема: її закрив процес Opsbox, з причиною (PT-5.4).
    Ended(SessionEnd),
    /// Номера сесії процес не знає: Opsbox перезапускався (P-4.8).
    NoSession,
    /// Opsbox іншої версії (DR-201); `host` — його збірка.
    Version { host: String },
    /// Зв'язок чи Opsbox не відповів.
    Connect(VfsError),
}

impl std::fmt::Display for TakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TakeError::Busy { machine } => write!(f, "The session is open in another window ({machine})"),
            TakeError::Taken => f.write_str("The session was taken over by another window"),
            TakeError::Ended(why) => f.write_str(why.text()),
            TakeError::NoSession => f.write_str("The session is lost: the host process has ended"),
            TakeError::Version { .. } => f.write_str(VERSION_MESSAGE),
            TakeError::Connect(err) => write!(f, "{err}"),
        }
    }
}

/// Чому сесію закрив процес Opsbox (PT-5.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEnd {
    /// Простій без вікна (EK-5.8): незбережене викинуто.
    Idle,
    /// Закрито зі списку сесій (F8 у будь-якому вікні).
    ClosedFromList,
    /// Закрило своє вікно.
    ClosedByWindow,
}

impl SessionEnd {
    /// Що сказати людині.
    pub fn text(&self) -> &'static str {
        match self {
            SessionEnd::Idle => "The session was closed after a day without a window; unsaved changes were discarded.",
            SessionEnd::ClosedFromList => "The session was closed from the session list.",
            SessionEnd::ClosedByWindow => "The session was closed by its window.",
        }
    }
}

/// Що вийшло з закриття сесії (PT-5.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionClosed {
    /// Закрито.
    Closed,
    /// Сесії вже нема: повтор закриття — не помилка.
    Gone,
    /// Сесію тримає вікно на машині `machine` (TS-10.2).
    Held { machine: String },
}

/// Що вийшло з закриття своєї сесії на `Session` (PT-5.14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionClose {
    /// Закрито.
    Closed,
    /// Для цього з'єднання сесії вже нема: її закрито чи підхопило інше
    /// вікно.
    Gone,
}

/// Opsbox іншої версії (DR-201).
pub const VERSION_MESSAGE: &str = "The host process is from another ZMC version; close all ZMC windows of this host to restart it";

/// Сесія табору в списку (S-2.1).
#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub id: u64,
    /// UUID валізи; порожній — без валізи.
    pub valise: String,
    pub name: String,
    pub machine: String,
    /// Сесію тримає вікно.
    pub held: bool,
    /// Сесія цього з'єднання.
    pub current: bool,
    /// Відколи без вікна (секунди Unix); 0 — вікно є.
    pub detached_at: i64,
    /// Скільки секунд до закриття за простоєм; -1 — не закриється.
    pub idle_left: i64,
    pub runs: u32,
    pub busy_runs: u32,
    pub operations: u32,
    pub unsaved: u32,
    /// Пункти списку сесії (bigjob screen-cache EK-7.4).
    pub files: u32,
    /// Змінені буфери, що пропадуть із закриттям сесії (EK-7.5).
    pub lost: u32,
}

/// Табір на з'єднанні після рукостискання.
pub struct CampLink {
    connection: Connection,
    info: HostInfo,
    build: String,
}

impl CampLink {
    /// Рукостискання (P-5.5, DR-201): Opsbox іншої збірки — відмова
    /// `Version`. RPC з'єднання має вже крутитися.
    pub fn hello(connection: Connection, machine: &str) -> crate::Reply<Result<CampLink, TakeError>> {
        Self::hello_as(connection, machine, mc_proto::BUILD)
    }

    /// Рукостискання, що називає Opsbox збірку `build`, — для тестів
    /// відмови `Version` з боку Opsbox. Відповідь звіряється з власною
    /// збіркою, `mc_proto::BUILD`.
    #[doc(hidden)]
    pub fn hello_as(connection: Connection, machine: &str, build: &str) -> crate::Reply<Result<CampLink, TakeError>> {
        let mut hello = connection.opsbox.hello_request();
        hello.get().set_build(build);
        hello.get().set_machine(machine);
        hello.long(move |reply| {
            let reply = reply.map_err(|err| TakeError::Connect(call_error(err)))?;
            let reply = reply.get().map_err(|err| TakeError::Connect(call_error(err)))?;
            let build = reply.get_build().ok().and_then(|b| b.to_str().ok()).unwrap_or_default().to_string();
            if build != mc_proto::BUILD {
                return Err(TakeError::Version { host: build });
            }
            let info = reply.get_host().and_then(read_host_info).map_err(|err| TakeError::Connect(call_error(err)))?;
            Ok(CampLink { connection, info, build })
        })
    }

    pub fn info(&self) -> &HostInfo {
        &self.info
    }

    /// Збірка Opsbox табору.
    pub fn build(&self) -> &str {
        &self.build
    }

    /// Узяти сесію (SC-3.1): `window` — номер вікна (S-5.3).
    pub fn take(&self, how: Take, window: u64) -> crate::Reply<Result<Taken, TakeError>> {
        let mut request = self.connection.opsbox.take_session_request();
        {
            let mut params = request.get();
            params.set_window(window);
            let mut out = params.init_how();
            match how {
                Take::New => {
                    out.init_new();
                }
                Take::Resume(id) => out.set_resume(id),
                Take::Pickup { id, take } => {
                    let mut pickup = out.init_pickup();
                    pickup.set_id(id);
                    pickup.set_take(take);
                }
            }
        }
        request.long(|reply| {
            let reply = reply.map_err(|err| TakeError::Connect(call_error(err)))?;
            read_taken(reply.get().map_err(|err| TakeError::Connect(call_error(err)))?)
        })
    }

    /// Сесії табору (S-2.1).
    pub fn sessions(&self) -> crate::Reply<Result<Vec<SessionInfo>, VfsError>> {
        self.connection.opsbox.sessions_request().ask(|reply| {
            let reply = reply.map_err(call_error)?;
            let list = reply.get().and_then(|r| r.get_sessions()).map_err(call_error)?;
            // Зіпсоване поле — помилка відповіді, а не порожній рядок (B-122).
            let text = |t: capnp::Result<capnp::text::Reader>| convert::text(t?);
            list.iter()
                .map(|s| -> capnp::Result<SessionInfo> {
                    Ok(SessionInfo {
                        id: s.get_id(),
                        valise: text(s.get_valise())?,
                        name: text(s.get_name())?,
                        machine: text(s.get_machine())?,
                        held: s.get_held(),
                        current: s.get_current(),
                        detached_at: s.get_detached_at(),
                        idle_left: s.get_idle_left(),
                        runs: s.get_runs(),
                        busy_runs: s.get_busy_runs(),
                        operations: s.get_operations(),
                        unsaved: s.get_unsaved(),
                        files: s.get_files(),
                        lost: s.get_lost(),
                    })
                })
                .collect::<capnp::Result<Vec<_>>>()
                .map_err(call_error)
        })
    }

    /// Закрити сесію `id`, якої це з'єднання не тримає (SC-4.5, PT-5.14):
    /// покинуту — закрито, з вікном — `Held`. Відповідь — коли сесію справді
    /// закрито чи вирішено не закривати (PT-5.5). Свою — `Host::close`.
    pub fn close_session(&self, id: u64) -> crate::Reply<Result<SessionClosed, VfsError>> {
        use mc_proto::opsbox_capnp::session_closed;
        let mut request = self.connection.opsbox.close_session_request();
        request.get().set_id(id);
        request.ask(|reply| {
            let reply = reply.map_err(call_error)?;
            let result = reply.get().and_then(|r| r.get_result()).map_err(call_error)?;
            Ok(match result.which().map_err(|err| VfsError::Protocol(err.to_string()))? {
                session_closed::Closed(_) => SessionClosed::Closed,
                session_closed::Gone(_) => SessionClosed::Gone,
                session_closed::Held(machine) => SessionClosed::Held { machine: machine.and_then(convert::text).map_err(call_error)? },
            })
        })
    }

    /// Ідентифікатори валіз, розпакованих у сесіях табору (P-13.2).
    pub fn unpacked(&self) -> crate::Reply<Result<Vec<String>, VfsError>> {
        self.connection.opsbox.unpacked_request().ask(|reply| {
            let reply = reply.map_err(call_error)?;
            let list = reply.get().and_then(|r| r.get_valises()).map_err(call_error)?;
            list.iter().map(|id| convert::text(id?)).collect::<capnp::Result<Vec<_>>>().map_err(call_error)
        })
    }
}

fn read_taken(reply: opsbox::take_session_results::Reader) -> Result<Taken, TakeError> {
    let protocol = |err: capnp::Error| TakeError::Connect(call_error(err));
    let refused = match reply.get_refusal().map_err(protocol)?.which().map_err(|err| TakeError::Connect(VfsError::Protocol(err.to_string())))? {
        refusal::None(_) => None,
        refusal::Busy(machine) => Some(TakeError::Busy { machine: machine.map_err(protocol)?.to_string().unwrap_or_default() }),
        refusal::Taken(_) => Some(TakeError::Taken),
        refusal::Ended(why) => Some(TakeError::Ended(match why.map_err(|err| TakeError::Connect(VfsError::Protocol(err.to_string())))? {
            mc_proto::opsbox_capnp::SessionEnd::Idle => SessionEnd::Idle,
            mc_proto::opsbox_capnp::SessionEnd::ClosedFromList => SessionEnd::ClosedFromList,
            mc_proto::opsbox_capnp::SessionEnd::ClosedByWindow => SessionEnd::ClosedByWindow,
        })),
        refusal::NoSession(_) => Some(TakeError::NoSession),
        refusal::Version(_) => Some(TakeError::Version { host: String::new() }),
        // Сесію не відкрито — помилка з видом (OP-8.10).
        refusal::Failed(err) => Some(TakeError::Connect(err.and_then(convert::read_error).map_err(protocol)?)),
    };
    if let Some(refused) = refused {
        return Err(refused);
    }
    let kind = match reply.get_kind().map_err(|err| TakeError::Connect(VfsError::Protocol(err.to_string())))? {
        mc_proto::opsbox_capnp::TakeKind::Opened => TakeKind::Opened,
        mc_proto::opsbox_capnp::TakeKind::Resumed => TakeKind::Resumed,
        mc_proto::opsbox_capnp::TakeKind::PickedUp => TakeKind::PickedUp,
        mc_proto::opsbox_capnp::TakeKind::Restored => TakeKind::Restored,
    };
    Ok(Taken {
        host: Host::new(reply.get_session().map_err(protocol)?),
        id: reply.get_id(),
        kind,
        return_point: String::from_utf8_lossy(reply.get_return_point().map_err(protocol)?).into_owned(),
    })
}

fn read_host_info(input: mc_proto::opsbox_capnp::host_info::Reader) -> capnp::Result<HostInfo> {
    let path = |bytes: &[u8]| PathBuf::from(OsString::from_vec(bytes.to_vec()));
    let names = |list: capnp::struct_list::Reader<mc_proto::opsbox_capnp::id_name::Owned>| {
        list.iter().map(|item| Ok((item.get_id(), convert::text(item.get_name()?)?))).collect::<capnp::Result<Vec<_>>>()
    };
    Ok(HostInfo {
        user: convert::text(input.get_user()?)?,
        hostname: convert::text(input.get_hostname()?)?,
        home: path(input.get_home()?),
        home_real: path(input.get_home_real()?),
        uid: input.get_uid(),
        euid: input.get_euid(),
        groups: input.get_groups()?.iter().collect(),
        users: names(input.get_users()?)?,
        group_names: names(input.get_group_names()?)?,
        env: input.get_env()?.iter().map(|item| Ok((convert::text(item.get_name()?)?, convert::text(item.get_value()?)?))).collect::<capnp::Result<Vec<_>>>()?,
        machine_id: convert::text(input.get_machine_id()?)?,
    })
}

/// Одне питання локальному табору окремим з'єднанням (діалог валіз, P-13.2,
/// S-4.3): `ask` — що спитати. Локального Opsbox своєї збірки нема —
/// `Ok(None)`: питання Opsbox не запускає й не заміщає (SC-3.5). Табір
/// привітався, а відповів помилкою чи обірвався — `Err` (CE-4.6, R-219): це
/// не «табору нема».
pub async fn ask_local<T>(ask: impl AsyncFnOnce(&CampLink) -> Result<T, VfsError>) -> Result<Option<T>, VfsError> {
    let Knock::Same(stream) = socket::knock(&mc_paths::opsbox_socket(), socket::LOCAL_KNOCK).await else { return Ok(None) };
    let Ok(stream) = socket::enter(stream, None).await else { return Ok(None) };
    let (connection, driver) = socket::connection(stream);
    let greeted = std::cell::Cell::new(false);
    let asked = async {
        let Ok(camp) = CampLink::hello(connection, "").await else { return Ok(None) };
        greeted.set(true);
        ask(&camp).await.map(Some)
    };
    futures::select! {
        answer = futures::FutureExt::fuse(asked) => answer,
        _ = futures::FutureExt::fuse(driver) => if greeted.get() { Err(VfsError::Lost(socket::NO_GREETING.into())) } else { Ok(None) },
    }
}
