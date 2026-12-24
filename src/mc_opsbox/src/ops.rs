//! Довгі операції (P-6.5): копіювання, переміщення, видалення. Робота —
//! тими самими `mc_fileops` в окремому потоці; хід і питання — у приймач
//! Pult, відповіді — назад у задачу.


use futures::StreamExt as _;
use mc_fileops::{Answer, Cancel, OnError, Overwrite, Progress, Recursive, Request};
use mc_proto::convert;
use mc_proto::opsbox_capnp::{self as schema, operation, operation_sink};
use crate::session::ConnId;
use mc_vfs::VfsPath;

use mc_proto::fileops::{on_error_from, overwrite_from, recursive_from, write_info, write_progress};
use crate::vfs_calls::path_bytes;

/// Що запускається.
pub enum Job {
    Copy {
        sources: Vec<VfsPath>,
        target: VfsPath,
        mode: mc_fileops::Mode,
        masks: mc_fileops::Masks,
        options: mc_fileops::Options,
    },
    Delete {
        targets: Vec<VfsPath>,
        /// У кошик хоста (B-213, DR-521).
        trash: bool,
    },
}

/// Операція сесії, що йде (bigjob session-pickup S-3.2): номер, підпис,
/// змінний приймач Pult, останній стан ходу й відкрите питання для нового
/// приймача.
pub struct Running {
    pub id: u64,
    /// Ключ запиту `copy` чи `delete` (PT-6.1).
    pub key: mc_proto::convert::RequestKey,
    /// Вид операції (OP-8.3).
    pub kind: mc_proto::opsbox_capnp::OperationKind,
    /// Підпис, який склав Pult, і план — на екрані чи у фоні (bigjob
    /// entities EN-10.2).
    pub label: String,
    pub background: bool,
    /// Час старту, секунди Unix.
    pub started_at: i64,
    /// Підсумок скінченої: кількість помилок і чи перервано. Скінчена не
    /// працює й сесії не тримає; її забирає вікно `forget` (§0.4, п. 5).
    summary: std::cell::Cell<Option<(u32, bool)>>,
    slot: crate::slot::Slot<operation_sink::Client>,
    replay: std::cell::RefCell<Replay>,
    /// Відкрите питання (SPEC transitions TS-1.1): поки воно є, операція
    /// роботою не вважається (P-4.7). Відповідь будь-якого приймача з його
    /// номером закриває його; пізня відповідь на закрите — без наслідків.
    pending: std::cell::RefCell<Option<Pending>>,
    /// Номер останнього питання операції.
    asked: std::cell::Cell<u64>,
    /// Сесію закрито: приймача вже не буде, тож нове питання рушія —
    /// одразу Abort, а не відкрите назавжди (TS-1.6, R-04).
    closed: std::cell::Cell<bool>,
    cancel: Cancel,
    operation: operation::Client,
    /// Сам цей запис — для задач відповідей, що переживають виклик.
    me: std::rc::Weak<Running>,
}

/// Питання, що чекає людину: номер у межах операції й запит рушія.
struct Pending {
    id: u64,
    request: Request,
}

impl Running {
    /// Об'єкт операції для кнопок вікна прогресу.
    pub fn operation(&self) -> operation::Client {
        self.operation.clone()
    }

    /// Операція працює, а не чекає відповіді людини й не скінчилась.
    pub fn working(&self) -> bool {
        self.pending.borrow().is_none() && self.summary.get().is_none()
    }

    /// Підсумок скінченої; `None` — ще йде.
    pub fn summary(&self) -> Option<(u32, bool)> {
        self.summary.get()
    }

    pub fn suspended(&self) -> bool {
        self.cancel.is_suspended()
    }

    /// Новий приймач (повторне підключення, підхоплення, SPEC §40.1): тим
    /// самим ходом — знімок: події ходу по порядку й відкрите питання з тим
    /// самим номером (TS-1.2).
    pub fn attach(&self, owner: ConnId, sink: operation_sink::Client) -> operation::Client {
        self.slot.attach(Some(owner), sink, self);
        self.operation.clone()
    }

    /// З'єднання `owner` скінчилось: його приймач — геть (SC-5.3).
    pub fn disconnected(&self, owner: ConnId) {
        self.slot.clear(owner);
    }

    /// Сесія закривається: операцію скасувати, відкрите питання — Abort
    /// рушію, щоб він дійшов до кінця (TS-1.3).
    pub fn close(&self) {
        self.closed.set(true);
        self.cancel.cancel();
        self.close_pending();
        self.slot.take();
    }

    /// Нове питання рушія: номер, запис і — поточному приймачеві. Сесію
    /// вже закрито — Abort одразу: для «Incomplete file was retrieved», що
    /// рушій ставить, побачивши скасування посеред файла, це Keep, як Esc
    /// у MC.
    fn ask(&self, request: Request) {
        if self.closed.get() {
            request.abort();
            return;
        }
        let id = self.asked.get() + 1;
        self.asked.set(id);
        *self.pending.borrow_mut() = Some(Pending { id, request });
        self.send_pending(&self.slot);
    }

