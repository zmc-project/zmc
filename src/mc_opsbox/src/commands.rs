//! Командний інтерфейс сесії (P-6.7): скрипти й команди користувача
//! працюють на хості, тож їхній сокет — тут. Виклик — дія інтерфейсу
//! («перейди в каталог», «скопіюй»), тож Opsbox пересилає його в Pult сесії
//! й повертає відповідь тим самим шляхом. Виклик, на який вікно ще не
//! відповіло, лишається в таблиці сесії з номером і переживає обрив
//! з'єднання вікна (PT-7.1–PT-7.5).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::BufReader;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::rc::Rc;

use futures::channel::oneshot;
use mc_cmd::protocol::{self, Status};
use mc_proto::opsbox_capnp::command_sink;

use crate::server::spawn_local;
use crate::session::{ConnId, WindowId};
use crate::slot::Slot;

/// Сокет сесії й Pult, що приймає її команди.
pub struct Commands {
    pub path: PathBuf,
    calls: Rc<Calls>,
    _stop: futures::channel::oneshot::Sender<()>,
}

/// Відповідь вікна: статус, повідомлення, елементи й місця `Get … local`.
type Answer = (u8, String, Vec<String>, Vec<mc_vfs::VfsPath>);

/// Виклик `zmc-cmd`, переказаний вікну й ще без відповіді (PT-7.2).
struct Pending {
    request: protocol::Request,
    /// Вікно, якому виклик переказано: повтор — лише йому (PT-7.4).
    window: WindowId,
    /// З'єднання `zmc-cmd`, що чекає.
    answer: oneshot::Sender<Answer>,
}

/// Приймач вікна й таблиця викликів сесії (PT-7.1, PT-7.2).
#[derive(Default)]
struct Calls {
    sink: Slot<command_sink::Client>,
    /// Вікно, чий приймач у слоті.
    window: Cell<WindowId>,
    /// Номер останнього виклику сесії.
    last: Cell<u64>,
    table: RefCell<BTreeMap<u64, Pending>>,
}

/// Виклик прийшов, коли приймача нема: він точно не виконаний (CI-2.6a).
const NOT_CONNECTED: &str = "The window of this session is not connected; the command did not run";
/// Виклик чекав вікна, яке сесію вже віддало (PT-7.4).
const WINDOW_LEFT: &str = "The window that received the command left the session before answering";
/// Вікно відмовилось від виклику, не виконавши його: його приймача вже нема.
const WINDOW_GONE: &str = "The window left the session";
/// Сесія закрилась із викликами в таблиці (PT-7.5).
const SESSION_CLOSED: &str = "The session closed before the window answered";

impl Calls {
    /// Виклик `number` — у приймач, якщо він є. Невдалий виклик лишає його в
    /// таблиці: відповість повтор новому приймачу того самого вікна.
    fn send(self: &Rc<Self>, number: u64) {
        let lowest = self.table.borrow().keys().next().copied().unwrap_or(number);
        let sent = {
            let table = self.table.borrow();
            let Some(pending) = table.get(&number) else { return };
            let request = &pending.request;
            self.sink.ask(|sink| {
                let mut call = sink.call_request();
                {
                    let mut params = call.get();
                    params.set_command(request.command.as_str());
                    let mut list = params.reborrow().init_args(request.args.len() as u32);
                    for (index, arg) in request.args.iter().enumerate() {
                        list.set(index as u32, arg.as_str());
                    }
                    if let Some(data) = &request.data {
                        params.set_data(data);
                        params.set_has_data(true);
                    }
                    params.set_number(number);
                    params.set_lowest(lowest);
                }
                call.send().promise
            })
        };
        let Some((_, reply)) = sent else { return };
        let calls = Rc::downgrade(self);
        spawn_local(async move {
            let answer: Answer = match reply.await {
                // Обрив з'єднання вікна: виклик лишається в таблиці до
                // повтору новому приймачу (PT-7.2); виняток приймача на
                // живому з'єднанні — відповідь статусом 1 (CE-1.2, R-329).
                Err(err) if mc_session::is_lost(&err) => return,
                Err(err) => (Status::Failed as u8, err.to_string(), Vec::new(), Vec::new()),
                Ok(reply) => match reply.get().and_then(|r| r.get_result()).and_then(|r| Ok(r.which()?)) {
                    Ok(mc_proto::opsbox_capnp::result::Ok(Ok(reply))) => {
                        let text = |t: capnp::text::Reader<'_>| t.to_string().unwrap_or_default();
                        let items = reply.get_items().map(|list| list.iter().filter_map(|i| i.ok().map(text)).collect()).unwrap_or_default();
                        let local = reply.get_local().map(|list| list.iter().filter_map(|place| mc_proto::convert::read_path(place).ok()).collect()).unwrap_or_default();
                        (reply.get_status(), reply.get_message().map(text).unwrap_or_default(), items, local)
                    }
                    Ok(mc_proto::opsbox_capnp::result::Err(_)) => (Status::Failed as u8, WINDOW_GONE.to_string(), Vec::new(), Vec::new()),
                    Ok(mc_proto::opsbox_capnp::result::Ok(Err(err))) | Err(err) => (Status::Failed as u8, err.to_string(), Vec::new(), Vec::new()),
                },
            };
            if let Some(calls) = calls.upgrade() {
                calls.answer(number, answer);
            }
        });
    }

