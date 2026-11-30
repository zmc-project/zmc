//! Переходи панелі: каталог читає Opsbox (doc/SPEC-zmc.md §30 P-6.1),
//! прочитане приходить у модель панелі подією — перехід (`open`,
//! `open_history`) чи перечитування (`refresh`), B-124: історія й курсор на
//! каталозі, з якого вийшли, — справа моделі. Клавіші, набрані, поки каталог читається, ідуть уже в
//! новий каталог, як у MC.

use mc_vfs::{VfsError, VfsPath};

use super::*;
use crate::targets::Target;

/// Клавіші, натиснуті, поки каталог читається у фоні: вони йдуть у новий
/// каталог, коли він прочитаний, — як набір наперед у MC, що блокує на
/// читанні. Інакше Down і Enter діяли б на старий список. Esc скасовує
/// перехід (мертвий мережевий диск не тримає клавіатуру).
#[derive(Default)]
pub(crate) enum Typeahead {
    #[default]
    Idle,
    /// Перехід панелі, на який чекають клавіші.
    Pending(Target, Vec<gpui::Keystroke>),
    Cancelled(Target),
}

/// Typeahead свого переходу: задача переходу, відпущена недоведеною
/// (новий перехід, скидання сесії), знімає його разом із собою — інакше
/// перехоплювач їв би клавіші вікна далі (EN-13.2).
struct TypeaheadGuard {
    typeahead: std::rc::Rc<std::cell::RefCell<Typeahead>>,
    addressee: Target,
}

impl Drop for TypeaheadGuard {
    fn drop(&mut self) {
        let mut state = self.typeahead.borrow_mut();
        if matches!(&*state, Typeahead::Pending(waited, _) | Typeahead::Cancelled(waited) if *waited == self.addressee) {
            *state = Typeahead::Idle;
        }
    }
}

/// Частина відповіді `zmc-cmd` на перехід чи перечитування (CI-2.7):
/// кінчається з продовження переходу. Перехід, що не ліг (його перебив інший
/// перехід тієї самої панелі, скасовано, вікно закрилось), — частина,
/// відпущена недоведеною, — дає «panel went elsewhere».
struct NavReply(Option<crate::cmd_server::CommandReply>);

impl NavReply {
    /// Відповідь іде далі — іншому переходу.
    fn pass(mut self) -> Option<crate::cmd_server::CommandReply> {
        self.0.take()
    }

    /// Перехід дійшов до кінця: `Err` — текст того, що побачила людина.
    fn send(mut self, outcome: Result<(), String>) {
        match (self.0.take(), outcome) {
            (Some(reply), Ok(())) => reply.done(),
            (Some(reply), Err(text)) => reply.fail(text),
            (None, _) => {}
        }
    }
}

impl Drop for NavReply {
    fn drop(&mut self) {
        if let Some(reply) = self.0.take() {
            reply.fail(crate::cmd_server::PANEL_WENT_ELSEWHERE);
        }
    }
}

/// Куди йде панель.
pub(crate) enum Nav {
    /// Enter на каталозі (або на `..`).
    Enter,
    /// До батьківського каталогу.
    Up,
    /// У каталог.
    Load(VfsPath),
    /// У каталог, а не вийшло — це повідомлення (`cd`, Quick cd, hotlist:
    /// «Cannot change directory to» MC, `cd_error_message`, а не загальне про читання каталогу).
    Cd(VfsPath, String),
    /// Назад / вперед по історії каталогів.
    HistoryBack,
    HistoryForward,
}

/// Що зробити, коли каталог прочитано.
enum Step {
    Load(VfsPath),
    Cd(VfsPath, String),
    Up { from: VfsPath },
    History { from: usize, to: usize },
}