    /// Відкрите питання — приймачеві слота; його відповідь закриває питання,
    /// `answered = false` чи невдача лишають його відкритим.
    fn send_pending(&self, slot: &crate::slot::Slot<operation_sink::Client>) {
        let sent = {
            let pending = self.pending.borrow();
            let Some(pending) = pending.as_ref() else { return };
            let id = pending.id;
            slot.ask(|sink| ask(sink, id, &pending.request)).map(|(epoch, sent)| (id, epoch, sent))
        };
        let Some((id, epoch, sent)) = sent else { return };
        let me = self.me.clone();
        crate::server::spawn_local(async move {
            let Ok(Some(reply)) = sent.await else { return };
            if let Some(running) = me.upgrade() {
                running.answered(id, epoch, reply);
            }
        });
    }

    /// Відповідь на питання `id` від приймача епохи `epoch`.
    fn answered(&self, id: u64, epoch: u64, reply: Reply) {
        let pending = {
            let mut pending = self.pending.borrow_mut();
            if pending.as_ref().is_none_or(|pending| pending.id != id) {
                return;
            }
            pending.take()
        };
        if let Some(pending) = pending {
            answer(pending.request, reply);
        }
        // Відповіло вікно, якого в слоті вже нема: поточному — `closed`.
        if self.slot.epoch().is_some_and(|current| current != epoch) {
            self.send_closed(id);
        }
    }

    /// Закрити відкрите питання не відповіддю (скасування, кінець, закриття
    /// сесії): рушію — Abort, поточному приймачеві — `closed`.
    fn close_pending(&self) {
        let pending = self.pending.borrow_mut().take();
        if let Some(pending) = pending {
            pending.request.abort();
            self.send_closed(pending.id);
        }
    }

    fn send_closed(&self, id: u64) {
        self.slot.call(|sink| {
            let mut request = sink.closed_request();
            request.get().set_request(id);
            request.send().promise
        });
    }
}

/// Знімок операції для нового приймача (TS-1.2): події ходу по порядку,
/// далі відкрите питання з тим самим номером.
impl crate::slot::Current<operation_sink::Client> for Running {
    fn current(&self, slot: &crate::slot::Slot<operation_sink::Client>) {
        for event in self.replay.borrow().events() {
            slot.call(|sink| {
                let mut request = sink.progress_request();
                write_progress(request.get().init_event(), &event);
                request.send()
            });
        }
        // Питання нема — а вікно могло показувати те, на яке поки його не
        // було відповіло інше: останній номер закрито.
        if self.pending.borrow().is_none() && self.asked.get() > 0 {
            let id = self.asked.get();
            slot.call(|sink| {
                let mut request = sink.closed_request();
                request.get().set_request(id);
                request.send().promise
            });
        }
        self.send_pending(slot);
    }
}

/// Останні події ходу кожного виду: з них новий приймач будує вікно.
#[derive(Default)]
struct Replay {
    total: Option<Progress>,
    total_bytes: Option<Progress>,
    started: Option<Progress>,
    bytes: Option<Progress>,
    item: Option<Progress>,
    /// Рядки переліку кінця (VO-5.10) у порядку надходження: знімок —
    /// стан цілком (RM-1.4), і вікно, що підхопило операцію, показує їх
    /// так само, як те, що бачило її від початку (R-102).
    failed: Vec<Progress>,
    /// Кінець: новий приймач без нього чекав би вічно.
    finished: Option<Progress>,
}

/// Скільки рядків переліку тримає знімок; вікно показує перші десять.
const REPLAY_FAILED: usize = 10_000;

impl Replay {
    fn note(&mut self, event: &Progress) {
        let slot = match event {
            Progress::Total(_) => &mut self.total,
            Progress::TotalBytes(_) => &mut self.total_bytes,
            Progress::Started { .. } => &mut self.started,
            Progress::Bytes { .. } => &mut self.bytes,
            Progress::Item { .. } => &mut self.item,
            Progress::Finished { .. } => &mut self.finished,
            Progress::Failed { .. } => {
                if self.failed.len() < REPLAY_FAILED {
                    self.failed.push(event.clone());
                }
                return;
            }
        };
        *slot = Some(event.clone());
    }

    fn events(&self) -> Vec<Progress> {
        let progress = [&self.total, &self.total_bytes, &self.started, &self.bytes, &self.item].into_iter().flatten();
        progress.chain(&self.failed).chain(&self.finished).cloned().collect()
    }
}

