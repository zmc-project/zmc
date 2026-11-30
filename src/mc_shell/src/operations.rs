//! Файлові операції з боку каркаса (§12, §13, §14).
//!
//! Сама робота — у mc_fileops; тут лише запуск задач, показ прогресу й
//! відповіді на запити задачі (I-12.3).

use super::*;

/// Що вийшло зі спробою `try_chmod` / `try_chown`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attempt {
    Done,
    /// Не вдалося, і людина сказала Ignore чи Ignore all.
    Ignored,
    Abort,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkKind {
    Hard,
    Symbolic,
    SymbolicRelative,
}

/// Вікно для задачі з файлами в світі її запуску (SPEC transitions TS-2.3):
/// після зміни сесії звернення до вікна не виконуються.
#[derive(Clone)]
pub(crate) struct WorldShell {
    pub(crate) this: gpui::WeakEntity<McShell>,
    pub(crate) world: u64,
    /// Задачу скасовано Esc на її заглушці (bigjob dialog-base DB-3.4).
    pub(crate) cancelled: std::rc::Rc<std::cell::Cell<bool>>,
}

impl WorldShell {
    /// Виклик вікна, якщо воно живе, сесія та сама й задачу не скасовано;
    /// `None` — ні: скасована задача нічого не питає й не показує.
    pub(crate) fn update<R>(&self, cx: &mut gpui::AsyncApp, f: impl FnOnce(&mut McShell, &mut Context<McShell>) -> R) -> Option<R> {
        if self.cancelled.get() {
            return None;
        }
        self.this.update(cx, |this, cx| this.in_world(self.world).then(|| f(this, cx))).ok().flatten()
    }

    /// Задачу скасовано: тіло виходить перед наступним файлом.
    pub(crate) fn cancelled(&self) -> bool {
        self.cancelled.get()
    }
}

impl McShell {
    /// Світ `world` — досі поточний: сесію не змінено.
    pub(crate) fn in_world(&self, world: u64) -> bool {
        self.modals.world() == world
    }
}

/// Стан операції, що триває. Живе окремо від модалки, бо діалог конфлікту
/// тимчасово перекриває прогрес і потім повертається.
/// Вид операції (OP-8.3): підпис — з виду, а не вид — з підпису.
/// `Compare` — лише в Pult (Compare directories, Thorough): операцією сесії
/// він не буває.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpKind {
    Copy,
    Move,
    Delete,
    Compare,
}

impl OpKind {
    pub(crate) fn title(self) -> &'static str {
        match self {
            OpKind::Copy => "Copy",
            OpKind::Move => "Move",
            OpKind::Delete => "Delete",
            OpKind::Compare => "Compare directories",
        }
    }
}

impl From<mc_session::OperationKind> for OpKind {
    fn from(kind: mc_session::OperationKind) -> Self {
        match kind {
            mc_session::OperationKind::Copy => OpKind::Copy,
            mc_session::OperationKind::Move => OpKind::Move,
            mc_session::OperationKind::Delete => OpKind::Delete,
        }
    }
}

impl From<mc_fileops::Mode> for OpKind {
    fn from(mode: mc_fileops::Mode) -> Self {
        match mode {
            mc_fileops::Mode::Copy => OpKind::Copy,
            mc_fileops::Mode::Move => OpKind::Move,
        }
    }
}

pub(crate) struct OpState {
    pub(crate) kind: OpKind,
    pub(crate) current: String,
    /// Куди пишеться поточний файл (`Target` у діалозі MC).
    pub(crate) target: String,
    pub(crate) done: usize,
    pub(crate) total: usize,
    /// Байти поточного файлу: зроблено і всього.
    pub(crate) file_done: u64,
    pub(crate) file_bytes: u64,
    /// Байти всієї операції.
    pub(crate) bytes_done: u64,
    pub(crate) bytes_total: u64,
    /// Коли операція почалася — для часу, ETA і швидкості.
    pub(crate) started: std::time::Instant,
    /// Коли почався поточний файл — для його власної ETA.
    pub(crate) file_started: std::time::Instant,
    pub(crate) suspended: bool,
    pub(crate) cancel: mc_fileops::Cancel,
    /// Операція над позначеними: панель і каталог, чиї позначки знімає її
    /// кінець; `None` — одиночна операція позначок не чіпає.
    pub(crate) marks: Option<crate::targets::Target>,
    /// Видалення: поточний файл показується й без цілі.
    pub(crate) delete: bool,
    /// Кілька елементів (`FILEGUI_DIALOG_MULTI_ITEM`, `file.c:3610`):
    /// позначені чи один каталог. Лише з нею вікно показує рядки Total,
    /// Files processed і Time (`filegui.c:922`).
    pub(crate) multi: bool,
}

impl OpState {
    pub(crate) fn new(kind: OpKind, cancel: mc_fileops::Cancel) -> Self {
        Self {
            kind,
            current: String::new(),
            target: String::new(),
            done: 0,
            total: 0,
            file_done: 0,
            file_bytes: 0,
            bytes_done: 0,
            bytes_total: 0,
            started: std::time::Instant::now(),
            file_started: std::time::Instant::now(),
            suspended: false,
            cancel,
            marks: None,
            delete: kind == OpKind::Delete,
            multi: true,
        }
    }
}

/// Операція в Pult (bigjob entities EN-10.1): один об'єкт від запуску чи
/// підхоплення до кінця — вид, хід, позначки, підпис, план (на екрані чи у
/// фоні), черга своїх питань і чекачі `zmc-cmd`. Її кінець закриває її
/// квитки. Compare — з'єднаний (EN-10.4): дзеркала в сесії в нього нема.
pub(crate) struct Operation {
    /// Номер у вікні: події шукають за ним свою операцію.
    pub(crate) key: u64,
    mirror: Option<mc_session::OpMirror>,
    pub(crate) state: OpState,
    /// `op_names: каталог панелі` — рядок «Background jobs».
    pub(crate) label: String,
    /// План: у фоні, без вікна прогресу.
    pub(crate) background: bool,
    /// Питання, що чекають вільного екрана (фонова операція): номер питання
    /// в Opsbox і запит (SPEC transitions TS-1.5).
    asks: std::collections::VecDeque<(u64, mc_fileops::Request)>,
    /// Показані питання за номером: повтор того самого номера замінює
    /// діалог на місці, `closed` і кінець операції знімають саме їх.
    shown: Vec<(u64, crate::modals::Ticket)>,
    /// Вікно операції на екрані (TS-14); фонова — без нього.
    progress: Option<crate::modals::Ticket>,
    /// Найбільший номер питання, що дійшов до вікна.
    asked: u64,
    /// Номери питань, бачених до Kill: їхні повтори не показуються —
    /// Opsbox їх закриє. Нове питання після Kill (недописаний файл,
    /// `file.c:2927`) — показується.
    killed_at: Option<u64>,
    /// Виклики `zmc-cmd`, що чекають кінця операції (CI-2.7, EN-10.6).
    pub(crate) waiters: Vec<futures::channel::oneshot::Sender<crate::cmd_server::Reply>>,
    _events: gpui::Task<()>,
}

impl Operation {
    /// Показані питання — тому, хто тримає стек модалок (скидання сесії).
    pub(crate) fn take_shown(&mut self) -> Vec<crate::modals::Ticket> {
        std::mem::take(&mut self.shown).into_iter().map(|(_, ticket)| ticket).chain(self.progress.take()).collect()
    }
}

/// Як операція з'являється у вікні (EN-10.7): один шлях для запуску,
/// підхоплення й Compare. Живе мить — розмір варіантів байдужий.
#[allow(clippy::large_enum_variant)]
pub(crate) enum OpLaunch {
    Start { start: mc_session::OpStart, kind: OpKind, label: String, background: bool, marks: Option<crate::targets::Target>, multi: bool },
    Adopted { mirror: mc_session::OpMirror, info: mc_session::OperationInfo, progress: futures::channel::mpsc::UnboundedReceiver<mc_fileops::Progress>, requests: futures::channel::mpsc::UnboundedReceiver<mc_session::OpAsk> },
    Compare { cancel: mc_fileops::Cancel, progress: futures::channel::mpsc::UnboundedReceiver<mc_fileops::Progress> },
}

enum OpEvent {
    Progress(mc_fileops::Progress),
    Ask(mc_session::OpAsk),
}