/// Каталог, відкритий переходом (PT-6.21): `Dir` і, коли його вже просили,
/// стеження — поставлене конвеєром разом з `open`. Зміни, що прийшли, поки
/// перехід ішов, чекають у каналі; не ліг перехід — кидається з ними.
pub(crate) struct Opened {
    pub(crate) dir: mc_session::Dir,
    watch: Option<(mc_session::DirWatch, futures::channel::mpsc::UnboundedReceiver<mc_session::DirChange>)>,
}

impl Opened {
    pub(crate) fn new(dir: mc_session::Dir, watch: bool) -> Self {
        let watch = watch.then(|| dir.watch());
        Self { dir, watch }
    }

    /// Каталог зі стеженням: не просили — тепер (`Dir` копить зміни від
    /// відкриття, PT-6.20).
    #[allow(clippy::type_complexity)]
    fn watched(self) -> (mc_session::Dir, mc_session::DirWatch, futures::channel::mpsc::UnboundedReceiver<mc_session::DirChange>) {
        let (watch, changes) = match self.watch {
            Some(watch) => watch,
            None => self.dir.watch(),
        };
        (self.dir, watch, changes)
    }
}

impl McShell {
    /// Перехід панелі. Почала його дія команди протоколу (`CdParent`,
    /// `CdChild`, Enter на каталозі) — він кінчає свою частину її відповіді.
    pub(crate) fn navigate(&mut self, side: Side, nav: Nav, cx: &mut Context<Self>) {
        let reply = self.command_part();
        self.navigate_replying(side, nav, reply, cx);
    }

    /// `navigate` з відповіддю `zmc-cmd` (CI-1.2, CI-2.7): той самий перехід,
    /// що з клавіші, а відповідь — з його продовження: 0 — панель у каталозі
    /// чи йти нікуди (`..` з кореня); статус 1 — текст показаної помилки чи
    /// «panel went elsewhere».
    pub(crate) fn navigate_replying(&mut self, side: Side, nav: Nav, reply: Option<crate::cmd_server::CommandReply>, cx: &mut Context<Self>) {
        let reply = NavReply(reply);
        let list = self.list(side);
        // `..` з кореня сервера SFTP — туди, звідки підключались.
        let leaving = matches!(nav, Nav::Up)
            || matches!(&nav, Nav::Enter if list.selected().is_some_and(|e| e.is_parent));
        if leaving && let Some(back) = self.sftp_leave(&list.cwd) {
            self.navigate_replying(side, Nav::Load(back), reply.pass(), cx);
            return;
        }
        let step = match nav {
            Nav::Enter => match list.selected() {
                Some(entry) if entry.is_parent => Self::up_step(list),
                Some(entry) if entry.sorts_as_dir() => Some(Step::Load(entry.path())),
                _ => None,
            },
            Nav::Up => Self::up_step(list),
            Nav::Load(path) => Some(Step::Load(path)),
            Nav::Cd(path, failure) => Some(Step::Cd(path, failure)),
            Nav::HistoryBack => {
                let at = list.history_position();
                (at > 0).then(|| Step::History { from: at, to: at - 1 })
            }
            Nav::HistoryForward => {
                let at = list.history_position();
                (at + 1 < list.history().len()).then(|| Step::History { from: at, to: at + 1 })
            }
        };
        let Some(step) = step else {
            reply.send(Ok(()));
            return;
        };
        let target = match &step {
            Step::Load(path) | Step::Cd(path, _) => path.clone(),
            Step::Up { from } => from.parent().unwrap_or_else(|| from.clone()),
            Step::History { to, .. } => list.history()[*to].clone(),
        };
        let addressee = self.begin_nav(side);
        // `open`, конвеєром стеження на відкритому і, для активної панелі,
        // прихований `cd` у нього — одним пакетом; чекати — лише прочитаного
        // (PT-6.21, PT-3.25).
        let (opened, read) = self.open_dir(target.clone(), true);
        if side == self.active
            && let Some(opened) = &opened
        {
            self.hide_shell_into(&opened.dir, &target, cx);
        }
        // Клавіші чекають лише на перехід активної панелі: сусідня
        // перечитується, не забираючи клавіатури.
        if side == self.active {
            *self.typeahead.borrow_mut() = Typeahead::Pending(addressee.clone(), Vec::new());
        }
        let typeahead = self.typeahead.clone();
        let window = self.window_handle;
        let guard = TypeaheadGuard { typeahead: typeahead.clone(), addressee: addressee.clone() };
        // Перехід — задача вмісту: новий її замінює, і відпущена задача
        // скасовується разом зі своєю відповіддю.
        let task = cx.spawn(async move |this, cx| {
            let _guard = guard;
            let listing = read.await;
            // Стан береться окремим виразом: позичання з `match` жило б до
            // кінця виразу, і повернення стану нижче впало б на другому
            // позиченні.
            let state = std::mem::take(&mut *typeahead.borrow_mut());
            let keys = match state {
                Typeahead::Pending(waited, keys) if waited == addressee => Some(keys),
                Typeahead::Cancelled(waited) if waited == addressee => None,
                // Чекають не на цей перехід — стан лишається, а перехід
                // застосовується без клавіш (новіший перехід цієї ж панелі
                // відсіє перевірка номера нижче).
                other => {
                    *typeahead.borrow_mut() = other;
                    Some(Vec::new())
                }
            };
            let applied = this
                .update(cx, |this, cx| {
                    // Панель тим часом пішла деінде або перехід скасовано —
                    // прочитане вже не потрібне. Вміст — хоч би на якому боці
                    // він тепер стояв (Ctrl+U).
                    let side = this.target_side(&addressee);
                    if let (Some(side), Some(_)) = (side, &keys) {
                        let outcome = this.apply_step(side, step, listing, opened, cx);
                        reply.send(outcome);
                        cx.notify();
                    }
                    side.is_some()
                })
                .unwrap_or(false);
            if let (true, Some(keys), Some(window)) = (applied, keys, window) {
                cx.update_window(window, |_, window, cx| {
                    for key in keys {
                        window.dispatch_keystroke(key, cx);
                    }
                })
                .ok();
            }
        });
        self.content_mut(side).loading = Some(task);
    }