/// Запускає операцію `id` і віддає її запис; `finished` — коли скінчилась.
/// `session` — сесія, з якої `Operation.forget` забирає підсумок (PT-6.27).
#[allow(clippy::too_many_arguments)]
pub fn start(id: u64, key: mc_proto::convert::RequestKey, job: Job, label: String, background: bool, owner: ConnId, sink: operation_sink::Client, session: std::rc::Weak<crate::session::SessionState>) -> std::rc::Rc<Running> {
    let cancel = Cancel::new();
    let kind = match &job {
        Job::Copy { mode: mc_fileops::Mode::Copy, .. } => mc_proto::opsbox_capnp::OperationKind::Copy,
        Job::Copy { mode: mc_fileops::Mode::Move, .. } => mc_proto::opsbox_capnp::OperationKind::Move,
        Job::Delete { .. } => mc_proto::opsbox_capnp::OperationKind::Delete,
    };
    let (ptx, prx) = futures::channel::mpsc::unbounded();
    let (rtx, rrx) = futures::channel::mpsc::unbounded();
    let task_cancel = cancel.clone();
    // Сервери й архіви джерел і цілі — утримані на всю операцію, план і
    // виконання (I-21.11a): «Free VFSs now» між двома файлами не рве
    // з'єднання, що потім вимагало б пароля, і не забуває архів.
    let places: Vec<&VfsPath> = match &job {
        Job::Copy { sources, target, .. } => sources.iter().chain([target]).collect(),
        Job::Delete { targets, .. } => targets.iter().collect(),
    };
    log::info!("operation {id} {kind:?} started: {label} ({} places)", places.len());
    let holds: Vec<mc_vfs::Hold> = places.into_iter().map(mc_vfs::hold).collect();
    // Рушії `mc_fileops` усередині блокують на диску — власний потік.
    std::thread::Builder::new()
        .name("opsbox-op".into())
        .spawn(move || {
            let _holds = holds;
            futures::executor::block_on(run(job, task_cancel, ptx, rtx))
        })
        .expect("потік операції");
    let running = new_running(id, key, kind, label, background, cancel, session);
    running.slot.attach(Some(owner), sink, &crate::slot::Nothing);
    crate::server::spawn_local(forward_requests(rrx, std::rc::Rc::downgrade(&running)));
    crate::server::spawn_local(forward_progress(prx, running.clone()));
    running
}

/// Запис операції з об'єктом кнопок, що тримає його слабко (TS-1.3).
fn new_running(id: u64, key: mc_proto::convert::RequestKey, kind: mc_proto::opsbox_capnp::OperationKind, label: String, background: bool, cancel: Cancel, session: std::rc::Weak<crate::session::SessionState>) -> std::rc::Rc<Running> {
    let started_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    std::rc::Rc::new_cyclic(|me| Running {
        id,
        key,
        kind,
        label,
        background,
        started_at,
        summary: std::cell::Cell::new(None),
        slot: Default::default(),
        replay: Default::default(),
        pending: Default::default(),
        asked: Default::default(),
        closed: Default::default(),
        operation: capnp_rpc::new_client(RunningOperation { running: me.clone(), session }),
        cancel,
        me: me.clone(),
    })
}

async fn run(
    job: Job,
    cancel: Cancel,
    progress: futures::channel::mpsc::UnboundedSender<Progress>,
    requests: futures::channel::mpsc::UnboundedSender<Request>,
) {
    match job {
        // Один рушій для всіх провайдерів (SPEC §39, VO-3.1); усе на
        // одному хості `ops://` — там і копіюється.
        Job::Copy {
            sources,
            target,
            mode,
            masks,
            options,
        } => {
            // Усе на одному хості `ops://` — там і копіюється (P-14.4).
            let all: Vec<&VfsPath> = sources.iter().chain([&target]).collect();
            if let Some((server, mut local)) = crate::ops_client::same_host(&all) {
                let target = local.pop().unwrap_or(target);
                crate::ops_client::backend().copy(&server, local, target, mode, masks, options, cancel, progress, requests).await;
                return;
            }
            mc_fileops::copy(sources, target, mode, masks, options, cancel, progress, requests).await;
        }
        Job::Delete { targets, trash } => {
            if let Some((server, local)) = crate::ops_client::same_host(&targets.iter().collect::<Vec<_>>()) {
                crate::ops_client::backend().delete(&server, local, trash, cancel, progress, requests).await;
                return;
            }
            if trash {
                mc_fileops::trash(targets, cancel, progress, requests).await;
            } else {
                mc_fileops::delete(targets, cancel, progress, requests).await;
            }
        }
    }
}

async fn forward_progress(mut events: futures::channel::mpsc::UnboundedReceiver<Progress>, running: std::rc::Rc<Running>) {
    while let Some(first) = events.next().await {
        // Усе, що набралося, поки чекали відповіді Pult, — разом, і хід, що
        // вже застарів, не шлеться (R-271): тисячі дрібних файлів інакше
        // росли б чергою в пам'яті Opsbox, а вікно відставало б на хвилини.
        let mut batch = vec![first];
        while let Ok(more) = events.try_recv() {
            batch.push(more);
        }
        for event in squash(batch) {
            forward_one(event, &running).await;
        }
    }
}

/// З підряд `Started`, `Item` і `Bytes` лишається останнє кожного виду
/// (`Bytes` попереднього файла — геть, щойно почався новий); `Total`,
/// `Failed` і `Finished` — усі, у своєму порядку.
fn squash(batch: Vec<Progress>) -> Vec<Progress> {
    let mut out = Vec::with_capacity(batch.len());
    let (mut started, mut item, mut bytes): (Option<Progress>, Option<Progress>, Option<Progress>) = (None, None, None);
    for event in batch {
        match event {
            Progress::Started { .. } => {
                bytes = None;
                started = Some(event);
            }
            Progress::Item { .. } => item = Some(event),
            Progress::Bytes { .. } => bytes = Some(event),
            other => {
                out.extend(started.take());
                out.extend(item.take());
                out.extend(bytes.take());
                out.push(other);
            }
        }
    }
    out.extend(started);
    out.extend(item);
    out.extend(bytes);
    out
}