impl crate::session_view::SessionView {
    /// Фонові операції — рядки «Background jobs».
    pub(crate) fn background_ops(&self) -> impl Iterator<Item = &Operation> {
        self.ops.iter().filter(|op| op.background)
    }

    pub(crate) fn op(&self, key: u64) -> Option<&Operation> {
        self.ops.iter().find(|op| op.key == key)
    }

    pub(crate) fn op_mut(&mut self, key: u64) -> Option<&mut Operation> {
        self.ops.iter_mut().find(|op| op.key == key)
    }
}

impl McShell {
    /// Операція у вікні: стан, канали, переказ кнопок — одним шляхом.
    pub(crate) fn launch_operation(&mut self, launch: OpLaunch, cx: &mut Context<Self>) -> Option<u64> {
        // Запуск людиною без сесії — пояснення (SO-1.4); підхоплена операція
        // й порівняння — без нього.
        if matches!(launch, OpLaunch::Start { .. }) && !self.session_ready(cx) {
            return None;
        }
        let session = self.quiet()?;
        static KEYS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let key = KEYS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let (mirror, state, label, background, progress, requests) = match launch {
            OpLaunch::Start { start, kind, label, background, marks, multi } => {
                let started = session.start_operation(start, &label, background);
                cx.spawn(async move |_, _| started.drive.await).detach();
                let state = OpState { marks, multi, ..OpState::new(kind, started.mirror.cancel().clone()) };
                (Some(started.mirror), state, label, background, started.progress, Some(started.requests))
            }
            // Підхоплена: позначок свідомо нема — іншому вікну панель не
            // передати (EN-10.3); хід і ETA — від справжнього старту.
            OpLaunch::Adopted { mirror, info, progress, requests } => {
                let mut state = OpState::new(info.kind.into(), mirror.cancel().clone());
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                if let Some(started) = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(now.saturating_sub(info.started_at).max(0) as u64)) {
                    state.started = started;
                }
                state.suspended = info.suspended;
                mirror.cancel().set_suspended(info.suspended);
                (Some(mirror), state, info.label, info.background, progress, Some(requests))
            }
            OpLaunch::Compare { cancel, progress } => (None, OpState::new(OpKind::Compare, cancel), String::new(), false, progress, None),
        };
        let events = cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            let progress = progress.map(OpEvent::Progress);
            let requests: futures::stream::BoxStream<'static, OpEvent> = match requests {
                Some(requests) => requests.map(OpEvent::Ask).boxed(),
                None => futures::stream::empty().boxed(),
            };
            let mut events = futures::stream::select(progress, requests);
            while let Some(event) = events.next().await {
                let alive = this.update(cx, |this, cx| this.op_event(key, event, cx)).unwrap_or(false);
                if !alive {
                    break;
                }
            }
        });
        // Вікно операції — діалог під відкритими (TS-14): питання, що вже
        // на екрані, лишаються над ним.
        let progress = (!background).then(|| self.modals.show_beneath(Box::new(crate::modal::ProgressDialog { key, suspended: Default::default() })));
        // `zmc-cmd Copy` чекає кінця саме цієї операції (PT-7.6).
        let waiters = if matches!(state.kind, OpKind::Compare) { Vec::new() } else { std::mem::take(&mut self.session.op_claim) };
        self.session.ops.push(Operation { key, mirror, state, label, background, asks: Default::default(), shown: Vec::new(), progress, asked: 0, killed_at: None, waiters, _events: events });
        cx.notify();
        Some(key)
    }

    /// Подія операції `key`; `false` — операції вже нема.
    fn op_event(&mut self, key: u64, event: OpEvent, cx: &mut Context<Self>) -> bool {
        let Some(op) = self.session.op_mut(key) else { return false };
        match event {
            OpEvent::Ask(mc_session::OpAsk::Ask { request: number, ask }) => {
                // Kill уже зроблено: питання, бачене до нього, Opsbox закриє,
                // і повтор лише блимнув би (TS-1.7). Новіше — вже після Kill:
                // рушій питає про недописаний файл.
                if op.killed_at.is_some_and(|seen| number <= seen) {
                    return true;
                }
                op.asked = op.asked.max(number);
                // Питання операції відкрите одне: новіший номер означає, що
                // старіші закрито (відповіло інше вікно, поки цього не було).
                self.close_op_asks(key, number, false, cx);
                let Some(op) = self.session.op_mut(key) else { return false };
                // Той самий номер — те саме питання, повторене на новому
                // з'єднанні: замінити на місці, а не ставити друге.
                if let Some(queued) = op.asks.iter_mut().find(|(asked, _)| *asked == number) {
                    queued.1 = ask;
                    return true;
                }
                let shown = op.shown.iter().find(|(asked, _)| *asked == number).map(|(_, ticket)| *ticket);
                let background = op.background;
                if let Some(ticket) = shown {
                    // Старий діалог відповідав би мертвому з'єднанню: він
                    // зникає разом зі своїм каналом відповіді, тобто без
                    // відповіді, а новий стає на те саме місце.
                    let modal = self.request_modal(ask, background);
                    self.modals.replace(ticket, modal);
                } else if background {
                    // Показати зараз чи в чергу — за планом операції.
                    op.asks.push_back((number, ask));
                    self.show_waiting_asks(cx);
                } else {
                    let modal = self.request_modal(ask, false);
                    let ticket = self.modals.show(modal);
                    if let Some(op) = self.session.op_mut(key) {
                        op.shown.push((number, ticket));
                    }
                }
            }
            OpEvent::Ask(mc_session::OpAsk::Closed { request: number }) => {
                // Питання закрито не цим вікном: відповіло інше, операцію
                // скасовано чи вона скінчилась.
                self.close_op_asks(key, number, true, cx);
                self.show_waiting_asks(cx);
            }
            OpEvent::Progress(event) => {
                let state = &mut op.state;
                match event {
                    mc_fileops::Progress::Total(total) => state.total = total,
                    mc_fileops::Progress::TotalBytes(bytes) => state.bytes_total = bytes,
                    mc_fileops::Progress::Started { source, target, bytes } => {
                        state.current = source.to_string_lossy().into_owned();
                        state.target = target.to_string_lossy().into_owned();
                        state.file_bytes = bytes;
                        state.file_done = 0;
                        state.file_started = std::time::Instant::now();
                    }
                    mc_fileops::Progress::Bytes { file, overall } => {
                        state.file_done = file;
                        state.bytes_done = overall;
                    }
                    mc_fileops::Progress::Item { path, done } => {
                        if state.delete || state.current.is_empty() {
                            state.current = path.to_string_lossy().into_owned();
                        }
                        state.done = done;
                    }
                    mc_fileops::Progress::Failed { .. } => {}
                    mc_fileops::Progress::Finished { errors, aborted } => {
                        self.op_finished(key, errors, aborted, cx);
                        return false;
                    }
                }
            }
        }
        cx.notify();
        true
    }

    /// Кінець операції — одним шляхом: її питання геть, помилки людині,
    /// позначки, панелі, чекачі `zmc-cmd`, підсумок — забути в Opsbox.
    /// «Перервано» — з підсумку рушія: він бачить Abort у будь-якому своєму
    /// питанні й Kill.
    fn op_finished(&mut self, key: u64, errors: usize, aborted: bool, cx: &mut Context<Self>) {
        let Some(at) = self.session.ops.iter().position(|op| op.key == key) else { return };
        let op = self.session.ops.remove(at);
        for ticket in op.shown.iter().map(|(_, ticket)| *ticket).chain(op.progress) {
            self.dismiss(ticket, cx);
        }
        // Фонове завдання не перебиває відкритий діалог.
        if errors > 0 && (!op.background || self.can_show_modal()) {
            self.modals.message(op.state.kind.title(), format!("Errors: {errors}"));
        }
        for waiter in op.waiters {
            let _ = waiter.send(finished_reply(errors, aborted));
        }
        if let Some(mirror) = op.mirror {
            let forget = mirror.forget();
            cx.spawn(async move |_, _| forget.await).detach();
        }
        // Одиночна операція позначок не чіпає: `marks` — лише над
        // позначеними (codeReview260927 #68).
        self.fs_finish(op.state.marks.as_ref(), errors, aborted, cx);
    }

    /// Opsbox перезапускався (P-4.8): операцій вікна в ньому вже нема —
    /// кожна кінчається помилкою, як Runs у `runs_lost`: вікно прогресу й
    /// питання геть, чекачі `zmc-cmd` дістають відмову, людина — пояснення.
    /// Порівняння каталогів іде в Pult і лишається.
    pub(crate) fn ops_lost(&mut self, cx: &mut Context<Self>) {
        let (lost, kept): (Vec<Operation>, Vec<Operation>) = std::mem::take(&mut self.session.ops).into_iter().partition(|op| op.mirror.is_some());
        self.session.ops = kept;
        if lost.is_empty() {
            return;
        }
        for op in lost {
            for ticket in op.shown.iter().map(|(_, ticket)| *ticket).chain(op.progress) {
                self.dismiss(ticket, cx);
            }
            for waiter in op.waiters {
                let _ = waiter.send(crate::cmd_server::Reply::fail(mc_cmd::protocol::Status::Failed, "the operation is lost: Opsbox restarted"));
            }
        }
        self.modals.message("Operation", "Opsbox restarted: the operations that were running are lost.");
        self.refresh_both(cx);
    }

    /// Питання операції `key` з номером, меншим за `number` (`closed` — і
    /// з ним самим), — геть: у черзі й показані, без відповіді.
    fn close_op_asks(&mut self, key: u64, number: u64, closed: bool, cx: &mut Context<Self>) {
        let Some(op) = self.session.op_mut(key) else { return };
        let gone = |asked: u64| asked < number || (closed && asked == number);
        op.asks.retain(|(asked, _)| !gone(*asked));
        let tickets: Vec<crate::modals::Ticket> = op.shown.iter().filter(|(asked, _)| gone(*asked)).map(|(_, ticket)| *ticket).collect();
        op.shown.retain(|(asked, _)| !gone(*asked));
        for ticket in tickets {
            self.dismiss(ticket, cx);
        }
    }

    /// Kill і Abort — прапорець дзеркала (TS-1.7): є з'єднання — `cancel`
    /// іде одразу, нема — на підключенні. Питання закриває Opsbox; вікно
    /// знімає свої вже зараз — відповідати на них нема чого — і не показує
    /// їхніх повторів. Нове питання рушія після Kill — показує.
    pub(crate) fn kill_operation(&mut self, key: u64, cx: &mut Context<Self>) {
        let Some(op) = self.session.op_mut(key) else { return };
        op.killed_at = Some(op.asked);
        match &op.mirror {
            Some(mirror) => mirror.abort(),
            None => op.state.cancel.cancel(),
        }
        op.asks.clear();
        let shown = std::mem::take(&mut op.shown);
        for (_, ticket) in shown {
            self.dismiss(ticket, cx);
        }
    }

    /// Питання фонових операцій, що чекали вільного екрана.
    pub(crate) fn show_waiting_asks(&mut self, cx: &mut Context<Self>) {
        if !self.can_show_modal() {
            return;
        }
        let Some(op) = self.session.ops.iter_mut().find(|op| !op.asks.is_empty()) else { return };
        let (key, (number, request)) = (op.key, op.asks.pop_front().expect("питання є"));
        let modal = self.request_modal(request, true);
        let ticket = self.modals.show(modal);
        if let Some(op) = self.session.op_mut(key) {
            op.shown.push((number, ticket));
        }
        cx.notify();
    }

    pub(crate) fn make_dir(&mut self, _: &MakeDir, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.fs_allowed(crate::fsop::FsCommand::MkDir, None, cx) {
            return;
        }
        // `auto_fill_mkdir_name` (за замовчуванням увімкнено): ім'я під
        // курсором, якщо це не `..` (`cmd.c:750`).
        let name = self
            .list(self.active)
            .selected()
            .filter(|e| !e.is_parent && self.conf.config().options.mkdir_autoname)
            .map(|e| e.display_name())
            .unwrap_or_default();
        self.show_dialog(crate::field_dialogs::MakeDirDialog {
            input: self.history_input(name, 40, "mc.fm.mkdir"),
        });
        cx.notify();
    }

    /// F8 (F-3.1): діє на позначені, інакше — на запис під курсором (I-12.4).
    pub(crate) fn delete(&mut self, _: &Delete, _w: &mut Window, cx: &mut Context<Self>) {
        self.delete_entries(false, cx);
    }

    /// `single` — лише запис під курсором (`DeleteSingle`, Shift+F8).
    pub(crate) fn delete_entries(&mut self, single: bool, cx: &mut Context<Self>) {
        if !self.fs_allowed(crate::fsop::FsCommand::Write, None, cx) {
            return;
        }
        let targets = self.operation_targets(single);
        if targets.is_empty() {
            self.refuse_parent(single, cx);
            return;
        }
        let prompt = operate_prompt("Delete", &targets, true);
        if self.conf.config().confirm.delete {
            // `safe_delete`: фокус на No (`query_set_sel (1)`).
            self.modals.show(crate::query::QueryDialog::new("Delete", prompt, &["&Yes", "&No"], usize::from(self.conf.config().options.safe_delete), true, move |this, answer, _, cx| {
                if answer == Some(0) { this.start_delete(targets, single, cx); }
            }).boxed());
        } else {
            self.start_delete(targets, single, cx);
        }
        cx.notify();
    }

    /// `single` — Shift+F8: позначок не чіпає (`fs_origin`).
    pub(crate) fn start_delete(&mut self, targets: Vec<Target>, single: bool, cx: &mut Context<Self>) {
        // Запит «Delete» уже знято тим, хто відповів на нього (`answer_query`).
        // I-12.1, P-6.5: сама робота — в Opsbox; UI лише читає канал. Delete
        // у фон не йде, як у MC (`do_bg` лише з діалогу Copy/Move).
        let marks = self.marks_target(&targets).filter(|_| !single);
        let label = format!("Delete: {}", self.list(self.active).cwd.display());
        let start = mc_session::OpStart::Delete { targets: targets.into_iter().map(|t| t.path).collect() };
        self.launch_operation(OpLaunch::Start { start, kind: OpKind::Delete, label, background: false, marks, multi: true }, cx);
    }

    /// F7: каталог створює Opsbox, панель перечитується потім, курсор — на
    /// новий каталог. З батьками на всіх видах, наявний каталог — помилка,
    /// як у MC (SPEC transitions TS-9.2).
    pub(crate) fn make_dir_vfs(&mut self, dir: mc_vfs::VfsPath, name: String, cx: &mut Context<Self>) {
        // Абсолютний шлях — ціль деінде: її теж перевіряє таблиця (SO-5.2).
        if let Some(parent) = dir.parent()
            && !self.fs_allowed(crate::fsop::FsCommand::MkDir, Some(&parent), cx)
        {
            return;
        }
        let side = self.active;
        // Курсор на новий каталог — лише якщо панель стоїть там, де він
        // створився; з батьками (`x/y/z`) — на перший новий (`x`).
        let cwd = self.list(side).cwd.clone();
        let mut first = dir.clone();
        while let Some(parent) = first.parent().filter(|parent| *parent != cwd) {
            first = parent;
        }
        let first = if first.parent().as_ref() == Some(&cwd) { first } else { dir.clone() };
        let panel = first.parent().map(|parent| crate::targets::Target::ContentDir(self.content(side).id, parent));
        let created = first.file_name().unwrap_or_else(|| std::ffi::OsString::from(&name));
        // Робота — задачею з заглушкою (SO-5.5); бік — з адресата після
        // відповіді (B-140), перечитуються обидві панелі.
        self.run_fs_task(cx, move |host, this, mut cx| async move {
            let result = host.files().create_dir(&dir, true).reply.await.map(drop);
            this.update(&mut cx, |this, cx| {
                match result {
                    Ok(()) => {
                        if let Some(side) = panel.as_ref().and_then(|panel| this.target_side(panel)) {
                            this.select_after_load(side, Some(created));
                        }
                    }
                    Err(err) => {
                        // `zmc-cmd MakeDir` чекає кінця: помилка — йому теж (CI-2.7).
                        for waiter in this.session.op_waiters.drain(..) {
                            waiter.fail(format!("Cannot create directory: {err}"));
                        }
                        this.modals.error(format!("Cannot create directory\n{}\n{err}", dir.display()));
                    }
                }
                this.fs_finish(None, 0, false, cx);
            });
        });
    }

    pub(crate) fn copy(&mut self, _: &Copy, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_copy_dialog(mc_fileops::Mode::Copy, cx);
    }

    pub(crate) fn move_(&mut self, _: &Move, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_copy_dialog(mc_fileops::Mode::Move, cx);
    }

    pub(crate) fn open_copy_dialog(&mut self, mode: mc_fileops::Mode, cx: &mut Context<Self>) {
        self.open_copy_dialog_for(mode, false, cx);
    }

    /// `single` — лише запис під курсором (`CopySingle`, `MoveSingle`).
    pub(crate) fn open_copy_dialog_for(&mut self, mode: mc_fileops::Mode, single: bool, cx: &mut Context<Self>) {
        // З архіву можна копіювати, але не переносити: він лише для читання.
        if mode == mc_fileops::Mode::Move && !self.fs_allowed(crate::fsop::FsCommand::Write, None, cx) {
            return;
        }
        let sources = self.operation_targets(single);
        if sources.is_empty() {
            self.refuse_parent(single, cx);
            return;
        }
        // F-3.1: призначення за замовчуванням — каталог іншої панелі, з `/` у
        // кінці, як у `do_confirm_copy_move` (`file.c:1960`): тоді зниклий
        // каталог призначення не перетворить копію на перейменування.
        // Shift+F5 / Shift+F6 (`force_single`) — ім'я самого файла: копія чи
        // нове ім'я поруч (`do_confirm_copy_move`, `file.c:1951`); відносна
        // ціль рахується від каталогу панелі.
        // Ім'я — як у списку (`fe->fname`, `file.c:1812`): у панелізованому
        // `sub/a.txt`, а не `a.txt`, інакше Shift+F6 переніс би файл у корінь
        // списку. Інша панель у Info чи Quick view каталогу не показує — тоді
        // каталог активної (`file.c:1954`).
        let target = if single {
            self.list(self.active)
                .selected()
                .filter(|e| !e.is_parent)
                .map(|e| e.name.to_string_lossy().into_owned())
                .or_else(|| sources[0].path.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_default()
        } else {
            let side = if self.mode(self.active.other()) == crate::navigation::PanelMode::Listing {
                self.active.other()
            } else {
                self.active
            };
            let mut target = self.list(side).cwd.display();
            if !target.ends_with('/') {
                target.push('/');
            }
            target
        };
        // Типова маска — `*`, а без шаблонів shell — `^(.*)$`, як у MC
        // (`filegui.c:1383`): `*` як регулярний вираз не розбирається (R-11).
        let options = self.copy_options();
        let mask = if options.shell_patterns { "*" } else { "^(.*)$" };
        let dialog = crate::copy_dialog::CopyMoveDialog::new(mode, sources, single, self.history_input(mask, 20, "input-def"), self.history_input(target, 50, "input2"), options);
        self.show_dialog(dialog);
        cx.notify();
    }

    /// Опції копіювання, з якими відкривається діалог Copy / Move.
    pub(crate) fn copy_options(&self) -> mc_fileops::Options {
        mc_fileops::Options {
            // `easy_patterns`: маска типово — shell-патерн.
            shell_patterns: self.conf.config().options.shell_patterns,
            cloning: self.conf.config().options.file_cloning,
            preallocate: self.conf.config().options.preallocate_space,
            confirm_overwrite: self.conf.config().confirm.overwrite,
            ..mc_fileops::Options::default()
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_copy(
        &mut self,
        mode: mc_fileops::Mode,
        sources: Vec<Target>,
        target: mc_vfs::VfsPath,
        masks: mc_fileops::Masks,
        options: mc_fileops::Options,
        background: bool,
        origin: crate::fsop::Origin,
        cx: &mut Context<Self>,
    ) {
        // I-12.6: перейменування в межах однієї ФС робить сама задача —
        // з питанням про перезапис, як `move_file_file` MC. Діалог Copy /
        // Move уже знято тим, хто його віддав сюди (`dialog_ok`).
        // `do_background`: завдання в списку «Background jobs», без вікна
        // прогресу; підпис — `op_names: каталог панелі`.
        // Підпис і позначки — з панелі, з якої почали (SO-5.4), а не з
        // активної в мить відповіді.
        let kind: OpKind = mode.into();
        let label = format!("{}: {}", kind.title(), origin.dir.display());
        let marks = origin.marks;
        // P-6.5: робота — в Opsbox; UI лише читає канали.
        let multi = sources.len() > 1 || sources.first().is_some_and(|source| source.is_dir);
        let start = mc_session::OpStart::Copy { sources: sources.into_iter().map(|t| t.path).collect(), target, mode, masks, options };
        self.launch_operation(OpLaunch::Start { start, kind, label, background, marks, multi }, cx);
    }

    /// Питання задачі операції — діалогом. Діалог лише відповідає: Abort
    /// перериває операцію сам рушій, що питав.
    fn request_modal(&self, request: mc_fileops::Request, background: bool) -> Box<dyn crate::dialog::Dialog> {
        match request {
            mc_fileops::Request::Conflict { source, target, reply } => {
                crate::op_dialogs::ConflictDialog::new(source, target, self.conf.config().options.safe_overwrite, background, reply).boxed()
            }
            mc_fileops::Request::Error { text, reply } => crate::op_dialogs::OpErrorDialog::new(text, reply).boxed(),
            // Питання задачі (SPEC §45.3). «Incomplete file was retrieved» —
            // як MC (`file.c:2927`), фокус на Keep; ціль лише для читання —
            // як `mv`, з «для всіх».
            mc_fileops::Request::Query { kind, text, reply } => {
                let (title, buttons, focus): (&'static str, &'static [&'static str], usize) = match kind {
                    mc_fileops::QueryKind::Incomplete => ("Copy", &["&Delete", "&Keep"], 1),
                    mc_fileops::QueryKind::ReadOnly => ("Move", &["&Yes", "&No", "A&ll", "Non&e", "&Abort"], 1),
                    mc_fileops::QueryKind::Failed => ("Error", &["&Skip", "&Abort"], 0),
                };
                // Esc — явна відсутня відповідь; зняття ззовні — жодної
                // (SPEC transitions TS-1.5).
                crate::query::QueryDialog::ended(title, format!("{}{text}", if background { "Background process:\n" } else { "" }), buttons, focus, true, {
                    let reply = crate::cmd_server::InputReply::new(reply);
                    move |_, answer, end, _, _| {
                        if end != crate::dialog::DialogEnd::Dismissed {
                            reply.send(answer.unwrap_or(mc_fileops::QUERY_NO_ANSWER));
                        }
                    }
                }).boxed()
            }
            // `real_query_recursive` (`file.c:978`); `safe_delete` — фокус на No.
            mc_fileops::Request::Recursive { path, reply } => crate::query::QueryDialog::ended("Delete", format!(
                    "{}Directory\n{}\nis not empty.\nDelete it recursively?",
                    if background { "Background process:\n" } else { "" },
                    path.display()
                ), &["&Yes", "&No", "A&ll", "Non&e", "&Abort"], usize::from(self.conf.config().options.safe_delete), true, { let reply = crate::cmd_server::RecursiveReply(
                    std::rc::Rc::new(std::cell::RefCell::new(Some(reply))),
                ); move |_, answer, end, _, _| {
                    use mc_fileops::Recursive::*;
                    if end != crate::dialog::DialogEnd::Dismissed {
                        reply.send(match answer { Some(0) => Yes, Some(1) => No, Some(2) => All, Some(3) => None, _ => Abort });
                    }
                } }).boxed(),
        }
    }

    /// Кнопка вікна операції `key` (клавіша чи миша): Skip, Suspend
    /// (Continue), Abort — у порядку малювання (EN-12.1).
    pub(crate) fn press_operation(&mut self, key: u64, id: usize, cx: &mut Context<Self>) {
        let Some(op) = self.session.op_mut(key) else { return };
        match id {
            0 => op.state.cancel.skip(),
            1 => {
                op.state.suspended = !op.state.suspended;
                op.state.cancel.set_suspended(op.state.suspended);
            }
            _ => {
                self.kill_operation(key, cx);
                return;
            }
        }
        cx.notify();
    }

    /// Порядок прапорців у діалозі — як у MC: від setuid до «інші виконують».
    pub(crate) const CHMOD_BITS: [(u32, &'static str); 12] = [
        (0o4000, "set &user ID on execution"),
        (0o2000, "set &group ID on execution"),
        (0o1000, "stick&y bit"),
        (0o0400, "&read by owner"),
        (0o0200, "&write by owner"),
        (0o0100, "e&xecute/search by owner"),
        (0o0040, "rea&d by group"),
        (0o0020, "write by grou&p"),
        (0o0010, "execu&te/search by group"),
        (0o0004, "read &by others"),
        (0o0002, "wr&ite by others"),
        (0o0001, "execute/searc&h by others"),
    ];

    /// Підписи полів правої рамки (`file_info_labels`, `chmod.c:93`).
    pub(crate) const CHMOD_LABELS: [&'static str; 4] = [
        "Name:",
        "Permissions (octal):",
        "Owner name:",
        "Group name:",
    ];

    /// Ширини нутрощів двох рамок Chmod (`chmod_dlg_create`): ліва — за
    /// найдовшим прапорцем, права — за найдовшим підписом або іменем файлу.
    /// Коли разом не влазять, стискається права.
    pub(crate) fn chmod_boxes(&self, name: &str, columns: usize) -> (usize, usize) {
        let perm = Self::CHMOD_BITS
            .iter()
            // `str_term_width1` рахує й `&` гарячої літери — через це рамка MC
            // на знакомісце ширша за найдовший підпис.
            .map(|(_, label)| mc_text::display_width(label))
            .max()
            .unwrap_or(0)
            // `check_perm_len += 1 + 3 + 1` — зірочка, `[x]` і пробіл.
            + 5;
        let mut file = Self::CHMOD_LABELS
            .iter()
            .map(|label| mc_text::display_width(label) + 2)
            .max()
            .unwrap_or(0)
            .max(mc_text::display_width(name) + 2);
        let available = columns.saturating_sub(6);
        if perm + file + 5 > available {
            file = available.saturating_sub(perm + 5);
        }
        (perm, file)
    }

    pub(crate) fn change_mode(&mut self, _: &ChangeMode, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.fs_allowed(crate::fsop::FsCommand::Attrs, None, cx) {
            return;
        }
        let targets: Vec<mc_vfs::VfsPath> = self.operation_targets(false).into_iter().map(|t| t.path).collect();
        if targets.is_empty() {
            return;
        }
        self.attrs_begin();
        self.chmod_next(targets, cx);
    }

    /// `try_chmod`, `try_chown` (`chmod.c:392`, `chown.c:269`): `op`
    /// повторюється, поки не вдасться або людина не відповість на запит
    /// `file_error` (`file.c:3759`) — Ignore, Ignore all (до кінця команди
    /// більше не питати), Retry, Abort.
    pub(crate) async fn try_fs<E: std::fmt::Display, F: std::future::Future<Output = Result<(), E>>>(
        this: &WorldShell,
        cx: &mut gpui::AsyncApp,
        what: &str,
        path: &mc_vfs::VfsPath,
        mut op: impl FnMut() -> F,
    ) -> Attempt {
        Self::try_fs_titled(this, cx, path, || {
            let done = op();
            async move { done.await.map_err(|err| (what.to_string(), err.to_string())) }
        })
        .await
    }

    /// `try_fs`, де назву запиту (`Cannot chmod`, `Cannot chown`) дає сама
    /// помилка: атрибути одним викликом (bigjob opsbox-protocol PT-6.17).
    pub(crate) async fn try_fs_titled<F: std::future::Future<Output = Result<(), (String, String)>>>(
        this: &WorldShell,
        cx: &mut gpui::AsyncApp,
        path: &mc_vfs::VfsPath,
        mut op: impl FnMut() -> F,
    ) -> Attempt {
        loop {
            let Err((what, err)) = op().await else {
                return Attempt::Done;
            };
            // MC називає файл коротко (`x_basename`).
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let (reply, answer) = futures::channel::oneshot::channel();
            // Запит лягає поверх заглушки очікування (`run_fs_task`).
            let asked = this.update(cx, |this, cx| {
                if this.attrs_ignore_all() {
                    this.attrs_error();
                    return None;
                }
                let ticket = this.modals.show(crate::op_dialogs::OpErrorDialog::new(format!("{what}\n{name}\n{err}"), reply).boxed());
                cx.notify();
                Some(ticket)
            });
            let ticket = match asked {
                Some(Some(ticket)) => ticket,
                Some(None) => return Attempt::Ignored,
                // Вікна нема чи сесію змінено: далі не йти.
                None => {
                    this.update(cx, |this, _| this.attrs_abort());
                    return Attempt::Abort;
                }
            };
            let answer = answer.await.unwrap_or(mc_fileops::OnError::Abort);
            // Відповідь людини вже зняла запит; якщо він лишився — знімається
            // за квитком, і екран знову тримає заглушка.
            this.update(cx, |this, cx| {
                this.dismiss(ticket, cx);
                cx.notify();
            });
            match answer {
                mc_fileops::OnError::Retry => {}
                mc_fileops::OnError::Skip => {
                    this.update(cx, |this, _| this.attrs_error());
                    return Attempt::Ignored;
                }
                mc_fileops::OnError::IgnoreAll => {
                    this.update(cx, |this, _| {
                        this.attrs_set_ignore_all();
                        this.attrs_error();
                    });
                    return Attempt::Ignored;
                }
                mc_fileops::OnError::Abort => {
                    this.update(cx, |this, _| this.attrs_abort());
                    return Attempt::Abort;
                }
            }
        }
    }

    /// Власник і група (Chown); `None` — не міняти.
    pub(crate) fn owner_attributes((uid, gid): (Option<u32>, Option<u32>)) -> mc_vfs::Attributes {
        mc_vfs::Attributes { uid, gid, ..mc_vfs::Attributes::default() }
    }

    /// Власник і група одним `setAttributes`; збій кроку — помилка.
    fn chown_file(host: &mc_session::Session, path: &mc_vfs::VfsPath, owner: (Option<u32>, Option<u32>)) -> impl std::future::Future<Output = mc_vfs::VfsResult<()>> + 'static + use<> {
        let set = host.files().set_attributes(path, &Self::owner_attributes(owner));
        async move { set.await.and_then(Self::first_failure) }
    }

    /// Точні права (Chmod, Chown з правами).
    pub(crate) fn mode_attributes(mode: u32) -> mc_vfs::Attributes {
        mc_vfs::Attributes { mode: Some(mc_vfs::ModeMasks::exact(mode)), ..mc_vfs::Attributes::default() }
    }

    /// Відповідь `set_attributes` з одним кроком: його збій — помилка.
    pub(crate) fn first_failure((_, failures): (mc_vfs::Meta, Vec<mc_vfs::AttributeFailure>)) -> mc_vfs::VfsResult<()> {
        match failures.into_iter().next() {
            Some(failure) => Err(failure.error),
            None => Ok(()),
        }
    }

    /// Відповідь `set_attributes` (PT-6.15) — для запиту: перший збій
    /// кроку з назвою MC (`Cannot chown`, `Cannot chmod`); помилка самого
    /// вузла — назвою першого заданого кроку.
    pub(crate) fn attrs_outcome(attributes: &mc_vfs::Attributes, set: mc_vfs::VfsResult<(mc_vfs::Meta, Vec<mc_vfs::AttributeFailure>)>) -> Result<(), (String, String)> {
        let title = |step| match step {
            mc_vfs::AttributeStep::Owner => "Cannot chown",
            mc_vfs::AttributeStep::Mode => "Cannot chmod",
            mc_vfs::AttributeStep::Times => "Cannot set times",
        };
        match set {
            Ok((_, failures)) => match failures.first() {
                None => Ok(()),
                Some(failure) => Err((title(failure.step).to_string(), failure.error.to_string())),
            },
            Err(err) => {
                let step = if attributes.has_owner() { mc_vfs::AttributeStep::Owner } else { mc_vfs::AttributeStep::Mode };
                Err((title(step).to_string(), err.to_string()))
            }
        }
    }

    /// `file_error_message` (`util.c:85`): помилка на єдиному чи останньому
    /// файлі — без повтору й без «далі», повним шляхом; після «Ignore all»
    /// (`ignore`) — без повідомлення. Помилка рахується для кінця команди.
    pub(crate) fn file_error_message(
        this: &WorldShell,
        cx: &mut gpui::AsyncApp,
        what: &str,
        path: &mc_vfs::VfsPath,
        err: impl std::fmt::Display,
        ignore: bool,
    ) {
        let body = format!("{what}\n{}\n{err}", path.display());
        this.update(cx, |this, cx| {
            this.attrs_error();
            if !ignore {
                this.modals.error(body);
            }
            cx.notify();
        });
    }

    /// Власник і група запису: на сервері — імена з сервера.
    fn owner_names(&self, meta: &mc_vfs::Meta) -> (String, String) {
        (
            meta.user.clone().unwrap_or_else(|| self.host_facts().user_name(meta.uid)),
            meta.group.clone().unwrap_or_else(|| self.host_facts().group_name(meta.gid)),
        )
    }

    /// Підписи правої рамки Chown (`chown_refresh`, `chown.c:124`).
    pub(crate) const CHOWN_LABELS: [&'static str; 5] = [
        "Name",
        "Owner name",
        "Group name",
        "Size",
        "Permission",
    ];

    /// `B_ENTER`: застосувати показаний режим до поточного файлу і перейти
    /// до наступного позначеного; на останньому — закрити діалог.
    pub(crate) fn chmod_set_current(&mut self, mut queue: Vec<mc_vfs::VfsPath>, mode: u32, initial: u32, cx: &mut Context<Self>) {
        if queue.is_empty() {
            return;
        }
        let (path, changed, mode) = (queue.remove(0), mode != initial, mode & 0o7777);
        let rest = queue;
        // Режим не міняли — файл лишається як є (`mode_change`, `chmod.c:538`):
        // подивитись права чужого файла й натиснути Enter — не помилка.
        if !changed {
            self.chmod_next(rest, cx);
            return;
        }
        self.run_fs_task(cx, move |host, this, mut cx| async move {
            // Єдиний чи останній файл — просте повідомлення, якщо раніше не
            // відповіли Ignore all; з кількох — запит із повтором, Abort
            // зупиняє решту (`chmod_cmd`).
            let go_on = if rest.is_empty() {
                let ignore = this.update(&mut cx, |this, _| this.attrs_ignore_all()).unwrap_or(false);
                if let Err(err) = host.files().set_attributes(&path, &Self::mode_attributes(mode)).await.and_then(Self::first_failure) {
                    Self::file_error_message(&this, &mut cx, "Cannot chmod", &path, err, ignore);
                }
                true
            } else {
                Self::try_fs(&this, &mut cx, "Cannot chmod", &path, || {
                    let set = host.files().set_attributes(&path, &Self::mode_attributes(mode));
                    async move { set.await.and_then(Self::first_failure) }
                })
                .await
                    != Attempt::Abort
            };
            this.update(&mut cx, |this, cx| this.chmod_next(if go_on { rest } else { Vec::new() }, cx));
        });
    }

    /// `B_SETALL` / `B_MARKED` / `B_SETMRK` / `B_CLRMRK`: зібрати маски і
    /// прогнати їх по всіх позначених, що лишилися (`apply_mask`).
    pub(crate) fn chmod_apply_mask(&mut self, kind: ChmodMask, queue: Vec<mc_vfs::VfsPath>, mode: u32, marked: [bool; 12], cx: &mut Context<Self>) {
        let (mut and_mask, mut or_mask) = (u32::MAX, 0u32);
        for (index, (bit, _)) in Self::CHMOD_BITS.iter().enumerate() {
            let on = mode & bit != 0;
            match kind {
                ChmodMask::SetAll => {
                    if on {
                        or_mask |= bit;
                    } else {
                        and_mask &= !bit;
                    }
                }
                ChmodMask::MarkedAll if marked[index] => {
                    if on {
                        or_mask |= bit;
                    } else {
                        and_mask &= !bit;
                    }
                }
                ChmodMask::SetMarked if marked[index] => or_mask |= bit,
                ChmodMask::ClearMarked if marked[index] => and_mask &= !bit,
                _ => {}
            }
        }
        self.run_fs_task(cx, move |host, this, mut cx| async move {
            // Маски — в один `setAttributes` на файл (bigjob opsbox-protocol
            // PT-6.17): старі права бере сам хост, без `metadata` заради них.
            let attributes = mc_vfs::Attributes { mode: Some(mc_vfs::ModeMasks { and: and_mask, or: or_mask }), ..mc_vfs::Attributes::default() };
            for path in queue {
                if this.cancelled() {
                    break;
                }
                let attempt = Self::try_fs(&this, &mut cx, "Cannot chmod", &path, || {
                    let set = host.files().set_attributes(&path, &attributes);
                    async move {
                        match set.await {
                            // Файл зник — наступний, як у MC.
                            Err(mc_vfs::VfsError::NotFound) => Ok(()),
                            set => set.and_then(Self::first_failure),
                        }
                    }
                })
                .await;
                if attempt == Attempt::Abort {
                    break;
                }
            }
            this.update(&mut cx, |this, cx| this.chmod_finish(cx));
        });
    }

    /// Показати діалог для наступного файлу черги або закрити його. Права —
    /// цілі симлінка, як `mc_stat` (`chmod.c:520`, codeReview261006 #3): їх і
    /// міняє запис.
    fn chmod_next(&mut self, queue: Vec<mc_vfs::VfsPath>, cx: &mut Context<Self>) {
        let Some(next) = queue.first().cloned() else {
            self.chmod_finish(cx);
            return;
        };
        self.call_result(self.link_target(), crate::call::Call::action().wait(),
            move |host| async move { host.files().metadata(&next, true).await.ok() },
            move |this, meta, cx| this.chmod_show(queue, meta, cx),
            cx,
        );
    }

    fn chmod_show(&mut self, queue: Vec<mc_vfs::VfsPath>, meta: Option<mc_vfs::Meta>, cx: &mut Context<Self>) {
        let Some(meta) = meta else {
            let mut queue = queue;
            queue.remove(0);
            self.chmod_next(queue, cx);
            return;
        };
        let (owner, group) = self.owner_names(&meta);
        // MC тримає в `ch_mode` увесь `st_mode` — тому в полі видно `100644`.
        self.show_dialog(crate::attr_dialogs::ChmodDialog::new(queue, meta.mode, owner, group));
        cx.notify();
    }

    pub(crate) fn chmod_finish(&mut self, cx: &mut Context<Self>) {
        self.file_attrs_finish(cx);
    }

    pub(crate) fn change_own(&mut self, _: &ChangeOwn, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.fs_allowed(crate::fsop::FsCommand::Attrs, None, cx) {
            return;
        }
        let targets: Vec<mc_vfs::VfsPath> = self.operation_targets(false).into_iter().map(|t| t.path).collect();
        if targets.is_empty() {
            return;
        }
        self.attrs_begin();
        self.chown_show(targets, cx);
    }

    /// Показати діалог для першого файлу черги або закрити його.
    fn chown_show(&mut self, queue: Vec<mc_vfs::VfsPath>, cx: &mut Context<Self>) {
        let Some(path) = queue.first().cloned() else {
            self.chown_finish(cx);
            return;
        };
        self.call_result(self.link_target(), crate::call::Call::action().wait(),
            // Списки — користувачі й групи тієї машини, де лежить файл.
            move |host| async move { (host.files().metadata(&path, true).await.ok(), host.files().owner_tables(&path).await.unwrap_or_else(|err| {
                    log::warn!("owner tables: {err}");
                    Default::default()
                })) },
            move |this, (meta, tables), cx| this.chown_dialog(queue, meta, tables, cx),
            cx,
        );
    }

    fn chown_dialog(
        &mut self,
        queue: Vec<mc_vfs::VfsPath>,
        meta: Option<mc_vfs::Meta>,
        (all_users, all_groups): (IdNames, IdNames),
        cx: &mut Context<Self>,
    ) {
        let Some(path) = queue.first() else {
            return;
        };
        let Some(meta) = meta else {
            let mut queue = queue;
            queue.remove(0);
            self.chown_show(queue, cx);
            return;
        };
        // MC ставить першим пунктом «невідомого» власника, решту сортує.
        let mut users = vec![(u32::MAX, "<Unknown user>".to_string())];
        users.extend(all_users);
        users[1..].sort_by(|a, b| a.1.cmp(&b.1));
        let mut groups = vec![(u32::MAX, "<Unknown group>".to_string())];
        groups.extend(all_groups);
        groups[1..].sort_by(|a, b| a.1.cmp(&b.1));
        let (owner, group_name) = self.owner_names(&meta);
        let user = users.iter().position(|(id, _)| *id == meta.uid).unwrap_or(0);
        let group = groups.iter().position(|(id, _)| *id == meta.gid).unwrap_or(0);
        let info = [
            path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            owner,
            group_name,
            mc_panel::size_trunc(meta.size, 17),
            mc_panel::mode_string(meta.mode),
        ];
        self.show_dialog(crate::attr_dialogs::ChownDialog::new(queue, users, groups, user, group, info));
        cx.notify();
    }

    /// `B_ENTER`: застосувати вибір до поточного файлу і перейти до наступного.
    pub(crate) fn chown_set_current(&mut self, mut queue: Vec<mc_vfs::VfsPath>, uid: u32, gid: u32, cx: &mut Context<Self>) {
        if queue.is_empty() {
            return;
        }
        let path = queue.remove(0);
        let rest = queue;
        self.run_fs_task(cx, move |host, this, mut cx| async move {
            let owner = Self::owner_ids(uid, gid);
            // Єдиний чи останній файл — просте повідомлення (`chown_cmd`).
            let go_on = if rest.is_empty() {
                // «Ignore all» діє й на останньому файлі (SO-5.6).
                let ignore = this.update(&mut cx, |this, _| this.attrs_ignore_all()).unwrap_or(false);
                if let Err(err) = host.files().set_attributes(&path, &Self::owner_attributes(owner)).await.and_then(Self::first_failure) {
                    Self::file_error_message(&this, &mut cx, "Cannot chown", &path, err, ignore);
                }
                true
            } else {
                Self::try_fs(&this, &mut cx, "Cannot chown", &path, || Self::chown_file(&host, &path, owner)).await != Attempt::Abort
            };
            this.update(&mut cx, |this, cx| this.chown_show(if go_on { rest } else { Vec::new() }, cx));
        });
    }

    /// `B_SETALL` / `B_SETUSR` / `B_SETGRP`: прогнати вибір по всій черзі.
    pub(crate) fn chown_apply_all(&mut self, queue: Vec<mc_vfs::VfsPath>, uid: Option<u32>, gid: Option<u32>, cx: &mut Context<Self>) {
        self.run_fs_task(cx, move |host, this, mut cx| async move {
            for path in queue {
                if this.cancelled() || Self::try_fs(&this, &mut cx, "Cannot chown", &path, || Self::chown_file(&host, &path, (uid, gid))).await == Attempt::Abort {
                    break;
                }
            }
            this.update(&mut cx, |this, cx| this.chown_finish(cx));
        });
    }

    /// `u32::MAX` означає «не чіпати» — так само як `(uid_t) -1` у `chown(2)`.
    pub(crate) fn owner_ids(uid: u32, gid: u32) -> (Option<u32>, Option<u32>) {
        ((uid != u32::MAX).then_some(uid), (gid != u32::MAX).then_some(gid))
    }

    pub(crate) fn chown_finish(&mut self, cx: &mut Context<Self>) {
        self.file_attrs_finish(cx);
    }

    /// `do_link` (`cmd.c:303`): жорсткому — порожнє поле; символьним —
    /// повний шлях файлу (для відносного — від каталогу іншої панелі,
    /// `diff_two_paths`) і те саме ім'я в каталозі іншої панелі.
    pub(crate) fn open_link_dialog(&mut self, kind: LinkKind, cx: &mut Context<Self>) {
        // Лише джерело: ціль вирішує людина, її перевіряє `make_link`.
        if !self.fs_allowed(crate::fsop::FsCommand::Link, None, cx) {
            return;
        }
        let Some(entry) = self.list(self.active).selected() else {
            return;
        };
        let name = entry.display_name();
        let source = self.list(self.active).cwd.join(&name);
        let other = self.list(self.active.other()).cwd.clone();
        // На сервері ціль посилання — шлях там, а не синтаксис VFS.
        let inner = |path: &mc_vfs::VfsPath| match path {
            mc_vfs::VfsPath::Sftp { path, .. } | mc_vfs::VfsPath::Ops { path, .. } => path.clone(),
            other => other.display(),
        };
        let existing = match (kind, source.as_local(), other.as_local()) {
            (LinkKind::SymbolicRelative, Some(source), Some(other)) => diff_two_paths(other, source),
            _ => inner(&source),
        };
        // Типова ціль — з іншої панелі, лише коли вона на тій самій файловій
        // системі: локальний шлях на панелі сервера нікуди б не вів.
        let cwd = self.list(self.active).cwd.clone();
        let same = cwd.space() == other.space();
        let target = match kind {
            LinkKind::Hard => String::new(),
            _ => inner(&if same { other.clone() } else { cwd }.join(&name)),
        };
        self.show_dialog(crate::field_dialogs::MakeLinkDialog {
            kind,
            name,
            existing: self.history_input(existing, 58, "input-2"),
            target: self.history_input(target, 58, "input-1"),
        });
        cx.notify();
    }

    pub(crate) fn link(&mut self, _: &Link, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_link_dialog(LinkKind::Hard, cx);
    }

    pub(crate) fn link_symbolic(&mut self, _: &LinkSymbolic, _w: &mut Window, cx: &mut Context<Self>) {
        self.open_link_dialog(LinkKind::Symbolic, cx);
    }

    pub(crate) fn link_symbolic_relative(
        &mut self,
        _: &LinkSymbolicRelative,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_link_dialog(LinkKind::SymbolicRelative, cx);
    }

    /// Створює посилання з діалогу. Порожнє поле — нічого не робиться, як
    /// у `do_link`; відносні шляхи — від каталогу активної панелі.
    pub(crate) fn make_link(&mut self, kind: LinkKind, name: &str, existing: &str, target: &str, cx: &mut Context<Self>) {
        let cwd = self.list(self.active).cwd.clone();
        // Абсолютний шлях на панелі сервера — шлях на цьому сервері.
        let resolve = |path: &str| self.resolve_user_path(path, &cwd, crate::paths::Absolute::SameHost);
        let source = cwd.join(name);
        let (link, format, shown) = match kind {
            LinkKind::Hard => {
                if target.is_empty() {
                    return;
                }
                (resolve(target), "Cannot create link", target.to_string())
            }
            _ => {
                if existing.is_empty() || target.is_empty() {
                    return;
                }
                (resolve(target), "Cannot create symbolic link", existing.to_string())
            }
        };
        // Хибна адреса цілі — помилка людині, а не посилання в каталозі
        // панелі (codeReview260929 #82).
        let link = match link {
            Ok(link) => link,
            Err(bad) => {
                self.modals.error(bad.to_string());
                cx.notify();
                return;
            }
        };
        if let Some(parent) = link.parent()
            && !self.fs_allowed(crate::fsop::FsCommand::Link, Some(&parent), cx)
        {
            return;
        }
        // Існуючий шлях іде в посилання як є (`VPF_NO_CANON`). Задачею з
        // заглушкою (SO-5.5): чекач `zmc-cmd` дістає відповідь, коли
        // посилання вже є.
        let existing = std::path::PathBuf::from(existing);
        self.run_fs_task(cx, move |host, this, mut cx| async move {
            let result = match kind {
                LinkKind::Hard => host.files().hard_link(&source, &link).reply.await.map(drop),
                _ => host.files().symlink(&existing, &link).reply.await.map(drop),
            };
            this.update(&mut cx, |this, cx| {
                // `file_error_message`: формат, шлях і `unix_error_string`.
                if let Err(err) = result {
                    this.modals.error(format!("{format}\n{shown}\n{err}"));
                }
                this.fs_finish(None, 0, false, cx);
            });
        });
    }

    /// F-4.8: панелізація — панель показує результати замість каталогу.
    /// Поза пошуком — «Panelize» меню панелі (`panel_panelize_restore`).
    pub(crate) fn panelize(&mut self, action: &Panelize, _w: &mut Window, cx: &mut Context<Self>) {
        let side = action.side.unwrap_or(self.active);
        let (Some(results), Some(ticket)) = (self.modals.top_as::<crate::find_dialog::FindResults>(), self.modals.top_ticket()) else {
            if !self.input_layer().blocked()
                && let Some((root, names)) = self.list(side).panelize_saved()
            {
                self.panelize_in_background(side, root, names, cx);
            }
            return;
        };
        results.cancel.cancel();
        // `find_file`, `B_PANELIZE`: знахідки — шляхами від каталогу пошуку,
        // кожна один раз.
        let start = results.start_dir.clone();
        let base = start.display();
        let base = base.trim_end_matches('/');
        let mut names: Vec<String> = Vec::new();
        for hit in results.rows.iter().filter_map(|row| row.hit.as_ref()) {
            let path = hit.path().display();
            let name = path
                .strip_prefix(base)
                .map(|rest| rest.trim_start_matches('/').to_string())
                .filter(|rest| !rest.is_empty())
                .unwrap_or(path);
            if names.last() != Some(&name) {
                names.push(name);
            }
        }
        self.dismiss(ticket, cx);
        self.panelize_in_background(side, start, names, cx);
    }

    /// Імена від `root` — панелізованим списком панелі `side`. Кожне ім'я —
    /// `lstat`, на сервері це запит по мережі: не локальний корінь — у фоні.
    pub(crate) fn panelize_in_background(
        &mut self,
        side: Side,
        root: mc_vfs::VfsPath,
        names: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.panelize_replying(side, root, names, None, cx);
    }

    /// `panelize_in_background` з відповіддю `zmc-cmd` (PT-7.7): 0 — список
    /// ліг на панель; статус 1 — машина не відповіла (з причиною) чи панель
    /// тим часом пішла деінде (PT-7.8).
    pub(crate) fn panelize_replying(
        &mut self,
        side: Side,
        root: mc_vfs::VfsPath,
        names: Vec<String>,
        reply: Option<crate::cmd_server::ReplySender>,
        cx: &mut Context<Self>,
    ) {
        use crate::cmd_server::Reply;
        use mc_cmd::protocol::Status;
        // Панель тим часом пішла деінде — список їй уже не потрібен.
        // Машина не відповіла — панель лишається, як була, і каже чому
        // (PT-6.9). Продовження — завжди (адресат — вікно): відповідь
        // `zmc-cmd` потрібна й тоді, коли панель пішла деінде.
        // Панелізація — новий перехід панелі (CI-2.7): перехід, що ще
        // читається, скасовується, інакше він ліг би поверх списку, на який
        // уже відповіли 0; пізніший перехід так само перебиває її.
        let target = self.begin_nav(side);
        let asked = (root.clone(), names.clone());
        self.call_result(crate::targets::Target::Window, crate::call::Call::action(), move |host| host.panel().panelize(&asked.0, &asked.1), move |this, result, cx| {
            let answer = match (this.target_side(&target), result) {
                (None, _) => Reply::fail(Status::Failed, crate::cmd_server::PANEL_WENT_ELSEWHERE),
                (Some(side), Ok((root, items))) => {
                    this.list_mut(side).apply_panelize(mc_panel::Panelized::new(root, names, items));
                    Reply::ok(Vec::new())
                }
                (Some(side), Err(err)) => {
                    let text = err.to_string();
                    this.panelize_failed(side, root, err, crate::sftp::Connected::Panelize(names), cx);
                    Reply::fail(Status::Failed, text)
                }
            };
            if let Some(reply) = reply {
                let _ = reply.send(answer);
            }
        }, cx);
    }
}

/// Відповідь `zmc-cmd` на кінець файлової операції (PT-7.6, CI-2.7): 0 —
/// лише без помилок і не перервана; інакше статус 1 з тим, що бачить людина.
fn finished_reply(errors: usize, aborted: bool) -> crate::cmd_server::Reply {
    use crate::cmd_server::Reply;
    use mc_cmd::protocol::Status;
    if aborted {
        Reply::fail(Status::Failed, "aborted")
    } else if errors > 0 {
        Reply::fail(Status::Failed, format!("Errors: {errors}"))
    } else {
        Reply::ok(Vec::new())
    }
}

/// Яку маску збирають кнопки Chmod (`B_SETALL` та сусіди, `chmod.c:557`).
#[derive(Clone, Copy)]
pub(crate) enum ChmodMask {
    SetAll,
    MarkedAll,
    SetMarked,
    ClearMarked,
}

/// Що саме міняють кнопки Chown (`B_SETALL` та сусіди, `chown.c:420`).
#[derive(Clone, Copy)]
pub(crate) enum ChownWhat {
    Both,
    User,
    Group,
}

/// Номери й імена користувачів чи груп машини.
type IdNames = Vec<(u32, String)>;

/// Запис, над яким операція: шлях і чи це каталог — із запису панелі, щоб
/// підпис діалогу, що малюється щокадру, не питав ФС (на сервері — мережу).
#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub path: mc_vfs::VfsPath,
    pub is_dir: bool,
}

impl Target {
    pub(crate) fn of(entry: &mc_panel::FileEntry) -> Self {
        Self {
            path: entry.path(),
            is_dir: entry.is_dir(),
        }
    }
}

/// Підпис запиту операції — `panel_operate_generate_prompt` (`file.c:1875`):
/// `%o %f%n"%s"%m` для одного запису, `%o %d %f%m` для кількох. У Delete `%n`
/// — перевід рядка, а `%m` — знак питання; в інших — пробіл і
/// ` with source mask:`. Ім'я ріжеться посередині, щоб діалог не вилазив за
/// 64 знакомісця (`fmd_xlen = 64`, `file.c:2014`).
pub(crate) fn operate_prompt(op: &str, targets: &[Target], delete: bool) -> String {
    let is_dir = |target: &Target| target.is_dir;
    let tail = if delete { "?" } else { " with source mask:" };
    if let [target] = targets {
        let kind = if is_dir(target) { "directory" } else { "file" };
        let sep = if delete { "\n" } else { " " };
        let name = target
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let format_len = op.len() + 1 + kind.len() + 1 + 2 + 2 + tail.len();
        let name = if delete {
            mc_text::truncate_middle(&name, 64usize.saturating_sub(format_len + 4))
        } else {
            name
        };
        format!("{op} {kind}{sep}\"{name}\"{tail}")
    } else {
        let dirs = targets.iter().filter(|t| is_dir(t)).count();
        let kind = if dirs == targets.len() {
            "directories"
        } else if dirs > 0 {
            "files/directories"
        } else {
            "files"
        };
        format!("{op} {} {kind}{tail}", targets.len())
    }
}

/// `diff_two_paths` (`lib/util.c`): шлях до `file` від каталогу `dir`. MC
/// розкриває в обох символьні посилання; каталоги панелей Opsbox уже віддає
/// канонізованими, тож тут — лише текст шляхів. Як у MC, останній компонент
/// `dir` не вважається спільним, тож із того самого каталогу виходить
/// `../dir/file`.
pub(crate) fn diff_two_paths(dir: &std::path::Path, file: &std::path::Path) -> String {
    let resolve = |p: &std::path::Path| p.to_string_lossy().into_owned();
    let (first, second) = (resolve(dir), resolve(file));
    let (mut p, mut q) = (first.as_str(), second.as_str());
    while let (Some((p_head, p_rest)), Some((q_head, q_rest))) = (p.split_once('/'), q.split_once('/')) {
        if p_head != q_head {
            break;
        }
        p = p_rest;
        q = q_rest;
    }
    // `p--` стає на `/` перед рештою; кожен `/` далі — ще один `../`.
    let ups = p.matches('/').count() + 1;
    format!("{}{q}", "../".repeat(ups))
}

#[cfg(test)]
mod link_tests {
    use super::*;

    /// R-109, PT-7.6: `Copy` з помилками — статус 1 «Errors: N», перерваний
    /// — «aborted», без помилок — 0.
    #[test]
    fn відповідь_на_кінець_операції() {
        let reply = |errors, aborted| {
            let reply = finished_reply(errors, aborted);
            (reply.status() as u8, reply.message().to_string())
        };
        assert_eq!(reply(0, false), (0, String::new()));
        assert_eq!(reply(2, false), (1, "Errors: 2".to_string()));
        assert_eq!(reply(0, true), (1, "aborted".to_string()));
        assert_eq!(reply(3, true), (1, "aborted".to_string()));
    }

    #[test]
    fn відносний_шлях_як_у_mc() {
        let base = std::path::Path::new("/nonexistent-zmc/x");
        assert_eq!(
            diff_two_paths(&base.join("tdir"), &base.join("tdir/beta.rs")),
            "../tdir/beta.rs"
        );
        assert_eq!(
            diff_two_paths(&base.join("a/b"), &base.join("c/f")),
            "../../c/f"
        );
    }
}