    /// Перехоплення клавіш, поки каталог читається (`Typeahead`).
    /// Esc скасовує перехід (O-1.4a): задача читання кидається, а з нею
    /// запит і замітка очікування (codeReview261018 R-20, R-50).
    pub(crate) fn watch_typeahead(&mut self, cx: &mut Context<Self>) {
        let typeahead = self.typeahead.clone();
        let shell = cx.entity().downgrade();
        let subscription = cx.intercept_keystrokes(move |event, _, cx| {
            let mut state = typeahead.borrow_mut();
            let Typeahead::Pending(waited, keys) = &mut *state else {
                return;
            };
            if event.keystroke.key == "escape" && event.keystroke.modifiers == gpui::Modifiers::none() {
                let addressee = waited.clone();
                *state = Typeahead::Cancelled(addressee.clone());
                let shell = shell.clone();
                cx.defer(move |cx| {
                    shell.update(cx, |this, cx| this.cancel_nav(&addressee, cx)).ok();
                });
            } else {
                keys.push(event.keystroke.clone());
            }
            cx.stop_propagation();
        });
        self.typeahead_subscription = Some(subscription);
    }

    /// Прочитане — у панель. `Err` — текст того, що побачила людина
    /// (повідомлення, питання сервера): відповідь `zmc-cmd` (CI-2.7).
    fn apply_step(&mut self, side: Side, step: Step, listing: Result<mc_panel::Listing, VfsError>, opened: Option<Opened>, cx: &mut Context<Self>) -> Result<(), String> {
        // Перший перелік — частина першого стану вікна (`startup`).
        self.startup_panel(side, cx);
        // Не прочитався — панель лишається, як була, і каже чому; сервер,
        // що просить пароль чи довіри до ключа, — питання до людини.
        // Перечитувати на головному потоці не можна: на сервері це мережа.
        let listing = match listing {
            Ok(listing) => listing,
            Err(VfsError::Connect(err)) => {
                let target = match &step {
                    Step::Load(path) | Step::Cd(path, _) => Some(path.clone()),
                    Step::Up { from } => from.parent(),
                    Step::History { to, .. } => self.list(side).history().get(*to).cloned(),
                };
                // Людина бачить питання пароля чи ключа; скрипт — причину.
                let text = match &target {
                    Some(target) => format!("cannot connect to {}: {err}", target.display()),
                    None => format!("cannot connect: {err}"),
                };
                if let Some(target) = target {
                    self.sftp_connect_failed(side, target, err, crate::sftp::Connected::Enter, cx);
                }
                return Err(text);
            }
            // Каталогу з історії вже нема — крок далі в той самий бік, мовчки,
            // як MC: «skip directories that present in history but absent in
            // file system» (`panel.c:3436`; codeReview261009 #22).
            Err(_) if matches!(step, Step::History { from, .. } if self.list(side).history_position() == from) => {
                let Step::History { from, to } = step else { return Ok(()) };
                self.list_mut(side).skip_history(to);
                self.navigate(side, if to < from { Nav::HistoryBack } else { Nav::HistoryForward }, cx);
                return Ok(());
            }
            Err(err) => {
                let text = match &step {
                    // `file_error_message` (`util.c:85`): за текстом — причина.
                    Step::Cd(_, failure) => format!("{failure}\n{err}"),
                    _ => format!("Cannot read directory contents\n{err}"),
                };
                self.modals.error(text.clone());
                return Err(text);
            }
        };
        let select = self.take_select(side);
        let list = self.list_mut(side);
        // Перехід — подією моделі з прочитаним каталогом (B-124).
        let applied = match step {
            Step::Load(_) | Step::Cd(..) => {
                list.open(listing);
                true
            }
            Step::Up { from } if list.cwd == from => {
                list.open(listing);
                true
            }
            Step::History { from, to } if list.history_position() == from => {
                list.open_history(to, listing);
                true
            }
            _ => false,
        };
        if let Some(name) = select {
            list.select_by_name(&name);
        }
        if applied && let Some(opened) = opened {
            self.attach_dir(side, opened, cx);
        }
        self.valise_dirs_changed(cx);
        // Перехід активної панелі — current dir; бекенд Prompt іде за ним
        // (SL-9.2). Прихований `cd` уже пішов конвеєром на початку переходу
        // (PT-3.25); тут — лише коли Shell звільнився чи каталог назвався
        // інакше, ніж його просили.
        if side == self.active {
            self.sync_shell_dir(cx);
        }
        Ok(())
    }