/// Одна подія ходу — у стан для нового приймача й поточному приймачеві.
async fn forward_one(event: Progress, running: &std::rc::Rc<Running>) {
    running.replay.borrow_mut().note(&event);
    match &event {
        Progress::Failed { path, error } => log::info!("operation {} failed on {path:?}: {error:?}", running.id),
        Progress::Finished { errors, aborted, skipped } => log::info!("operation {} finished: {errors} errors, aborted {aborted}, skipped {skipped}", running.id),
        _ => {}
    }
    if let Progress::Finished { errors, aborted, .. } = event {
        running.summary.set(Some((errors as u32, aborted)));
        // Кінець закриває питання, якщо воно ще відкрите.
        running.close_pending();
    }
    // Pult нема — хід нікому показувати; задача йде далі, новий
    // приймач отримає стан із `replay`.
    let sent = running.slot.ask(|sink| {
        let mut request = sink.progress_request();
        write_progress(request.get().init_event(), &event);
        request.send()
    });
    if let Some((_, sent)) = sent {
        let _ = sent.await;
    }
}

/// Питання рушія — запису операції (TS-1.1): рушій живе в своєму потоці,
/// тож питання приходять каналом; запис дає номер і шле приймачеві.
async fn forward_requests(mut requests: futures::channel::mpsc::UnboundedReceiver<Request>, running: std::rc::Weak<Running>) {
    while let Some(request) = requests.next().await {
        match running.upgrade() {
            Some(running) => running.ask(request),
            None => request.abort(),
        }
    }
}

/// Відповідь приймача на питання — у вигляді для рушія.
enum Reply {
    Conflict(Answer),
    Error(OnError),
    Query(Option<usize>),
    Recursive(Recursive),
}

/// Виклик приймача для питання `id`; відповідь — уже розібрана, `None` —
/// вікно відповіді не дало (`answered = false`). Нерозбірна відповідь —
/// «Abort».
fn ask(sink: &operation_sink::Client, id: u64, request: &Request) -> capnp::capability::Promise<Option<Reply>, capnp::Error> {
    match request {
        Request::Conflict { source, target, .. } => {
            let mut call = sink.conflict_request();
            write_info(call.get().init_source(), source);
            write_info(call.get().init_target(), target);
            call.get().set_request(id);
            let sent = call.send().promise;
            capnp::capability::Promise::from_future(async move {
                let answer = sent.await?;
                let answer = answer.get()?;
                if !answer.get_answered() {
                    return Ok(None);
                }
                let overwrite = answer.get_overwrite().map(overwrite_from).unwrap_or(Overwrite::Abort);
                Ok(Some(Reply::Conflict(Answer { overwrite, skip_zero_length: answer.get_skip_zero_length() })))
            })
        }
        Request::Error { text, .. } => {
            let mut call = sink.error_request();
            call.get().set_text(text);
            call.get().set_request(id);
            let sent = call.send().promise;
            capnp::capability::Promise::from_future(async move {
                let answer = sent.await?;
                let answer = answer.get()?;
                if !answer.get_answered() {
                    return Ok(None);
                }
                Ok(Some(Reply::Error(answer.get_answer().map(on_error_from).unwrap_or(OnError::Abort))))
            })
        }
        Request::Query { kind, text, .. } => {
            let mut call = sink.query_request();
            call.get().set_kind(mc_proto::fileops::query_kind_to(*kind));
            call.get().set_text(text);
            call.get().set_request(id);
            let sent = call.send().promise;
            capnp::capability::Promise::from_future(async move {
                let answer = sent.await?;
                let answer = answer.get()?;
                if !answer.get_answered() {
                    return Ok(None);
                }
                // Явна відсутня відповідь (Esc, -1) — теж відповідь, і на
                // проміжному Opsbox `ops://` вона йде далі, а не лишає рушій
                // хоста чекати вічно (R-40).
                Ok(Some(Reply::Query(Some(usize::try_from(answer.get_answer()).unwrap_or(mc_fileops::QUERY_NO_ANSWER)))))
            })
        }
        Request::Recursive { path, .. } => {
            let mut call = sink.recursive_request();
            call.get().set_path(&path_bytes(path));
            call.get().set_request(id);
            let sent = call.send().promise;
            capnp::capability::Promise::from_future(async move {
                let answer = sent.await?;
                let answer = answer.get()?;
                if !answer.get_answered() {
                    return Ok(None);
                }
                Ok(Some(Reply::Recursive(answer.get_answer().map(recursive_from).unwrap_or(Recursive::Abort))))
            })
        }
    }
}

/// Відповідь — рушію; відповідь не того виду чи «без відповіді» — Abort.
fn answer(request: Request, reply: Reply) {
    match (request, reply) {
        (Request::Conflict { reply, .. }, Reply::Conflict(answer)) => {
            let _ = reply.send(answer);
        }
        (Request::Error { reply, .. }, Reply::Error(answer)) => {
            let _ = reply.send(answer);
        }
        (Request::Query { reply, .. }, Reply::Query(Some(answer))) => {
            let _ = reply.send(answer);
        }
        (Request::Recursive { reply, .. }, Reply::Recursive(answer)) => {
            let _ = reply.send(answer);
        }
        (request, _) => request.abort(),
    }
}