    /// Відповідь на виклик `number`: геть із таблиці й клієнтові. Повтор
    /// уже відповіденого нічого не робить.
    fn answer(&self, number: u64, answer: Answer) {
        let pending = self.table.borrow_mut().remove(&number);
        if let Some(pending) = pending {
            let _ = pending.answer.send(answer);
        }
    }

    /// Виклики, переказані не вікну `window`, — статус 1 з причиною
    /// (PT-7.4): нове вікно не знає, чи старе їх виконало.
    fn fail_others(&self, window: WindowId) {
        let others: Vec<u64> = self.table.borrow().iter().filter(|(_, pending)| pending.window != window).map(|(number, _)| *number).collect();
        for number in others {
            self.answer(number, (Status::Failed as u8, WINDOW_LEFT.to_string(), Vec::new(), Vec::new()));
        }
    }
}

impl Drop for Calls {
    fn drop(&mut self) {
        for (_, pending) in std::mem::take(&mut *self.table.borrow_mut()) {
            let _ = pending.answer.send((Status::Failed as u8, SESSION_CLOSED.to_string(), Vec::new(), Vec::new()));
        }
    }
}

impl Commands {
    /// Слухає `<каталог сокетів>/<pid Opsbox>-<сесія>.sock` (`0600`): так
    /// `zmc-cmd` знаходить і живі сесії, і процес, якому вони належать.
    /// `Get … local` копіює місця сам і віддає копію Run сесії, якому
    /// належить процес виклику, чи сесії (TS-3.3).
    pub(crate) fn bind(state: &Rc<crate::session::SessionState>) -> std::io::Result<Self> {
        let session = state.id;
        let owner = Rc::downgrade(state);
        // Батьківський `/tmp/zmc-<uid>` — теж приватний: його створює і
        // перевіряє `opsbox_dir` при старті.
        mc_paths::opsbox_dir()?;
        let dir = mc_paths::socket_dir();
        mc_paths::ensure_private_dir(&dir)?;
        mc_paths::clean_stale();
        let path = dir.join(format!("{}-{session}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let calls: Rc<Calls> = Rc::default();
        let listener = smol::Async::new(listener)?;
        let serving = Rc::downgrade(&calls);
        // Сесія закрилась (`Commands` упав) — прийом зупиняється і
        // відпускає сокет.
        let (stop, stopped) = futures::channel::oneshot::channel::<()>();
        spawn_local(async move {
            use futures::FutureExt as _;
            let mut stopped = stopped.fuse();
            loop {
                let accepted = futures::select! {
                    accepted = futures::FutureExt::fuse(listener.accept()) => accepted,
                    _ = stopped => break,
                };
                let Ok((stream, _)) = accepted else {
                    break;
                };
                let calls = serving.clone();
                let owner = owner.clone();
                spawn_local(async move {
                    // async-io робить прийнятий сокет неблокуючим, а далі він
                    // читається й пишеться блокуючими функціями.
                    if let Ok(stream) = stream.into_inner()
                        && stream.set_nonblocking(false).is_ok()
                    {
                        serve(stream, calls, owner).await;
                    }
                });
            }
        });
        Ok(Self { path, calls, _stop: stop })
    }

    /// Pult вікна `window` сесії підключився з'єднанням `connection`: виклики
    /// цього вікна без відповіді — йому знову, з тими самими номерами, у
    /// порядку номерів; виклики іншого вікна — статус 1 (PT-7.2, PT-7.4).
    pub fn set_sink(&self, connection: ConnId, window: WindowId, sink: command_sink::Client) {
        self.calls.sink.attach(Some(connection), sink, &crate::slot::Nothing);
        self.calls.window.set(window);
        self.calls.fail_others(window);
        let numbers: Vec<u64> = self.calls.table.borrow().keys().copied().collect();
        for number in numbers {
            self.calls.send(number);
        }
    }

    /// Сесію взяло вікно `window` (підхоплення, S-5.2): виклики, переказані
    /// іншому вікну, — статус 1 одразу (PT-7.4).
    pub fn taken_by(&self, window: WindowId) {
        self.calls.fail_others(window);
    }

    /// З'єднання `connection` скінчилось: приймач знімається, лише якщо він
    /// його (старе з'єднання, що рветься пізно, не знімає приймача нового).
    /// Виклики, що чекали його відповіді, лишаються в таблиці.
    pub fn clear_sink(&self, connection: ConnId) {
        self.calls.sink.clear(connection);
    }
}

impl Drop for Commands {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Одне з'єднання: перевірка uid, запит, виклик у Pult, відповідь.
async fn serve(stream: UnixStream, calls: std::rc::Weak<Calls>, session: std::rc::Weak<crate::session::SessionState>) {
    // Чужий uid — закрити без відповіді (CI-3.3).
    if mc_paths::peer_uid(&stream) != Some(mc_paths::uid()) {
        return;
    }
    // Run сесії, якому належить процес виклику: копії `Get … local` — його
    // (TS-3.3). Факт народжується тут і тут лишається.
    let run = mc_paths::peer_pid(&stream).and_then(|pid| session.upgrade()?.runner.borrow().as_ref()?.run_of(pid));
    let Ok(read) = stream.try_clone() else {
        return;
    };
    // Запит читається блокуюче — у пулі потоків.
    let request = smol::unblock(move || protocol::read_request(&mut BufReader::new(read), mc_cmd::registry::takes_data, mc_proto::DATA_LIMIT)).await;
    let (status, message, items) = match request {
        Err((status, message)) => (status as u8, message, Vec::new()),
        Ok(request) => match call(&calls, request) {
            None => (Status::Failed as u8, NOT_CONNECTED.to_string(), Vec::new()),
            // Таблиця зникла разом із сесією, не відповівши.
            Some(answer) => match answer.await {
                Err(_) => (Status::Failed as u8, SESSION_CLOSED.to_string(), Vec::new()),
                Ok((status, message, items, local)) if local.is_empty() => (status, message, items),
                Ok((_, _, _, local)) => local_copies(local, run, &session).await,
            },
        },
    };
    smol::unblock(move || {
        let mut stream = stream;
        let status = match status {
            0 => Status::Ok,
            2 => Status::BadRequest,
            3 => Status::Busy,
            4 => Status::Version,
            _ => Status::Failed,
        };
        let _ = protocol::write_response(&mut stream, status, &message, &items);
    })
    .await;
}

/// Виклик — у таблицю з наступним номером і вікну. `None` — приймача нема,
/// виклик не пішов (PT-7.5).
fn call(calls: &std::rc::Weak<Calls>, request: protocol::Request) -> Option<oneshot::Receiver<Answer>> {
    let calls = calls.upgrade()?;
    if !calls.sink.is_set() {
        return None;
    }
    let number = calls.last.get() + 1;
    calls.last.set(number);
    let (answer, answered) = oneshot::channel();
    calls.table.borrow_mut().insert(number, Pending { request, window: calls.window.get(), answer });
    calls.send(number);
    Some(answered)
}

/// `Get … local` (TS-3.3): місця, які вікно назвало, — у локальні копії
/// насосом; копія — Run, що кличе, поки він не скінчився, інакше сесії.
/// Відповідь — шляхи копій у порядку запиту; перша невдача — `Failed` із
/// «`{шлях}: {помилка}`».
async fn local_copies(places: Vec<mc_vfs::VfsPath>, run: Option<std::rc::Weak<crate::runner::RunCore>>, session: &std::rc::Weak<crate::session::SessionState>) -> (u8, String, Vec<String>) {
    let mut items = Vec::new();
    for place in places {
        let source = place.clone();
        let copy = crate::vfs_calls::blocking(move || mc_vfs::block_on(mc_vfs::local_copy(&source))).await;
        let copy = match copy {
            Ok(copy) => crate::copies::OwnedCopy::new(copy, None, crate::copies::Policy::Never),
            Err(err) => return (Status::Failed as u8, format!("{}: {err}", place.display()), Vec::new()),
        };
        items.push(copy.path().to_string_lossy().into_owned());
        // Власник — у мить реєстрації: Run міг скінчитись, поки копія
        // качалась (codeReview261012 R-11).
        let unowned = match run.as_ref().and_then(std::rc::Weak::upgrade) {
            Some(run) => run.adopt(copy),
            None => Some(copy),
        };
        if let Some(copy) = unowned
            && let Some(session) = session.upgrade()
        {
            session.copies.add_session(copy);
        }
    }
    (Status::Ok as u8, String::new(), items)
}