    /// Каталог переходу лягає у вміст `side` (P-6.1, PT-6.21): панель
    /// тримає `Dir` зі стеженням, Opsbox каже, що каталог змінився, — панель
    /// перечитується тим самим `Dir`. Окремого стеження після читання нема:
    /// його поставив перехід.
    fn attach_dir(&mut self, side: Side, opened: Opened, cx: &mut Context<Self>) {
        let cwd = self.list(side).cwd.clone();
        let (dir, watch, mut changes) = opened.watched();
        let watched = cwd.clone();
        // Стеження належить вмісту: після Ctrl+U воно їде з ним.
        let content = self.content(side).id;
        let task = cx.spawn(async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(change) = changes.next().await {
                let alive = this.update(cx, |this, cx| match change {
                    mc_session::DirChange::Changed => this.dir_changed(content, &watched, cx),
                    mc_session::DirChange::Gone => this.dir_gone(content, &watched, cx),
                });
                if alive.is_err() || change == mc_session::DirChange::Gone {
                    break;
                }
            }
        });
        self.content_mut(side).watch = Some(crate::panel::PanelDir { path: cwd, dir, _watch: watch, _task: task });
    }

    /// Стеженню кінець (PT-6.8): каталог видалено чи переміщено, а під тим
    /// самим шляхом міг з'явитися новий. Старе стеження — геть, панель
    /// перечитується звичайним переходом, що ставить стеження наново;
    /// каталогу нема — як для каталогу, що не прочитався.
    fn dir_gone(&mut self, content: u64, watched: &VfsPath, cx: &mut Context<Self>) {
        let Some(side) = self.side_of(content) else {
            return;
        };
        if self.content(side).watch.as_ref().is_some_and(|held| held.path == *watched) {
            // Задача стеження саме доходить до кінця: кидається після неї.
            let ended = self.content_mut(side).watch.take();
            cx.defer(move |_| drop(ended));
        }
        let list = self.list(side);
        if list.panelized || list.cwd != *watched {
            return;
        }
        self.reload_panel(side, cx);
    }

    /// Каталог панелі змінився на диску: перечитати тим самим `Dir`
    /// (PT-6.21), не заважаючи переходу, що саме йде, — перехід новіший за це
    /// перечитування.
    fn dir_changed(&mut self, content: u64, watched: &VfsPath, cx: &mut Context<Self>) {
        let Some(side) = self.side_of(content) else {
            return;
        };
        let list = self.list(side);
        if list.panelized || list.cwd != *watched {
            return;
        }
        let Some(dir) = self.content(side).watch.as_ref().filter(|held| held.path == *watched).map(|held| held.dir.clone()) else {
            return;
        };
        let target = list.cwd.clone();
        let addressee = self.content_target(side);
        let panel = self.content_mut(side);
        panel.reload += 1;
        let reload = panel.reload;
        let read = dir.list();
        // Нове перечитування замінює попереднє; перехід (новіше покоління)
        // робить його застарілим.
        let task = cx.spawn(async move |this, cx| {
            let listing = read.await;
            this.update(cx, |this, cx| {
                let Some(side) = this.target_side(&addressee) else {
                    return;
                };
                let list = this.list(side);
                if this.content(side).reload != reload || list.cwd != target || list.panelized {
                    return;
                }
                match listing {
                    Ok(listing) => {
                        this.list_mut(side).refresh(crate::link::panel_listing(listing));
                        cx.notify();
                    }
                    // Під тим самим шляхом — інший каталог: перечитати
                    // звичайним відкриттям, з новим `Dir` і стеженням.
                    Err(VfsError::Changed(_)) => this.reload_panel(side, cx),
                    // Каталог зник — найближчий наявний батько, як у MC.
                    Err(_) if target.is_local() => this.load_existing_parent(side, target, NavReply(None), cx),
                    Err(_) => {}
                }
            })
            .ok();
        });
        self.content_mut(side).reloading = Some(task);
    }

    /// Панель — у каталог `dir`, курсор на `select`. Читання — як у
    /// будь-якого переходу (DR-078): швидке — одразу, довге — у фоні, і
    /// курсор ставиться, коли прочитано.
    pub(crate) fn load_and_select(&mut self, side: Side, dir: VfsPath, select: Option<std::ffi::OsString>, cx: &mut Context<Self>) {
        self.select_after_load(side, select);
        self.navigate(side, Nav::Load(dir), cx);
    }

    fn apply_reload(&mut self, side: Side, target: VfsPath, listing: Result<mc_panel::Listing, VfsError>, opened: Option<Opened>, reply: NavReply, cx: &mut Context<Self>) {
        let select = self.take_select(side);
        let list = self.list_mut(side);
        match listing {
            Ok(listing) => {
                list.refresh(listing);
                if let Some(name) = select {
                    list.select_by_name(&name);
                }
                if let Some(opened) = opened {
                    self.attach_dir(side, opened, cx);
                }
                reply.send(Ok(()));
            }
            // Локальний каталог зник — найближчий наявний батько
            // (`panel_recursive_cd_to_parent`, `panel.c:4641`), а не список
            // зниклого.
            Err(_) if target.is_local() => self.load_existing_parent(side, target, reply, cx),
            // Сервер і архів: список лишається, а людина бачить, чому він не
            // оновився.
            Err(err) => {
                let text = format!("Cannot read directory contents\n{err}");
                list.last_error = Some(err.to_string());
                if self.can_show_modal() {
                    self.modals.error(text.clone());
                }
                reply.send(Err(text));
            }
        }
    }

    /// Панелізація чи її перечитування не вдались (PT-6.9): список
    /// лишається, як був, а причина — тим самим шляхом, що для каталогу, який
    /// не прочитався; машина, що просить пароль чи довіри до ключа, — питання
    /// людині, після підключення — `then`.
    pub(crate) fn panelize_failed(&mut self, side: Side, root: VfsPath, err: VfsError, then: crate::sftp::Connected, cx: &mut Context<Self>) {
        match err {
            VfsError::Connect(err) => self.sftp_connect_failed(side, root, err, then, cx),
            err => {
                self.list_mut(side).last_error = Some(err.to_string());
                if self.can_show_modal() {
                    self.modals.error(format!("Cannot read directory contents\n{err}"));
                }
            }
        }
    }

    /// Каталог панелі зник: перший наявний предок.
    fn load_existing_parent(&mut self, side: Side, gone: VfsPath, reply: NavReply, cx: &mut Context<Self>) {
        let target = self.begin_nav(side);
        let mut reads = Vec::new();
        let mut dir = gone.parent();
        // Проміжні каталоги — без стеження: `Dir`, на якому `watch` не
        // кликали, знімає його, щойно кинутий (PT-6.20); стеження ставить
        // той, що ляже.
        while let Some(parent) = dir {
            dir = parent.parent();
            reads.push(self.open_dir(parent, false));
        }
        let task = cx.spawn(async move |this, cx| {
            for (opened, read) in reads {
                if let Ok(listing) = read.await {
                    this.update(cx, |this, cx| {
                        if let Some(side) = this.target_side(&target) {
                            let path = listing.path().clone();
                            reply.send(this.apply_step(side, Step::Load(path), Ok(listing), opened, cx));
                            cx.notify();
                        }
                    })
                    .ok();
                    return;
                }
            }
        });
        self.content_mut(side).loading = Some(task);
    }

    fn up_step(list: &mc_panel::FileList) -> Option<Step> {
        list.cwd.parent().is_some().then(|| Step::Up { from: list.cwd.clone() })
    }

    /// Перехід `addressee` скасовано: його задача — геть.
    fn cancel_nav(&mut self, addressee: &crate::targets::Target, cx: &mut Context<Self>) {
        if let Some(side) = self.target_side(addressee) {
            self.content_mut(side).loading = None;
            cx.notify();
        }
    }

    /// Новий перехід вмісту панелі `side`: адресат для його відповіді;
    /// відповіді попередніх переходів цього вмісту застарівають, а задача
    /// переходу, що ще йде, кидається разом зі своєю відповіддю («panel went
    /// elsewhere») і typeahead — хоч би яким був новий перехід, зі своєю
    /// задачею чи без неї (EN-13.2).
    pub(crate) fn begin_nav(&mut self, side: Side) -> crate::targets::Target {
        let content = self.content_mut(side);
        content.loading = None;
        content.nav += 1;
        let generation = content.nav;
        // Ім'я для курсора належить першому переходу після того, як його
        // поставили; перехід, що не відбувся, забирає його з собою
        // (codeReview260929 #77).
        content.pending_select = match content.pending_select.take() {
            Some((None, name)) => Some((Some(generation), name)),
            _ => None,
        };
        Target::Content(content.id, generation)
    }

    /// Ім'я для курсора, якщо його ставили для переходу, що застосовується.
    fn take_select(&mut self, side: Side) -> Option<std::ffi::OsString> {
        let content = self.content_mut(side);
        match content.pending_select.take() {
            Some((Some(owner), name)) if owner == content.nav => Some(name),
            _ => None,
        }
    }

    /// Курсор — на `name` після наступного переходу чи перечитування панелі.
    pub(crate) fn select_after_load(&mut self, side: Side, name: Option<std::ffi::OsString>) {
        self.content_mut(side).pending_select = name.map(|name| (None, name));
    }

    /// Перечитати панель у фоні (`reload`): курсор і позначки — за іменами,
    /// у момент, коли прочитане прийшло.
    pub(crate) fn reload_panel(&mut self, side: Side, cx: &mut Context<Self>) {
        let list = self.list(side);
        // Панелізований список — `lstat` кожного запису в Opsbox.
        if list.panelized {
            let Some(host) = self.quiet() else {
                return;
            };
            let (root, names) = (list.cwd.clone(), list.panelized_names());
            let task = host.panel().restat(&root, &names);
            // Доповнення до каталогу: вмісту, поки він у тому самому каталозі.
            let panel = self.content_dir_target(side);
            // `zmc-cmd Reread` чекає й цього перечитування (CI-2.7).
            let reply = NavReply(self.command_part());
            cx.spawn(async move |this, cx| {
                let items = task.await;
                this.update(cx, |this, cx| {
                    let Some(side) = this.target_side(&panel) else {
                        return;
                    };
                    let list = this.list_mut(side);
                    if !list.panelized || list.cwd != root {
                        return;
                    }
                    match items {
                        Ok(items) => {
                            list.set_panelized_entries(mc_panel::panel_entries(&root, items));
                            reply.send(Ok(()));
                        }
                        // Машина не відповіла — список лишається, як був
                        // (PT-6.9).
                        Err(err) => {
                            let text = err.to_string();
                            this.panelize_failed(side, root, err, crate::sftp::Connected::Restat, cx);
                            reply.send(Err(text));
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
            return;
        }
        let target = list.cwd.clone();
        let addressee = self.begin_nav(side);
        // На обліку, як перехід (`navigate`): довге перечитування людина бачить,
        // а `zmc-cmd Reread` відповідає, коли воно скінчилось (PT-7.7).
        // Відкриття наново: новий `Dir` і стеження (після переприв'язки
        // старий мертвий, PT-6.21; каталог міг підмінитись).
        let (opened, read) = self.open_dir(target.clone(), true);
        // Перечитування, почате `zmc-cmd Reread`, кінчає свою частину його
        // відповіді (CI-2.7); перебите переходом — «panel went elsewhere».
        let reply = NavReply(self.command_part());
        let task = cx.spawn(async move |this, cx| {
            let listing = read.await;
            this.update(cx, |this, cx| {
                if let Some(side) = this.target_side(&addressee) {
                    this.apply_reload(side, target, listing, opened, reply, cx);
                    cx.notify();
                }
            })
            .ok();
        });
        self.content_mut(side).loading = Some(task);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd_server::{CommandReply, PANEL_WENT_ELSEWHERE};
    use futures::channel::oneshot;
    use mc_cmd::protocol::Status;

    fn status(receiver: &mut oneshot::Receiver<crate::cmd_server::Reply>) -> Option<(Status, String)> {
        receiver.try_recv().ok().flatten().map(|reply| (reply.status(), reply.message().to_string()))
    }

    /// Перехід, якого не стало (перебив інший, Esc), кінчає частину
    /// відповіді «panel went elsewhere»; перехід, якому йти нікуди (`..` з
    /// кореня), — успіхом, як клавіша (R-24).
    #[test]
    fn частина_переходу() {
        let (sender, mut receiver) = oneshot::channel();
        drop(NavReply(Some(CommandReply::new(sender))));
        assert_eq!(status(&mut receiver), Some((Status::Failed, PANEL_WENT_ELSEWHERE.into())));
        let (sender, mut receiver) = oneshot::channel();
        NavReply(Some(CommandReply::new(sender))).send(Ok(()));
        assert_eq!(status(&mut receiver), Some((Status::Ok, String::new())));
    }
}