/// Параметри копіювання з виклику.
pub fn copy_job(params: schema::operations::copy_params::Reader) -> capnp::Result<Job> {
    let sources = params.get_sources()?.iter().map(convert::read_path).collect::<capnp::Result<Vec<_>>>()?;
    let options = params.get_options()?;
    Ok(Job::Copy {
        sources,
        target: convert::read_path(params.get_target()?)?,
        mode: match params.get_mode()? {
            schema::CopyMode::Copy => mc_fileops::Mode::Copy,
            schema::CopyMode::Move => mc_fileops::Mode::Move,
        },
        masks: mc_fileops::Masks {
            source: convert::text(params.get_source_mask()?)?,
            target: convert::text(params.get_target_mask()?)?,
        },
        options: mc_fileops::Options {
            follow_links: options.get_follow_links(),
            preserve: options.get_preserve(),
            dive_into_existing: options.get_dive_into_existing(),
            shell_patterns: options.get_shell_patterns(),
            stable_symlinks: options.get_stable_symlinks(),
            skip_zero_length: options.get_skip_zero_length(),
            cloning: options.get_cloning(),
            preallocate: options.get_preallocate(),
            confirm_overwrite: options.get_confirm_overwrite(),
        },
    })
}

/// Кнопки операції сесії (TS-1.3): скасування закриває й відкрите питання,
/// щоб рушій дійшов до кінця, а не висів на відповіді. Запис — слабко:
/// клієнт живе в самому записі. Сесія — для `forget` (PT-6.27).
struct RunningOperation {
    running: std::rc::Weak<Running>,
    session: std::rc::Weak<crate::session::SessionState>,
}

impl operation::Server for RunningOperation {
    /// Повтор скасування нічого не робить: питання, поставлене вже після
    /// першого (недописаний файл, `file.c:2927`), — живе, а не застаріле.
    async fn cancel(self: capnp::capability::Rc<Self>, _: operation::CancelParams, _: operation::CancelResults) -> Result<(), capnp::Error> {
        if let Some(running) = self.running.upgrade()
            && !running.cancel.is_cancelled()
        {
            running.cancel.cancel();
            running.close_pending();
        }
        Ok(())
    }

    async fn skip(self: capnp::capability::Rc<Self>, _: operation::SkipParams, _: operation::SkipResults) -> Result<(), capnp::Error> {
        if let Some(running) = self.running.upgrade() {
            running.cancel.skip();
        }
        Ok(())
    }

    async fn suspend(self: capnp::capability::Rc<Self>, params: operation::SuspendParams, _: operation::SuspendResults) -> Result<(), capnp::Error> {
        if let Some(running) = self.running.upgrade() {
            running.cancel.set_suspended(params.get()?.get_on());
        }
        Ok(())
    }

    /// Підсумок застосовано (PT-6.27): скінчена операція зникає з сесії;
    /// та, що йде, і вже забута — нічого (PT-2.15).
    async fn forget(self: capnp::capability::Rc<Self>, _: operation::ForgetParams, _: operation::ForgetResults) -> Result<(), capnp::Error> {
        if let (Some(running), Some(session)) = (self.running.upgrade(), self.session.upgrade()) {
            session.forget_operation(running.id);
        }
        Ok(())
    }
}

/// Кнопки пошуку й порівняння: лише прапорці рушія.
struct OperationImpl {
    cancel: Cancel,
}

/// Pult відпустив пошук чи порівняння (вікно закрито, з'єднання впало):
/// кнопок ніхто не натисне, а знахідки нікому слати — робота геть, хоч би
/// стояла на Suspend і нічого не слала (R-83).
impl Drop for OperationImpl {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl operation::Server for OperationImpl {
    async fn cancel(
        self: capnp::capability::Rc<Self>,
        _: operation::CancelParams,
        _: operation::CancelResults,
    ) -> Result<(), capnp::Error> {
        self.cancel.cancel();
        Ok(())
    }

    async fn skip(self: capnp::capability::Rc<Self>, _: operation::SkipParams, _: operation::SkipResults) -> Result<(), capnp::Error> {
        self.cancel.skip();
        Ok(())
    }

    async fn suspend(
        self: capnp::capability::Rc<Self>,
        params: operation::SuspendParams,
        _: operation::SuspendResults,
    ) -> Result<(), capnp::Error> {
        self.cancel.set_suspended(params.get()?.get_on());
        Ok(())
    }

    /// Пошук і порівняння підсумку в сесії не лишають (PT-6.27).
    async fn forget(self: capnp::capability::Rc<Self>, _: operation::ForgetParams, _: operation::ForgetResults) -> Result<(), capnp::Error> {
        Ok(())
    }
}

/// Пошук файлів (P-6.5): `mc_find` у своєму потоці, знахідки — у приймач
/// Pult, кнопки вікна — через `Operation`.
pub fn find(query: mc_find::Query, sink: mc_proto::opsbox_capnp::find_sink::Client) -> operation::Client {
    let cancel = Cancel::new();
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let task_cancel = cancel.clone();
    // Сервер чи архів, де шукають, — утриманий, поки пошук іде (I-21.11a).
    let hold = mc_vfs::hold(&query.start);
    if let Some((server, start)) = mc_vfs::on_host(&query.start) {
        // Пошук на хості `ops://` — там само, мережею йдуть лише знахідки
        // (P-14.3); їхні шляхи — назад у `ops://`.
        let mut remote = query.clone();
        remote.start = start;
        let (found, mut hits) = futures::channel::mpsc::unbounded();
        let searching = crate::ops_client::backend().find(&server, remote, task_cancel, found);
        let failed = tx.clone();
        crate::server::spawn_local(async move {
            let _hold = hold;
            if let Err(err) = searching.await {
                let _ = failed.unbounded_send(mc_find::Found::Failed(err.to_string()));
            }
        });
        crate::server::spawn_local(async move {
            use futures::StreamExt as _;
            let ops = |path: mc_vfs::VfsPath| mc_vfs::from_host(&server, path);
            while let Some(found) = hits.next().await {
                // Знахідка, що не лягає в простір `ops://` хоста (хост назвав
                // місце іншої машини), — помилка пошуку, а не чуже місце
                // (TS-8.1).
                let found = match found {
                    mc_find::Found::Scanning(path) => ops(path).map(mc_find::Found::Scanning),
                    mc_find::Found::Batch(hits) => hits.into_iter().map(|hit| Ok(mc_find::Hit { dir: ops(hit.dir)?, ..hit })).collect::<Result<Vec<_>, _>>().map(mc_find::Found::Batch),
                    finished => Ok(finished),
                };
                let found = found.unwrap_or_else(|err| mc_find::Found::Failed(err.to_string()));
                if tx.unbounded_send(found).is_err() {
                    break;
                }
            }
        });
    } else {
        std::thread::Builder::new()
            .name("opsbox-find".into())
            .spawn(move || {
                let _hold = hold;
                mc_find::search(query, task_cancel, tx)
            })
            .expect("потік пошуку");
    }
    let sink_cancel = cancel.clone();
    crate::server::spawn_local(async move {
        use futures::StreamExt as _;
        while let Some(found) = rx.next().await {
            let sent = match found {
                mc_find::Found::Scanning(path) => {
                    let mut request = sink.scanning_request();
                    mc_proto::convert::write_path(request.get().init_path(), &path);
                    request.send().promise.await.map(drop)
                }
                mc_find::Found::Batch(hits) => {
                    let mut request = sink.batch_request();
                    let mut list = request.get().init_hits(hits.len() as u32);
                    for (index, hit) in hits.iter().enumerate() {
                        mc_proto::find::write_hit(list.reborrow().get(index as u32), hit);
                    }
                    request.send().promise.await.map(drop)
                }
                mc_find::Found::Finished { total, ignored } => {
                    let mut request = sink.finished_request();
                    request.get().set_total(total as u64);
                    request.get().set_ignored(ignored as u64);
                    request.send().promise.await.map(drop)
                }
                mc_find::Found::Failed(text) => {
                    let mut request = sink.failed_request();
                    request.get().set_text(text.as_str());
                    request.send().promise.await.map(drop)
                }
            };
            // Pult зник — пошук далі нікому: зупинити й сам обхід.
            if sent.is_err() {
                sink_cancel.cancel();
                break;
            }
        }
    });
    capnp_rpc::new_client(OperationImpl { cancel })
}

/// Порівняння вмісту для Compare directories, Thorough (OP-8.1): як пошук —
/// робота в своєму потоці, хід і підсумок — у приймач Pult, кнопки вікна —
/// через `Operation`. Два каталоги на одному хості `ops://` порівнює Opsbox
/// того хоста: мережею йдуть лише хід і імена.
pub fn compare(
    left: VfsPath,
    right: VfsPath,
    items: Vec<(std::ffi::OsString, u64)>,
    sink: schema::compare_sink::Client,
) -> operation::Client {
    let cancel = Cancel::new();
    let (progress, mut events) = futures::channel::mpsc::unbounded();
    let (done, outcome) = futures::channel::oneshot::channel();
    let task_cancel = cancel.clone();
    // Локальні файли читаються блокуючи — власний потік, як у операцій.
    std::thread::Builder::new()
        .name("opsbox-compare".into())
        .spawn(move || {
            let compared = futures::executor::block_on(async move {
                if let Some((server, mut local)) = crate::ops_client::same_host(&[&left, &right]) {
                    let (right, left) = (local.pop().unwrap_or(right), local.pop().unwrap_or(left));
                    return crate::ops_client::backend().compare(&server, left, right, items, task_cancel, progress).await;
                }
                mc_fileops::compare(left, right, items, task_cancel, progress).await
            });
            let _ = done.send(compared);
        })
        .expect("потік порівняння");
    let sink_cancel = cancel.clone();
    crate::server::spawn_local(async move {
        let send = |event: &Progress| {
            let mut request = sink.progress_request();
            write_progress(request.get().init_event(), event);
            request.send()
        };
        // Хід і кінець — одним завданням: підсумок іде в приймач після
        // всього ходу.
        let mut outcome = outcome;
        let compared = loop {
            futures::select! {
                event = events.next() => {
                    if let Some(event) = event
                        && send(&event).await.is_err()
                    {
                        // Pult зник — порівнювати далі нікому.
                        sink_cancel.cancel();
                    }
                }
                compared = outcome => break compared.unwrap_or(mc_fileops::Compared::Cancelled),
            }
        };
        while let Ok(event) = events.try_recv() {
            let _ = send(&event).await;
        }
        let _ = match compared {
            mc_fileops::Compared::Failed(err) => {
                let mut request = sink.failed_request();
                convert::write_error(request.get().init_error(), &err);
                request.send().promise.await.map(drop)
            }
            compared => {
                let mut request = sink.finished_request();
                match &compared {
                    mc_fileops::Compared::Done(differ) => {
                        mc_proto::fileops::write_names(request.get().init_differ(differ.len() as u32), differ);
                    }
                    _ => request.get().set_cancelled(true),
                }
                request.send().promise.await.map(drop)
            }
        };
    });
    capnp_rpc::new_client(OperationImpl { cancel })
}

#[cfg(test)]
mod tests {
    //! Питання операції — об'єкт із номером (SPEC transitions TS-1): приймач
    //! у тому самому процесі, рушій — імітація, що чекає відповіді й кінчає.

    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Що чув приймач: питання з номером, `closed`, кінець.
    #[derive(Debug, PartialEq)]
    enum Heard {
        Asked(u64),
        Closed(u64),
        Finished,
    }

    type Waiting = Rc<RefCell<Vec<(u64, futures::channel::oneshot::Sender<Option<Overwrite>>)>>>;

    /// Приймач вікна: питання чекають відповіді тесту — `Some(перезапис)`
    /// чи `None` (вікно відповіді не дало).
    struct TestSink {
        heard: Rc<RefCell<Vec<Heard>>>,
        waiting: Waiting,
    }

    impl operation_sink::Server for TestSink {
        async fn progress(self: capnp::capability::Rc<Self>, params: operation_sink::ProgressParams) -> Result<(), capnp::Error> {
            if let Progress::Finished { .. } = mc_proto::fileops::read_progress(params.get()?.get_event()?)? {
                self.heard.borrow_mut().push(Heard::Finished);
            }
            Ok(())
        }

        async fn conflict(self: capnp::capability::Rc<Self>, params: operation_sink::ConflictParams, mut results: operation_sink::ConflictResults) -> Result<(), capnp::Error> {
            let id = params.get()?.get_request();
            self.heard.borrow_mut().push(Heard::Asked(id));
            let (tx, rx) = futures::channel::oneshot::channel();
            self.waiting.borrow_mut().push((id, tx));
            if let Ok(Some(overwrite)) = rx.await {
                results.get().set_overwrite(mc_proto::fileops::overwrite_to(overwrite));
                results.get().set_answered(true);
            }
            Ok(())
        }

        async fn closed(self: capnp::capability::Rc<Self>, params: operation_sink::ClosedParams, _: operation_sink::ClosedResults) -> Result<(), capnp::Error> {
            self.heard.borrow_mut().push(Heard::Closed(params.get()?.get_request()));
            Ok(())
        }
    }

    struct Window {
        sink: operation_sink::Client,
        heard: Rc<RefCell<Vec<Heard>>>,
        waiting: Waiting,
    }

    impl Window {
        fn new() -> Self {
            let (heard, waiting) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
            let sink = capnp_rpc::new_client(TestSink { heard: heard.clone(), waiting: waiting.clone() });
            Self { sink, heard, waiting }
        }

        /// Відповісти на питання `id`: `None` — діалог знято, відповіді нема.
        fn answer(&self, id: u64, overwrite: Option<Overwrite>) {
            let mut waiting = self.waiting.borrow_mut();
            let at = waiting.iter().position(|(asked, _)| *asked == id).expect("питання чекає");
            let _ = waiting.remove(at).1.send(overwrite);
        }

        fn heard(&self) -> std::cell::Ref<'_, Vec<Heard>> {
            self.heard.borrow()
        }
    }

    fn info(name: &str) -> mc_fileops::FileInfo {
        mc_fileops::FileInfo { path: name.into(), size: 1, mtime: 0, is_dir: false }
    }

    /// Операція з рушієм-імітацією: одне питання про перезапис, далі —
    /// кінець з тим, що відповіли. Повертає запис і відповідь рушію.
    fn operation(window: &Window) -> (Rc<Running>, Rc<RefCell<Option<Overwrite>>>) {
        let running = new_running(1, Default::default(), mc_proto::opsbox_capnp::OperationKind::Copy, "Copy".into(), false, Cancel::new(), std::rc::Weak::new());
        running.slot.attach(Some(ConnId(1)), window.sink.clone(), &crate::slot::Nothing);
        let (progress, events) = futures::channel::mpsc::unbounded();
        crate::server::spawn_local(forward_progress(events, running.clone()));
        let (reply, answer) = futures::channel::oneshot::channel();
        running.ask(Request::Conflict { source: info("a"), target: info("b"), reply });
        let got = Rc::new(RefCell::new(None));
        let engine = got.clone();
        crate::server::spawn_local(async move {
            let answer = answer.await.map(|answer| answer.overwrite).unwrap_or(Overwrite::Abort);
            *engine.borrow_mut() = Some(answer);
            let _ = progress.unbounded_send(Progress::Finished { errors: 0, aborted: answer == Overwrite::Abort, skipped: false });
        });
        (running, got)
    }

    async fn settle() {
        for _ in 0..20 {
            smol::future::yield_now().await;
        }
    }

    #[test]
    fn новий_приймач_одразу_отримує_те_саме_питання() {
        crate::server::run_thread(async {
            let a = Window::new();
            let (running, engine) = operation(&a);
            settle().await;
            assert_eq!(*a.heard(), [Heard::Asked(1)]);
            // Діалог у вікні A знято ззовні: відповіді нема, питання лишається.
            a.answer(1, None);
            settle().await;
            assert!(!running.working(), "питання відкрите — операція не працює");
            assert_eq!(*engine.borrow(), None, "рушій без відповіді");
            // Вікно B на attach — те саме питання з тим самим номером, одразу.
            let b = Window::new();
            running.attach(ConnId(2), b.sink.clone());
            settle().await;
            assert_eq!(*b.heard(), [Heard::Asked(1)]);
            b.answer(1, Some(Overwrite::Yes));
            settle().await;
            assert_eq!(*engine.borrow(), Some(Overwrite::Yes));
            assert_eq!(*b.heard(), [Heard::Asked(1), Heard::Finished]);
        });
    }

    #[test]
    fn пізня_відповідь_на_закрите_питання_без_наслідків() {
        crate::server::run_thread(async {
            let a = Window::new();
            let (running, engine) = operation(&a);
            settle().await;
            let b = Window::new();
            running.attach(ConnId(2), b.sink.clone());
            settle().await;
            // Відповідає вікно A, якого в слоті вже нема: B дізнається `closed`.
            a.answer(1, Some(Overwrite::No));
            settle().await;
            assert_eq!(*engine.borrow(), Some(Overwrite::No));
            assert_eq!(b.heard()[..2], [Heard::Asked(1), Heard::Closed(1)]);
            // Пізня відповідь B — ні рушію, ні нового закриття.
            b.answer(1, Some(Overwrite::Yes));
            settle().await;
            assert_eq!(*engine.borrow(), Some(Overwrite::No));
            assert_eq!(*b.heard(), [Heard::Asked(1), Heard::Closed(1), Heard::Finished]);
        });
    }

    #[test]
    fn скасування_закриває_питання_і_доводить_до_кінця() {
        crate::server::run_thread(async {
            let a = Window::new();
            let (running, engine) = operation(&a);
            settle().await;
            let _ = running.operation().cancel_request().send().promise.await;
            settle().await;
            assert_eq!(*engine.borrow(), Some(Overwrite::Abort));
            assert_eq!(*a.heard(), [Heard::Asked(1), Heard::Closed(1), Heard::Finished]);
            assert_eq!(running.summary(), Some((0, true)));
        });
    }

    /// Повторне скасування (дзеркало шле `cancel` на кожну зміну прапорців)
    /// не закриває питання, яке рушій поставив уже після першого, — про
    /// недописаний файл (`file.c:2927`).
    #[test]
    fn повторне_скасування_не_закриває_нового_питання() {
        crate::server::run_thread(async {
            let a = Window::new();
            let running = new_running(1, Default::default(), mc_proto::opsbox_capnp::OperationKind::Copy, "Copy".into(), false, Cancel::new(), std::rc::Weak::new());
            running.slot.attach(Some(ConnId(1)), a.sink.clone(), &crate::slot::Nothing);
            let _ = running.operation().cancel_request().send().promise.await;
            let (reply, answer) = futures::channel::oneshot::channel();
            running.ask(Request::Conflict { source: info("a"), target: info("b"), reply });
            settle().await;
            let _ = running.operation().cancel_request().send().promise.await;
            settle().await;
            assert_eq!(*a.heard(), [Heard::Asked(1)], "питання після скасування живе");
            a.answer(1, Some(Overwrite::Yes));
            assert_eq!(answer.await.map(|answer| answer.overwrite).ok(), Some(Overwrite::Yes));
        });
    }

    #[test]
    fn закриття_сесії_з_відкритим_питанням_доводить_рушій_до_кінця() {
        crate::server::run_thread(async {
            let a = Window::new();
            let (running, engine) = operation(&a);
            settle().await;
            running.close();
            settle().await;
            assert_eq!(*engine.borrow(), Some(Overwrite::Abort));
            assert!(running.summary().is_some(), "кінець рушія дійшов до запису");
        });
    }

    #[test]
    fn знімок_без_питання_закриває_останнє() {
        crate::server::run_thread(async {
            let a = Window::new();
            let (running, _) = operation(&a);
            settle().await;
            a.answer(1, Some(Overwrite::Yes));
            settle().await;
            let b = Window::new();
            running.attach(ConnId(2), b.sink.clone());
            settle().await;
            assert_eq!(*b.heard(), [Heard::Finished, Heard::Closed(1)]);
        });
    }
}
